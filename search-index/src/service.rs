//! Local JSON-lines protocol over a Unix domain socket.
use crate::{
    ahead::Crew,
    query::{self, Access, BudgetExhausted, Index, OutOfTime, Position, Saved},
    store::is_digest,
    Res,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, Permissions},
    io::{BufRead, BufReader, BufWriter, Read, Write},
    os::unix::{
        fs::PermissionsExt,
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering::Relaxed},
        Arc, Mutex,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const MAX_LINE: u64 = 64 << 10;
/// A list of saved matches may be longer than other requests.
const MAX_CARDS_LINE: u64 = 4 << 20;
/// Most matches that one list can hold.
pub(crate) const MAX_MATCHES: usize = 1_000_000;
const MAX_POLICY: u64 = 8 << 20;
const CONNECTIONS: u64 = 384;
const LEASE: Duration = Duration::from_secs(60);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    epoch: i64,
    expires_unix: u64,
    source_watermark: i64,
    grants: BTreeMap<String, BTreeSet<String>>,
    deleted: BTreeSet<(String, String)>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Health,
    Metrics,
    Search {
        token: String,
        query: Box<serde_json::value::RawValue>,
    },
    ApiSearch {
        token: String,
        query: Box<serde_json::value::RawValue>,
        page: Option<PageStart>,
        require_complete: bool,
    },
    ApiOpen {
        token: String,
        scope: String,
        key: String,
        rev: String,
    },
    /// Counts every match and lists the newest `most`.
    FindAll {
        token: String,
        query: Box<serde_json::value::RawValue>,
        most: usize,
        require_complete: bool,
        /// Gives up with `out_of_time` when it takes longer.
        within_ms: Option<u32>,
    },
    /// Reads the cards of listed matches from the current generation.
    Cards {
        token: String,
        matches: Vec<Saved>,
    },
    Next {
        token: String,
    },
    Open {
        token: String,
        scope: String,
        key: String,
        rev: String,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PageStart {
    generation: String,
    after: Position,
}

struct Generation {
    digest: String,
    index: Index,
}

struct Cursor {
    generation: Arc<Generation>,
    query: Vec<u8>,
    token: String,
    after: Position,
    expires: Instant,
}

struct Service {
    root: PathBuf,
    state: PathBuf,
    lease: Duration,
    /// Index bytes one request may read.
    read_budget: u64,
    /// The same for a request that finds every match.
    find_budget: u64,
    crew: Arc<Crew>,
    latest: Mutex<Option<Arc<Generation>>>,
    connections: AtomicU64,
    requests: AtomicU64,
    errors: AtomicU64,
}

fn bounded(path: &Path, limit: u64) -> Res<Vec<u8>> {
    let mut data = Vec::new();
    File::open(path)?.take(limit + 1).read_to_end(&mut data)?;
    if data.len() as u64 > limit {
        return Err("control file exceeds size limit".into());
    }
    Ok(data)
}

fn error(code: &str) -> Value {
    json!({"error":{"code":code}})
}

/// Whether a query asks only for scopes that the caller may see.
fn may_ask(query: &Value, scopes: &BTreeSet<String>) -> bool {
    let asked = query["scopes"].as_array().into_iter().flatten();
    asked
        .filter_map(Value::as_str)
        .all(|scope| scopes.contains(scope))
}

/// Packs expose attachment states on returned cards, but contain no authorized corpus-wide
/// completeness attestation for text searches.
fn coverage(query: &Value) -> Vec<&'static str> {
    let content = query["attachment"].get("content").is_some();
    match content || query.get("anywhere").is_some() {
        true => vec!["attachment_text_coverage_unknown"],
        false => vec![],
    }
}

impl Service {
    fn generation(&self) -> Res<Arc<Generation>> {
        let mut latest = self.latest.lock().map_err(|_| "generation lock poisoned")?;
        let bytes = bounded(&self.state.join("current"), 128)?;
        let digest = std::str::from_utf8(&bytes)?.trim();
        if !is_digest(digest) {
            return Err("invalid generation pointer".into());
        }
        if let Some(current) = latest.as_ref().filter(|g| g.digest == digest) {
            return Ok(current.clone());
        }
        let generation = Arc::new(Generation {
            digest: digest.to_owned(),
            index: query::load(&self.root, digest, self.crew.clone())?,
        });
        *latest = Some(generation.clone());
        Ok(generation)
    }

