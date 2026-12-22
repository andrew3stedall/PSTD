//! The reference reader: parses queries, searches parts newest first, prints hits.
use crate::{
    ahead::{self, Crew, Work},
    bits::Fields,
    flow::{lock, parallel},
    pack::Section,
    pairs::PairPack,
    part::*,
    read::*,
    routing::{FilterKind, RoutingPack},
    store::{Manifest, LEMMAS},
    text::{folded, split},
    Res,
};

mod saved;
pub(crate) use saved::Saved;

use serde::{
    de::{Error as _, MapAccess, SeqAccess, Visitor},
    Deserialize, Deserializer, Serialize,
};
use std::{
    cmp::Reverse,
    collections::{BTreeSet, BinaryHeap, HashMap},
    fs::File,
    io::{BufRead, BufReader, BufWriter, Write},
    path::Path,
    sync::{Arc, LazyLock, Mutex, OnceLock},
};

// Parsing --------------------------------------------------------------------

/// A JSON value. Unlike other parsers it does not drop repeated keys silently.
enum Json {
    Text(String),
    Whole(u64),
    True,
    List(Vec<Json>),
    Object(Vec<(String, Json)>),
    Other,
}

impl<'de> Deserialize<'de> for Json {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Json;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("JSON")
            }
            fn visit_str<E>(self, v: &str) -> Result<Json, E> {
                Ok(Json::Text(v.into()))
            }
            fn visit_u64<E>(self, v: u64) -> Result<Json, E> {
                Ok(Json::Whole(v))
            }
            fn visit_bool<E>(self, v: bool) -> Result<Json, E> {
                Ok(if v { Json::True } else { Json::Other })
            }
            fn visit_i64<E>(self, _: i64) -> Result<Json, E> {
                Ok(Json::Other)
            }
            fn visit_f64<E>(self, _: f64) -> Result<Json, E> {
                Ok(Json::Other)
            }
            fn visit_unit<E>(self) -> Result<Json, E> {
                Ok(Json::Other)
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut a: A) -> Result<Json, A::Error> {
                let mut out = vec![];
                while let Some(v) = a.next_element()? {
                    out.push(v);
                }
                Ok(Json::List(out))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<Json, A::Error> {
                let mut out: Vec<(String, Json)> = vec![];
                while let Some((k, v)) = a.next_entry()? {
                    if out.iter().any(|o| o.0 == k) {
                        return Err(A::Error::custom("a key is repeated"));
                    }
                    out.push((k, v));
                }
                Ok(Json::Object(out))
            }
        }
        d.deserialize_any(V)
    }
}

/// Why a query is refused.
enum Refusal {
    Invalid(String),
    Unsupported(String),
}

type Parsed<T> = Result<T, Refusal>;

fn invalid<T>(message: impl Into<String>) -> Parsed<T> {
    Err(Refusal::Invalid(message.into()))
}

/// Words that must occur in one source.
enum Clause {
    /// One word of every group.
    All(Vec<Vec<String>>),
    /// Words in order with at most `extra` others between them. A phrase also fixes the
    /// text before, between and after them.
    Near {
        words: Vec<String>,
        gaps: Option<Vec<Vec<u8>>>,
        extra: u64,
    },
    /// One of these, none of which is `Any`.
    Any(Vec<Clause>),
}

#[derive(Default)]
struct Query {
    /// Facets of which one must hold, for each filter.
    facets: Vec<Vec<Vec<u8>>>,
    /// Facets of which none may hold.
    without: Vec<Vec<u8>>,
    /// Time range from inclusive, before exclusive.
    range: Option<(Option<i64>, Option<i64>)>,
    /// Field and clause.
    text: Vec<(usize, Clause)>,
    files: Option<Files>,
    /// A clause for the subject, the body, or the name or text of one attachment.
    anywhere: Option<Clause>,
    limit: usize,
}

impl Query {
    /// Every text clause. Each must hold in one source of a matching message.
    fn clauses(&self) -> impl Iterator<Item = &Clause> {
        let files = self.files.iter().flat_map(|f| &f.text);
        let bound = self.text.iter().chain(files).map(|(_, c)| c);
        bound.chain(&self.anywhere)
    }

    /// Searches only the scopes that the caller may see.
    fn within(&mut self, access: &Access) {
        let scopes = access.scopes.iter();
        self.facets
            .push(scopes.map(|s| facet(FACET_SCOPE, s)).collect());
    }
}

/// Conditions for one attachment.
#[derive(Default)]
struct Files {
    facets: Vec<Vec<u8>>,
    text: Vec<(usize, Clause)>,
}

fn facet(kind: u8, value: &str) -> Vec<u8> {
    [&[kind], value.as_bytes()].concat()
}

fn strings<'a>(name: &str, v: &'a Json) -> Parsed<Vec<&'a str>> {
    let Json::List(list) = v else {
        return invalid(format!("{name} must be a list"));
    };
    if list.is_empty() {
        return invalid(format!("{name} must not be empty"));
    }
    let text = |v: &'a Json| match v {
        Json::Text(s) if !s.trim().is_empty() => Ok(&s[..]),
        _ => invalid(format!("{name} must hold strings")),
    };
    list.iter().map(text).collect()
}

fn object<'a>(name: &str, v: &'a Json) -> Parsed<&'a [(String, Json)]> {
    match v {
        Json::Object(o) if !o.is_empty() => Ok(o),
        Json::Object(_) => invalid(format!("{name} must not be empty")),
        _ => invalid(format!("{name} must be an object")),
    }
}

fn string<'a>(name: &str, v: &'a Json) -> Parsed<&'a str> {
    match v {
        Json::Text(s) if !s.trim().is_empty() => Ok(s),
        _ => invalid(format!("{name} must be a string")),
    }
}

static LEMMA_GROUPS: LazyLock<HashMap<&str, BTreeSet<&str>>> = LazyLock::new(|| {
    let mut groups: HashMap<&str, BTreeSet<&str>> = HashMap::new();
    for line in LEMMAS.lines().filter(|l| !l.starts_with('#')) {
        for word in line.split_whitespace() {
            groups
                .entry(word)
                .or_default()
                .extend(line.split_whitespace());
        }
    }
    groups
});

/// Every word once, so that repeated ones cost nothing.
fn groups(words: Vec<String>, mode: &str) -> Parsed<Clause> {
    if words.is_empty() {
        return invalid(format!("{mode} has no words"));
    }
    let words: BTreeSet<String> = words.into_iter().collect();
    Ok(Clause::All(words.into_iter().map(|w| vec![w]).collect()))
}

fn clause(mode: &str, v: &Json) -> Parsed<Clause> {
    match mode {
        "phrase" => {
            let (words, gaps) = split(string(mode, v)?);
            if words.is_empty() {
                if gaps.iter().all(Vec::is_empty) {
                    return invalid("phrase is empty");
                }
                return Err(Refusal::Unsupported("a phrase needs a word".into()));
            }
            if words.len() == 1 && gaps.iter().all(Vec::is_empty) {
                return groups(words, mode);
            }
            Ok(Clause::Near {
                words,
                gaps: Some(gaps),
                extra: 0,
            })
        }
        "ordered" => {
            let (mut text, mut extra) = (None, 0);
            for (k, v) in object(mode, v)? {
                match (&k[..], v) {
                    ("text", v) => text = Some(string("text", v)?),
                    ("max_extra_words", Json::Whole(n)) => extra = *n,
                    ("max_extra_words", _) => {
                        return invalid("max_extra_words must be a whole number from 0 up")
                    }
                    _ => return invalid("ordered has an unknown key"),
                }
            }
            let Some(text) = text else {
                return invalid("ordered needs text");
            };
            let words = split(text).0;
            match words.len() {
                0 | 1 => groups(words, mode),
                _ => Ok(Clause::Near {
                    words,
                    gaps: None,
                    extra,
                }),
            }
        }
        "all" => groups(
            strings(mode, v)?
                .into_iter()
                .flat_map(|s| split(s).0)
                .collect(),
            mode,
        ),
        "broad" => {
            let (mut text, mut language, mut lemma) = (None, false, false);
            for (k, v) in object(mode, v)? {
                match (&k[..], v) {
                    ("text", v) => text = Some(string("text", v)?),
                    ("language", Json::Text(l)) if l == "en" => language = true,
                    ("lemma", Json::True) => lemma = true,
                    ("language", _) => return invalid("language must be en"),
                    ("lemma", _) => return invalid("lemma must be true"),
                    _ => return invalid("broad has an unknown key"),
                }
            }
            let (Some(text), true, true) = (text, language, lemma) else {
                return invalid("broad needs text, language and lemma");
            };
            let mut clause = groups(split(text).0, mode)?;
            if let Clause::All(groups) = &mut clause {
                for group in groups {
                    if let Some(same) = LEMMA_GROUPS.get(&group[0][..]) {
                        *group = same.iter().map(|&w| w.into()).collect();
                    }
                }
            }
            Ok(clause)
        }
        "any" => {
            let Json::List(list) = v else {
                return invalid("any must be a list");
            };
            if list.is_empty() {
                return invalid("any must not be empty");
            }
            let mut out = vec![];
            for v in list {
                match text_clause("any", v)? {
                    Clause::Any(_) => return invalid("any must not hold another any"),
                    clause => out.push(clause),
                }
            }
            Ok(Clause::Any(out))
        }
        _ => invalid("a text clause has an unknown mode"),
    }
}

