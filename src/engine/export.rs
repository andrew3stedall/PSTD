//! Direct export shares the canonical record and MIME serializers, without TAR staging.
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::Path;
use std::sync::{mpsc, Arc, Mutex};
use std::thread;

use super::metadata::{extract_file_records, DecodedMail, MetadataExtractionOutput};
use crate::error::{PstdError, PstdResult};
use crate::output::attachment_store::write_disk_rows;
use crate::output::ids;
use crate::output::mailbox::{ineligible_status, render_eml, MailIndex, MailboxDecision};
use crate::output::metadata::MessageRecord;
use crate::output::reconstruction::write_email_content_ndjson;
use crate::pst::capability::InputCapability;
use crate::pst::limits::InputLimits;

fn writer(path: &Path) -> PstdResult<BufWriter<File>> {
    Ok(BufWriter::with_capacity(
        256 * 1024,
        File::create_new(path)?,
    ))
}

fn write_content(root: &Path, m: &MetadataExtractionOutput, jobs: usize) -> PstdResult<()> {
    write_email_content_ndjson(
        writer(&root.join("email_content.ndjson"))?,
        &m.messages,
        &m.headers,
        &m.recipients,
        &m.bodies,
        &m.body_payloads,
        &m.attachments,
        jobs,
    )
}

/// Threads creating EML files. They mostly wait on the filesystem.
const MAIL_WRITERS: usize = 2;
/// Rendered messages waiting for a writer before decoding pauses.
const MAIL_QUEUE: usize = 256;

type Statuses = HashMap<String, &'static str>;

fn eml_name(message_key: &str) -> PstdResult<String> {
    // Only generated IDs can become file names.
    if !message_key
        .strip_prefix("msg_")
        .is_some_and(|id| id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return Err(PstdError::OutputWrite("invalid message ID".into()));
    }
    Ok(format!("{message_key}.eml"))
}

fn write_eml(path: &Path, bytes: &[u8]) -> PstdResult<()> {
    match File::create_new(path) {
        Ok(mut file) => Ok(file.write_all(bytes)?),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Err(ambiguous_message()),
        Err(error) => Err(error.into()),
    }
}

fn ambiguous_message() -> PstdError {
    PstdError::OutputWrite("ambiguous message ID".into())
}

/// Render one batch and hand each EML to `write`. Statuses are kept for the report.
fn render_mail(
    mail: DecodedMail,
    statuses: &Mutex<Statuses>,
    write: impl Fn(String, Vec<u8>) -> PstdResult<()>,
) -> PstdResult<()> {
    // External attachments never enter the MIME tree.
    let index = MailIndex::new(
        mail.headers,
        mail.recipients,
        mail.bodies,
        mail.body_payloads,
        &[],
        &[],
    );
    let mut batch = Vec::with_capacity(mail.messages.len());
    for msg in mail.messages {
        let status = match ineligible_status(msg) {
            Some(status) => status,
            None => match render_eml(msg, &index, &[], true) {
                Ok(bytes) => {
                    write(eml_name(&msg.message_key)?, bytes)?;
                    "emitted_message_file"
                }
                Err(error) => error.status,
            },
        };
        batch.push((msg.message_key.clone(), status));
    }
    statuses
        .lock()
        .expect("message status poisoned")
        .extend(batch);
    Ok(())
}

/// Decode the mailbox and write each EML while later messages are still being read.
fn extract_with_mail(
    path: &str,
    run_id: &str,
    pst_id: &str,
    mail: &Path,
    jobs: usize,
) -> PstdResult<(MetadataExtractionOutput, Statuses)> {
    let statuses = Mutex::new(Statuses::new());
    let records = if jobs == 1 {
        extract_file_records(path, run_id, pst_id, jobs, &|batch| {
            render_mail(batch, &statuses, |name, bytes| {
                write_eml(&mail.join(name), &bytes)
            })
        })?
    } else {
        let (queue, rendered) = mpsc::sync_channel::<(String, Vec<u8>)>(MAIL_QUEUE);
        // Writers own the receiver between them, so decoding stops if they all fail.
        let rendered = Arc::new(Mutex::new(rendered));
        thread::scope(|scope| {
            let writers = (0..MAIL_WRITERS)
                .map(|_| {
                    let rendered = Arc::clone(&rendered);
                    scope.spawn(move || -> PstdResult<()> {
                        loop {
                            let next = rendered.lock().expect("EML queue poisoned").recv();
                            let Ok((name, bytes)) = next else {
                                return Ok(());
                            };
                            write_eml(&mail.join(name), &bytes)?;
                        }
                    })
                })
                .collect::<Vec<_>>();
            drop(rendered);
            let records = extract_file_records(path, run_id, pst_id, jobs, &|batch| {
                render_mail(batch, &statuses, |name, bytes| {
                    queue
                        .send((name, bytes))
                        .map_err(|_| PstdError::OutputWrite("EML writer stopped".into()))
                })
            });
            drop(queue);
            // A writer's own error explains a stopped queue, so report it first.
            for writer in writers {
                writer.join().expect("EML writer panicked")?;
            }
            records
        })?
    };
    Ok((
        records,
        statuses.into_inner().expect("message status poisoned"),
    ))
}

#[derive(Default)]
struct MailCounts {
    emitted: usize,
    skipped: usize,
    unavailable: usize,
}