    fn policy(&self) -> Res<(Vec<u8>, Policy)> {
        let raw = bounded(&self.state.join("policy.json"), MAX_POLICY)?;
        let policy: Policy = serde_json::from_slice(&raw)?;
        if policy.expires_unix <= SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() {
            return Err("policy expired".into());
        }
        Ok((raw, policy))
    }

    /// Counts and lists every match. Takes as long as it needs, so the policy may be renewed
    /// meanwhile, but not change what the caller may see.
    fn find_all(
        &self,
        token: &str,
        query: &[u8],
        most: usize,
        strict: bool,
        within_ms: Option<u32>,
    ) -> Res<Value> {
        let until = within_ms.map(|ms| Instant::now() + Duration::from_millis(ms.into()));
        let asked: Value = serde_json::from_slice(query)?;
        if most == 0 || most > MAX_MATCHES || asked.get("limit").is_some() {
            return Ok(error("invalid_query"));
        }
        let generation = self.generation()?;
        let policy = self.policy()?.1;
        let scopes = match self.scopes(&policy, &generation, token) {
            Ok(scopes) => scopes,
            Err(code) => return Ok(error(code)),
        };
        if !may_ask(&asked, scopes) {
            return Ok(error("access_denied"));
        }
        let warnings = coverage(&asked);
        if strict && !warnings.is_empty() {
            return Ok(json!({"error":{"code":"partial_coverage"},"coverage_warnings":warnings}));
        }
        let access = Access {
            scopes,
            deleted: &policy.deleted,
            after: None,
            exact: None,
            byte_budget: self.find_budget,
        };
        let answer = match generation.index.find_all(query, &access, most, until) {
            Ok(Ok(answer)) => answer,
            Ok(Err(code)) => return Ok(error(code)),
            Err(e) if e.is::<BudgetExhausted>() => return Ok(error("budget_exhausted")),
            Err(e) if e.is::<OutOfTime>() => return Ok(error("out_of_time")),
            Err(e) => return Err(e),
        };
        let now = self.policy()?.1;
        if now.epoch != policy.epoch
            || now.deleted != policy.deleted
            || now.grants.get(token) != Some(scopes)
        {
            return Ok(error("policy_changed"));
        }
        Ok(json!({"generation":generation.digest,"answer":answer,"coverage_warnings":warnings}))
    }

    fn cards(&self, token: &str, matches: &[Saved]) -> Res<Value> {
        let generation = self.generation()?;
        let (raw, policy) = self.policy()?;
        let scopes = match self.scopes(&policy, &generation, token) {
            Ok(scopes) => scopes,
            Err(code) => return Ok(error(code)),
        };
        let access = Access {
            scopes,
            deleted: &policy.deleted,
            after: None,
            exact: None,
            byte_budget: self.read_budget,
        };
        let cards = match generation.index.saved_cards(matches, &access) {
            Ok(cards) => cards,
            Err(e) if e.is::<BudgetExhausted>() => return Ok(error("budget_exhausted")),
            Err(e) => return Err(e),
        };
        if raw != self.policy()?.0 {
            return Ok(error("policy_changed"));
        }
        Ok(json!({"generation":generation.digest,"cards":cards}))
    }