fn text_clause(name: &str, v: &Json) -> Parsed<Clause> {
    match object(name, v)? {
        [(mode, v)] => clause(mode, v),
        _ => invalid(format!("{name} must have exactly one mode")),
    }
}

/// The address with its domain part in lower case.
fn address(s: &str) -> String {
    let at = s.rfind('@').map_or(0, |at| at + 1);
    format!("{}{}", &s[..at], s[at..].to_lowercase())
}

/// Microseconds since the epoch, rounded up. Stored times are whole, so this keeps the
/// meaning of both ends of a range.
fn micros(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    let number = |from: usize, to: usize| -> Option<i64> {
        let part = b.get(from..to)?;
        part.iter().all(u8::is_ascii_digit).then_some(())?;
        Some(part.iter().fold(0, |n, d| n * 10 + i64::from(d - b'0')))
    };
    let mark = |at: usize, want: &[u8]| b.get(at).filter(|c| want.contains(c)).map(|_| ());
    let (year, month, day) = (number(0, 4)?, number(5, 7)?, number(8, 10)?);
    let (hour, minute, second) = (number(11, 13)?, number(14, 16)?, number(17, 19)?);
    for (at, want) in [
        (4, b"-" as &[u8]),
        (7, b"-"),
        (10, b"Tt "),
        (13, b":"),
        (16, b":"),
    ] {
        mark(at, want)?;
    }
    let leap = year % 4 == 0 && year % 100 != 0 || year % 400 == 0;
    let days = match month {
        2 => 28 + i64::from(leap),
        4 | 6 | 9 | 11 => 30,
        1..=12 => 31,
        _ => return None,
    };
    if !(1..=days).contains(&day) || hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    let (mut at, mut fraction) = (19, 0);
    if mark(at, b".").is_some() {
        let len = b[at + 1..]
            .iter()
            .take_while(|c| c.is_ascii_digit())
            .count();
        let digits = &b[at + 1..at + 1 + len];
        (len > 0).then_some(())?;
        let kept = digits.iter().chain(b"000000").take(6);
        fraction = kept.fold(0, |n, d| n * 10 + i64::from(d - b'0'));
        fraction += i64::from(digits.iter().skip(6).any(|&d| d > b'0'));
        at += 1 + len;
    }
    let offset = match b.get(at)? {
        b'Z' | b'z' if b.len() == at + 1 => 0,
        sign @ (b'+' | b'-') if b.len() == at + 6 => {
            let (h, m) = (number(at + 1, at + 3)?, number(at + 4, at + 6)?);
            mark(at + 3, b":")?;
            (h < 24 && m < 60).then_some(())?;
            (h * 60 + m) * if *sign == b'-' { -60 } else { 60 }
        }
        _ => return None,
    };
    // Days since 1970-01-01, counting years from March.
    let (y, m) = if month > 2 {
        (year, month - 3)
    } else {
        (year - 1, month + 9)
    };
    let days =
        y * 365 + y.div_euclid(4) - y.div_euclid(100) + y.div_euclid(400) + (m * 153 + 2) / 5 + day
            - 719_469;
    Some((days * 86_400 + hour * 3600 + minute * 60 + second - offset) * 1_000_000 + fraction)
}

/// Facets of a filter on participants, of which one must hold. `None` for another key.
fn people(k: &str, v: &Json) -> Parsed<Option<Vec<Vec<u8>>>> {
    const ROLES: [&str; 4] = ["from", "to", "cc", "bcc"];
    let every = 0..ROLES.len() as u8;
    let roles = match k {
        "sender" => 0..1,
        "recipient" => 1..2,
        "cc" => 2..3,
        "bcc" => BCC..BCC + 1,
        "any_participant" => every,
        "domain" => {
            let (mut exact, mut roles) = (None, every);
            for (k, v) in object(k, v)? {
                match &k[..] {
                    "exact" => exact = Some(string(k, v)?.to_lowercase()),
                    "role" => {
                        let role = string(k, v)?;
                        let Some(role) = ROLES.iter().position(|r| *r == role) else {
                            return invalid("role must be from, to, cc or bcc");
                        };
                        roles = role as u8..role as u8 + 1;
                    }
                    _ => return invalid("domain has an unknown key"),
                }
            }
            let Some(exact) = exact else {
                return invalid("domain needs exact");
            };
            let facets = roles.map(|r| domain_facet(r, exact.as_bytes()));
            return Ok(Some(facets.collect()));
        }
        _ => return Ok(None),
    };
    let list: BTreeSet<_> = strings(k, v)?.into_iter().map(address).collect();
    let facets = roles.flat_map(|r| list.iter().map(move |a| address_facet(r, a.as_bytes())));
    Ok(Some(facets.collect()))
}

fn files(v: &Json) -> Parsed<Files> {
    let mut out = Files::default();
    for (k, v) in object("attachment", v)? {
        match &k[..] {
            "content" => out.text.push((CONTENT, text_clause("content", v)?)),
            "name" => {
                let mut clauses = 0;
                for (mode, v) in object("name", v)? {
                    match &mode[..] {
                        "exact" => {
                            let name = folded(string(mode, v)?);
                            out.facets.push(facet(FACET_BASENAME, &name));
                        }
                        "extension" => {
                            let name = folded(string(mode, v)?);
                            out.facets.push(facet(FACET_EXTENSION, &name));
                        }
                        _ => {
                            out.text.push((NAME, clause(mode, v)?));
                            clauses += 1;
                        }
                    }
                }
                if clauses > 1 {
                    return invalid("name must have at most one text mode");
                }
            }
            _ => return invalid("attachment has an unknown key"),
        }
    }
    Ok(out)
}

fn parse(line: &[u8]) -> Parsed<Query> {
    let Ok(json) = serde_json::from_slice::<Json>(line) else {
        return invalid("the query is not valid JSON");
    };
    let mut q = Query {
        limit: 50,
        ..Query::default()
    };
    let mut unsupported = None;
    let mut filters = 0;
    for (k, v) in object("the query", &json)? {
        let mut step = || -> Parsed<()> {
            match &k[..] {
                "date_range" => {
                    let (mut from, mut before) = (None, None);
                    for (k, v) in object(k, v)? {
                        let Some(t) = micros(string(k, v)?) else {
                            return invalid("a time must be RFC 3339 with an offset");
                        };
                        match &k[..] {
                            "from" => from = Some(t),
                            "before" => before = Some(t),
                            _ => return invalid("date_range has an unknown key"),
                        }
                    }
                    q.range = Some((from, before));
                }
                "scopes" => {
                    let list: BTreeSet<&str> = strings(k, v)?.into_iter().collect();
                    q.facets
                        .push(list.into_iter().map(|s| facet(FACET_SCOPE, s)).collect());
                }
                "subject" => q.text.push((SUBJECT, text_clause(k, v)?)),
                "body" => q.text.push((BODY, text_clause(k, v)?)),
                "attachment" => q.files = Some(files(v)?),
                "anywhere" => q.anywhere = Some(text_clause(k, v)?),
                "limit" => match v {
                    Json::Whole(n @ 1..=50) => q.limit = *n as usize,
                    _ => return invalid("limit must be a whole number from 1 to 50"),
                },
                "not" => {
                    for (k, v) in object(k, v)? {
                        match people(k, v)? {
                            Some(facets) => q.without.extend(facets),
                            None => return invalid("not has an unknown key"),
                        }
                    }
                }
                _ => match people(k, v)? {
                    Some(facets) => q.facets.push(facets),
                    None => return invalid("the query has an unknown key"),
                },
            }
            filters += usize::from(k != "limit");
            Ok(())
        };
        match step() {
            Err(Refusal::Unsupported(m)) => unsupported = Some(m),
            other => other?,
        }
    }
    // A query with both kinds of error is invalid.
    match unsupported {
        Some(m) => Err(Refusal::Unsupported(m)),
        None if filters == 0 => invalid("the query has no filter"),
        None => Ok(q),
    }
}

// Searching one part -----------------------------------------------------------

/// A part being searched for one query.
#[derive(Clone, Copy)]
struct View<'a> {
    part: &'a Part,
    reads: &'a Reads,
}

/// Whether there is a window from which every list has a value within its reach.
fn line_up(cursors: &mut [(Cursor, u32)]) -> Res<bool> {
    let mut at = 0;
    'next: loop {
        for (cursor, reach) in cursors.iter_mut() {
            let Some(w) = cursor.seek(at).ok_or_else(damaged)? else {
                return Ok(false);
            };
            let first = w.saturating_sub(*reach);
            if first > at {
                at = first;
                continue 'next;
            }
        }
        return Ok(true);
    }
}

/// First value from `v` on in any of the lists.
fn seek(cursors: &mut [Cursor], v: u32) -> Res<Option<u32>> {
    let mut least = None;
    for c in cursors {
        if let Some(x) = c.seek(v).ok_or_else(damaged)? {
            least = Some(least.map_or(x, |l: u32| l.min(x)));
        }
    }
    Ok(least)
}

fn total(cursors: &[Cursor]) -> u64 {
    cursors.iter().map(|c| u64::from(c.count)).sum()
}

