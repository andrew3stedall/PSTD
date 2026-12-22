"""Checks mail-index against CONTRACT.md with an exhaustive reference search.

    cargo build --release --bins --examples
    python3 tests/acceptance.py [--quick] [TestCase.test_name ...]

Standard library only. --quick skips the memory test.
"""
import csv
import hashlib
import http.client
import io
import json
import os
import random
import shutil
import signal
import socket
import socketserver
import subprocess
import sys
import tempfile
import time
import unittest
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime, timezone
from pathlib import Path
from threading import Barrier, Event, Thread
from types import SimpleNamespace
from unittest import mock

HERE = Path(__file__).resolve().parent.parent
PROTOTYPE = HERE.parent / "prototypes" / "storage-search"
sys.path[:0] = [str(PROTOTYPE / "fields"), str(PROTOTYPE / "deploy")]
sys.dont_write_bytecode = True
import unicodedata as ud

import phrase_cases
import verify

RELEASE = HERE / "target" / os.environ.get("MAIL_INDEX_PROFILE", "release")
EXE = os.environ.get("MAIL_INDEX", str(RELEASE / "mail-index"))
FIXTURE = str(RELEASE / "examples" / "export_fixture")
CORPUS = str(RELEASE / "examples" / "gen_corpus")
STATES = ["INDEXED", "ENCRYPTED", "FAILED", "UNSUPPORTED", "PENDING"]
QUICK = "--quick" in sys.argv
BCC = ("--include-bcc", "yes")

LEMMAS = {}
for line in (HERE / "lemma_en.txt").read_text().splitlines():
    if line and not line.startswith("#"):
        for form in line.split():
            LEMMAS.setdefault(form, set()).update(line.split())


# Reference search ----------------------------------------------------------

def clause(c, text):
    (mode, value), = c.items()
    if mode == "any":
        return any(clause(x, text) for x in value)
    if mode == "phrase":
        return phrase_cases.matches("phrase", value, text)
    if mode == "ordered":
        return phrase_cases.matches("ordered", value["text"], text, value.get("max_extra_words", 0))
    have = set(phrase_cases.words(text))
    if mode == "all":
        return {w for s in value for w in phrase_cases.words(s)} <= have
    return all(have & ({w} | LEMMAS.get(w, set())) for w in phrase_cases.words(value["text"]))


def fold(s):
    return ud.normalize("NFC", ud.normalize("NFC", s).casefold())


def name_matches(c, name):
    if name is None:
        return False
    for mode, value in c.items():
        if mode == "exact":
            if fold(value) != fold(name):
                return False
        elif mode == "extension":
            stem, dot, ext = fold(name).rpartition(".")
            if not stem or ext != fold(value):
                return False
        elif not clause({mode: value}, name):
            return False
    return True


def address(a):
    local, at, domain = a.rpartition("@")
    return local + at + domain.lower()


def micros(s):
    d = datetime.fromisoformat(s) - datetime(1970, 1, 1, tzinfo=timezone.utc)
    return (d.days * 86400 + d.seconds) * 10**6 + d.microseconds


def person_matches(m, key, value):
    """A filter on participants, or None for another key."""
    roles = {"sender": ["FROM"], "recipient": ["TO"], "cc": ["CC"], "bcc": ["BCC"],
             "any_participant": ["FROM", "TO", "CC", "BCC"]}
    if key in roles:
        return any(p["role_name"] in roles[key] and p["smtp_exact"] in map(address, value)
                   for p in m["people"] if p["smtp_exact"])
    if key == "domain":
        want = [value["role"].upper()] if "role" in value else roles["any_participant"]
        return any(p["role_name"] in want and p["domain_ascii"] == value["exact"].lower() for p in m["people"])


def search(mail, q):
    hits = []
    for m in mail:
        matched, anywhere = [], None
        for key, value in q.items():
            if key == "limit":
                continue
            if key == "not":
                ok = not any(person_matches(m, k, v) for k, v in value.items())
            elif (person := person_matches(m, key, value)) is not None:
                ok = person
            elif key == "date_range":
                t = m["sent_us"]
                ok = (t is not None and ("from" not in value or micros(value["from"]) <= t)
                      and ("before" not in value or t < micros(value["before"])))
            elif key == "scopes":
                ok = m["scope_id"] in value
            elif key == "subject":
                ok = clause(value, m["subject"] or "")
            elif key == "body":
                ok = clause(value, "".join(m["body"]))
            elif key == "anywhere":
                anywhere = [{"field": f} for f, text in (("subject", m["subject"] or ""), ("body", "".join(m["body"])))
                            if clause(value, text)]
                for a in sorted(m["files"], key=lambda a: a["key"].encode()):
                    anywhere += [{"field": f"attachment_{f}", "attachment_key": a["key"]}
                                 for f, text in (("name", a["name"] or ""), ("content", "".join(a["text"])))
                                 if clause(value, text)]
                ok = bool(anywhere)
            else:
                matched = [a["key"] for a in m["files"]
                           if ("name" not in value or name_matches(value["name"], a["name"]))
                           and ("content" not in value or a["state"] == "INDEXED"
                                and clause(value["content"], "".join(a["text"])))]
                ok = bool(matched)
            if not ok:
                break
        else:
            hits.append((m, sorted(matched, key=str.encode), anywhere))
    hits.sort(key=lambda h: order(h[0]))
    return [expected_hit(*h) for h in hits[:q.get("limit", 50)]]


def order(m):
    return (m["sent_us"] is None, -(m["sent_us"] or 0), m["msg_key"].encode())


def expected_hit(m, matched, anywhere):
    return {
        **({} if anywhere is None else {"matched_anywhere": anywhere}),
        "key": m["msg_key"], "rev": m["rev"], "scope": m["scope_id"], "sent_us": m["sent_us"],
        "subject": m["subject"],
        "from": [p["smtp_exact"] or p["display_name"] or "" for p in m["people"]
                 if p["role_name"] == "FROM"],
        "attachments": [{"key": a["key"], "name": a["name"], "state": a["state"]}
                        for a in sorted(m["files"], key=lambda a: a["key"].encode())],
        "matched_attachments": matched}


# Fixtures ------------------------------------------------------------------

def person(role, smtp=None, name=None):
    return {"role_name": role, "display_name": name, "address_type": "SMTP" if smtp else "EX",
            "smtp_exact": smtp, "domain_ascii": smtp.rpartition("@")[2] if smtp else None}


def attached(key, name="file.txt", text=None, state=None):
    return {"key": key, "name": name, "text": text or [],
            "state": state or ("INDEXED" if text else "ENCRYPTED")}


def message(key, sent=0, subject="", body=(), people=(), files=(), seq=1, scope="t1", op="UPSERT", rev=None):
    m = {"msg_key": key, "rev": rev or f"r{seq}", "source_seq": seq, "op": op, "scope_id": scope,
         "sent_us": sent, "subject": subject, "body": list(body), "people": list(people),
         "files": list(files)}
    m["payload_hash"] = hashlib.sha256(json.dumps(m, sort_keys=True).encode()).hexdigest()
    return m


def deleted(key, seq):
    return message(key, None, None, seq=seq, op="DELETE")


def tables(mail):
    t = {"head": [], "participant": [], "attachment": [], "chunk": []}
    for doc, m in enumerate(sorted(mail, key=order)):
        ids = {"doc_no": doc, "msg_key": m["msg_key"], "rev": m["rev"]}
        t["head"].append({**ids, **{k: m[k] for k in (
            "source_seq", "op", "payload_hash", "scope_id", "sent_us", "subject")},
            "visible_participant_rows": len(m["people"]), "attachment_rows": len(m["files"]),
            "body_parts": len(m["body"])})
        for i, p in enumerate(m["people"]):
            t["participant"].append({**ids, "ordinal_no": i, **p})
        for i, s in enumerate(m["body"]):
            t["chunk"].append({**ids, "source_kind": "BODY", "attachment_key": None,
                               "part_no": i, "chunk_text": s})
        for a in sorted(m["files"], key=lambda a: a["key"].encode()):
            t["attachment"].append({**ids, "attachment_key": a["key"],
                                    "original_basename": a["name"],
                                    "extraction_state": a["state"], "text_parts": len(a["text"])})
            for i, s in enumerate(a["text"]):
                t["chunk"].append({**ids, "source_kind": "ATTACHMENT", "attachment_key": a["key"],
                                   "part_no": i, "chunk_text": s})
    return t