    /// The scopes that a credential may see now.
    fn scopes<'a>(
        &self,
        policy: &'a Policy,
        generation: &Generation,
        token: &str,
    ) -> Result<&'a BTreeSet<String>, &'static str> {
        if policy.epoch != generation.index.policy_epoch()
            || policy.source_watermark < generation.index.watermark()
        {
            return Err("stale_policy");
        }
        let scopes = policy.grants.get(token).filter(|s| !s.is_empty());
        scopes.ok_or("access_denied")
    }

    fn handle(&self, request: Request, cursor: &mut Option<Cursor>) -> Res<Value> {
        if cursor
            .as_ref()
            .is_some_and(|saved| Instant::now() >= saved.expires)
        {
            *cursor = None;
        }
        let mut exact = None;
        let mut api = false;
        let mut require_complete = false;
        let (generation, query, token, after, expires) = match request {
            Request::Health => {
                let generation = self.generation()?;
                let (_, policy) = self.policy()?;
                if policy.epoch != generation.index.policy_epoch()
                    || policy.source_watermark < generation.index.watermark()
                {
                    return Ok(error("stale_policy"));
                }
                return Ok(json!({"status":"ready","generation":generation.digest}));
            }
            Request::Metrics => {
                return Ok(json!({
                    "connections":self.connections.load(Relaxed),
                    "requests":self.requests.load(Relaxed),
                    "errors":self.errors.load(Relaxed),
                }))
            }
            Request::FindAll {
                token,
                query,
                most,
                require_complete,
                within_ms,
            } => {
                let query = query.get().as_bytes();
                return self.find_all(&token, query, most, require_complete, within_ms);
            }
            Request::Cards { token, matches } => return self.cards(&token, &matches),
            Request::Search { token, query } => {
                *cursor = None;
                (
                    self.generation()?,
                    query.get().as_bytes().to_vec(),
                    token,
                    None,
                    Instant::now() + self.lease,
                )
            }
            Request::ApiSearch {
                token,
                query,
                page,
                require_complete: strict,
            } => {
                api = true;
                require_complete = strict;
                let (generation, after) = if let Some(page) = page {
                    if !is_digest(&page.generation) {
                        return Ok(error("invalid_cursor"));
                    }
                    let current = self.generation()?;
                    let digest = page.generation;
                    let generation = if current.digest == digest {
                        current
                    } else {
                        Arc::new(Generation {
                            index: query::load(&self.root, &digest, self.crew.clone())?,
                            digest,
                        })
                    };
                    (generation, Some(page.after))
                } else {
                    (self.generation()?, None)
                };
                (
                    generation,
                    query.get().as_bytes().to_vec(),
                    token,
                    after,
                    Instant::now() + self.lease,
                )
            }
            Request::Next { token } => {
                let Some(saved) = cursor.take() else {
                    return Ok(error("cursor_expired"));
                };
                if Instant::now() >= saved.expires || saved.token != token {
                    return Ok(error("cursor_expired"));
                }
                (
                    saved.generation,
                    saved.query,
                    token,
                    Some(saved.after),
                    saved.expires,
                )
            }
            request @ (Request::Open { .. } | Request::ApiOpen { .. }) => {
                api = matches!(request, Request::ApiOpen { .. });
                let (Request::Open {
                    token,
                    scope,
                    key,
                    rev,
                }
                | Request::ApiOpen {
                    token,
                    scope,
                    key,
                    rev,
                }) = request
                else {
                    unreachable!();
                };
                let query = serde_json::to_vec(&json!({"scopes":[scope],"limit":1}))?;
                exact = Some((scope, key, rev));
                (
                    self.generation()?,
                    query,
                    token,
                    None,
                    Instant::now() + self.lease,
                )
            }
        };
        let (raw, policy) = self.policy()?;
        let scopes = match self.scopes(&policy, &generation, &token) {
            Ok(scopes) => scopes,
            Err(code) => return Ok(error(code)),
        };
        let api_query: Value = if api {
            serde_json::from_slice(&query)?
        } else {
            Value::Null
        };
        if !may_ask(&api_query, scopes) {
            return Ok(error("access_denied"));
        }
        let access = Access {
            scopes,
            deleted: &policy.deleted,
            after: after.as_ref(),
            exact: exact.as_ref(),
            byte_budget: self.read_budget,
        };
        let (answer, more) =
            match generation
                .index
                .serve_page(&query, &access, api && exact.is_none())
            {
                Ok(Ok(result)) => result,
                Ok(Err(code)) => return Ok(error(if api { code } else { "invalid_query" })),
                Err(e) if e.is::<BudgetExhausted>() => return Ok(error("budget_exhausted")),
                Err(e) => return Err(e),
            };
        let current = self.generation()?;
        if current.index.policy_epoch() != policy.epoch
            || current.index.watermark() > policy.source_watermark
        {
            return Ok(error("stale_policy"));
        }
        if raw != self.policy()?.0 {
            return Ok(error("policy_changed"));
        }
        if Instant::now() >= expires {
            return Ok(error("cursor_expired"));
        }
        let digest = generation.digest.clone();
        if api {
            let warnings = coverage(&api_query);
            if !warnings.is_empty() && require_complete {
                return Ok(
                    json!({"error":{"code":"partial_coverage"},"coverage_warnings":warnings}),
                );
            }
            let after = if more {
                answer.hits.last().map(|hit| hit.position())
            } else {
                None
            };
            return Ok(json!({"generation":digest,"page":answer,"after":after,
                             "coverage_warnings":warnings}));
        }
        if exact.is_none() {
            *cursor = answer.hits.last().map(|hit| Cursor {
                generation,
                query,
                token,
                after: hit.position(),
                expires,
            });
        }
        Ok(json!({"generation":digest,"page":answer,"cursor":exact.is_none() && cursor.is_some()}))
    }

    fn connection(&self, stream: UnixStream) -> Res<()> {
        stream.set_read_timeout(Some(LEASE))?;
        stream.set_write_timeout(Some(Duration::from_secs(10)))?;
        let mut reader = BufReader::new(stream);
        let mut cursor = None;
        loop {
            let mut line = Vec::new();
            let size = reader
                .by_ref()
                .take(MAX_CARDS_LINE + 1)
                .read_until(b'\n', &mut line)?;
            let most = match line.starts_with(b"{\"cards\":") {
                true => MAX_CARDS_LINE,
                false => MAX_LINE,
            };
            if size == 0 || size as u64 > most || line.last() != Some(&b'\n') {
                return Ok(());
            }
            self.requests.fetch_add(1, Relaxed);
            let response = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                match serde_json::from_slice(&line) {
                    Ok(request) => self
                        .handle(request, &mut cursor)
                        .unwrap_or_else(|_| error("unavailable")),
                    Err(_) => error("invalid_request"),
                }
            }))
            .unwrap_or_else(|_| {
                cursor = None;
                error("unavailable")
            });
            if response.get("error").is_some() {
                self.errors.fetch_add(1, Relaxed);
            }
            // Without a buffer, every token of the answer would be a write of its own.
            let mut out = BufWriter::with_capacity(64 << 10, reader.get_mut());
            serde_json::to_writer(&mut out, &response)?;
            out.write_all(b"\n")?;
            out.flush()?;
        }
    }
}