/// A condition on messages or attachments, both numbered within the part.
enum Filter {
    /// Any of these lists.
    Units(Vec<Cursor>),
    /// None of these lists.
    Without(Vec<Cursor>),
    /// One word of each group in the same source of the field that starts at source `.0`.
    Words(u32, Vec<Vec<Cursor>>),
    Near(Box<Near>),
    /// One attachment of the message meets all conditions.
    Files(Vec<Filter>),
    /// One of several clauses, or one clause in any of several fields.
    Any(Vec<Place>),
}

/// The fields that an `anywhere` clause looks into, cheapest first, and their names.
const ANYWHERE: [(usize, &str); 4] = [
    (SUBJECT, "subject"),
    (BODY, "body"),
    (NAME, "attachment_name"),
    (CONTENT, "attachment_content"),
];

/// One of the choices of [`Filter::Any`].
struct Place {
    filter: Filter,
    /// Number in [`ANYWHERE`] of the field, for an `anywhere` clause.
    field: Option<usize>,
    /// No unit from the last one asked for up to this one, exclusive, is a candidate.
    at: u32,
    /// Whether unit `at` is a candidate.
    hit: bool,
}

impl Place {
    fn new(filter: Filter, field: Option<usize>) -> Self {
        Self {
            filter,
            field,
            at: 0,
            hit: false,
        }
    }

    fn seek(&mut self, view: View, from: u32, limit: u32) -> Res<Option<u32>> {
        if self.at < from {
            (self.at, self.hit) = (from, false);
        }
        if !self.hit && self.at < limit {
            let found = self.filter.seek_candidate(view, self.at, limit)?;
            (self.at, self.hit) = (found.unwrap_or(limit), found.is_some());
        }
        Ok((self.hit && self.at < limit).then_some(self.at))
    }

    /// Whether `unit`, which was just sought, matches.
    fn holds(&mut self, view: View, unit: u32) -> Res<bool> {
        Ok(self.hit && self.at == unit && self.filter.verify(view, unit)?)
    }
}

impl Filter {
    fn text(view: View, field: usize, clause: &Clause) -> Res<Option<Self>> {
        let View { part, reads } = view;
        let base = part.field(field);
        let windows = part.counts().windows;
        match clause {
            Clause::Any(clauses) => {
                let mut places = vec![];
                for clause in clauses {
                    if let Some(filter) = Self::text(view, field, clause)? {
                        places.push(Place::new(filter, None));
                    }
                }
                Ok((!places.is_empty()).then_some(Self::Any(places)))
            }
            Clause::All(groups) => {
                let mut out = vec![];
                for group in groups {
                    let mut cursors = vec![];
                    for word in group {
                        if let Some(found) = part.find_word(word.as_bytes(), reads)? {
                            cursors.push(part.cursor(&found, true, windows, reads)?);
                        }
                    }
                    if cursors.is_empty() {
                        return Ok(None);
                    }
                    out.push(cursors);
                }
                out.sort_by_key(|g| total(g));
                Ok(Some(Self::Words(base, out)))
            }
            Clause::Near { words, gaps, extra } => {
                let books = part.books()?;
                let top_slots: Vec<Option<usize>> =
                    words.iter().map(|w| books.top_slot(w.as_bytes())).collect();
                let reach_of = |i: usize| -> u32 {
                    if i == 0 {
                        0
                    } else {
                        ((i as u64)
                            .saturating_add(*extra)
                            .saturating_add(WINDOW as u64 - 1)
                            / WINDOW as u64)
                            .min(u32::MAX.into()) as u32
                    }
                };
                let mut cursors: Vec<(Cursor, u32)> = vec![];
                let mut covered = vec![false; words.len()];
                let mut pair_slots: Vec<Option<usize>> = vec![None; words.len()];
                let mut exact_from_cursors = false;
                if *extra == 0 && words.len() >= 2 {
                    let plain_two = words.len() == 2
                        && gaps.as_deref() == Some(&[vec![], b" ".to_vec(), vec![]][..]);
                    let pairs = part.pair_words()?;
                    for i in 0..words.len() - 1 {
                        if let (Some(s0), Some(s1)) = (top_slots[i], top_slots[i + 1]) {
                            let Some(c) = part.bigram_cursor(s0, s1, reads)? else {
                                return Ok(None);
                            };
                            cursors.push((c, reach_of(i)));
                            covered[i] = true;
                            covered[i + 1] = true;
                            if plain_two {
                                exact_from_cursors = true;
                            }
                            continue;
                        }
                        let (Some(a), Some(b)) = (
                            pairs.find(words[i].as_bytes()),
                            pairs.find(words[i + 1].as_bytes()),
                        ) else {
                            continue;
                        };
                        // Both are frequent, so a pair that never occurs rules out the part.
                        let Some(c) = part.pair_cursor(a, b, reads)? else {
                            return Ok(None);
                        };
                        cursors.push((c, reach_of(i)));
                        (pair_slots[i], pair_slots[i + 1]) = (Some(a), Some(b));
                        covered[i] = true;
                        covered[i + 1] = true;
                    }
                }
                let mut word_refs: Vec<WordRef> = vec![];
                let mut order = Vec::with_capacity(words.len());
                for (i, word) in words.iter().enumerate() {
                    let wi = if let Some(first) = words[..i].iter().position(|w| w == word) {
                        order[first]
                    } else {
                        let wi = word_refs.len();
                        let pair_slot = (i..words.len())
                            .filter(|&j| words[j] == *word)
                            .find_map(|j| pair_slots[j]);
                        let (direct_code, found) = if let Some(slot) = top_slots[i] {
                            (Some(books.top_words[slot].code), None)
                        } else if pair_slot.is_some() {
                            // Its text code is in its pair row, read only if a window matches.
                            (None, None)
                        } else {
                            let Some(found) = part.find_word(word.as_bytes(), reads)? else {
                                return Ok(None);
                            };
                            (found.direct_code, Some(found))
                        };
                        word_refs.push(WordRef {
                            word: word.clone(),
                            direct_code,
                            pair_slot,
                            found,
                            opened: false,
                        });
                        wi
                    };
                    order.push(wi);
                    if !covered[i] && !word_refs[wi].opened {
                        let wref = &mut word_refs[wi];
                        if wref.found.is_none() {
                            let Some(found) = part.find_word(word.as_bytes(), reads)? else {
                                return Ok(None);
                            };
                            wref.found = Some(found);
                        }
                        let found = wref.found.as_ref().ok_or_else(damaged)?;
                        let cursor = part.cursor(found, true, windows, reads)?;
                        cursors.push((cursor, reach_of(i)));
                        wref.opened = true;
                    }
                }
                cursors.sort_by_key(|(c, _)| c.count);
                let span = (words.len() as u64).saturating_add(*extra);
                let mut near = Box::new(Near {
                    base,
                    cursors,
                    exact_from_cursors,
                    floor: 0,
                    last_at: (u32::MAX, 0),
                    words: word_refs,
                    order,
                    gaps: gaps.clone(),
                    span,
                    codes: vec![],
                    text: TextReader::new(),
                    ids: vec![],
                    block: None,
                });
                // Without a window where all lists align, no source of the part can match,
                // and the part's messages and sources need not be read.
                let Some(first) = near.next_window(0, windows)? else {
                    return Ok(None);
                };
                near.floor = first;
                Ok(Some(Self::Near(near)))
            }
        }
    }

    /// The same clause for each field of [`ANYWHERE`].
    fn anywhere(view: View, clause: &Clause) -> Res<Option<Self>> {
        if let Clause::Any(clauses) = clause {
            let mut places = vec![];
            for clause in clauses {
                if let Some(Self::Any(more)) = Self::anywhere(view, clause)? {
                    places.extend(more);
                }
            }
            return Ok((!places.is_empty()).then_some(Self::Any(places)));
        }
        // The lists of a word span all fields, so they are read once. Without a filter for
        // one field there is none for the others.
        let Some(first) = Self::text(view, ANYWHERE[0].0, clause)? else {
            return Ok(None);
        };
        let mut places = Vec::with_capacity(ANYWHERE.len());
        for (i, (field, _)) in ANYWHERE.into_iter().enumerate() {
            let base = view.part.field(field);
            let filter = match &first {
                Self::Words(_, groups) => Self::Words(base, groups.clone()),
                Self::Near(near) => Self::Near(Box::new(near.for_field(base))),
                _ => return Err(damaged()),
            };
            let filter = match field {
                NAME | CONTENT => Self::Files(vec![filter]),
                _ => filter,
            };
            places.push(Place::new(filter, Some(i)));
        }
        Ok(Some(Self::Any(places)))
    }

    fn facets(view: View, names: &[Vec<u8>]) -> Res<Option<Self>> {
        let View { part, reads } = view;
        let c = part.counts();
        let mut cursors = vec![];
        for name in names {
            if let Some(found) = part.find_facet(name, reads)? {
                let universe = facet_universe(name, c.docs, c.attachments);
                cursors.push(part.cursor(&found, false, universe, reads)?);
            }
        }
        Ok((!cursors.is_empty()).then_some(Self::Units(cursors)))
    }

    /// At most about this many units pass.
    fn estimate(&self) -> u64 {
        match self {
            Self::Units(c) => total(c),
            Self::Words(_, groups) => total(&groups[0]),
            Self::Near(n) => n.cursors[0].0.count.into(),
            Self::Files(f) => f[0].estimate(),
            // The fields of a clause share the same lists.
            Self::Any(p) => p.iter().map(|p| p.filter.estimate()).max().unwrap_or(0),
            // Nearly everything passes.
            Self::Without(_) => u64::MAX,
        }
    }