class Base(unittest.TestCase):
    maxDiff = 4000

    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="acceptance-", dir=HERE / "target"))
        self.addCleanup(shutil.rmtree, self.tmp, ignore_errors=True)
        self.root = self.tmp / "root"
        self.root.mkdir()
        self.serial = 0

    def path(self, name):
        self.serial += 1
        return self.tmp / f"{name}{self.serial}"

    def spec(self, shards, parent=None, run=None, watermark=1, epoch=1):
        shards = [tables(s) for s in shards]
        return {"version": 1, "run": run or f"run{self.serial}", "parent": parent,
                "kind": "delta" if parent else "bootstrap", "policy_epoch": epoch,
                "watermark": watermark, "work_count": sum(len(s["head"]) for s in shards),
                "shards": shards}

    def export(self, spec):
        out = self.path("export")
        out.mkdir()
        (out / "spec").write_text(json.dumps(spec))
        subprocess.run([FIXTURE, out / "spec", out], check=True)
        return out

    def run_exe(self, *args, fails=False):
        p = subprocess.run([EXE, *map(str, args)], capture_output=True, text=True)
        if fails:
            self.assertNotEqual(p.returncode, 0, "should fail")
            self.assertTrue(p.stderr.strip(), "no error message")
            self.assertNotIn("panicked", p.stderr)
            return p.stderr
        self.assertEqual(p.returncode, 0, p.stderr)
        return p.stdout

    def files(self, root=None):
        root = root or self.root
        return {str(p.relative_to(root)): p.read_bytes() for d in ("packs", "manifests")
                for p in (root / d).glob("*") if p.is_file()}

    def build(self, export, *args, root=None, status="built", fails=False):
        root = root or self.root
        before = self.files(root)
        out = self.run_exe("build", "--input", export, "--root", root, *args, fails=fails)
        after = self.files(root)
        for name, data in before.items():
            self.assertEqual(data, after.get(name), f"{name} changed")
        if fails:
            self.assertEqual([n for n in after if n.startswith("manifests")],
                             [n for n in before if n.startswith("manifests")])
            return out
        result = json.loads(out)
        self.assertEqual(result["status"], status)
        self.check_manifest(result["manifest"], root)
        return result["manifest"]

    def compact(self, sha, *args, status="built"):
        before = self.files()
        out = json.loads(self.run_exe("compact", "--root", self.root, "--manifest", sha,
                                      "--run", "compact", *args))
        self.assertEqual(out["status"], status)
        after = self.files()
        for name, data in before.items():
            self.assertEqual(data, after.get(name), f"{name} changed")
        return out["manifest"]

    def manifest(self, sha, root=None):
        return json.loads(((root or self.root) / "manifests" / f"{sha}.json").read_bytes())

    def check_manifest(self, sha, root=None):
        root = root or self.root
        verify.check(root, sha)
        m = self.manifest(sha, root)
        for pack in m["packs"]:
            self.assertEqual(pack["path"], f"packs/{pack['sha256']}.pack")
        self.assertFalse([p for p in root.rglob("*") if p.is_symlink()])

    def query(self, sha, queries, root=None):
        f = self.path("queries")
        f.write_text("".join(json.dumps(q) + "\n" for q in queries))
        out = self.run_exe("query", "--root", root or self.root, "--manifest", sha, "--queries", f)
        rows = [json.loads(s) for s in out.splitlines()]
        self.assertEqual(len(rows), len(queries))
        return rows

    def keys(self, sha, q):
        row, = self.query(sha, [q])
        self.assertIn("hits", row, row)
        return [h["key"] for h in row["hits"]]

    def listing(self, sha):
        return [json.loads(s) for s in self.run_exe(
            "list", "--root", self.root, "--manifest", sha).splitlines()]

    def compare(self, sha, mail, queries, root=None):
        """Index results equal the exhaustive search, order and cards included."""
        found = 0
        for q, row in zip(queries, self.query(sha, queries, root)):
            want = search(mail, q)
            self.assertEqual(row.get("hits"), want, f"{q} -> {row.get('error')}")
            found += bool(want)
        return found

    def check_state(self, sha, live, suppressed=None, tombstones=None):
        c = self.manifest(sha)["counts"]
        self.assertEqual(c["live_messages"], len(live))
        states = Counter(a["state"] for m in live for a in m["files"])
        self.assertEqual(c["attachments"], {s: states[s] for s in STATES})
        if suppressed is not None:
            self.assertEqual(c["suppressed_messages"], suppressed)
        if tombstones is not None:
            self.assertEqual(c["tombstones"], tombstones)
        self.assertEqual(self.listing(sha), [
            {"key": m["msg_key"], "rev": m["rev"], "source_seq": m["source_seq"]}
            for m in sorted(live, key=lambda m: m["msg_key"].encode())])


# Random corpus -------------------------------------------------------------

WORDS = ("the to and of not do pay net revenue annual terms conditions please review approve "
         "approved approving payment payments contract termination invoice sent c++ go can't "
         "can’t CAFÉ café cafe\u0301 Straße STRASSE ΣΑΣ σας İstanbul istanbul 日本語 शब्द ½ x² "
         "ﬁle file ŉ \u0301x a.b ++ - ½½ 12 1,2 😀 👩‍💻 e-mail").split()
SEPARATORS = [" "] * 8 + ["\n", "\t ", ", ", "-", " - ", ".", "\u00a0", "\u2003", "\x1c", "\u200b", "'", "/", "  "]
PEOPLE = ["ann@a.example", "Ann@a.example", "bob@b.example", "cy@sub.b.example", "dee@c.example",
          '"q@x"@b.example', None]
NAMES = ["FY25.xlsx", "fy25.XLSX", "net revenue.pdf", "Net  Revenue.pdf", "Straße.txt", ".hidden",
         "noext", "dot.", "a.tar.gz", "café.pdf", "cafe\u0301.pdf", None]


class Maker:
    def __init__(self, seed, roles=("FROM", "TO", "TO", "CC")):
        self.r, self.roles = random.Random(seed), roles

    def text(self, n):
        # Two in three words come from the front, so adjacent pairs repeat.
        r = self.r
        pick = lambda: r.choice(WORDS[:14] if r.random() < .67 else WORDS)
        return "".join(x for _ in range(n) for x in (pick(), r.choice(SEPARATORS)))

    def split(self, s):
        cuts = sorted(self.r.randrange(len(s) + 1) for _ in range(self.r.choice([0, 0, 1, 3])))
        return [s[a:b] for a, b in zip([0, *cuts], [*cuts, len(s)])]

    def mail(self, key, seq=1):
        r = self.r
        files = []
        for i in r.sample(range(12), r.choice([0, 0, 1, 2, 3])):
            state = r.choice(STATES[:1] * 4 + STATES)
            text = self.split(self.text(r.randrange(30))) if state == "INDEXED" else []
            files.append(attached(f"a{i}", r.choice(NAMES), text, state))
        return message(
            key, r.choice([None, *[n * 10**6 for n in range(25)], r.randrange(-10**9, 25 * 10**6)]),
            r.choice([None, "", self.text(r.randrange(6))]),
            self.split(self.text(r.randrange(40))) if r.random() < .9 else [],
            [person(r.choice(self.roles), r.choice(PEOPLE), r.choice([None, "Ann", ""]))
             for _ in range(r.randrange(5))],
            files, seq, r.choice(["t1", "t2", "t3"]))

    def clause(self):
        r = self.r
        n = r.choice([1, 1, 2, 2, 3, 4])
        while True:
            s = self.text(n)
            if not phrase_cases.words(s):
                continue
            mode = r.choice(["phrase", "phrase", "ordered", "all", "broad"])
            if mode == "phrase":
                return {"phrase": s}
            if mode == "ordered":
                return {"ordered": {"text": s, "max_extra_words": r.randrange(4)}}
            if mode == "all":
                return {"all": [s]}
            return {"broad": {"text": s, "language": "en", "lemma": True}}

    def query(self, mail):
        r, q = self.r, {}
        for key in r.sample(["sender", "recipient", "cc", "any_participant", "domain", "date_range",
                             "scopes", "subject", "body", "attachment", "body", "attachment",
                             "anywhere", "anywhere", "not", "bcc"],
                            r.choice([1, 1, 1, 2, 3])):
            if key == "not":
                q[key] = {}
                for k in r.sample(["sender", "recipient", "cc", "bcc", "any_participant"], r.choice([1, 1, 2])):
                    q[key][k] = r.sample([p for p in PEOPLE if p], r.choice([1, 2]))
                if r.random() < .3:
                    q[key]["domain"] = {"exact": r.choice(["a.example", "sub.b.example"])}
            elif key == "domain":
                q[key] = {"exact": r.choice(["a.example", "B.example", "sub.b.example", "no.example"])}
                if r.random() < .5:
                    q[key]["role"] = r.choice(["from", "to", "cc", "bcc"])
            elif key == "date_range":
                a, b = sorted([r.randrange(25), r.randrange(26)])
                q[key] = {"from": f"1970-01-01T10:00:{a:02}+10:00", "before": f"1970-01-01T00:00:{b:02}Z"}
                if r.random() < .4:
                    del q[key][r.choice(["from", "before"])]
            elif key == "scopes":
                q[key] = r.sample(["t1", "t2", "t9"], r.choice([1, 2]))
            elif key in ("subject", "body", "anywhere"):
                q[key] = self.clause()
                if r.random() < .3:
                    q[key] = {"any": [q[key]] + [self.clause() for _ in range(r.choice([1, 1, 2]))]}
            elif key == "attachment":
                q[key] = {}
                if r.random() < .6:
                    q[key]["content"] = self.clause()
                if r.random() < .5 or not q[key]:
                    q[key]["name"] = r.choice([
                        {"exact": r.choice(NAMES[:-1])}, {"extension": r.choice(["pdf", "XLSX", "gz", "hidden"])},
                        {"all": ["revenue"]}, {"phrase": "net revenue"},
                        {"extension": "pdf", "ordered": {"text": "net revenue"}}])
            else:
                q[key] = r.sample([p for p in PEOPLE if p], r.choice([1, 2]))
                q[key][0] = q[key][0].replace("example", "EXAMPLE")
        if r.random() < .2:
            q["limit"] = r.randrange(1, 10)
        return q


# Tests ---------------------------------------------------------------------