pub(crate) fn run(
    root: PathBuf,
    state: PathBuf,
    socket: &Path,
    lease: Duration,
    (read_budget, find_budget): (u64, u64),
    read_ahead: usize,
    preload: u64,
) -> Res<()> {
    let service = Arc::new(Service {
        root,
        state,
        lease,
        read_budget,
        find_budget,
        crew: Arc::new(Crew::new(read_ahead)),
        latest: Mutex::new(None),
        connections: AtomicU64::new(0),
        requests: AtomicU64::new(0),
        errors: AtomicU64::new(0),
    });
    // Without a readable generation the service starts anyway and answers `unavailable`.
    if preload > 0 {
        if let Ok(generation) = service.generation() {
            let _ = generation.index.preload(preload);
        }
    }
    let listener = UnixListener::bind(socket)?;
    fs::set_permissions(socket, Permissions::from_mode(0o600))?;
    for stream in listener.incoming() {
        let stream = stream?;
        if service.connections.fetch_add(1, Relaxed) >= CONNECTIONS {
            service.connections.fetch_sub(1, Relaxed);
            continue;
        }
        let worker = service.clone();
        if std::thread::Builder::new()
            .spawn(move || {
                let _ = worker.connection(stream);
                worker.connections.fetch_sub(1, Relaxed);
            })
            .is_err()
        {
            service.connections.fetch_sub(1, Relaxed);
        }
    }
    Ok(())
}