    /// Whether the filter requires a separate text verification pass after cursor alignment.
    fn needs_verify(&self) -> bool {
        match self {
            Self::Near(n) => !n.exact_from_cursors,
            Self::Any(p) => p.iter().any(|p| p.filter.needs_verify()),
            _ => false,
        }
    }

    /// Whether advancing this filter may itself read text (only `Files` with unverified `Near`).
    fn scans_text(&self) -> bool {
        match self {
            Self::Files(f) => f.iter().any(|x| x.needs_verify() || x.scans_text()),
            Self::Any(p) => p.iter().any(|p| p.filter.scans_text()),
            _ => false,
        }
    }

    /// First candidate unit from `from` up to `limit`, exclusive, using only posting lists.
    fn seek_candidate(&mut self, view: View, from: u32, limit: u32) -> Res<Option<u32>> {
        match self {
            Self::Units(cursors) => Ok(seek(cursors, from)?.filter(|&v| v < limit)),
            Self::Without(cursors) => {
                let mut unit = from;
                while unit < limit && seek(cursors, unit)? == Some(unit) {
                    unit += 1;
                }
                Ok((unit < limit).then_some(unit))
            }
            Self::Words(base, groups) => {
                let windows = &view.part.sources(view.reads)?.windows;
                let end = windows[(*base + limit) as usize];
                let mut source = *base + from;
                'next: loop {
                    for group in groups.iter_mut() {
                        match seek(group, windows[source as usize])? {
                            Some(w) if w < end => {
                                let found = source_of(windows, source, w);
                                if found > source {
                                    source = found;
                                    continue 'next;
                                }
                            }
                            _ => return Ok(None),
                        }
                    }
                    return Ok(Some(source - *base));
                }
            }
            Self::Near(near) => near.seek_candidate(view, from, limit),
            Self::Files(filters) => {
                let docs = view.part.docs(view.reads)?;
                let (a, b) = (
                    docs.attachments[from as usize],
                    docs.attachments[limit as usize],
                );
                let found = all(filters, view, a, b)?;
                Ok(found.map(|a| docs.attachments.partition_point(|&x| x <= a) as u32 - 1))
            }
            Self::Any(places) => {
                // Later places need not look past what an earlier one found.
                let (mut end, mut first) = (limit, None);
                for place in places {
                    if let Some(unit) = place.seek(view, from, end)? {
                        (end, first) = (unit + 1, Some(unit));
                    }
                }
                Ok(first)
            }
        }
    }

    /// Verifies text/separators for a single candidate unit that passed all posting filters.
    fn verify(&mut self, view: View, unit: u32) -> Res<bool> {
        match self {
            Self::Near(near) if !near.exact_from_cursors => near.verify(view, unit),
            Self::Any(places) => {
                for place in places {
                    if place.holds(view, unit)? {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            _ => Ok(true),
        }
    }
}

/// Source that holds window or word `w`, which is not before source `from`.
fn source_of(windows: &[u32], from: u32, w: u32) -> u32 {
    let from = from as usize;
    let mut step = 1;
    while windows.get(from + step).is_some_and(|&x| x <= w) {
        step *= 2;
    }
    let part = &windows[from + step / 2..windows.len().min(from + step)];
    (from + step / 2 + part.partition_point(|&x| x <= w)) as u32 - 1
}

/// Cheapest first, placing nested text-scanning `Files` last unless most selective.
fn arrange(filters: &mut [Filter]) {
    filters.sort_by_key(Filter::estimate);
    if let Some((_, rest)) = filters.split_first_mut() {
        rest.sort_by_key(|f| (f.scans_text(), f.estimate()));
    }
}

/// First unit from `from` up to `limit` that passes all filters.
/// All posting/cursor filters leapfrog before any `Near` filter reads `Text` or `Gaps`.
fn all(filters: &mut [Filter], view: View, from: u32, limit: u32) -> Res<Option<u32>> {
    let mut unit = from;
    'next: while unit < limit {
        for (i, f) in filters.iter_mut().enumerate() {
            let single = i > 0 && f.scans_text();
            let end = if single { unit + 1 } else { limit };
            match f.seek_candidate(view, unit, end)? {
                Some(u) if u == unit => {}
                Some(u) if i == 0 => unit = u,
                Some(u) => {
                    unit = u;
                    continue 'next;
                }
                None if single => {
                    unit += 1;
                    continue 'next;
                }
                None => return Ok(None),
            }
        }
        for f in filters.iter_mut() {
            if f.needs_verify() && !f.verify(view, unit)? {
                unit += 1;
                continue 'next;
            }
        }
        return Ok(Some(unit));
    }
    Ok(None)
}

#[derive(Clone)]
struct WordRef {
    word: String,
    direct_code: Option<u32>,
    /// Number among the pair words, which also gives the text code.
    pair_slot: Option<usize>,
    found: Option<Found>,
    opened: bool,
}

/// A phrase or ordered clause.
struct Near {
    base: u32,
    /// Window cursors (bigrams and/or unigrams) with their reach, rarest first.
    cursors: Vec<(Cursor, u32)>,
    /// True when a single plain-space bigram cursor is already exact (2-word top-32 phrase).
    exact_from_cursors: bool,
    /// No window before this one aligns.
    floor: u32,
    /// `(source, window)` of the last candidate found by `seek_candidate`.
    last_at: (u32, u32),
    /// Each distinct word of the clause, for resolving text codes lazily.
    words: Vec<WordRef>,
    /// Word index at each place in the clause.
    order: Vec<usize>,
    gaps: Option<Vec<Vec<u8>>>,
    /// Most words from the first to the last one.
    span: u64,
    /// Numbers of the clause's words in the text code, once needed.
    codes: Vec<u32>,
    text: TextReader,
    ids: Vec<u32>,
    /// The last block of separators read.
    block: Option<(u32, Vec<(u32, u32)>)>,
}

/// With a longer reach than this many windows, the whole source is checked at once.
const FAR: u64 = 8;

impl Near {
    /// The same clause for the field that starts at source `base`, before any search.
    fn for_field(&self, base: u32) -> Self {
        Self {
            base,
            cursors: self.cursors.clone(),
            exact_from_cursors: self.exact_from_cursors,
            floor: self.floor,
            last_at: (u32::MAX, 0),
            words: self.words.clone(),
            order: self.order.clone(),
            gaps: self.gaps.clone(),
            span: self.span,
            codes: vec![],
            text: TextReader::new(),
            ids: vec![],
            block: None,
        }
    }

    /// Finds the next window in `at..end` where all cursors align.
    fn next_window(&mut self, at: u32, end: u32) -> Res<Option<u32>> {
        let mut at = at.max(self.floor);
        if self.exact_from_cursors {
            return Ok(self.cursors[0]
                .0
                .seek_plain(at)
                .ok_or_else(damaged)?
                .filter(|&w| w < end));
        }
        'next: while at < end {
            for (cursor, reach) in &mut self.cursors {
                let Some(w) = cursor.seek(at).ok_or_else(damaged)?.filter(|&w| w < end) else {
                    return Ok(None);
                };
                let first = w.saturating_sub(*reach);
                if first > at {
                    at = first;
                    continue 'next;
                }
            }
            return Ok(Some(at));
        }
        Ok(None)
    }

    fn seek_candidate(&mut self, view: View, from: u32, limit: u32) -> Res<Option<u32>> {
        let windows = &view.part.sources(view.reads)?.windows;
        let end = windows[(self.base + limit) as usize];
        let source = self.base + from;
        let Some(at) = self.next_window(windows[source as usize], end)? else {
            return Ok(None);
        };
        let found = source_of(windows, source, at);
        self.last_at = (found, at);
        Ok(Some(found - self.base))
    }

    fn verify(&mut self, view: View, unit: u32) -> Res<bool> {
        let source = self.base + unit;
        let windows = &view.part.sources(view.reads)?.windows;
        let (start_w, end_w) = (windows[source as usize], windows[source as usize + 1]);
        let mut at = if self.last_at.0 == source && self.last_at.1 >= start_w {
            self.last_at.1
        } else {
            start_w
        };
        while let Some(w) = self.next_window(at, end_w)? {
            self.prepare(view)?;
            let (found, whole) = self.check(view, source, w)?;
            if found {
                return Ok(true);
            }
            if whole {
                return Ok(false);
            }
            at = w + 1;
        }
        Ok(false)
    }

    /// Looks up the text codes of the words once a candidate window actually matches.
    fn prepare(&mut self, View { part, reads }: View) -> Res<()> {
        if !self.codes.is_empty() {
            return Ok(());
        }
        let mut codes = Vec::with_capacity(self.words.len());
        for w in &self.words {
            if let Some(c) = w.direct_code {
                codes.push(c);
            } else if let Some(found) = &w.found {
                codes.push(part.code(w.word.as_bytes(), found, reads)?);
            } else if let Some(slot) = w.pair_slot {
                codes.push(part.pair_code(slot, reads)?);
            } else {
                return Err(damaged());
            }
        }
        self.codes = self.order.iter().map(|&i| codes[i]).collect();
        Ok(())
    }

    /// Whether a match starts in window `at` of a source. The second result tells that
    /// the answer holds for the whole source.
    fn check(&mut self, view: View, source: u32, at: u32) -> Res<(bool, bool)> {
        let View { part, reads } = view;
        let sources = part.sources(reads)?;
        let start = sources.text_start[source as usize];
        let end = start + sources.text_len[source as usize];
        let gap_start = sources.gap_start[source as usize];
        let whole = self.span > FAR * WINDOW as u64;
        let range = if whole {
            start..end
        } else {
            let from = start + (at - sources.windows[source as usize]) * WINDOW as u32;
            from..end.min(from.saturating_add(WINDOW as u32 + self.span as u32 - 1))
        };
        let first = range.start;
        self.text.get(part, range, &mut self.ids, reads)?;
        let n = self.codes.len();
        if self.gaps.is_none() {
            return Ok((ordered(&self.ids, &self.codes, self.span), whole));
        }
        for i in 0..(self.ids.len() + 1).saturating_sub(n) {
            if self.ids[i] == self.codes[0] && self.ids[i..i + n] == self.codes {
                let word = first + i as u32;
                let ends = (word == start, word + n as u32 == end);
                if self.separators(view, gap_start + (word - start), ends)? {
                    return Ok((true, whole));
                }
            }
        }
        Ok((false, whole))
    }

    /// Compares the separators from slot `slot` on with those of the phrase. `ends`
    /// tells whether the first and the last one end the source.
    fn separators(&mut self, view: View, slot: u32, ends: (bool, bool)) -> Res<bool> {
        let gaps = self.gaps.as_deref().unwrap_or_default();
        let last = gaps.len() - 1;
        for (i, want) in gaps.iter().enumerate() {
            let outer = i == 0 || i == last;
            if outer && want.is_empty() {
                continue;
            }
            let slot = slot + i as u32;
            let number = slot / GAP_BLOCK as u32;
            if self.block.as_ref().is_none_or(|b| b.0 != number) {
                self.block = Some((number, view.part.gaps(number, view.reads)?));
            }
            let block = self.block.as_ref().map(|b| &b.1[..]).unwrap_or_default();
            let have = match block.binary_search_by_key(&slot, |g| g.0) {
                Ok(at) => {
                    let names = view.part.gap_names(view.reads)?;
                    names.get(block[at].1 as usize).ok_or_else(damaged)?
                }
                Err(_) if i == 0 && ends.0 || i == last && ends.1 => b"",
                Err(_) => b" ",
            };
            let same = match i {
                0 => have.ends_with(want),
                _ if i == last => have.starts_with(want),
                _ => have == want,
            };
            if !same {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

/// Attachments from `a` up to `b` that pass all filters, numbered from `a`.
fn places(filters: &mut [Filter], view: View, a: u32, b: u32) -> Res<Vec<u32>> {
    let (mut out, mut from) = (vec![], a);
    while let Some(x) = all(filters, view, from, b)? {
        out.push(x - a);
        from = x + 1;
    }
    Ok(out)
}

/// Whether `words` occur in order within `span` words.
fn ordered(text: &[u32], words: &[u32], span: u64) -> bool {
    // For each number of words, the latest start of such a sequence so far.
    let mut starts = vec![None; words.len()];
    for (i, id) in text.iter().enumerate() {
        for j in (0..words.len()).rev() {
            if words[j] != *id {
                continue;
            }
            starts[j] = if j == 0 { Some(i) } else { starts[j - 1] };
            if j + 1 == words.len() && starts[j].is_some_and(|s| ((i - s) as u64) < span) {
                return true;
            }
        }
    }
    false
}

// Searching a generation ---------------------------------------------------------

/// Sort key of a sent time: newest first, none last.
type Age = (bool, Reverse<Option<i64>>);

fn age(sent: Option<i64>) -> Age {
    (sent.is_none(), Reverse(sent))
}

/// A matching message whose card is not read yet.
struct Candidate {
    age: Age,
    part: usize,
    doc: u32,
    states: Vec<u8>,
    /// Places of the matching attachments in the message.
    matched: Vec<u32>,
    /// Where the `anywhere` clause holds: number in [`ANYWHERE`] and place of the attachment.
    anywhere: Option<Vec<(usize, Option<u32>)>>,
    /// Key, scope and revision, only when every match is collected.
    identity: Option<(String, String, String)>,
}

#[derive(Serialize)]
pub(crate) struct Hit {
    key: String,
    rev: String,
    scope: String,
    sent_us: Option<i64>,
    subject: Option<String>,
    from: Vec<String>,
    attachments: Vec<FileOut>,
    matched_attachments: Vec<String>,
    /// Only for a query with `anywhere`.
    #[serde(skip_serializing_if = "Option::is_none")]
    matched_anywhere: Option<Vec<SourceOut>>,
}

#[derive(Serialize)]
struct SourceOut {
    field: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    attachment_key: Option<String>,
}

#[derive(Serialize)]
struct FileOut {
    key: String,
    name: Option<String>,
    state: &'static str,
}

#[derive(Serialize)]
pub(crate) struct Stats {
    reads: u64,
    bytes: u64,
}

#[derive(Serialize)]
pub(crate) struct Answer {
    pub(crate) hits: Vec<Hit>,
    stats: Stats,
}

pub(crate) type Position = (Age, String, String, String);

impl Hit {
    pub(crate) fn position(&self) -> Position {
        (
            age(self.sent_us),
            self.key.clone(),
            self.scope.clone(),
            self.rev.clone(),
        )
    }
}

pub(crate) struct Access<'a> {
    pub scopes: &'a BTreeSet<String>,
    pub deleted: &'a BTreeSet<(String, String)>,
    pub after: Option<&'a Position>,
    pub exact: Option<&'a (String, String, String)>,
    pub byte_budget: u64,
}

impl Access<'_> {
    fn permits(&self, scope: &[u8], key: &[u8], rev: &[u8], age: Age) -> Res<bool> {
        let (Ok(scope), Ok(key), Ok(rev)) = (
            std::str::from_utf8(scope),
            std::str::from_utf8(key),
            std::str::from_utf8(rev),
        ) else {
            return Err(damaged());
        };
        Ok(self.scopes.contains(scope)
            && !self.deleted.contains(&(scope.to_owned(), key.to_owned()))
            && self.after.is_none_or(|(a, k, s, r)| {
                (age, key, scope, rev) > (*a, k.as_str(), s.as_str(), r.as_str())
            })
            && self
                .exact
                .is_none_or(|(s, k, r)| (scope, key, rev) == (s.as_str(), k.as_str(), r.as_str())))
    }
}

#[derive(Debug)]
pub(crate) struct BudgetExhausted;
impl std::fmt::Display for BudgetExhausted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("query read budget exhausted")
    }
}
impl std::error::Error for BudgetExhausted {}

