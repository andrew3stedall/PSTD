"""Saved lists of every match of a query.

A list is two files in an owner-only directory: `ID.json` with the query, its state and counts, and
`ID.matches` with one match a line. They hold message keys but no subjects, names or text. Cards are read
from the index each time a page or export is made, so access and deletions apply as they are then.
"""
import concurrent.futures
import csv
import hashlib
import io
import itertools
import json
import os
from pathlib import Path
import re
import secrets
import tempfile
import threading
import time
from datetime import datetime, timedelta, timezone

PAGE = 50
# Lists that one credential may have, running ones included.
MAX_LISTS = 100
# Requests that find every match at the same time. Others wait.
FINDERS = 2
# One that takes longer than these seconds gives its place up and starts again in a queue of its own, which
# answers `BROAD_FINDERS` at a time. So a common word with millions of matches does not hold up the others.
QUICK = 3
BROAD_FINDERS = 1
# Longest time to find every match of a query.
FIND_TIMEOUT = 3600
# A new list that is ready within this time is returned at once.
WAIT = 2
ID = re.compile(r"[A-Za-z0-9_-]{22}")
FILE = re.compile(r"([A-Za-z0-9_-]{22})\.(json|matches)(\.part)?")
SHOWN = ("id", "state", "error", "query", "created_unix", "expires_unix", "generation", "total", "saved",
         "complete", "coverage_warnings")
COLUMNS = ("position", "status", "sent", "from", "subject", "attachments", "matched_in", "key", "revision",
           "scope", "id")


class ListError(Exception):
    """A refusal with a code of the API."""


def owner_of(token):
    return hashlib.sha256(b"mail-list\0" + token.encode()).hexdigest()


def sent_text(us):
    if us is None:
        return ""
    try:
        return (datetime(1970, 1, 1, tzinfo=timezone.utc) + timedelta(microseconds=us)).isoformat()
    except OverflowError:
        return str(us)


def cell(value):
    """Mail can hold text that a spreadsheet would run as a formula."""
    value = str(value)
    return "'" + value if value.lstrip(" ")[:1] in ("=", "+", "-", "@", "\t", "\r", "\n") else value


