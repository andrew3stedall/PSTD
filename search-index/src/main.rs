//! Builds, compacts and checks immutable email search indexes. See CONTRACT.md.
mod ahead;
mod bits;
mod build;
mod compact;
mod flow;
mod input;
mod pack;
mod pairs;
mod part;
mod query;
mod read;
mod routing;
#[cfg(unix)]
mod service;
mod sha;
mod store;
mod tables;
mod text;

use std::{collections::HashMap, path::PathBuf, process::ExitCode};

pub type Res<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

const USAGE: &str = "usage:
  mail-index build   --input DIR --root DIR [--threads N] [--memory-mb N] [--part-text-mib N]
                     [--attachment-words N] [--include-bcc yes]
  mail-index pairs   --root DIR --manifest SHA [--threads N]
  mail-index compact --root DIR --manifest SHA --run ID [--small-docs N] [--threads N] [--memory-mb N]
  mail-index query   --root DIR --manifest SHA --queries FILE
  mail-index list    --root DIR --manifest SHA
  mail-index serve   --root DIR --state DIR --socket PATH [--lease-seconds N]
                     [--read-budget-mib N] [--find-all-budget-mib N] [--read-ahead N] [--preload-mib N]";

/// Limits for building and compaction.
pub struct Options {
    pub threads: usize,
    /// Budget in bytes.
    pub memory: usize,
    /// Text of one part in bytes, for `build`.
    pub part_text: usize,
    /// Most words to index of one attachment's text, for `build`.
    pub attachment_words: Option<usize>,
    /// Whether `build` takes Bcc participants.
    pub include_bcc: bool,
}

pub struct Outcome {
    pub built: bool,
    pub manifest: String,
    /// Attachments this build cut short, if it has a limit.
    pub attachments_cut: Option<u64>,
}

struct Args(HashMap<String, String>);

impl Args {
    fn parse(args: &[String], allowed: &[&str]) -> Res<Self> {
        let mut map = HashMap::new();
        let mut args = args.iter();
        while let Some(name) = args.next() {
            let known = name.strip_prefix("--").filter(|n| allowed.contains(n));
            let name = known.ok_or_else(|| format!("unknown argument {name}\n{USAGE}"))?;
            let value = args
                .next()
                .ok_or_else(|| format!("--{name} needs a value"))?;
            if map.insert(name.to_owned(), value.clone()).is_some() {
                return Err(format!("--{name} is given twice").into());
            }
        }
        Ok(Self(map))
    }

    fn get(&self, name: &str) -> Res<&str> {
        let value = self.0.get(name).map(String::as_str);
        Ok(value.ok_or_else(|| format!("--{name} is missing\n{USAGE}"))?)
    }

    fn number(&self, name: &str, default: usize, least: usize) -> Res<usize> {
        let Some(value) = self.0.get(name) else {
            return Ok(default);
        };
        let value = value.parse().ok().filter(|&n| n >= least);
        Ok(value.ok_or_else(|| format!("--{name} needs a whole number from {least} up"))?)
    }

    fn options(&self) -> Res<Options> {
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
        Ok(Options {
            threads: self.number("threads", cores, 1)?.min(1024),
            memory: self.number("memory-mb", 2048, 1)?.min(1 << 24) << 20,
            part_text: self
                .number("part-text-mib", build::PART_TEXT >> 20, 48)?
                .min(512)
                << 20,
            include_bcc: match self.0.get("include-bcc").map(String::as_str) {
                None | Some("no") => false,
                Some("yes") => true,
                Some(_) => return Err("--include-bcc needs yes or no".into()),
            },
            attachment_words: match self.0.contains_key("attachment-words") {
                true => Some(self.number("attachment-words", 0, 1)?),
                false => None,
            },
        })
    }
}