/// The request took longer than its caller allowed.
#[derive(Debug)]
pub(crate) struct OutOfTime;
impl std::fmt::Display for OutOfTime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("out of time")
    }
}
impl std::error::Error for OutOfTime {}

impl Index {
    pub(crate) fn policy_epoch(&self) -> i64 {
        self.manifest.policy_epoch
    }

    pub(crate) fn watermark(&self) -> i64 {
        self.manifest.source_watermark
    }

    pub(crate) fn serve_page(
        &self,
        line: &[u8],
        access: &Access<'_>,
        lookahead: bool,
    ) -> Res<Result<(Answer, bool), &'static str>> {
        let mut query = match parse(line) {
            Ok(query) => query,
            Err(Refusal::Invalid(_)) => return Ok(Err("invalid_query")),
            Err(Refusal::Unsupported(_)) => return Ok(Err("unsupported_query")),
        };
        query.within(access);
        let limit = query.limit;
        query.limit += usize::from(lookahead);
        let mut answer = self.search(&query, Some(access))?;
        let more = answer.hits.len() > limit;
        answer.hits.truncate(limit);
        Ok(Ok((answer, more)))
    }
}

/// Slots of `mask` whose parts may have the words of a clause.
fn may_hold(pack: &RoutingPack, clause: &Clause, mut mask: u64, reads: &Reads) -> Res<u64> {
    match clause {
        Clause::All(groups) => {
            for group in groups {
                let mut any = 0;
                for w in group {
                    if any & mask == mask {
                        break;
                    }
                    any |= pack.may_have(FilterKind::Word, w.as_bytes(), reads)?;
                }
                mask &= any;
            }
            Ok(mask)
        }
        Clause::Near { words, .. } => {
            for (i, w) in words.iter().enumerate() {
                if mask != 0 && !words[..i].contains(w) {
                    mask &= pack.may_have(FilterKind::Word, w.as_bytes(), reads)?;
                }
            }
            Ok(mask)
        }
        Clause::Any(clauses) => {
            let mut any = 0;
            for clause in clauses {
                any |= may_hold(pack, clause, mask & !any, reads)?;
            }
            Ok(any)
        }
    }
}

/// A pair pack once opened, with the reads and bytes that took.
type OpenPairs = OnceLock<(PairPack, u64, u64)>;

struct RoutingSlot {
    pack_index: usize,
    parts: Vec<Option<usize>>,
    open: OnceLock<(RoutingPack, u64, u64)>,
    /// The pair pack of the same parts, if there is one.
    pairs: Option<(usize, OpenPairs)>,
}