class Lists:
    """`find(token, query, strict, most, seconds)` returns the index's answer, or raises `out_of_time`
    after `seconds` unless that is None. `cards(token, query, matches)` returns the messages of matches, with
    None for those that are gone or not allowed. Both raise on failure."""

    def __init__(self, directory, find, cards, days=30, most=100_000):
        self.dir = Path(directory)
        self.dir.mkdir(mode=0o700, parents=True, exist_ok=True)
        info = self.dir.stat()
        if info.st_uid != os.getuid() or info.st_mode & 0o077:
            raise ValueError("the directory of lists must be private and owned by the service user")
        self.find, self.cards = find, cards
        self.keep_s, self.most = days * 86400, most
        self.lock = threading.Lock()
        self.pool = concurrent.futures.ThreadPoolExecutor(FINDERS, thread_name_prefix="find-all")
        self.broad = concurrent.futures.ThreadPoolExecutor(BROAD_FINDERS, thread_name_prefix="find-broad")
        self.lists = {}
        # Other files in the directory are left alone.
        ours = [(m, p) for p in self.dir.iterdir() if (m := FILE.fullmatch(p.name))]
        for path in [p for m, p in ours if m[2] == "json" and not m[3]]:
            entry = json.loads(path.read_bytes())
            if entry["state"] == "running":
                entry.update(state="failed", error="interrupted")
                self.write(path, [json.dumps(entry)])
            self.lists[entry["id"]] = entry
        for name, path in ours:
            if name[3] or name[1] not in self.lists:
                path.unlink(missing_ok=True)

    @staticmethod
    def write(path, lines):
        part = path.with_name(path.name + ".part")
        with os.fdopen(os.open(part, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600), "w") as f:
            f.writelines(line + "\n" for line in lines)
            f.flush()
            os.fsync(f.fileno())
        part.replace(path)

    def remove(self, identifier):
        self.lists.pop(identifier, None)
        for suffix in (".json", ".matches"):
            (self.dir / (identifier + suffix)).unlink(missing_ok=True)

    def purge(self):
        now = time.time()
        for identifier in [i for i, e in self.lists.items() if e["expires_unix"] <= now]:
            self.remove(identifier)

    def get(self, token, identifier):
        with self.lock:
            self.purge()
            entry = self.lists.get(identifier)
            if entry is None or not secrets.compare_digest(entry["owner"], owner_of(token)):
                raise ListError("not_found")
            return dict(entry)

    @staticmethod
    def shown(entry):
        return {k: entry[k] for k in SHOWN if k in entry}

    def all(self, token):
        owner = owner_of(token)
        with self.lock:
            self.purge()
            mine = [self.shown(e) for e in self.lists.values() if e["owner"] == owner]
        return sorted(mine, key=lambda e: (-e["created_unix"], e["id"]))

    def create(self, token, query, strict):
        """The new list, and the failure if it failed at once."""
        now = int(time.time())
        entry = {"id": secrets.token_urlsafe(16), "owner": owner_of(token), "state": "running", "query": query,
                 "created_unix": now, "expires_unix": now + self.keep_s}
        with self.lock:
            self.purge()
            if sum(e["owner"] == entry["owner"] for e in self.lists.values()) >= MAX_LISTS:
                raise ListError("too_many_lists")
            self.write(self.dir / f"{entry['id']}.json", [json.dumps(entry)])
            self.lists[entry["id"]] = entry
        job = self.pool.submit(self.run, token, dict(entry), strict, QUICK)
        concurrent.futures.wait([job], WAIT)
        entry = self.get(token, entry["id"])
        if entry["state"] == "failed":
            with self.lock:
                self.remove(entry["id"])
            raise ListError(entry["error"])
        return self.shown(entry)

    def run(self, token, entry, strict, seconds=None):
        with self.lock:
            if entry["id"] not in self.lists:
                return  # deleted while it waited
        path = self.dir / f"{entry['id']}.matches"
        try:
            found = self.find(token, entry["query"], strict, self.most, seconds)
            matches = found["answer"]["matches"]
            self.write(path, map(json.dumps, matches))
            entry.update(state="ready", generation=found["generation"], total=found["answer"]["total"],
                         saved=len(matches), complete=found["answer"]["total"] == len(matches),
                         coverage_warnings=found["coverage_warnings"])
        except ListError as e:
            if seconds is not None and str(e) == "out_of_time":
                self.broad.submit(self.run, token, entry, strict)
                return
            entry.update(state="failed", error=str(e))
        except Exception:
            entry.update(state="failed", error="unavailable")
        with self.lock:
            if entry["id"] in self.lists:
                self.write(self.dir / f"{entry['id']}.json", [json.dumps(entry)])
                self.lists[entry["id"]] = entry
            else:
                path.unlink(missing_ok=True)  # deleted meanwhile

    def ready(self, token, identifier):
        entry = self.get(token, identifier)
        if entry["state"] != "ready":
            raise ListError("list_not_ready")
        return entry

    def pages(self, token, entry, start, end):
        """Position and message of the matches from `start` up to `end`, a page at a time."""
        try:
            f = (self.dir / f"{entry['id']}.matches").open()
        except FileNotFoundError:
            raise ListError("not_found") from None
        with f:
            lines = itertools.islice(f, start, end)
            while page := [json.loads(line) for line in itertools.islice(lines, PAGE)]:
                yield [(start + i, m) for i, m in enumerate(self.cards(token, entry["query"], page))]
                start += len(page)

    def page(self, token, identifier, offset, limit):
        entry = self.ready(token, identifier)
        end = min(offset + limit, entry["saved"])
        items = [{"position": n + 1, "message": m}
                 for page in self.pages(token, entry, offset, end) for n, m in page]
        return {"list": self.shown(entry), "items": items, "next_offset": end if end < entry["saved"] else None}

    def export(self, token, identifier):
        """A temporary file with a CSV of the whole list, every match on its row."""
        entry = self.ready(token, identifier)
        out, rows = tempfile.TemporaryFile(dir=self.dir), 0
        try:
            text = io.TextIOWrapper(out, encoding="utf-8-sig", newline="", write_through=True)
            table = csv.writer(text)
            table.writerow(COLUMNS)
            for page in self.pages(token, entry, 0, entry["saved"]):
                for n, m in page:
                    rows += 1
                    if m is None:
                        table.writerow([n + 1, "unavailable"] + [""] * (len(COLUMNS) - 2))
                        continue
                    sources = [" ".join(filter(None, (s["field"], s.get("attachment_key"))))
                               for s in m["matched_sources"]]
                    table.writerow([n + 1, "ok", *map(cell, (
                        sent_text(m["sent_us"]), "; ".join(m["from"]), m["subject"] or "",
                        "; ".join(a["name"] or a["key"] for a in m["attachments"]), "; ".join(sources),
                        m["key"], m["rev"], m["scope"], m["id"]))])
            if rows != entry["saved"]:
                raise ListError("unavailable")
            text.detach()
            return out
        except BaseException:
            out.close()
            raise

    def delete(self, token, identifier):
        self.get(token, identifier)
        with self.lock:
            self.remove(identifier)
