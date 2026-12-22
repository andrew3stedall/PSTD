//! Finds every match of a query, and later reads the cards of matches found earlier.
//!
//! The list of matches holds no subjects or names. It says where each message was, and the card
//! is read again each time, so that a deleted or replaced message, or one the caller may no
//! longer see, does not come back from an old list.
use super::*;
use std::time::Instant;

/// Sent time, key, scope and revision: the order of hits.
type Order<'a> = (Age, &'a str, &'a str, &'a str);

/// Which matches to list. Others are counted.
pub(super) struct Keep {
    /// Most matches to list.
    pub most: usize,
    /// Matches sent before this cannot be among the newest `most`.
    bound: Mutex<Option<Age>>,
}

impl Keep {
    pub fn past(&self, sent: Age) -> bool {
        lock(&self.bound).is_some_and(|b| sent > b)
    }
}

/// A message found earlier.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Saved {
    key: String,
    scope: String,
    rev: String,
    sent_us: Option<i64>,
    /// Digest of the pack that held it, and its number there.
    pack: String,
    doc: u32,
    /// Places of the matching attachments in the message.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    matched: Vec<u32>,
    /// Where an `anywhere` clause holds: number of the field and place of the attachment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    anywhere: Option<Vec<(usize, Option<u32>)>>,
}

#[derive(Serialize)]
pub(crate) struct Everything {
    /// Number of matches, also of those not listed.
    total: u64,
    /// The newest matches, in the order of hits.
    matches: Vec<Saved>,
    stats: Stats,
}

fn order(c: &Candidate) -> Order<'_> {
    let (key, scope, rev) = match &c.identity {
        Some((key, scope, rev)) => (&key[..], &scope[..], &rev[..]),
        None => ("", "", ""),
    };
    (c.age, key, scope, rev)
}

/// Keeps the newest `most`.
fn trim(found: &mut Vec<Candidate>, most: usize) {
    found.sort_by(|a, b| order(a).cmp(&order(b)));
    found.truncate(most);
}