pub(crate) struct Index {
    root: std::path::PathBuf,
    manifest: Manifest,
    shelf: Shelf<Part>,
    cache: Arc<PageCache>,
    routings: Vec<RoutingSlot>,
    part_routes: Vec<Vec<(usize, usize)>>,
    /// Parts by their newest message.
    order: Vec<usize>,
    crew: Arc<Crew>,
}

/// One search over the parts of an index.
struct Hunt<'a> {
    index: &'a Index,
    query: &'a Query,
    access: Option<&'a Access<'a>>,
    /// Parts to search, and whether each part of the index is among them.
    visit: Vec<usize>,
    in_range: Vec<bool>,
    has_filters: bool,
    /// Set to collect every match instead of the newest `limit`.
    keep: Option<saved::Keep>,
}

/// The matches of one part.
#[derive(Default)]
struct Matches {
    found: Vec<Candidate>,
    /// Matches that are only counted, when every match is collected.
    counted: u64,
}

impl Hunt<'_> {
    fn newest(&self, place: usize) -> Age {
        let entry = self.index.manifest.packs[self.visit[place]].part.as_ref();
        age(entry.and_then(|p| p.newest))
    }
}

impl Work for Hunt<'_> {
    /// Age of the last hit of a full page.
    type Cutoff = Option<Age>;
    type Found = Matches;

    fn places(&self) -> usize {
        self.visit.len()
    }

    fn routes(&self, place: usize) -> &[(usize, usize)] {
        match self.has_filters {
            true => &self.index.part_routes[self.visit[place]],
            false => &[],
        }
    }

    /// Later parts matter only if they hold something as new as the last hit.
    fn beyond(&self, place: usize, cutoff: Option<Age>) -> bool {
        cutoff.is_some_and(|c| self.newest(place) > c)
    }

    fn route(&self, route: usize, reads: &Reads) -> Res<u64> {
        let slot = &self.index.routings[route];
        self.index.route(slot, self.query, &self.in_range, reads)
    }

    fn search(&self, place: usize, cutoff: Option<Age>, reads: &Reads) -> Res<Matches> {
        let i = self.visit[place];
        let part = self.index.open(i, reads)?;
        let view = View { part: &part, reads };
        let mut found = Matches::default();
        self.index.search_part(self, i, view, cutoff, &mut found)?;
        Ok(found)
    }
}

/// What a preload reads first: small sections that nearly every search needs in every part
/// it visits, then larger ones by how many reads they save for their size.
const PRELOAD: [&[Section]; 4] = [
    // Phrases of frequent words that match nothing look into this section of every part.
    &[Section::PairRows],
    &[
        Section::Docs,
        Section::Sources,
        Section::BigramDir,
        Section::TextDir,
        Section::GapDir,
        Section::GapNames,
        Section::WordDir,
        Section::WordMarks,
        Section::FacetDir,
        Section::FacetLists,
        Section::CardDir,
    ],
    &[Section::PairLists],
    &[Section::Bigrams],
];

/// Reads that a preload makes at the same time, and the most bytes of one.
const PRELOAD_THREADS: usize = 32;
const PRELOAD_READ: usize = 1 << 20;

impl Index {
    /// Brings the busiest sections of all parts into the page cache, so that the first
    /// searches do not read them in small pieces. Goes on to the next group of sections as
    /// long as that fits into `budget` bytes as a whole. Returns the bytes read.
    pub(crate) fn preload(&self, budget: u64) -> Res<u64> {
        let sizes = Mutex::new([0u64; PRELOAD.len()]);
        parallel(PRELOAD_THREADS, self.order.len(), |n| {
            let part = self.open(self.order[n], &Reads::default())?;
            for (size, group) in lock(&sizes).iter_mut().zip(PRELOAD) {
                *size += group.iter().fold(0, |sum, &s| {
                    let (a, b) = part.pack.footer.section(s);
                    sum + (b - a)
                });
            }
            Ok(())
        })?;
        let mut done = 0;
        for (size, group) in lock(&sizes).iter().zip(PRELOAD) {
            if done + size > budget {
                break;
            }
            parallel(PRELOAD_THREADS, self.order.len(), |n| {
                let part = self.open(self.order[n], &Reads::default())?;
                part.pack.preload(group, &mut vec![0; PRELOAD_READ])
            })?;
            done += size;
        }
        Ok(done)
    }

    fn open(&self, i: usize, reads: &Reads) -> Res<Arc<Part>> {
        let part = self.shelf.get(i, || {
            self.manifest
                .open_cached(&self.root, i, Some(self.cache.clone()), &Reads::default())
        })?;
        reads.enter(&part);
        Ok(part)
    }

    fn open_routing<'a>(&'a self, slot: &'a RoutingSlot, reads: &Reads) -> Res<&'a RoutingPack> {
        let (pack, count, bytes) = match slot.open.get() {
            Some(v) => v,
            None => {
                let own = Reads::default();
                let opened = self.manifest.open_routing(
                    &self.root,
                    slot.pack_index,
                    Some(self.cache.clone()),
                    &own,
                )?;
                slot.open
                    .get_or_init(|| (opened, own.count.get(), own.bytes.get()))
            }
        };
        reads.add(*count, *bytes);
        Ok(pack)
    }

    /// Computes the surviving slots when the newest-first traversal reaches a routing pack.
    fn route(&self, slot: &RoutingSlot, q: &Query, in_range: &[bool], reads: &Reads) -> Res<u64> {
        let mut mask = 0u64;
        for (s, idx) in slot.parts.iter().enumerate() {
            if idx.is_some_and(|idx| in_range[idx]) {
                mask |= 1 << s;
            }
        }
        let rpack = self.open_routing(slot, reads)?;
        // Check facet filters first (higher selectivity, tiny filter).
        for group in &q.facets {
            let mut gmask = 0u64;
            for name in group {
                gmask |= rpack.may_have(FilterKind::Facet, name, reads)?;
                if (gmask & mask) == mask {
                    break;
                }
            }
            mask &= gmask;
            if mask == 0 {
                break;
            }
        }
        if mask != 0 {
            if let Some(files) = &q.files {
                for name in &files.facets {
                    mask &= rpack.may_have(FilterKind::Facet, name, reads)?;
                    if mask == 0 {
                        break;
                    }
                }
            }
        }
        if mask != 0 {
            for c in q.clauses() {
                mask = may_hold(rpack, c, mask, reads)?;
                if mask == 0 {
                    break;
                }
            }
        }
        if let Some((number, open)) = &slot.pairs {
            for clause in q.clauses() {
                mask = self.may_align(*number, open, clause, mask, reads)?;
            }
        }
        Ok(mask)
    }

    /// Slots of `mask` that a pair pack does not rule out for a clause.
    fn may_align(
        &self,
        number: usize,
        open: &OpenPairs,
        clause: &Clause,
        mask: u64,
        reads: &Reads,
    ) -> Res<u64> {
        match clause {
            Clause::Near { words, extra, .. } if mask != 0 && *extra == 0 && words.len() >= 2 => {
                Ok(mask & self.aligned(number, open, words, mask, reads)?)
            }
            Clause::Any(clauses) => {
                let mut any = 0;
                for clause in clauses {
                    // Slots that passed already need no other choice.
                    any |= self.may_align(number, open, clause, mask & !any, reads)?;
                }
                Ok(any)
            }
            _ => Ok(mask),
        }
    }

    /// Slots of `mask` in which the pairs of a phrase can line up, as far as a pair pack
    /// tells. Works like the search of a part, on the lists of all parts at once.
    fn aligned(
        &self,
        number: usize,
        open: &OpenPairs,
        words: &[String],
        mut mask: u64,
        reads: &Reads,
    ) -> Res<u64> {
        let (pack, count, bytes) = match open.get() {
            Some(v) => v,
            None => {
                let own = Reads::default();
                let opened = self.manifest.open_pairs(&self.root, number, &own)?;
                open.get_or_init(|| (opened, own.count.get(), own.bytes.get()))
            }
        };
        reads.add(*count, *bytes);
        let mut slots: Vec<Vec<(Cursor, u32)>> = (0..64).map(|_| vec![]).collect();
        for (i, pair) in words.windows(2).enumerate() {
            let Some(found) = pack.lists(&pair[0], &pair[1], mask, reads)? else {
                continue;
            };
            let has = found.lists.iter().fold(0u64, |m, (slot, _)| m | 1 << slot);
            mask &= !found.known | has;
            if mask == 0 {
                return Ok(0);
            }
            // The pair can start this many windows after the phrase.
            let reach = if i == 0 { 0 } else { i.div_ceil(WINDOW) as u64 };
            for (slot, cursor) in found.lists {
                slots[slot].push((cursor, reach.min(u32::MAX.into()) as u32));
            }
        }
        for (slot, cursors) in slots.iter_mut().enumerate() {
            if mask >> slot & 1 == 1 && cursors.len() > 1 && !line_up(cursors)? {
                mask &= !(1 << slot);
            }
        }
        Ok(mask)
    }