class Search(Base):
    def test_language_cases(self):
        queries, mail = [], []
        for i, (mode, text, sources, gap, expected) in enumerate(phrase_cases.cases):
            files = [attached(f"a{n}", text=s) for n, s in enumerate(sources)]
            mail.append(message(f"m{i}", i, body=sources[0], files=files, scope=f"t{i}"))
            c = {"phrase": {"phrase": text}, "ordered": {"ordered": {"text": text, "max_extra_words": gap}},
                 "broad": {"broad": {"text": text, "language": "en", "lemma": True}}}[mode]
            queries.append(({"scopes": [f"t{i}"], "attachment": {"content": c}}, expected, text))
        sha = self.build(self.export(self.spec([mail])))
        for (q, expected, text), row in zip(queries, self.query(sha, [q for q, *_ in queries])):
            if text == "++":
                self.assertEqual(row["error"]["code"], "unsupported_query")
            else:
                self.assertEqual(bool(row["hits"]), expected, q)
        self.compare(sha, mail, [q for q, _, text in queries if text != "++"])

    def test_random_against_exhaustive(self):
        for seed in range(3):
            make = Maker(seed, ("FROM", "TO", "TO", "CC", "BCC"))
            mail = [make.mail(f"k{i}") for i in range(300)]
            shards = [mail[:200], mail[200:299], mail[299:], []]
            sha = self.build(self.export(self.spec(shards, run=f"seed{seed}")), *BCC)
            found = self.compare(sha, mail, [make.query(mail) for _ in range(700)])
            self.assertGreater(found, 150)
            self.check_state(sha, mail, 0, 0)

    def test_same_attachment_binding(self):
        mail = [
            message("split", 3, files=[attached("a", "FY25.xlsx", ["gross"]), attached("b", "x.txt", ["net revenue"])]),
            message("same", 2, files=[attached("a", "FY25.xlsx", ["net rev", "enue"]), attached("b", "x.txt", ["gross"])]),
            message("name", 1, files=[attached("a", "FY25.xlsx")])]
        sha = self.build(self.export(self.spec([mail])))
        both = {"attachment": {"name": {"exact": "fy25.XLSX"}, "content": {"phrase": "net revenue"}}}
        self.assertEqual(self.keys(sha, both), ["same"])
        self.assertEqual(self.keys(sha, {"attachment": {"content": {"all": ["gross", "revenue"]}}}), [])
        self.assertEqual(self.keys(sha, {"attachment": {"name": {"exact": "fy25.xlsx"}}}), ["split", "same", "name"])

    def test_anywhere(self):
        phrase = {"phrase": "net revenue"}
        mail = [
            message("subject", 9, "Net revenue"), message("body", 8, body=["the net rev", "enue"]),
            message("name", 7, files=[attached("a", "net revenue.pdf")]),
            message("text", 6, files=[attached("a", text=["other"]), attached("b", text=["net revenue"])]),
            message("all", 5, "net revenue", ["net revenue"], files=[attached("a", "net revenue.txt", ["net revenue"])]),
            # Words in separate sources are not one match.
            message("apart", 4, "net", ["revenue"], files=[attached("a", "net.pdf", ["revenue"])]),
            message("none", 3, "revenue net")]
        sha = self.build(self.export(self.spec([mail])))
        self.assertEqual(self.keys(sha, {"anywhere": phrase}), ["subject", "body", "name", "text", "all"])
        found = self.compare(sha, mail, [
            {"anywhere": phrase}, {"anywhere": {"all": ["net", "revenue"]}}, {"anywhere": {"all": ["net"]}},
            {"anywhere": phrase, "limit": 2}, {"anywhere": phrase, "body": {"all": ["net"]}},
            {"anywhere": {"ordered": {"text": "revenue net"}}},
            {"anywhere": phrase, "attachment": {"content": {"all": ["other"]}}}])
        self.assertEqual(found, 7)
        self.assertEqual(self.keys(sha, {"anywhere": {"all": ["missing"]}}), [])
        for bad in ({}, {"phrase": "a", "all": ["a"]}, {"exact": "a"}, "net"):
            self.assertEqual(self.query(sha, [{"anywhere": bad}])[0]["error"]["code"], "invalid_query")

    def test_combined_filters(self):
        """A time range, a domain in any role, words anywhere, one subject or another, and not a sender."""
        def mail(key, sent=5, subject="annual report", body="net revenue", role="TO", domain="b.example",
                 sender="jo@a.example", files=()):
            people = [person("FROM", sender, "Jo"), person("TO", "x@c.example"), person(role, f"y@{domain}")]
            return message(key, sent, subject, [body], people, files)
        mails = [mail("to"), mail("bcc", role="BCC"), mail("cc", role="CC", subject="the budget"),
                 mail("from", sender="y@b.example", domain="d.example"), mail("nameless", sender=None),
                 mail("file", body="see file", files=[attached("a", text=["net revenue"])]),
                 mail("late", 11), mail("early", -1), mail("other", domain="d.example"),
                 mail("apart", subject="annual budget report", body="revenue net"),
                 mail("neither", subject="annual"), mail("sent", sender="ann@a.example")]
        self.build(self.export(self.spec([mails])), fails=True)
        sha = self.build(self.export(self.spec([mails])), *BCC)
        whole = {"date_range": {"from": "1970-01-01T00:00:00Z", "before": "1970-01-01T00:00:00.00001Z"},
                 "domain": {"exact": "b.example"}, "anywhere": {"phrase": "net revenue"},
                 "subject": {"any": [{"phrase": "annual report"}, {"phrase": "budget"}]},
                 "not": {"sender": ["ann@A.example"]}}
        self.assertEqual(self.keys(sha, whole), ["bcc", "cc", "file", "from", "nameless", "to"])
        self.compare(sha, mails, [whole] + [{k: whole[k]} for k in whole]
                     + [{k: v for k, v in whole.items() if k != skip} for skip in whole]
                     + [{"bcc": ["y@b.example"]}, {"domain": {"exact": "b.example", "role": "bcc"}},
                        {"not": {"bcc": ["y@b.example"], "sender": ["ann@a.example"]}},
                        {"not": {"domain": {"exact": "b.example"}}}])
        # Compaction keeps Bcc participants apart from the others.
        gone = self.build(self.export(self.spec([[deleted("to", 2)]], sha, watermark=2)))
        self.compare(self.compact(gone), mails[1:], [whole, {"bcc": ["y@b.example"]}, {"recipient": ["y@b.example"]}])

    def test_top_fifty_across_segments(self):
        # Interleaved times. A dense word, a rare word and a late match.
        mail = [message(f"k{i:05}", (i * 7919) % 20011 * 10**6, "common common" if i % 3 else "common rare",
                        ["common text " + ("needle" if i == 17 else "hay")]) for i in range(20000)]
        sha = self.build(self.export(self.spec([mail[:9000], mail[9000:9010], mail[9010:]])))
        self.compare(sha, mail, [
            {"subject": {"phrase": "common"}}, {"subject": {"phrase": "common common"}},
            {"subject": {"phrase": "common rare"}, "body": {"all": ["common", "text"]}},
            {"body": {"phrase": "text needle"}}, {"body": {"phrase": "needle text"}},
            {"anywhere": {"phrase": "text needle"}}, {"anywhere": {"all": ["rare"]}}, {"anywhere": {"phrase": "common common"}},
            {"date_range": {"from": "1970-01-01T01:00:00Z", "before": "1970-01-01T01:01:00Z"}},
            {"scopes": ["t1"]}, {"subject": {"all": ["missing"]}}])

    def test_pair_packs(self):
        """Pair packs rule out parts for phrases of frequent words, and never change a hit."""
        pick = random.Random(722)
        words = [f"w{i:02}" for i in range(60)]
        shards = []
        for s in range(6):
            # In each shard a word is followed by few others, so many pairs exist only in some parts.
            after = {w: pick.sample(words, 6) for w in words}

            def text(n):
                out = [pick.choice(words)]
                while len(out) < n:
                    out.append(pick.choice(after[out[-1]]))
                return " ".join(out)
            shards.append([message(f"k{s}-{i}", sent=pick.randrange(10**15), subject=text(4), body=[text(200)],
                                   files=[attached("a", "a.txt", [text(60)])]) for i in range(80)])
        mail = sum(shards, [])
        sha = self.build(self.export(self.spec(shards)), "--part-text-mib", 384)
        out = json.loads(self.run_exe("pairs", "--root", self.root, "--manifest", sha))
        self.assertEqual(out["status"], "built")
        paired = out["manifest"]
        self.check_manifest(paired)
        packs = self.manifest(paired)["packs"]
        extra = [p for p in packs if "pairs" in p]
        self.assertEqual(len(extra), 1)
        self.assertEqual([p for p in packs if p not in extra], self.manifest(sha)["packs"])
        again = json.loads(self.run_exe("pairs", "--root", self.root, "--manifest", paired))
        self.assertEqual(again, {"status": "no_changes", "manifest": paired})
        phrase = lambda n: {"phrase": " ".join(pick.choices(words, k=n))}
        queries = [{"body": phrase(pick.choice([2, 2, 3, 4]))} for _ in range(300)]
        queries += [{"attachment": {"content": phrase(2)}} for _ in range(50)]
        queries += [{"anywhere": phrase(n)} for n in (2, 3) for _ in range(50)]
        queries += [{field: {"any": [phrase(2), phrase(3)]}} for field in ("body", "anywhere") for _ in range(50)]
        queries += [{"body": {"phrase": " ".join(pick.choice(mail)["body"][0].split()[i:i + n])}}
                    for i in range(5, 105) for n in (3, 5)]
        self.assertGreater(self.compare(paired, mail, queries), 50)
        reads = [sum(r["stats"]["reads"] for r in self.query(m, queries)) for m in (sha, paired)]
        self.assertLess(reads[1], .8 * reads[0])
        # A delta and a compaction leave the pair packs out, and stay correct.
        new = message("new", 1, seq=2, body=["w01 w02 w03"])
        delta = self.build(self.export(self.spec([[new]], paired, watermark=2)))
        self.assertFalse([p for p in self.manifest(delta)["packs"] if "pairs" in p])
        self.compare(delta, mail + [new], queries[:100])
        packed = self.compact(delta)
        self.compare(packed, mail + [new], queries[:100])
        # Damage is found, not turned into missing hits.
        path = self.root / extra[0]["path"]
        good, want = path.read_bytes(), [r["hits"] for r in self.query(paired, queries[:100])]
        for at in range(40, len(good), len(good) // 12):
            path.write_bytes(good[:at] + bytes([good[at] ^ 1]) + good[at + 1:])
            f = self.path("queries")
            f.write_text("".join(json.dumps(q) + "\n" for q in queries[:100]))
            p = subprocess.run([EXE, "query", "--root", self.root, "--manifest", paired, "--queries", f],
                               capture_output=True)
            if p.returncode == 0:
                self.assertEqual([json.loads(r)["hits"] for r in p.stdout.splitlines()], want)
        path.write_bytes(good)

    def test_more_attachments_than_16_bits(self):
        files = [attached(f"a{i:05}", "no.txt") for i in range(65536)]
        files.append(attached("zz", "last.pdf", ["needle exact"]))
        sha = self.build(self.export(self.spec([[message("m", files=files)]])))
        for q in ({"content": {"all": ["needle"]}}, {"name": {"exact": "last.pdf"}}):
            row, = self.query(sha, [{"attachment": q}])
            self.assertEqual(row["hits"][0]["matched_attachments"], ["zz"])

    def test_times_finer_than_a_microsecond(self):
        mail = [message("c", 1), message("b", 0), message("a", -10**6)]
        sha = self.build(self.export(self.spec([mail])))
        for digits in ("0000001", "0000000001"):
            t = f"1970-01-01T00:00:00.{digits}Z"
            self.assertEqual(self.keys(sha, {"date_range": {"from": t}}), ["c"])
            self.assertEqual(self.keys(sha, {"date_range": {"before": t}}), ["b", "a"])

    def test_bad_queries(self):
        sha = self.build(self.export(self.spec([[message("a", body=["C++ x"])]])))
        bad = [{}, {"limit": 5}, {"bcc": []}, {"not": {}}, {"not": {"subject": {"all": ["x"]}}}, {"not": {"sender": []}},
               {"body": {"any": []}}, {"body": {"any": {"all": ["x"]}}}, {"body": {"any": [{"any": [{"all": ["x"]}]}]}}, {"sender": []}, {"body": {}}, {"body": {"phrase": " "}},
               {"body": {"all": []}}, {"body": {"all": ["++"]}}, {"body": {"ordered": {"text": "+"}}},
               {"body": {"phrase": "x", "all": ["x"]}}, {"body": {"fuzzy": "x"}}, {"attachment": {}},
               {"body": {"ordered": {"text": "x", "max_extra_words": -1}}}, {"scopes": ["t1"], "limit": 51},
               {"scopes": ["t1"], "limit": 0}, {"date_range": {}}, {"date_range": {"from": "2025-01-01T00:00:00"}},
               {"body": {"broad": {"text": "x", "language": "fr", "lemma": True}}},
               {"domain": {"exact": "a.example", "role": "reply-to"}}]
        rows = self.query(sha, bad + [{"body": {"phrase": "++"}}, {"body": {"phrase": "c++"}}])
        for q, row in zip(bad, rows):
            self.assertEqual(row.get("error", {}).get("code"), "invalid_query", (q, row))
        self.assertEqual(rows[-2]["error"]["code"], "unsupported_query")
        self.assertEqual([h["key"] for h in rows[-1]["hits"]], ["a"])


class Generations(Base):
    def test_history_against_exhaustive(self):
        """Random deltas with edits, deletes, stale and repeated rows, then compaction."""
        for seed in (11, 12):
            make, r = Maker(seed), random.Random(seed)
            known = {f"k{i}": make.mail(f"k{i}") for i in range(250)}
            mail = list(known.values())
            sha = self.build(self.export(self.spec([mail[:150], mail[150:]], run=f"h{seed}")))
            for step in range(2, 7):
                work = {}
                for key in r.sample(sorted(known), 40):
                    m = known[key]
                    kind = r.choice(["edit", "edit", "delete", "stale", "same"])
                    if kind == "edit":
                        work[key] = make.mail(key, m["source_seq"] + r.randrange(1, 4))
                    elif kind == "delete":
                        work[key] = deleted(key, m["source_seq"] + 1)
                    elif kind == "stale":
                        work[key] = make.mail(key, m["source_seq"] - 1)
                    else:
                        work[key] = m
                for i in range(r.choice([0, 15])):
                    work[f"n{step}-{i}"] = make.mail(f"n{step}-{i}")
                work[f"gone{step}"] = deleted(f"gone{step}", 5)
                rows = list(work.values())
                sha = self.build(self.export(self.spec([rows[:20], rows[20:]], sha, f"h{seed}-{step}", step)))
                for key, m in work.items():
                    if key not in known or m["source_seq"] > known[key]["source_seq"]:
                        known[key] = m
                live = [m for m in known.values() if m["op"] == "UPSERT"]
                dead = len(known) - len(live)
                queries = [make.query(live) for _ in range(250)]
                self.compare(sha, live, queries)
                self.check_state(sha, live, tombstones=dead)
                if step in (4, 6):
                    sha = self.compact(sha)
                    self.check_manifest(sha)
                    self.compare(sha, live, queries)
                    self.check_state(sha, live, 0, dead)
                    self.assertEqual(self.manifest(sha)["counts"]["segments"], 1)
                    self.compact(sha, status="no_changes")

    def test_revision_rules(self):
        a = message("a", 1, "oldterm", seq=5)
        sha = self.build(self.export(self.spec([[a, message("b", 2, "keep", seq=5)]])))
        delta = lambda rows, parent, **k: self.export(self.spec([rows], parent, watermark=k.pop("watermark", 2), **k))
        # Nothing applied.
        self.assertEqual(self.build(delta([a, message("b", 2, "stale", seq=4)], sha), status="no_changes"), sha)
        # Same sequence with other content.
        for m in (message("a", 1, "other", seq=5), deleted("a", 5), dict(a, rev="other")):
            self.build(delta([m], sha), fails=True)
        # Edit, then delete, then late arrivals.
        edit = self.build(delta([message("a", 1, "newterm", seq=6)], sha))
        self.assertEqual(self.keys(edit, {"subject": {"all": ["oldterm"]}}), [])
        self.assertEqual(self.keys(edit, {"subject": {"all": ["newterm"]}}), ["a"])
        self.assertEqual(self.keys(sha, {"subject": {"all": ["oldterm"]}}), ["a"])
        gone = deleted("a", 7)
        dead = self.build(delta([gone], edit, watermark=3))
        self.build(delta([gone, message("a", 1, "newterm", seq=6)][:1], dead, watermark=4), status="no_changes")
        packed = self.compact(dead)
        for parent in (dead, packed):
            self.build(delta([message("a", 1, "newterm", seq=6)], parent, watermark=4), status="no_changes")
            back = self.build(delta([message("a", 1, "again", seq=8)], parent, watermark=4))
            self.assertEqual(self.keys(back, {"scopes": ["t1"]}), ["b", "a"])
            self.assertEqual(self.manifest(back)["counts"]["tombstones"], 0)
        # Obsolete terms are physically gone after compaction.
        data = b"".join((self.root / p["path"]).read_bytes() for p in self.manifest(packed)["packs"])
        self.assertNotIn(b"oldterm", data)
        # Parent checks.
        self.build(delta([message("c", seq=1)], "0" * 64), fails=True)
        self.build(delta([message("c", seq=1)], dead, watermark=2), fails=True)
        self.build(delta([message("c", seq=1)], dead, watermark=4, epoch=0), fails=True)

    def test_equal_sequence_compares_each_field(self):
        a = dict(message("a", rev="x"), payload_hash="y\0UPSERT\0z")
        sha = self.build(self.export(self.spec([[a]])))
        b = dict(a, rev="x\0UPSERT\0y", payload_hash="z")
        self.build(self.export(self.spec([[b]], sha, watermark=2)), fails=True)

    def test_compaction_of_many_scopes(self):
        """The scopes of two segments together need more than 16 bits."""
        shards = [[message(f"{s}{i:05}", -i, scope=f"{s}{i:05}") for i in range(35000)] for s in "ab"]
        sha = self.build(self.export(self.spec(shards)))
        gone = [deleted(f"{s}{i:05}", 2) for i in range(15000) for s in "ab"]
        sha = self.build(self.export(self.spec([gone], sha, watermark=2)))
        sha = self.compact(sha)
        for key in ("a15000", "a34999", "b15000", "b30536", "b34999"):
            self.assertEqual(self.keys(sha, {"scopes": [key]}), [key])
        self.assertEqual(self.keys(sha, {"scopes": ["a00000"]}), [])

    def test_delta_reuses_packs(self):
        make = Maker(5)
        mail = [make.mail(f"k{i}") for i in range(600)]
        sha = self.build(self.export(self.spec([mail[:300], mail[300:]])))
        new = self.build(self.export(self.spec([[make.mail("k1", 2), deleted("k400", 2)]], sha, watermark=2)))
        old, now = ({p["path"]: p["bytes"] for p in self.manifest(s)["packs"]} for s in (sha, new))
        self.assertGreater(sum(old[p] for p in old if p in now), .8 * sum(old.values()))

    def test_compaction_keeps_clean_segments(self):
        make = Maker(6)
        mail = [make.mail(f"k{i}") for i in range(600)]
        sha = self.build(self.export(self.spec([mail[:300], mail[300:]])))
        new = self.build(self.export(self.spec([[make.mail("k1", 2)]], sha, watermark=2)))
        packed = self.compact(new, "--small-docs", 100)
        self.assertEqual(self.manifest(packed)["counts"]["suppressed_messages"], 0)
        old = {p["path"]: p["bytes"] for p in self.manifest(sha)["packs"]}
        now = {p["path"] for p in self.manifest(packed)["packs"]}
        self.assertGreater(sum(old[p] for p in old if p in now), .3 * sum(old.values()))

    def test_attachment_word_limit(self):
        """Only attachment text is cut, at the same word however it is split in chunks."""
        long = "one two, three-four five"
        mail = [
            message("body", 9, "s", [long]),
            message("whole", 8, files=[attached("a", text=["one two, three-four ... "])]),
            message("single", 7, files=[attached("a", text=[long]), attached("b", text=["tail five"])]),
            message("split", 6, files=[attached("a", text=["one t", "wo, three-fo", "ur", " ", "fi", "ve six"]),
                                       attached("b", "five six seven eight nine.txt", ["tail"])]),
        ]
        build = lambda spec, *args, **k: self.build(self.export(spec), "--attachment-words", *args, **k)
        content = lambda c: {"attachment": {"content": c}}
        sha = build(self.spec([mail]), 4)
        for clause, want in (
                ({"phrase": "one two, three-four"}, ["whole", "single", "split"]),
                ({"all": ["five"]}, ["single"]), ({"all": ["six"]}, []), ({"all": ["fi"]}, []),
                ({"all": ["tail"]}, ["single", "split"])):
            self.assertEqual(self.keys(sha, content(clause)), want, clause)
        self.assertEqual(self.query(sha, [content({"all": ["five"]})])[0]["hits"][0]["matched_attachments"], ["b"])
        self.assertEqual(self.keys(sha, {"body": {"all": ["five"]}}), ["body"])
        self.assertEqual(self.keys(sha, {"attachment": {"name": {"all": ["nine"]}}}), ["split"])
        self.assertEqual(self.manifest(sha)["attachment_words"], 4)
        out = json.loads(self.run_exe("build", "--input", self.export(self.spec([mail])),
                                      "--root", self.root, "--attachment-words", 4))
        self.assertEqual(out["attachments_cut"], 2)
        # Many small shards are read as groups.
        many = build(self.spec([[m] for m in mail] + [[message(f"x{i}")] for i in range(8)]), 4)
        self.assertEqual(self.keys(many, content({"all": ["five"]})), ["single"])
        # A delta keeps the limit of its parent.
        delta = self.spec([[message("new", 5, files=[attached("a", text=[long])])]], sha, watermark=2)
        self.build(self.export(delta), fails=True)
        build(delta, 5, fails=True)
        new = build(delta, 4)
        self.assertEqual(self.keys(new, content({"all": ["five"]})), ["single"])
        packed = self.compact(new)
        self.assertEqual(self.manifest(packed)["attachment_words"], 4)
        # A limit above every attachment changes no pack, and none is recorded by default.
        plain, high = self.build(self.export(self.spec([mail]))), build(self.spec([mail]), 300_000)
        self.assertEqual(self.manifest(plain)["packs"], self.manifest(high)["packs"])
        self.assertNotIn("attachment_words", self.manifest(plain))
        build(self.spec([mail]), 0, fails=True)

    def test_attachment_limit_saves_memory(self):
        """An attachment too large for the memory budget can be indexed when it is cut."""
        text = ["word " * 200_000] * 40
        spec = self.spec([[message("big", 1, files=[attached("a", text=text)])]])
        export = self.export(spec)
        self.build(export, "--memory-mb", 256, fails=True)
        sha = self.build(export, "--memory-mb", 256, "--attachment-words", 300_000)
        self.assertEqual(self.keys(sha, {"attachment": {"content": {"all": ["word"]}}}), ["big"])

    def test_manifest_fields(self):
        mail = [message("b", 1, seq=3), message("a", 2, seq=4), deleted("c", 9)]
        sha = self.build(self.export(self.spec([mail[:1], mail[1:]], run="first", watermark=7, epoch=3)))
        m = self.manifest(sha)
        work = "".join(f"{x['msg_key']}\0{x['rev']}\0{x['source_seq']}\0{x['op']}\n"
                       for x in sorted(mail, key=lambda x: x["msg_key"]))
        self.assertEqual(m["work_digest"], hashlib.sha256(work.encode()).hexdigest())
        self.assertEqual((m["run"], m["parent"], m["policy_epoch"], m["source_watermark"]), ("first", None, 3, 7))
        self.assertEqual(m["analyzer"]["lemma_sha256"],
                         hashlib.sha256((HERE / "lemma_en.txt").read_bytes()).hexdigest())
        self.assertGreaterEqual(int(str(m["analyzer"]["unicode"]).split(".")[0]), 16)
        packed = self.manifest(self.compact(sha))
        self.assertEqual(packed["work_digest"], m["work_digest"])
        self.assertEqual((packed["run"], packed["parent"], packed["source_watermark"]), ("compact", sha, 7))


@unittest.skipUnless(hasattr(socket, "AF_UNIX"), "Unix socket required")
class Service(Base):
    def publish(self, name, content):
        path = self.path("control")
        path.write_text(content)
        path.replace(self.tmp / name)

    def new_socket(self):
        # Keep the Unix socket path under the OS limit even in a deep checkout.
        directory = tempfile.TemporaryDirectory(prefix="mail-index-")
        self.addCleanup(directory.cleanup)
        return Path(directory.name) / "socket"

    def connect(self, lease=60, *options):
        path = self.new_socket()
        process = subprocess.Popen([EXE, "serve", "--root", self.root, "--state",
                                    self.tmp, "--socket", path, "--lease-seconds", str(lease), *options])
        self.addCleanup(process.wait, timeout=10)
        self.addCleanup(process.terminate)
        client = socket.socket(socket.AF_UNIX)
        self.addCleanup(client.close)
        client.settimeout(10)
        for _ in range(200):
            try:
                client.connect(str(path))
                break
            except (FileNotFoundError, ConnectionRefusedError):
                time.sleep(.01)
        else:
            self.fail("service did not open socket")
        wire = client.makefile("rwb")
        self.addCleanup(wire.close)

        def request(op, **kwargs):
            wire.write(json.dumps({op: kwargs} if kwargs else op).encode() + b"\n")
            wire.flush()
            return json.loads(wire.readline())

        self.socket_path, self.service_pid = path, process.pid
        return request

    def test_publication_compaction_revocation_and_expiry(self):
        sha = self.build(self.export(self.spec([
            [message("a", 1), message("b", 1), message("c", 1)],
            [message("private", 2, scope="t2")],
        ])))
        policy = {"epoch": 1, "source_watermark": 1,
                  "expires_unix": int(time.time()) + 120,
                  "grants": {"reader": ["t1"]}, "deleted": []}

        def publish_policy():
            self.publish("policy.json", json.dumps(policy))

        publish_policy()
        self.publish("current", sha)
        request = self.connect()
        self.assertEqual(request("health")["status"], "ready")
        query = {"scopes": ["t1", "t2"], "limit": 1}

        def search():
            return request("search", token="reader", query=query)

        def keys(result):
            return [hit["key"] for hit in result["page"]["hits"]]

        first = search()
        self.assertEqual(keys(first), ["a"])
        rev = first["page"]["hits"][0]["rev"]
        self.assertEqual(keys(request("open", token="reader", scope="t1", key="a", rev=rev)), ["a"])
        self.assertEqual(keys(request("open", token="reader", scope="t2", key="private", rev=rev)), [])
        delta = self.build(self.export(self.spec([[deleted("b", 2), message("new", 3)]], sha,
                                                 watermark=2)))
        compacted = self.compact(delta)
        self.publish("current", compacted)
        self.assertEqual(request("health")["error"]["code"], "stale_policy")
        self.publish("current", "0" * 64)
        self.assertEqual(request("health")["error"]["code"], "unavailable")
        self.publish("current", sha)
        policy["source_watermark"] = 2
        policy["deleted"] = [["t1", "b"]]
        publish_policy()
        self.publish("current", compacted)
        page = request("next", token="reader")
        self.assertEqual(page["generation"], sha)
        self.assertEqual(keys(page), ["c"])
        self.assertEqual(keys(request("next", token="reader")), [])
        current = search()
        self.assertEqual(current["generation"], compacted)
        self.assertEqual(keys(current), ["new"])
        policy["grants"] = {}
        publish_policy()
        self.assertEqual(request("next", token="reader")["error"]["code"], "access_denied")
        policy["expires_unix"] = 1
        publish_policy()
        self.assertEqual(search()["error"]["code"], "unavailable")
        policy["expires_unix"] = int(time.time()) + 120
        policy["grants"] = {"reader": ["t1"]}
        publish_policy()
        expiring = self.connect(lease=1)
        self.assertTrue(expiring("search", token="reader", query=query)["cursor"])
        time.sleep(1.05)
        self.assertEqual(expiring("next", token="reader")["error"]["code"], "cursor_expired")

    def test_read_budget(self):
        # Each pair of words in the phrase is common, but the phrase never occurs, so its
        # positions are read in every message.
        pick = random.Random(1)
        body = " ".join(pick.choice(["alpha beta", "beta alpha"]) + " gamma" * pick.randrange(1, 40)
                        for _ in range(60000))
        sha = self.build(self.export(self.spec([[message(f"m{i}", 1, body=[body]) for i in range(12)]])))
        self.publish("policy.json", json.dumps({
            "epoch": 1, "source_watermark": 1, "expires_unix": int(time.time()) + 120,
            "grants": {"reader": ["t1"]}, "deleted": []}))
        self.publish("current", sha)
        query = {"body": {"phrase": "alpha beta alpha"}}
        page = self.connect()("search", token="reader", query=query)["page"]
        self.assertEqual(page["hits"], [])
        self.assertGreater(page["stats"]["bytes"], 1 << 20)
        tight = self.connect(60, "--read-budget-mib", "1")
        self.assertEqual(tight("search", token="reader", query=query)["error"]["code"], "budget_exhausted")
        self.assertIn("page", tight("search", token="reader", query={"scopes": ["t1"], "limit": 1}))
        ask = {"token": "reader", "query": query, "most": 9, "require_complete": False}
        self.assertEqual(tight("find_all", **ask)["answer"]["total"], 0)
        tight = self.connect(60, "--find-all-budget-mib", "1")
        self.assertEqual(tight("find_all", **ask)["error"]["code"], "budget_exhausted")

    def test_read_ahead(self):
        # Every delta adds parts, so searches have many parts to read ahead.
        pick = random.Random(5)
        words = "alpha beta gamma delta epsilon zeta".split()
        sha = None
        for run in range(24):
            mail = [message(f"m{run}-{i}", seq=run + 1, scope=pick.choice(["t1", "t2"]),
                            sent=pick.choice([None, pick.randrange(10**15)]),
                            subject=" ".join(pick.choices(words, k=4)),
                            body=[" ".join(pick.choices(words[:run % 7 or 1], k=300)) + f" only{run}"])
                    for i in range(6)]
            sha = self.build(self.export(self.spec([mail], sha, watermark=run + 1, run=f"r{run}")))
        self.assertGreaterEqual(len(self.manifest(sha)["packs"]), 24)
        self.publish("policy.json", json.dumps({
            "epoch": 1, "source_watermark": 24, "expires_unix": int(time.time()) + 120,
            "grants": {"reader": ["t1"], "both": ["t1", "t2"]}, "deleted": [["t1", "m3-1"]]}))
        self.publish("current", sha)
        queries = [{"scopes": ["t1"]}, {"scopes": ["t1", "t2"], "limit": 2}, {"body": {"all": ["only20"]}},
                   {"body": {"all": ["absent"]}}, {"subject": {"all": ["alpha"]}, "limit": 7},
                   {"body": {"phrase": "gamma beta alpha"}, "limit": 3}, {"body": {"phrase": "beta absent"}},
                   {"body": {"ordered": {"text": "alpha zeta", "max_extra_words": 3}}}]

        def answers(*options):
            # Extra threads work only while reads wait for storage.
            for path in (p for p in self.root.rglob("*") if p.is_file()):
                with path.open("rb") as f:
                    os.posix_fadvise(f.fileno(), 0, 0, os.POSIX_FADV_DONTNEED)
            request, out = self.connect(60, *options), []
            for token in ("reader", "both"):
                for query in queries:
                    out.append(request("search", token=token, query=query))
                    while out[-1]["cursor"]:
                        out.append(request("next", token=token))
            return out

        want = answers("--read-ahead", "0")
        self.assertTrue(all("page" in a for a in want))
        self.assertGreater(sum(len(a["page"]["hits"]) for a in want), 500)
        for _ in range(3):
            self.assertEqual(answers(), want)
        self.assertEqual(answers("--read-ahead", "1"), want)
        for mib in ("1", "100"):
            self.assertEqual(answers("--preload-mib", mib), want)

        # The preload has read its sections before the socket opens. Without a readable
        # generation the service still starts.
        def bytes_read(*options):
            self.connect(60, *options)
            io = Path(f"/proc/{self.service_pid}/io").read_text()
            return int(io.split("rchar: ")[1].split()[0])

        self.assertGreater(bytes_read("--preload-mib", "1"), bytes_read() + 10_000)
        self.publish("current", "0" * 64)
        self.assertEqual(self.connect(60, "--preload-mib", "1")("health")["error"]["code"], "unavailable")

    def test_rest_and_mcp(self):
        sys.path.insert(0, str(HERE / "api"))
        self.addCleanup(sys.path.remove, str(HERE / "api"))
        from server import Gateway, Handler, Server, encode, opaque

        sha = self.build(self.export(self.spec([
            [message("a", 2, "Net revenue", body=["approve payments"],
                     people=[person("FROM", "a@example.org"), person("TO", "b@example.org"),
                             person("CC", "c@example.org")],
                     files=[attached("x", text=["net revenue"])]),
             message("b", 1, "Net revenue", files=[attached("y")])],
            [message("private", 3, "Net revenue", scope="t2")],
        ])))
        policy = {"epoch": 1, "source_watermark": 1,
                  "expires_unix": int(time.time()) + 120,
                  "grants": {"reader": ["t1"], "other": ["t1"]}, "deleted": []}
        self.publish("policy.json", json.dumps(policy))
        self.publish("current", sha)
        self.connect()
        server = Server(("127.0.0.1", 0), Handler)
        self.addCleanup(server.server_close)
        server.gateway = Gateway(self.socket_path, 60, 1000)
        thread = Thread(target=server.serve_forever, daemon=True)
        thread.start()
        self.addCleanup(thread.join)
        self.addCleanup(server.shutdown)
        port = server.server_port
        token_file = self.path("token")
        token_file.touch(mode=0o600)
        token_file.write_text("reader")
        mcp = subprocess.Popen([sys.executable, HERE / "api/mcp_stdio.py",
                                "--port", str(port), "--token-file", token_file],
                               stdin=subprocess.PIPE, stdout=subprocess.PIPE)
        self.addCleanup(mcp.stdout.close)
        self.addCleanup(mcp.stdin.close)
        self.addCleanup(mcp.wait, timeout=10)
        self.addCleanup(mcp.terminate)

        def rpc(method, params, notification=False):
            request = {"jsonrpc": "2.0", "method": method, "params": params}
            if not notification:
                request["id"] = 1
            mcp.stdin.write(encode(request) + b"\n")
            mcp.stdin.flush()
            if not notification:
                return json.loads(mcp.stdout.readline())["result"]

        def rest(body=None, path="/v1/search", token="reader"):
            conn = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
            try:
                conn.request("GET" if body is None else "POST", path,
                             encode(body) if body is not None else None,
                             {"Authorization": f"Bearer {token}", "Content-Type": "application/json"})
                response = conn.getresponse()
                return response.status, json.loads(response.read())
            finally:
                conn.close()

        def call(name, args, expected, path="/v1/search"):
            status, payload = rest(args if name == "search_mail" else None, path)
            self.assertEqual(status, expected, payload)
            result = rpc("tools/call", {"name": name, "arguments": args})
            self.assertEqual(result["isError"], expected >= 400)
            actual = result["structuredContent"]
            # Each first-page request issues its own expiring capability.
            for value in (actual, payload):
                if value.get("cursor"):
                    value["cursor"] = "signed"
            self.assertEqual(actual, payload)
            return payload

        self.assertEqual(rpc("initialize", {"protocolVersion": "2025-06-18"})["protocolVersion"],
                         "2025-06-18")
        rpc("notifications/initialized", {}, notification=True)
        self.assertEqual([tool["name"] for tool in rpc("tools/list", {})["tools"]],
                         ["search_mail", "open_mail"])
        query = {"subject": {"phrase": "NET revenue"}, "limit": 1}
        first = call("search_mail", {"query": query}, 200)
        self.assertEqual(first["generation"], sha)
        hit = first["hits"][0]
        self.assertEqual(hit["matched_sources"], [{"field": "subject"}])
        self.assertEqual(hit["key"], "a")
        args = {"id": hit["id"], "revision": hit["rev"]}
        path = f"/v1/messages/{args['id']}?revision={args['revision']}"
        self.assertEqual(call("open_mail", args, 200, path)["message"]["key"], "a")
        cursor = rest({"query": query})[1]["cursor"]
        page_args = {"query": query, "cursor": cursor}
        page = call("search_mail", page_args, 200)
        self.assertEqual([hit["key"] for hit in page["hits"]], ["b"])
        self.assertIsNone(page["cursor"])
        call("search_mail", {**page_args, "cursor": "A" + cursor}, 400)
        call("search_mail", {**page_args, "query": {**query, "limit": 2}}, 400)
        self.assertEqual(rest(page_args, token="other")[0], 400)
        call("search_mail", {"query": {"scopes": ["t2"]}}, 403)
        foreign = {"id": opaque(encode(["t2", "private"])), "revision": "r1"}
        call("open_mail", foreign, 403, f"/v1/messages/{foreign['id']}?revision=r1")
        call("search_mail", {"query": {"subject": {"substring": "revenue"}}}, 400)
        call("search_mail", {"query": {"sender": [""]}}, 400)
        call("search_mail", {"query": {"subject": {"phrase": "…"}}}, 400)
        combined = call("search_mail", {"query": {
            "sender": ["a@example.org"], "recipient": ["b@example.org"],
            "cc": ["c@example.org"], "any_participant": ["b@example.org"],
            "domain": {"exact": "example.org", "role": "to"},
            "date_range": {"from": "1970-01-01T00:00:00Z"},
            "subject": {"ordered": {"text": "net revenue"}},
            "body": {"broad": {"text": "approving payments", "language": "en", "lemma": True}},
            "attachment": {"name": {"exact": "FILE.TXT"}, "content": {"all": ["revenue"]}},
        }}, 200)
        self.assertEqual([h["key"] for h in combined["hits"]], ["a"])
        self.assertEqual(combined["hits"][0]["matched_sources"], [
            {"field": "subject"}, {"field": "body"},
            {"field": "attachment_name", "attachment_key": "x"},
            {"field": "attachment_content", "attachment_key": "x"},
        ])
        everywhere = {"query": {"anywhere": {"phrase": "net revenue"}, "subject": {"all": ["net"]}}}
        found = call("search_mail", everywhere, 200)
        self.assertEqual([hit["matched_sources"] for hit in found["hits"]], [
            [{"field": "subject"}, {"field": "attachment_content", "attachment_key": "x"}], [{"field": "subject"}]])
        self.assertNotIn("matched_anywhere", found["hits"][0])
        self.assertEqual(found["coverage_warnings"], ["attachment_text_coverage_unknown"])
        call("search_mail", {**everywhere, "require_complete": True}, 409)
        combined = {"query": {"subject": {"any": [{"phrase": "net revenue"}, {"all": ["budget"]}]},
                              "not": {"sender": ["a@example.org"]}}}
        self.assertEqual([hit["key"] for hit in call("search_mail", combined, 200)["hits"]], ["b"])
        content = {"query": {"attachment": {"content": {"all": ["missing"]}}}}
        self.assertEqual(call("search_mail", content, 200)["coverage_warnings"],
                         ["attachment_text_coverage_unknown"])
        call("search_mail", {**content, "require_complete": True}, 409)

        delta = self.build(self.export(self.spec([[message("new", 3, "Net revenue")]],
                                                 sha, watermark=2)))
        policy["source_watermark"] = 2
        self.publish("policy.json", json.dumps(policy))
        self.publish("current", delta)
        self.assertEqual(call("search_mail", page_args, 200)["generation"], sha)
        policy["grants"].pop("reader")
        self.publish("policy.json", json.dumps(policy))
        call("open_mail", args, 403, path)
        call("search_mail", page_args, 403)
        policy["grants"]["reader"] = ["t1"]
        self.publish("policy.json", json.dumps(policy))
        server.gateway.lease = 0.2
        short = rest({"query": query})[1]["cursor"]
        time.sleep(.22)
        call("search_mail", {"query": query, "cursor": short}, 410)
        server.gateway.rate = 0
        call("search_mail", {"query": query}, 429)

    def test_find_all_against_exhaustive(self):
        make = Maker(7)
        mail = [make.mail(f"k{i}") for i in range(500)]
        first, second = mail[:320], mail[320:]
        sha = self.build(self.export(self.spec([first[:200], first[200:]])))
        sha = self.build(self.export(self.spec([second], sha, watermark=2)))
        policy = {"epoch": 1, "source_watermark": 2, "expires_unix": int(time.time()) + 120,
                  "grants": {"all": sorted({m["scope_id"] for m in mail} | {"t9"}), "one": [mail[0]["scope_id"]]},
                  "deleted": [[m["scope_id"], m["msg_key"]] for m in mail[:9]]}
        self.publish("policy.json", json.dumps(policy))
        self.publish("current", sha)
        request = self.connect()

        def cards(matches, token="all"):
            return request("cards", token=token, matches=matches)["cards"]

        listed, long = 0, 0
        for i in range(400):
            query = make.query(mail)
            query.pop("limit", None)
            token = "one" if i % 4 == 0 else "all"
            if not query or token == "one" and "scopes" in query:
                continue
            seen = [m for m in mail[9:] if m["scope_id"] in policy["grants"][token]]
            want = search(seen, {**query, "limit": 10**9})
            for most in (1000, 1 + i % 7):
                answer = request("find_all", token=token, query=query, most=most, require_complete=False)
                self.assertIn("answer", answer, query)
                self.assertEqual(answer["answer"]["total"], len(want), query)
                self.assertEqual(cards(answer["answer"]["matches"], token), want[:most], query)
            listed, long = listed + len(want), long + (len(want) > 50)
        self.assertGreater(listed, 3000)
        self.assertGreater(long, 10)

        every = {"scopes": policy["grants"]["all"]}
        found = request("find_all", token="all", query=every, most=1000, require_complete=True)["answer"]["matches"]
        want = search(mail[9:], {**every, "limit": 1000})
        self.assertEqual(cards(found), want)
        # Another credential sees only its scope, also through the same list.
        self.assertEqual([c and c["key"] for c in cards(found, "one")],
                         [h["key"] if h["scope"] == mail[0]["scope_id"] else None for h in want])
        for bad in ({"limit": 5, **every}, {}):
            self.assertEqual(request("find_all", token="all", query=bad, most=9, require_complete=False)["error"]["code"],
                             "invalid_query")
        content = {"anywhere": {"all": ["revenue"]}}
        self.assertEqual(request("find_all", token="all", query=content, most=9, require_complete=True)["error"]["code"],
                         "partial_coverage")

        # Replaced and deleted messages do not come back. The others do, also from other packs.
        gone, new = [want[3], want[-1]], want[5]
        delta = self.build(self.export(self.spec([
            [deleted(g["key"], 2) for g in gone] + [message(new["key"], 5, "new", seq=2, scope=new["scope"])]],
            sha, watermark=3)))
        policy["source_watermark"] = 3
        self.publish("policy.json", json.dumps(policy))
        left = [None if h in (*gone, new) else h for h in want]
        for generation in (delta, self.compact(delta)):
            self.publish("current", generation)
            self.assertEqual(cards(found), left)
        self.assertGreater(len(left), len({p["sha256"] for p in self.manifest(generation)["packs"]}))

    def test_saved_lists(self):
        sys.path.insert(0, str(HERE / "api"))
        self.addCleanup(sys.path.remove, str(HERE / "api"))
        import lists
        from server import Gateway, Handler, Server, encode

        mail = [message(f"m{i:03}", 1000 - i, "Net revenue" if i else "=HYPERLINK(1) net revenue", body=["pay"],
                        people=[person("FROM", "a@example.org")], files=[attached("x", text=["terms"])])
                for i in range(130)]
        sha = self.build(self.export(self.spec([mail, [message("other", 5, "Net revenue", scope="t2")]])))
        policy = {"epoch": 1, "source_watermark": 1, "expires_unix": int(time.time()) + 120,
                  "grants": {"reader": ["t1"], "other": ["t1"]}, "deleted": []}
        self.publish("policy.json", json.dumps(policy))
        self.publish("current", sha)
        self.connect()
        server = Server(("127.0.0.1", 0), Handler)
        self.addCleanup(server.server_close)
        folder = self.tmp / "lists"

        def start(days=30, most=1000):
            server.gateway = Gateway(self.socket_path, 60, 100000)
            server.gateway.keep_lists(folder, days, most)
            self.addCleanup(server.gateway.lists.broad.shutdown)
            self.addCleanup(server.gateway.lists.pool.shutdown)

        server.gateway = Gateway(self.socket_path, 60, 1000)
        thread = Thread(target=server.serve_forever, daemon=True)
        thread.start()
        self.addCleanup(thread.join)
        self.addCleanup(server.shutdown)

        def rest(method, path, body=None, token="reader", raw=False):
            conn = http.client.HTTPConnection("127.0.0.1", server.server_port, timeout=10)
            try:
                conn.request(method, path, encode(body) if body is not None else None,
                             {"Authorization": f"Bearer {token}", "Content-Type": "application/json"})
                response = conn.getresponse()
                data = response.read()
                return response.status, data.decode("utf-8-sig") if raw else json.loads(data)
            finally:
                conn.close()

        ask = {"query": {"subject": {"phrase": "net revenue"}, "attachment": {"content": {"all": ["terms"]}}}}
        self.assertEqual(rest("POST", "/v1/lists", ask)[0], 404)  # not turned on
        folder.mkdir(mode=0o755)
        folder.chmod(0o755)
        self.assertRaises(ValueError, start)
        folder.chmod(0o700)
        (folder / "notes.txt").write_text("not ours")
        start()
        status, made = rest("POST", "/v1/lists", ask)
        self.assertEqual((status, made["state"], made["total"], made["saved"], made["complete"]),
                         (200, "ready", 130, 130, True))
        self.assertEqual(made["coverage_warnings"], ["attachment_text_coverage_unknown"])
        path = "/v1/lists/" + made["id"]
        self.assertEqual({p.stat().st_mode & 0o77 for p in folder.glob(made["id"] + "*")}, {0})
        self.assertNotIn("HYPERLINK", (folder / (made["id"] + ".matches")).read_text())

        # A restart of the gateway and of its key keeps the list.
        start()
        self.assertEqual((folder / "notes.txt").read_text(), "not ours")
        self.assertEqual(rest("GET", "/v1/lists")[1], {"lists": [made]})
        self.assertEqual(rest("GET", "/v1/lists", token="other")[1], {"lists": []})
        for method, tail in (("GET", ""), ("GET", "/matches"), ("GET", "/export"), ("DELETE", "")):
            self.assertEqual(rest(method, path + tail, token="other")[0], 404)
            self.assertEqual(rest(method, path + tail, token="nobody")[0], 403)
        items, offset = [], 0
        while offset is not None:
            status, page = rest("GET", f"{path}/matches?offset={offset}&limit=40")
            self.assertEqual(status, 200, page)
            items, offset = items + page["items"], page["next_offset"]
        self.assertEqual([(i["position"], i["message"]["key"]) for i in items],
                         [(i + 1, f"m{i:03}") for i in range(130)])
        self.assertEqual(items[0]["message"]["matched_sources"],
                         [{"field": "subject"}, {"field": "attachment_content", "attachment_key": "x"}])
        found = rest("POST", "/v1/search", {"query": {**ask["query"], "limit": 1}})[1]["hits"]
        self.assertEqual(found, [items[0]["message"]])
        self.assertEqual(rest("GET", path + "/matches?offset=130")[1]["items"], [])
        for bad in ("limit=0", "limit=51", "offset=-1", "page=2", "offset=1&offset=2"):
            self.assertEqual(rest("GET", f"{path}/matches?{bad}")[0], 400)

        # A deletion in the policy applies to pages and exports at once. The row stays.
        policy["deleted"] = [["t1", "m001"]]
        self.publish("policy.json", json.dumps(policy))
        self.assertIsNone(rest("GET", path + "/matches")[1]["items"][1]["message"])
        status, table = rest("GET", path + "/export", raw=True)
        rows = list(csv.DictReader(io.StringIO(table)))
        self.assertEqual((status, len(rows)), (200, 130))
        self.assertEqual([r["status"] for r in rows], ["ok", "unavailable"] + ["ok"] * 128)
        self.assertEqual((rows[0]["subject"], rows[1]["key"], rows[2]["key"]),
                         ("'=HYPERLINK(1) net revenue", "", "m002"))
        self.assertEqual(rows[0]["matched_in"], "subject; attachment_content x")

        self.assertEqual(rest("POST", "/v1/lists", {"query": {"subject": {}}})[0], 400)
        self.assertEqual(rest("POST", "/v1/lists", {"query": {"scopes": ["t2"]}})[0], 403)
        self.assertEqual(rest("POST", "/v1/lists", {**ask, "require_complete": True})[0], 409)
        self.assertEqual(rest("POST", "/v1/lists", {"q": 1})[0], 400)
        self.assertEqual(len(rest("GET", "/v1/lists")[1]["lists"]), 1)  # failures leave none
        self.assertEqual(rest("DELETE", path), (200, {"deleted": made["id"]}))
        self.assertEqual(rest("GET", path)[0], 404)
        self.assertEqual([p.name for p in folder.iterdir()], ["notes.txt"])

        # A list that holds fewer than all matches says so.
        start(most=7)
        short = rest("POST", "/v1/lists", ask)[1]
        self.assertEqual((short["total"], short["saved"], short["complete"]), (129, 7, False))
        self.assertIsNone(rest("GET", f"/v1/lists/{short['id']}/matches")[1]["next_offset"])
        # A slow one goes on by itself, and one that a stop interrupted is not taken for complete.
        with mock.patch.object(lists, "WAIT", 0), mock.patch.object(
                server.gateway.lists, "find", side_effect=lambda *a: time.sleep(.3) or server.gateway.find_all(*a)):
            status, slow = rest("POST", "/v1/lists", ask)
            self.assertEqual((status, slow["state"]), (202, "running"))
            path = "/v1/lists/" + slow["id"]
            self.assertEqual(rest("GET", path + "/matches")[1]["error"]["code"], "list_not_ready")
            for _ in range(100):
                if rest("GET", path)[1]["state"] == "ready":
                    break
                time.sleep(.05)
            else:
                self.fail("the list never became ready")
        entry = json.loads((folder / f"{slow['id']}.json").read_text())
        (folder / f"{slow['id']}.json").write_text(json.dumps({**entry, "state": "running"}))
        start()
        self.assertEqual((rest("GET", path)[1]["state"], rest("GET", path)[1]["error"]), ("failed", "interrupted"))
        with mock.patch.object(lists, "MAX_LISTS", 2):
            self.assertEqual(rest("POST", "/v1/lists", ask)[1]["error"]["code"], "too_many_lists")
        # Searches that take long wait for each other, and quick ones do not wait for them.
        answer, free, broad = server.gateway.find_all, Event(), []

        def find(token, query, strict, most, seconds):
            if query["subject"]["phrase"] != "net":
                return answer(token, query, strict, most, seconds)
            if seconds is not None:
                return answer(token, query, strict, most, 0)  # the index itself gives up
            broad.append(query)
            self.assertTrue(free.wait(10))
            return answer(token, query, strict, most, seconds)

        def settled(identifier):
            for _ in range(200):
                shown = rest("GET", "/v1/lists/" + identifier)[1]
                if shown["state"] != "running":
                    return shown
                time.sleep(.05)
            self.fail("the list never became ready")

        with mock.patch.object(server.gateway.lists, "find", find):
            slow = [rest("POST", "/v1/lists", {"query": {"subject": {"phrase": "net"}}}) for _ in range(4)]
            self.assertEqual([(status, made["state"]) for status, made in slow], [(202, "running")] * 4)
            status, quick = rest("POST", "/v1/lists", ask)
            self.assertEqual((status, quick["total"]), (200, 129))
            self.assertEqual(rest("DELETE", "/v1/lists/" + slow[3][1]["id"])[0], 200)
            self.assertEqual(len(broad), 1)
            free.set()
            self.assertEqual([settled(made["id"])["total"] for _, made in slow[:3]], [129] * 3)
            server.gateway.lists.broad.submit(int).result(10)
            self.assertEqual(len(broad), 3)  # the deleted one was not searched for
        # Lists are deleted when their days are over.
        with mock.patch.object(lists.time, "time", lambda: entry["expires_unix"] + 1):
            self.assertEqual(rest("GET", "/v1/lists")[1], {"lists": []})
        self.assertEqual([p.name for p in folder.iterdir()], ["notes.txt"])

    def test_gateway_answers_in_parallel(self):
        sys.path.insert(0, str(HERE / "api"))
        self.addCleanup(sys.path.remove, str(HERE / "api"))
        from server import Gateway, Handler, Server, encode

        # An index that answers only once every request of the group has reached it, so a
        # gateway that sends them one after another never gets an answer.
        group, page = 40, {"generation": "g", "coverage_warnings": [], "after": None, "page": {"hits": []}}
        together = Barrier(group, timeout=4)

        class Index(socketserver.StreamRequestHandler):
            def handle(self):
                self.rfile.readline()
                together.wait()
                self.wfile.write(encode(page) + b"\n")

        class Listener(socketserver.ThreadingUnixStreamServer):
            request_queue_size = group
            daemon_threads = True

        def start(server):
            self.addCleanup(server.server_close)
            thread = Thread(target=server.serve_forever, daemon=True)
            thread.start()
            self.addCleanup(thread.join)
            self.addCleanup(server.shutdown)
            return server

        path = str(self.new_socket())
        start(Listener(path, Index))
        server = start(Server(("127.0.0.1", 0), Handler))

        def search(_):
            conn = http.client.HTTPConnection("127.0.0.1", server.server_port, timeout=10)
            try:
                conn.request("POST", "/v1/search", encode({"query": {}}),
                             {"Authorization": "Bearer reader", "Content-Type": "application/json"})
                return conn.getresponse().status
            finally:
                conn.close()

        server.gateway = Gateway(path, 60, group)
        clock = SimpleNamespace(monotonic=lambda: 5.0)  # one budget window
        with ThreadPoolExecutor(2 * group) as pool, mock.patch("server.time", clock):
            statuses = Counter(pool.map(search, range(2 * group)))
        # The budget is exact although all requests arrive at once.
        self.assertEqual(statuses, {200: group, 429: group})



class Safety(Base):
    def test_rejects_bad_exports(self):
        def mail():
            return [message("a", 9, "s", ["one ", "two"], [person("FROM", "x@a.example")],
                            [attached("f", text=["p", "q"]), attached("g")]),
                    message("b", 8, "s", ["three"])]

        def edit(table, row, **values):
            return lambda s: s["shards"][0][table][row].update(values)

        def swap(table, i, j):
            def f(s):
                t = s["shards"][0][table]
                t[i], t[j] = t[j], t[i]
            return f
        cases = {
            "bcc": edit("participant", 0, role_name="BCC"), "role": edit("participant", 0, role_name="from"),
            "domain": edit("participant", 0, domain_ascii="b.example"),
            "upper domain": edit("participant", 0, smtp_exact="x@A.example", domain_ascii="A.example"),
            "half address": edit("participant", 0, domain_ascii=None),
            "gap": edit("chunk", 1, part_no=2), "repeat": edit("chunk", 1, part_no=0),
            "missing chunk": lambda s: s["shards"][0]["chunk"].pop(1),
            "orphan chunk": edit("chunk", 2, attachment_key="zz"), "chunk order": swap("chunk", 0, 1),
            "kind": edit("chunk", 0, source_kind="HTML"), "kind and key": edit("chunk", 2, source_kind="BODY"),
            "text of encrypted file": edit("attachment", 1, text_parts=1),
            "indexed without text": edit("attachment", 1, extraction_state="INDEXED"),
            "state": edit("attachment", 1, extraction_state="OK"),
            "repeated attachment": edit("attachment", 1, attachment_key="f"),
            "missing attachment": lambda s: s["shards"][0]["attachment"].pop(),
            "missing person": lambda s: s["shards"][0]["participant"].pop(),
            "rev mismatch": edit("chunk", 0, rev="r9"), "key mismatch": edit("participant", 0, msg_key="b"),
            "null key": edit("head", 1, msg_key=None), "null text": edit("chunk", 0, chunk_text=None),
            "op": edit("head", 1, op="PURGE"), "delete with body": edit("head", 1, op="DELETE"),
            "sort": edit("head", 1, sent_us=10), "doc_no": edit("head", 1, doc_no=2),
            "child doc": edit("chunk", -1, doc_no=7), "doc twice": edit("head", 1, doc_no=0),
            "work count": lambda s: s.update(work_count=3), "version": lambda s: s.update(version=2),
            "bootstrap with parent": lambda s: s.update(parent="0" * 64),
            "delta without parent": lambda s: s.update(kind="delta"),
            "huge part count": edit("head", 1, body_parts=2**32 + 1),
            "huge part_no": edit("chunk", -1, part_no=2**32),
            "type of an empty column": lambda s: (
                s.update(shards=[tables([message("a")])], work_count=1, wrong_type="role_name")),
            "repeated key": lambda s: s["shards"].append(tables([message("a", 1)])) or s.update(work_count=3),
        }
        for name, change in cases.items():
            with self.subTest(name):
                spec = self.spec([mail()])
                change(spec)
                err = self.build(self.export(spec), fails=True)
                self.assertNotIn("x@a.example", err)
        self.assertFalse(list((self.root / "manifests").glob("*")) if (self.root / "manifests").exists() else [])
        self.build(self.export(self.spec([mail()])))

    def test_ordinals_can_start_anywhere(self):
        spec = self.spec([[message("a", people=[person("FROM", "x@a.example"), person("TO", "y@a.example")])]])
        for row, n in zip(spec["shards"][0]["participant"], (-5, 7)):
            row["ordinal_no"] = n
        self.build(self.export(spec))

    def test_damaged_pack_at_its_final_path(self):
        out = self.export(self.spec([[message("a", body=["text"])]]))
        sha = self.build(out)
        pack = self.root / self.manifest(sha)["packs"][0]["path"]
        (self.root / "manifests" / f"{sha}.json").unlink()
        pack.chmod(0o644)
        pack.write_bytes(bytes(pack.stat().st_size))
        self.build(out, fails=True)

    def test_rejects_changed_files(self):
        for change in ("digest", "flip", "cut", "missing", "rows", "escape"):
            with self.subTest(change):
                out = self.export(self.spec([[message("a", body=["text " * 50])]]))
                f = out / "s0" / "chunk.parquet"
                data = bytearray(f.read_bytes())
                if change == "flip":
                    data[len(data) // 3] ^= 1
                    f.write_bytes(data)
                elif change == "cut":
                    f.write_bytes(data[:-1])
                elif change == "missing":
                    f.unlink()
                else:
                    spec = json.loads((out / "export.json").read_text())
                    if change == "digest":
                        spec["shards"][0]["chunk"]["sha256"] = "0" * 64
                    elif change == "rows":
                        spec["shards"][0]["chunk"]["rows"] = 2
                    else:
                        shutil.copy(f, self.tmp / "outside.parquet")
                        spec["shards"][0]["chunk"]["path"] = "../outside.parquet"
                    (out / "export.json").write_text(json.dumps(spec))
                self.build(out, fails=True)

    def test_same_result_for_any_thread_count(self):
        make = Maker(3)
        mail = [make.mail(f"k{i}") for i in range(400)]
        first = self.export(self.spec([mail[:250], mail[250:]], run="d"))
        second = None
        seen = set()
        for threads in (1, 2, 7, 12):
            root = self.path("root")
            root.mkdir()
            sha = self.build(first, "--threads", threads, root=root)
            second = second or self.export(self.spec([[make.mail("k1", 2)]], sha, "e", 2))
            seen.add((sha, self.build(second, "--threads", threads, root=root)))
            self.assertEqual(self.build(first, root=root), sha)
        self.assertEqual(len(seen), 1)

    def test_retry_after_kill(self):
        export = self.path("corpus")
        subprocess.run([CORPUS, "bootstrap", export, "2", "1500"], check=True)
        clean = self.path("root")
        clean.mkdir()
        start = time.monotonic()
        sha = self.build(export, root=clean)
        took = time.monotonic() - start
        for i in range(8):
            p = subprocess.Popen([EXE, "build", "--input", export, "--root", self.root],
                                 stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            time.sleep(took * (i + 1) / 9)
            p.send_signal(signal.SIGKILL)
            p.wait()
            for name, data in self.files().items():
                self.assertEqual(Path(name).stem, hashlib.sha256(data).hexdigest(), "partial file")
        self.assertEqual(self.build(export), sha)
        self.assertEqual(self.files(), self.files(clean))

    def test_damage_never_changes_results(self):
        make, r = Maker(8), random.Random(8)
        mail = [make.mail(f"k{i}") for i in range(200)]
        sha = self.build(self.export(self.spec([mail])))
        sha = self.build(self.export(self.spec([[make.mail("k3", 2), deleted("k4", 2)]], sha, watermark=2)))
        queries = self.path("queries")
        queries.write_text("".join(json.dumps(make.query(mail)) + "\n" for _ in range(60)))
        args = [EXE, "query", "--root", self.root, "--manifest", sha, "--queries", queries]
        strip = lambda out: [json.loads(s).get("hits") for s in out.splitlines()]
        want = strip(subprocess.run(args, capture_output=True, check=True).stdout)
        caught = 0
        for path in [p["path"] for p in self.manifest(sha)["packs"]] + [f"manifests/{sha}.json"]:
            f = self.root / path
            data = f.read_bytes()
            f.chmod(0o644)
            for at in {0, len(data) - 1, *(r.randrange(len(data)) for _ in range(40))}:
                f.write_bytes(data[:at] + bytes([data[at] ^ (1 << r.randrange(8))]) + data[at + 1:])
                p = subprocess.run(args, capture_output=True)
                caught += p.returncode != 0
                self.assertNotIn(b"panicked", p.stderr)
                got = strip(p.stdout)
                self.assertEqual(got, want[:len(got)], f"{path} at {at}")
                self.assertTrue(p.returncode or len(got) == len(want))
            f.write_bytes(data)
        self.assertGreater(caught, 40)

    @unittest.skipIf(QUICK, "--quick")
    def test_memory_limit(self):
        """One shard with about 500 MB of text and a 256 MiB budget, then a small budget compaction."""
        export = self.path("corpus")
        subprocess.run([CORPUS, "bootstrap", export, "1", "50000"], check=True)

        def peak(*args):
            # A new process's peak starts at the memory of the process that started it, and this one
            # holds hundreds of MB of test text. So a small process starts the build and reports.
            starter = ("import resource, subprocess, sys; code = subprocess.run(sys.argv[1:]).returncode; "
                       "print(resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss); sys.exit(code)")
            out = subprocess.run([sys.executable, "-c", starter, EXE, *map(str, args), "--memory-mb", "256"],
                                 stdout=subprocess.PIPE, check=True).stdout.splitlines()
            self.assertLess(int(out[-1]) / 1024, 256 * 1.25 + 64)
            return json.loads(out[0])["manifest"]
        crowd = self.path("crowd")
        subprocess.run([CORPUS, "crowd", crowd, "65536"], check=True)
        peak("build", "--input", crowd, "--root", self.root)
        # Large messages of short numbers, then of separators that do not repeat.
        marks = "!#$%&()*+,-./:;<=>?@[]^_{|}~"
        odd = "".join("a" + "".join(marks[i // 28**k % 28] for k in range(5)) for i in range(5_400_000))
        for text in ("1,2;3.4-" * 4_000_000, odd):
            cuts = [text[i:i + 2**20] for i in range(0, len(text), 2**20)]
            large = self.export(self.spec([[message(f"k{i}", i, body=cuts) for i in range(3)]]))
            peak("build", "--input", large, "--root", self.root)
        del text, odd, cuts
        sha = peak("build", "--input", export, "--root", self.root)
        q = [{"body": {"phrase": "to the"}}, {"body": {"all": ["please", "review"]}}]
        want = [row["hits"] for row in self.query(sha, q)]
        self.assertEqual(len(want[0]), 50)
        delta = self.path("delta")
        subprocess.run([CORPUS, "delta", delta, "50000", "1000", sha], check=True)
        sha = peak("build", "--input", delta, "--root", self.root)
        want = [row["hits"] for row in self.query(sha, q)]
        sha = peak("compact", "--root", self.root, "--manifest", sha, "--run", "c")
        self.assertEqual([row["hits"] for row in self.query(sha, q)], want)


if __name__ == "__main__":
    unittest.main(argv=[a for a in sys.argv if a != "--quick"], verbosity=2)