fn run() -> Res<()> {
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|a| a.into_string().map_err(|_| "arguments must be UTF-8"))
        .collect::<Result<_, _>>()?;
    let (command, rest) = args.split_first().ok_or(USAGE)?;
    let outcome = match command.as_str() {
        "build" => {
            let args = Args::parse(
                rest,
                &[
                    "input",
                    "root",
                    "threads",
                    "memory-mb",
                    "part-text-mib",
                    "attachment-words",
                    "include-bcc",
                ],
            )?;
            let (input, root) = (
                PathBuf::from(args.get("input")?),
                PathBuf::from(args.get("root")?),
            );
            build::build(&args.options()?, &input, &root)?
        }
        "compact" => {
            let allowed = [
                "root",
                "manifest",
                "run",
                "small-docs",
                "threads",
                "memory-mb",
            ];
            let args = Args::parse(rest, &allowed)?;
            let small = args.number("small-docs", 32_768, 0)? as u64;
            let root = PathBuf::from(args.get("root")?);
            compact::compact(
                &args.options()?,
                &root,
                args.get("manifest")?,
                args.get("run")?,
                small,
            )?
        }
        "pairs" => {
            let args = Args::parse(rest, &["root", "manifest", "threads"])?;
            let root = PathBuf::from(args.get("root")?);
            let (built, manifest) =
                pairs::add(&root, args.get("manifest")?, args.options()?.threads)?;
            Outcome {
                built,
                manifest,
                attachments_cut: None,
            }
        }
        "query" => {
            let args = Args::parse(rest, &["root", "manifest", "queries"])?;
            let (root, queries) = (
                PathBuf::from(args.get("root")?),
                PathBuf::from(args.get("queries")?),
            );
            return query::run(&root, args.get("manifest")?, &queries);
        }
        "list" => {
            let args = Args::parse(rest, &["root", "manifest"])?;
            return query::list(&PathBuf::from(args.get("root")?), args.get("manifest")?);
        }
        #[cfg(unix)]
        "serve" => {
            let names = [
                "root",
                "state",
                "socket",
                "lease-seconds",
                "read-budget-mib",
                "find-all-budget-mib",
                "read-ahead",
                "preload-mib",
            ];
            let args = Args::parse(rest, &names)?;
            let budget =
                |name, default| Res::Ok((args.number(name, default, 1)?.min(1 << 20) as u64) << 20);
            return service::run(
                args.get("root")?.into(),
                args.get("state")?.into(),
                std::path::Path::new(args.get("socket")?),
                std::time::Duration::from_secs(args.number("lease-seconds", 60, 1)?.min(60) as u64),
                (
                    budget("read-budget-mib", 128)?,
                    budget("find-all-budget-mib", 16 << 10)?,
                ),
                args.number("read-ahead", 32, 0)?.min(256),
                (args.number("preload-mib", 0, 0)?.min(1 << 24) as u64) << 20,
            );
        }
        "help" | "--help" | "-h" => {
            println!("{USAGE}");
            return Ok(());
        }
        _ => return Err(USAGE.into()),
    };
    let status = if outcome.built { "built" } else { "no_changes" };
    let mut line = serde_json::json!({"status": status, "manifest": outcome.manifest});
    if let Some(cut) = outcome.attachments_cut {
        line["attachments_cut"] = cut.into();
    }
    println!("{line}");
    Ok(())
}

/// Makes the allocator return large blocks to the system as soon as they are free. By
/// default it keeps up to 64 MiB per thread, which a small memory budget has no room for.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn return_large_blocks() {
    extern "C" {
        fn mallopt(param: std::ffi::c_int, value: std::ffi::c_int) -> std::ffi::c_int;
    }
    const M_MMAP_THRESHOLD: std::ffi::c_int = -3;
    // SAFETY: the C library declares this function so, and no other thread runs yet.
    unsafe { mallopt(M_MMAP_THRESHOLD, 4 << 20) };
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn return_large_blocks() {}

fn main() -> ExitCode {
    return_large_blocks();
    // Malformed input can make a decoder panic. That ends as an ordinary error, without
    // a message that might show content.
    std::panic::set_hook(Box::new(|_| {}));
    match std::panic::catch_unwind(run) {
        Ok(Ok(())) => ExitCode::SUCCESS,
        Ok(Err(e)) => {
            eprintln!("mail-index: {e}");
            ExitCode::FAILURE
        }
        Err(_) => {
            eprintln!("mail-index: internal error");
            ExitCode::FAILURE
        }
    }
}