    /// Chooses the parts for a search.
    fn hunt<'a>(
        &'a self,
        q: &'a Query,
        access: Option<&'a Access<'a>>,
        keep: Option<saved::Keep>,
    ) -> Hunt<'a> {
        let part_count = self.manifest.part_count();
        let mut in_range = vec![false; part_count];
        let mut visit = vec![];
        for &i in &self.order {
            let Some(entry) = &self.manifest.packs[i].part else {
                continue;
            };
            if let Some((from, before)) = q.range {
                let Some(newest) = entry.newest else {
                    break;
                };
                let late = before
                    .zip(entry.oldest)
                    .is_some_and(|(b, oldest)| oldest >= b);
                if late || from.is_some_and(|f| newest < f) {
                    continue;
                }
            }
            in_range[i] = true;
            visit.push(i);
        }
        let has_filters = !q.facets.is_empty()
            || q.files.as_ref().is_some_and(|f| !f.facets.is_empty())
            || q.clauses().next().is_some();
        Hunt {
            index: self,
            query: q,
            access,
            visit,
            in_range,
            has_filters,
            keep,
        }
    }

    fn search(&self, q: &Query, access: Option<&Access<'_>>) -> Res<Answer> {
        let reads = Reads::default();
        let hunt = self.hunt(q, access, None);
        let mut found: Vec<Candidate> = vec![];
        let routes = self.routings.len();
        ahead::run(&hunt, &self.crew, routes, None, &reads, |mut more| {
            found.append(&mut more.found);
            found.sort_by_key(|c| c.age);
            // The count only grows, so the request cannot succeed any more.
            if access.is_some_and(|a| reads.bytes.get() > a.byte_budget) {
                return Err(BudgetExhausted.into());
            }
            Ok(found.get(q.limit - 1).map(|c| c.age))
        })?;
        // Messages sent at the time of the last hit compete by key.
        if let Some(last) = found.get(q.limit - 1).map(|c| c.age) {
            found.retain(|c| c.age <= last);
        }
        let mut hits = self.cards(found, &reads)?;
        hits.sort_by(|a, b| {
            (age(a.sent_us), &a.key, &a.scope, &a.rev).cmp(&(
                age(b.sent_us),
                &b.key,
                &b.scope,
                &b.rev,
            ))
        });
        hits.truncate(q.limit);
        if access.is_some_and(|a| reads.bytes.get() > a.byte_budget) {
            return Err(BudgetExhausted.into());
        }
        Ok(Answer {
            hits,
            stats: Stats {
                reads: reads.count.get(),
                bytes: reads.bytes.get(),
            },
        })
    }

    /// Adds the first matches of a part, up to the limit.
    fn search_part(
        &self,
        hunt: &Hunt,
        index: usize,
        view: View,
        cutoff: Option<Age>,
        matches: &mut Matches,
    ) -> Res<()> {
        let (q, access, keep) = (hunt.query, hunt.access, hunt.keep.as_ref());
        let View { part, reads } = view;
        // Text first: a phrase whose words never line up rules a part out before its
        // facets, such as the scopes the service adds to every request, are read.
        let mut filters = vec![];
        for (field, clause) in &q.text {
            let Some(f) = Filter::text(view, *field, clause)? else {
                return Ok(());
            };
            filters.push(f);
        }
        if let Some(files) = &q.files {
            let mut inner = vec![];
            for name in &files.facets {
                let Some(f) = Filter::facets(view, std::slice::from_ref(name))? else {
                    return Ok(());
                };
                inner.push(f);
            }
            for (field, clause) in &files.text {
                let Some(f) = Filter::text(view, *field, clause)? else {
                    return Ok(());
                };
                inner.push(f);
            }
            arrange(&mut inner);
            filters.push(Filter::Files(inner));
        }
        if let Some(clause) = &q.anywhere {
            let Some(f) = Filter::anywhere(view, clause)? else {
                return Ok(());
            };
            filters.push(f);
        }
        for names in &q.facets {
            let Some(f) = Filter::facets(view, names)? else {
                return Ok(());
            };
            filters.push(f);
        }
        let mut without = vec![];
        for name in &q.without {
            if let Some(Filter::Units(lists)) = Filter::facets(view, std::slice::from_ref(name))? {
                without.extend(lists);
            }
        }
        if !without.is_empty() {
            filters.push(Filter::Without(without));
        }
        arrange(&mut filters);
        // Times and attachments are read when a range or cutoff needs them, or once a
        // message passes, so a part without one does not read them.
        let mut docs = None;
        let mut next = 0;
        let mut end = part.counts().docs as usize;
        if let Some((from, before)) = q.range {
            let sent = &docs.insert(part.docs(reads)?).sent;
            let timed = sent.partition_point(Option::is_some);
            let sent = &sent[..timed];
            next = before.map_or(0, |b| sent.partition_point(|&t| t >= Some(b)));
            end = from.map_or(timed, |f| sent.partition_point(|&t| t >= Some(f)));
        }
        if let Some(cutoff) = cutoff {
            let sent = &docs.get_or_insert(part.docs(reads)?).sent;
            end = end.min(sent.partition_point(|&t| age(t) <= cutoff));
        }
        let (mut next, end) = (next as u32, end as u32);
        let mut left = keep.map_or(q.limit, |_| usize::MAX);
        // Number and cards of a block, and the message and byte where reading goes on.
        let mut identity_block: Option<(u32, Vec<u8>, u32, usize)> = None;
        let mut identity = None;
        while left > 0 {
            let Some(doc) = all(&mut filters, view, next, end)? else {
                break;
            };
            let docs = match docs {
                Some(d) => d,
                None => *docs.insert(part.docs(reads)?),
            };
            next = doc + 1;
            if part.is_dead(doc) {
                continue;
            }
            if let Some(access) = access {
                if reads.bytes.get() > access.byte_budget {
                    return Err(BudgetExhausted.into());
                }
                let number = doc / CARD_BLOCK as u32;
                if identity_block
                    .as_ref()
                    .is_none_or(|(block, ..)| *block != number)
                {
                    let first = number * CARD_BLOCK as u32;
                    identity_block = Some((number, part.cards(number, reads)?, first, 0));
                }
                // The next message of a block is found from the last one, not from the first.
                let (_, data, at_doc, start) = identity_block.as_mut().ok_or_else(damaged)?;
                let mut fields = Fields(&data[*start..]);
                while *at_doc < doc {
                    card(&mut fields, None).ok_or_else(damaged)?;
                    *at_doc += 1;
                }
                *start = data.len() - fields.0.len();
                let key = fields.bytes().ok_or_else(damaged)?;
                let rev = fields.bytes().ok_or_else(damaged)?;
                let scope = fields.bytes().ok_or_else(damaged)?;
                let sent = age(docs.sent[doc as usize]);
                if !access.permits(scope, key, rev, sent)? {
                    continue;
                }
                if let Some(keep) = keep {
                    if matches.found.len() >= keep.most || keep.past(sent) {
                        matches.counted += 1;
                        continue;
                    }
                    let own = |b| Res::Ok(std::str::from_utf8(b)?.to_owned());
                    identity = Some((own(key)?, own(scope)?, own(rev)?));
                }
            }
            left -= 1;
            let (a, b) = (
                docs.attachments[doc as usize],
                docs.attachments[doc as usize + 1],
            );
            let mut matched = vec![];
            let mut anywhere = None;
            for f in &mut filters {
                match f {
                    Filter::Files(inner) => matched = places(inner, view, a, b)?,
                    Filter::Any(all) if all[0].field.is_some() => {
                        let mut out = vec![];
                        for place in all {
                            let i = place.field.ok_or_else(damaged)?;
                            // A place was not sought past what an earlier one found.
                            place.seek(view, doc, doc + 1)?;
                            if !place.holds(view, doc)? {
                                continue;
                            }
                            match &mut place.filter {
                                Filter::Files(inner) => {
                                    let found = places(inner, view, a, b)?;
                                    out.extend(found.into_iter().map(|x| (i, Some(x))));
                                }
                                _ => out.push((i, None)),
                            }
                        }
                        out.sort_by_key(|&(i, x)| (x, i));
                        // Several choices of `any` can hold in one place.
                        out.dedup();
                        anywhere = Some(out);
                    }
                    _ => {}
                }
            }
            matches.found.push(Candidate {
                age: age(docs.sent[doc as usize]),
                part: index,
                doc,
                states: docs.states[a as usize..b as usize].to_vec(),
                matched,
                anywhere,
                identity: identity.take(),
            });
        }
        Ok(())
    }

    /// Reads the cards of messages. Those in the same block share a read.
    fn cards(&self, mut found: Vec<Candidate>, reads: &Reads) -> Res<Vec<Hit>> {
        found.sort_by_key(|c| (c.part, c.doc));
        let mut hits = vec![];
        for group in found.chunk_by(|a, b| a.part == b.part) {
            let i = group[0].part;
            let part = self.shelf.get(i, || {
                self.manifest.open_cached(
                    &self.root,
                    i,
                    Some(self.cache.clone()),
                    &Reads::default(),
                )
            })?;
            let same = |a: &Candidate, b: &Candidate| {
                a.doc as usize / CARD_BLOCK == b.doc as usize / CARD_BLOCK
            };
            for group in group.chunk_by(same) {
                let number = group[0].doc / CARD_BLOCK as u32;
                let data = part.cards(number, reads)?;
                let mut f = Fields(&data);
                let mut at = number * CARD_BLOCK as u32;
                for c in group {
                    while at < c.doc {
                        card(&mut f, None).ok_or_else(damaged)?;
                        at += 1;
                    }
                    let hit = card(&mut f, Some(c)).flatten().ok_or_else(damaged)?;
                    at += 1;
                    hits.push(hit);
                }
            }
        }
        Ok(hits)
    }
}