fn write_statuses(
    root: &Path,
    messages: &[MessageRecord],
    statuses: &Statuses,
) -> PstdResult<MailCounts> {
    let mut messages: Vec<_> = messages.iter().collect();
    messages.sort_by_key(|msg| &msg.message_key);
    if messages
        .windows(2)
        .any(|pair| pair[0].message_key == pair[1].message_key)
    {
        return Err(ambiguous_message());
    }
    let mut out = writer(&root.join("message_status.ndjson"))?;
    let mut counts = MailCounts::default();
    for msg in messages {
        let status = *statuses.get(&msg.message_key).ok_or_else(|| {
            PstdError::OutputWrite(format!("message was not rendered: {}", msg.message_key))
        })?;
        match status {
            "emitted_message_file" => counts.emitted += 1,
            "skipped_non_mail_item" => counts.skipped += 1,
            _ => counts.unavailable += 1,
        }
        serde_json::to_writer(
            &mut out,
            &MailboxDecision {
                message_key: msg.message_key.clone(),
                folder_path: msg.folder_path.clone(),
                status: status.into(),
                source_class: msg.message_class.clone(),
            },
        )?;
        out.write_all(b"\n")?;
    }
    out.flush()?;
    Ok(counts)
}

pub(crate) fn run(
    input: &Path,
    output: &Path,
    jobs: usize,
    deduplicate: bool,
) -> PstdResult<serde_json::Value> {
    if output.symlink_metadata().is_ok() {
        return Err(PstdError::InvalidConfig(
            "output must be a new directory".into(),
        ));
    }
    let capability = InputCapability::probe(input, InputLimits::default());
    if !capability.allows_extraction {
        return Err(super::runner::capability_error(&capability));
    }
    let path = input
        .to_str()
        .ok_or_else(|| PstdError::InvalidConfig("input path must be UTF-8".into()))?;
    let run_id = ids::run_id(path);
    let pst_id = ids::pst_id(path);
    let parent = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let staging = tempfile::Builder::new()
        .prefix(".pstd-")
        .tempdir_in(parent)?;
    let root = staging.path();
    let mail = root.join("eml");
    fs::create_dir(&mail)?;
    let (m, statuses) = extract_with_mail(path, &run_id, &pst_id, &mail, jobs)?;
    let attachment_jobs = (jobs / 4).max(1);
    let content_jobs = jobs.saturating_sub(attachment_jobs + 1).max(1);
    let attachments = || {
        write_disk_rows(
            root,
            &m.attachments,
            &m.attachment_payloads,
            writer(&root.join("attachments.jsonl"))?,
            deduplicate,
            attachment_jobs,
        )
    };
    let (mail_count, attachment_count) = thread::scope(|scope| -> PstdResult<_> {
        let content = (jobs > 1).then(|| scope.spawn(|| write_content(root, &m, content_jobs)));
        let files = (jobs > 2).then(|| scope.spawn(attachments));
        let mail_count = write_statuses(root, &m.messages, &statuses)?;
        let attachment_count = match files {
            Some(t) => t.join().expect("attachment writer panicked")?,
            None => attachments()?,
        };
        match content {
            Some(t) => t.join().expect("content writer panicked")?,
            None => write_content(root, &m, 1)?,
        };
        Ok((mail_count, attachment_count))
    })?;
    let limits: Vec<_> = m
        .issues
        .iter()
        .filter(|x| x.code.ends_with("_limit_reached"))
        .map(|x| &x.code)
        .collect();
    let summary = serde_json::json!({
        "run_id": run_id,
        "pst_id": pst_id,
        "messages": m.messages.len(),
        "eml_files": mail_count.emitted,
        "skipped_messages": mail_count.skipped,
        "unavailable_messages": mail_count.unavailable,
        "attachment_files": attachment_count.files,
        "deduplicate_attachments": deduplicate,
        "attachment_files_reused": attachment_count.reused,
        "attachment_bytes_saved": attachment_count.bytes_saved,
        "attachment_records": m.attachments.len(),
        "limits": limits,
    });
    fs::write(
        root.join("run_summary.json"),
        serde_json::to_vec_pretty(&summary)?,
    )?;
    // The staging directory and destination share a filesystem. Refuse an
    // intervening destination even if it is an empty directory.
    #[cfg(target_os = "linux")]
    rustix::fs::renameat_with(
        rustix::fs::CWD,
        root,
        rustix::fs::CWD,
        output,
        rustix::fs::RenameFlags::NOREPLACE,
    )
    .map_err(std::io::Error::from)?;
    #[cfg(not(target_os = "linux"))]
    {
        if output.symlink_metadata().is_ok() {
            return Err(PstdError::OutputWrite("output already exists".into()));
        }
        fs::rename(root, output)?;
    }
    let _ = staging.keep();
    // The command exits next. Freeing every decoded record first only delays it.
    std::mem::forget(m);
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/upstream/tika-testPST.pst"
    );

    #[test]
    fn eml_write_errors_stop_the_export() {
        let tmp = tempfile::tempdir().unwrap();
        for jobs in [1, 8] {
            let missing = tmp.path().join("missing");
            let error = extract_with_mail(FIXTURE, "run", "pst", &missing, jobs)
                .map(drop)
                .expect_err("a missing directory must fail");
            assert!(!error.to_string().contains("EML writer stopped"));

            let mail = tmp.path().join(jobs.to_string());
            fs::create_dir(&mail).unwrap();
            extract_with_mail(FIXTURE, "run", "pst", &mail, jobs).unwrap();
            assert!(fs::read_dir(&mail).unwrap().count() > 1);
            let error = extract_with_mail(FIXTURE, "run", "pst", &mail, jobs)
                .map(drop)
                .expect_err("existing message files must fail");
            assert!(error.to_string().contains("ambiguous message ID"));
        }
    }

    #[test]
    fn only_generated_message_ids_become_file_names() {
        assert_eq!(
            eml_name("msg_0123456789abcdef").unwrap(),
            "msg_0123456789abcdef.eml"
        );
        for key in ["", "msg_", "msg_../../etc/passwd", "msg_0123456789abcdeg"] {
            assert!(eml_name(key).is_err());
        }
    }
}