impl Index {
    /// Counts all matches and lists the newest `most`, which is at least 1. Fails with
    /// `OutOfTime` at the first part that ends after `until`.
    pub(crate) fn find_all(
        &self,
        line: &[u8],
        access: &Access<'_>,
        most: usize,
        until: Option<Instant>,
    ) -> Res<Result<Everything, &'static str>> {
        let mut query = match parse(line) {
            Ok(query) => query,
            Err(Refusal::Invalid(_)) => return Ok(Err("invalid_query")),
            Err(Refusal::Unsupported(_)) => return Ok(Err("unsupported_query")),
        };
        query.within(access);
        let reads = Reads::default();
        let keep = Keep {
            most,
            bound: Mutex::new(None),
        };
        let hunt = self.hunt(&query, Some(access), Some(keep));
        let bound = hunt.keep.as_ref().map(|k| &k.bound);
        let (mut total, mut found) = (0, vec![]);
        ahead::run(
            &hunt,
            &self.crew,
            self.routings.len(),
            None,
            &reads,
            |mut more| {
                total += more.found.len() as u64 + more.counted;
                found.append(&mut more.found);
                // Trimming now and then keeps the sorting cheap.
                if found.len() >= most.saturating_mul(2) {
                    trim(&mut found, most);
                    if let Some(bound) = bound {
                        *lock(bound) = found.last().map(|c| c.age);
                    }
                }
                if reads.bytes.get() > access.byte_budget {
                    return Err(BudgetExhausted.into());
                }
                if until.is_some_and(|t| Instant::now() >= t) {
                    return Err(OutOfTime.into());
                }
                Ok(None)
            },
        )?;
        trim(&mut found, most);
        let matches = found
            .into_iter()
            .map(|c| {
                let (key, scope, rev) = c.identity.ok_or_else(damaged)?;
                Ok(Saved {
                    key,
                    scope,
                    rev,
                    sent_us: c.age.1 .0,
                    pack: self.manifest.packs[c.part].sha256.clone(),
                    doc: c.doc,
                    matched: c.matched,
                    anywhere: c.anywhere,
                })
            })
            .collect::<Res<_>>()?;
        Ok(Ok(Everything {
            total,
            matches,
            stats: Stats {
                reads: reads.count.get(),
                bytes: reads.bytes.get(),
            },
        }))
    }

    /// The cards of messages found earlier. One that is gone, was replaced by a newer
    /// revision, or is not for the caller gives `None`.
    pub(crate) fn saved_cards(
        &self,
        saved: &[Saved],
        access: &Access<'_>,
    ) -> Res<Vec<Option<Hit>>> {
        let reads = Reads::default();
        let mut cards = vec![];
        for s in saved {
            let sent = age(s.sent_us);
            let (scope, key, rev) = (s.scope.as_bytes(), s.key.as_bytes(), s.rev.as_bytes());
            let card = match access.permits(scope, key, rev, sent)? {
                true => self.saved_card(s, access.byte_budget, &reads)?,
                false => None,
            };
            cards.push(card);
        }
        Ok(cards)
    }

    fn saved_card(&self, s: &Saved, budget: u64, reads: &Reads) -> Res<Option<Hit>> {
        let held = |&i: &usize| self.manifest.packs[i].sha256 == s.pack;
        if let Some(&i) = self.order.iter().find(|i| held(i)) {
            let part = self.open(i, reads)?;
            if s.doc < part.counts().docs && !part.is_dead(s.doc) {
                if let Some(hit) = self.card_of(s, i, s.doc, reads)? {
                    return Ok(Some(hit));
                }
            }
            // Packs never change, so the message is dead there and a newer revision or
            // nothing took its place.
            return Ok(None);
        }
        // Compaction moved the message to another pack. Its sent time is still the same.
        for &i in &self.order {
            let Some(entry) = &self.manifest.packs[i].part else {
                continue;
            };
            if let Some(sent) = s.sent_us {
                if entry.newest.is_none_or(|t| t < sent) || entry.oldest.is_some_and(|t| t > sent) {
                    continue;
                }
            }
            let part = self.open(i, reads)?;
            let times = &part.docs(reads)?.sent;
            let sent = age(s.sent_us);
            let from = times.partition_point(|&t| age(t) < sent);
            let to = times.partition_point(|&t| age(t) <= sent);
            for doc in from as u32..to as u32 {
                if reads.bytes.get() > budget {
                    return Err(BudgetExhausted.into());
                }
                if part.is_dead(doc) {
                    continue;
                }
                if let Some(hit) = self.card_of(s, i, doc, reads)? {
                    return Ok(Some(hit));
                }
            }
        }
        Ok(None)
    }

    /// The card of a message, if it is the saved one.
    fn card_of(&self, s: &Saved, part: usize, doc: u32, reads: &Reads) -> Res<Option<Hit>> {
        let open = self.open(part, reads)?;
        let block = doc / CARD_BLOCK as u32;
        let data = open.cards(block, reads)?;
        let mut fields = Fields(&data);
        for _ in 0..doc % CARD_BLOCK as u32 {
            card(&mut fields, None).ok_or_else(damaged)?;
        }
        let mut names = [&[][..]; 3];
        let mut peek = Fields(fields.0);
        for name in &mut names {
            *name = peek.bytes().ok_or_else(damaged)?;
        }
        if names != [s.key.as_bytes(), s.rev.as_bytes(), s.scope.as_bytes()] {
            return Ok(None);
        }
        let docs = open.docs(reads)?;
        let (a, b) = (
            docs.attachments[doc as usize],
            docs.attachments[doc as usize + 1],
        );
        let files = b - a;
        let known = s.matched.iter().all(|&m| m < files)
            && s.anywhere
                .iter()
                .flatten()
                .all(|&(i, m)| i < ANYWHERE.len() && m.is_none_or(|m| m < files));
        if !known {
            return Err("the list does not fit the message".into());
        }
        let c = Candidate {
            age: age(docs.sent[doc as usize]),
            part,
            doc,
            states: docs.states[a as usize..b as usize].to_vec(),
            matched: s.matched.clone(),
            anywhere: s.anywhere.clone(),
            identity: None,
        };
        card(&mut fields, Some(&c)).ok_or_else(damaged)
    }
}