/// Reads a card, or skips it without a candidate. The outer `None` means damage.
fn card(f: &mut Fields, c: Option<&Candidate>) -> Option<Option<Hit>> {
    let string = |b: &[u8]| String::from_utf8(b.to_vec()).ok();
    let (key, rev, scope) = (f.bytes()?, f.bytes()?, f.bytes()?);
    let option = |f: &mut Fields| -> Option<Option<Vec<u8>>> {
        Some(match f.size()? {
            0 => None,
            n => Some(f.take(n - 1)?.to_vec()),
        })
    };
    let subject = option(f)?;
    let from = (0..f.size()?)
        .map(|_| f.bytes())
        .collect::<Option<Vec<_>>>()?;
    let mut files = vec![];
    for _ in 0..f.size()? {
        files.push((f.bytes()?, option(f)?));
    }
    let Some(c) = c else { return Some(None) };
    if files.len() != c.states.len() {
        return None;
    }
    let text = |v: Option<Vec<u8>>| v.map_or(Some(None), |v| String::from_utf8(v).ok().map(Some));
    let keys = files
        .iter()
        .map(|f| string(f.0))
        .collect::<Option<Vec<_>>>()?;
    let mut attachments = vec![];
    for ((key, (_, name)), &state) in keys.iter().zip(files).zip(&c.states) {
        attachments.push(FileOut {
            key: key.clone(),
            name: text(name)?,
            state: STATES.get(state as usize)?,
        });
    }
    Some(Some(Hit {
        key: string(key)?,
        rev: string(rev)?,
        scope: string(scope)?,
        sent_us: c.age.1 .0,
        subject: text(subject)?,
        from: from.into_iter().map(string).collect::<Option<_>>()?,
        attachments,
        matched_attachments: c
            .matched
            .iter()
            .map(|&m| keys.get(m as usize).cloned())
            .collect::<Option<_>>()?,
        matched_anywhere: match &c.anywhere {
            Some(found) => Some(
                found
                    .iter()
                    .map(|&(i, file)| {
                        Some(SourceOut {
                            field: ANYWHERE[i].1,
                            attachment_key: match file {
                                Some(m) => Some(keys.get(m as usize)?.clone()),
                                None => None,
                            },
                        })
                    })
                    .collect::<Option<_>>()?,
            ),
            None => None,
        },
    }))
}

// Commands ---------------------------------------------------------------------

/// Queries answered before their results are printed.
const GROUP: usize = 256;

fn answer(index: &Index, line: &[u8]) -> Res<Vec<u8>> {
    let mut out = match parse(line) {
        Ok(q) => serde_json::to_vec(&index.search(&q, None)?)?,
        Err(refusal) => {
            let (code, message) = match refusal {
                Refusal::Invalid(m) => ("invalid_query", m),
                Refusal::Unsupported(m) => ("unsupported_query", m),
            };
            serde_json::to_vec(&serde_json::json!({"error": {"code": code, "message": message}}))?
        }
    };
    out.push(b'\n');
    Ok(out)
}

pub(crate) fn load(root: &Path, digest: &str, crew: Arc<Crew>) -> Res<Index> {
    let manifest = Manifest::load(root, digest)?;
    let newest = |i: usize| manifest.packs[i].part.as_ref().map(|p| age(p.newest));
    let live = |i: &usize| {
        manifest.packs[*i]
            .part
            .as_ref()
            .is_some_and(|p| p.live() > 0)
    };
    let mut order: Vec<usize> = (0..manifest.part_count()).filter(live).collect();
    order.sort_by_key(|&i| newest(i));
    let routings: Vec<_> = manifest
        .routings()
        .map(|(pack_index, _, r)| RoutingSlot {
            pack_index,
            parts: r.parts.clone(),
            open: OnceLock::new(),
            pairs: manifest
                .packs
                .iter()
                .position(|p| p.pairs.as_ref().is_some_and(|x| x.parts == r.parts))
                .map(|i| (i, OnceLock::new())),
        })
        .collect();
    let mut part_routes = vec![vec![]; manifest.part_count()];
    for (route, routing) in routings.iter().enumerate() {
        for (slot, &part) in routing.parts.iter().enumerate() {
            if let Some(part) = part {
                part_routes[part].push((route, slot));
            }
        }
    }
    Ok(Index {
        root: root.to_owned(),
        shelf: Shelf::new(manifest.part_count()),
        cache: Arc::new(PageCache::default()),
        routings,
        part_routes,
        order,
        crew,
        manifest,
    })
}

pub fn run(root: &Path, digest: &str, queries: &Path) -> Res<()> {
    let index = load(root, digest, Arc::default())?;
    let file = File::open(queries).map_err(|e| format!("cannot read the queries: {e}"))?;
    let mut lines = BufReader::new(file).split(b'\n');
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    let mut out = std::io::stdout().lock();
    loop {
        let group = lines.by_ref().take(GROUP).collect::<Result<Vec<_>, _>>()?;
        if group.is_empty() {
            return Ok(());
        }
        let answers = Mutex::new(vec![vec![]; group.len()]);
        parallel(threads, group.len(), |i| {
            let answer = answer(&index, &group[i])?;
            lock(&answers)[i] = answer;
            Ok(())
        })?;
        for a in lock(&answers).iter() {
            out.write_all(a)?;
        }
        out.flush()?;
    }
}

#[derive(Serialize)]
struct Listed<'a> {
    key: &'a str,
    rev: &'a str,
    source_seq: i64,
}

/// Live keys of one part that are not printed yet.
#[derive(Default)]
struct Rows {
    block: usize,
    /// In reverse order.
    rows: Vec<(Vec<u8>, Vec<u8>, i64)>,
}

/// Prints the live messages in key order.
pub fn list(root: &Path, digest: &str) -> Res<()> {
    const BLOCKS: usize = 4;
    let manifest = Manifest::load(root, digest)?;
    let n = manifest.part_count();
    let shelf = Shelf::new(n);
    let mut parts: Vec<Rows> = (0..n).map(|_| Rows::default()).collect();
    let mut heap = BinaryHeap::new();
    let next = |i: usize, rows: &mut Rows| -> Res<Option<_>> {
        while rows.rows.is_empty() {
            let reads = Reads::default();
            let part = shelf.get(i, || manifest.open(root, i, &reads))?;
            let end = part.key_blocks().min(rows.block + BLOCKS);
            if rows.block == end {
                return Ok(None);
            }
            let docs = part.counts().docs;
            part.keys(rows.block..end, &reads, |row| {
                if row.place < docs && !part.is_dead(row.place) {
                    rows.rows
                        .push((row.key.into(), row.rev.into(), row.revision.seq));
                }
            })?;
            rows.rows.reverse();
            rows.block = end;
        }
        Ok(rows.rows.pop().map(|row| Reverse((row, i))))
    };
    for (i, rows) in parts.iter_mut().enumerate() {
        heap.extend(next(i, rows)?);
    }
    let mut out = BufWriter::new(std::io::stdout().lock());
    let mut last: Option<Vec<u8>> = None;
    while let Some(Reverse(((key, rev, source_seq), i))) = heap.pop() {
        if last.as_ref() == Some(&key) {
            return Err("a message is live twice".into());
        }
        let (k, rev) = (std::str::from_utf8(&key)?, std::str::from_utf8(&rev)?);
        serde_json::to_writer(
            &mut out,
            &Listed {
                key: k,
                rev,
                source_seq,
            },
        )?;
        out.write_all(b"\n")?;
        last = Some(key);
        heap.extend(next(i, &mut parts[i])?);
    }
    out.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times() {
        assert_eq!(micros("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(micros("1970-01-01T10:00:01+10:00"), Some(1_000_000));
        assert_eq!(
            micros("2024-02-29T23:59:59.1234561-00:30"),
            Some(1_709_253_000_123_457 - 1_000_000)
        );
        assert_eq!(
            micros("0000-03-01T00:00:00Z"),
            Some(-719_468 * 86_400_000_000)
        );
        for bad in [
            "",
            "1970-01-01",
            "1970-01-01T00:00:00",
            "2023-02-29T00:00:00Z",
            "1970-01-01T24:00:00Z",
            "1970-01-01T00:00:00.Z",
            "1970-01-01T00:00:00+1000",
            "1970-01-01T00:00:00Z ",
            "+970-01-01T00:00:00Z",
        ] {
            assert_eq!(micros(bad), None, "{bad}");
        }
    }

    #[test]
    fn ordered_words() {
        assert!(ordered(&[1, 9, 1, 2, 9, 3], &[1, 2, 3], 4));
        assert!(!ordered(&[1, 9, 1, 2, 9, 3], &[1, 2, 3], 3));
        assert!(ordered(&[1, 1], &[1, 1], 2));
        assert!(!ordered(&[1], &[1, 1], 9));
    }

    #[test]
    fn window_to_source() {
        let windows = [0, 0, 3, 3, 4, 9, 9];
        for (w, want) in [(0, 1), (2, 1), (3, 3), (4, 4), (8, 4)] {
            for from in 0..=want {
                assert_eq!(source_of(&windows, from, w), want);
            }
        }
    }
}
