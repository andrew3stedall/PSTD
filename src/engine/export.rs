//! Direct export shares the canonical record and MIME serializers, without TAR staging.
use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;

use super::metadata::{stream_messages, DecodedMessages};
use crate::error::{PstdError, PstdResult, StatusRecord};
use crate::output::attachment_store::{write_attachment_file, AttachmentStore};
use crate::output::ids;
use crate::output::mailbox::{ineligible_status, render_eml, MailIndex, MailboxDecision};
use crate::output::reconstruction::email_content_rows;
use crate::output::sorted_rows::{write_slices, RowBatch, SortedRows};
use crate::pst::capability::InputCapability;
use crate::pst::limits::InputLimits;
use crate::pst::payload_bytes::PayloadBytes;

/// Threads creating EML and attachment files. They mostly wait on the filesystem.
const FILE_WRITERS: usize = 2;
/// Files waiting for a writer before decoding pauses.
const FILE_QUEUE: usize = 256;

/// A file for a writer thread, named relative to the export directory.
enum OutputFile {
    Eml(String, Vec<u8>),
    Attachment(String, PayloadBytes),
}

impl OutputFile {
    fn write(self, root: &Path) -> PstdResult<()> {
        match self {
            Self::Eml(path, bytes) => write_eml(&root.join(path), &bytes),
            Self::Attachment(path, bytes) => write_attachment_file(root, &path, &bytes),
        }
    }
}

fn eml_name(message_key: &str) -> PstdResult<String> {
    // Only generated IDs can become file names.
    if !message_key
        .strip_prefix("msg_")
        .is_some_and(|id| id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return Err(PstdError::OutputWrite("invalid message ID".into()));
    }
    Ok(format!("eml/{message_key}.eml"))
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

/// Rows that are only written once every message has been decoded.
struct Collected {
    content: SortedRows<String>,
    statuses: SortedRows<String>,
    attachments: AttachmentStore,
    emitted: AtomicUsize,
    skipped: AtomicUsize,
    unavailable: AtomicUsize,
}

impl Collected {
    fn new(deduplicate: bool) -> Self {
        Self {
            content: SortedRows::default(),
            statuses: SortedRows::default(),
            attachments: AttachmentStore::new(deduplicate),
            emitted: AtomicUsize::new(0),
            skipped: AtomicUsize::new(0),
            unavailable: AtomicUsize::new(0),
        }
    }

    /// Render everything one batch contributes. Files go to `write` immediately.
    fn add(
        &self,
        batch: DecodedMessages,
        write: impl Fn(OutputFile) -> PstdResult<()>,
    ) -> PstdResult<()> {
        // External attachments never enter the MIME tree.
        let index = MailIndex::new(
            &batch.headers,
            &batch.recipients,
            &batch.bodies,
            &batch.body_payloads,
            &[],
            &[],
        );
        let mut statuses = RowBatch::new(batch.messages.len());
        for msg in &batch.messages {
            if msg.item_type == "metadata_status" {
                // A placeholder for a mailbox without messages, not a message.
                continue;
            }
            let status = match ineligible_status(msg) {
                Some(status) => status,
                None => match render_eml(msg, &index, &[], true) {
                    Ok(bytes) => {
                        write(OutputFile::Eml(eml_name(&msg.message_key)?, bytes))?;
                        "emitted_message_file"
                    }
                    Err(error) => error.status,
                },
            };
            let count = match status {
                "emitted_message_file" => &self.emitted,
                "skipped_non_mail_item" => &self.skipped,
                _ => &self.unavailable,
            };
            count.fetch_add(1, Ordering::Relaxed);
            let decision = MailboxDecision {
                message_key: msg.message_key.clone(),
                folder_path: msg.folder_path.clone(),
                status: status.into(),
                source_class: msg.message_class.clone(),
            };
            statuses.push(msg.message_key.clone(), |out| {
                Ok(serde_json::to_writer(out, &decision)?)
            })?;
        }
        self.statuses.add(statuses);
        self.content.add(email_content_rows(
            &batch.messages,
            &batch.headers,
            &batch.recipients,
            &batch.bodies,
            &batch.body_payloads,
            &batch.attachments,
        )?);
        self.attachments.add(
            &batch.attachments,
            &batch.attachment_payloads,
            |path, bytes| write(OutputFile::Attachment(path, bytes.clone())),
        )
    }
}

/// Decode the mailbox. Files are written while later messages are still being read.
fn stream_files(
    path: &str,
    run_id: &str,
    pst_id: &str,
    root: &Path,
    collected: &Collected,
    jobs: usize,
) -> PstdResult<Vec<StatusRecord>> {
    if jobs == 1 {
        return stream_messages(path, run_id, pst_id, jobs, &|batch| {
            collected.add(batch, |file| file.write(root))
        });
    }
    let (queue, files) = mpsc::sync_channel::<OutputFile>(FILE_QUEUE);
    // Writers own the receiver between them, so decoding stops if they all fail.
    let files = Arc::new(Mutex::new(files));
    thread::scope(|scope| {
        let writers = (0..FILE_WRITERS)
            .map(|_| {
                let files = Arc::clone(&files);
                scope.spawn(move || -> PstdResult<()> {
                    loop {
                        let next = files.lock().expect("file queue poisoned").recv();
                        let Ok(file) = next else {
                            return Ok(());
                        };
                        file.write(root)?;
                    }
                })
            })
            .collect::<Vec<_>>();
        drop(files);
        let issues = stream_messages(path, run_id, pst_id, jobs, &|batch| {
            collected.add(batch, |file| {
                queue
                    .send(file)
                    .map_err(|_| PstdError::OutputWrite("file writer stopped".into()))
            })
        });
        drop(queue);
        // A writer's own error explains a stopped queue, so report it first.
        for writer in writers {
            writer.join().expect("file writer panicked")?;
        }
        issues
    })
}

/// Write rows in message order. Returns how many there are.
fn write_rows(path: &Path, rows: &[RowBatch<String>]) -> PstdResult<usize> {
    let rows = SortedRows::sorted(rows);
    if rows.windows(2).any(|pair| pair[0].0 == pair[1].0) {
        return Err(ambiguous_message());
    }
    let count = rows.len();
    write_slices(
        File::create_new(path)?,
        rows.into_iter().map(|(_, row)| row),
    )?;
    Ok(count)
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
    fs::create_dir(root.join("eml"))?;
    let collected = Collected::new(deduplicate);
    let issues = stream_files(path, &run_id, &pst_id, root, &collected, jobs)?;
    let Collected {
        content,
        statuses,
        attachments,
        emitted,
        skipped,
        unavailable,
    } = collected;
    let content = content.into_batches();
    let write_content = || write_rows(&root.join("email_content.ndjson"), &content);
    let (messages, attachment_count) = thread::scope(|scope| -> PstdResult<_> {
        let content = (jobs > 1).then(|| scope.spawn(write_content));
        write_rows(
            &root.join("message_status.ndjson"),
            &statuses.into_batches(),
        )?;
        let attachments = attachments.finish(File::create_new(root.join("attachments.jsonl"))?)?;
        let messages = match content {
            Some(thread) => thread.join().expect("content writer panicked")?,
            None => write_content()?,
        };
        Ok((messages, attachments))
    })?;
    let limits: Vec<_> = issues
        .iter()
        .filter(|x| x.code.ends_with("_limit_reached"))
        .map(|x| &x.code)
        .collect();
    let summary = serde_json::json!({
        "run_id": run_id,
        "pst_id": pst_id,
        "messages": messages,
        "eml_files": emitted.into_inner(),
        "skipped_messages": skipped.into_inner(),
        "unavailable_messages": unavailable.into_inner(),
        "attachment_files": attachment_count.files,
        "deduplicate_attachments": deduplicate,
        "attachment_files_reused": attachment_count.reused,
        "attachment_bytes_saved": attachment_count.bytes_saved,
        "attachment_records": attachment_count.records,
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
    // The command exits next. Freeing the rows first only delays it.
    std::mem::forget(content);
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/upstream/tika-testPST.pst"
    );

    fn stream(root: &Path, jobs: usize) -> PstdResult<Vec<StatusRecord>> {
        stream_files(FIXTURE, "run", "pst", root, &Collected::new(false), jobs)
    }

    #[test]
    fn file_write_errors_stop_the_export() {
        let tmp = tempfile::tempdir().unwrap();
        for jobs in [1, 8] {
            let root = tmp.path().join(jobs.to_string());
            let error = stream(&root, jobs)
                .map(drop)
                .expect_err("a missing directory must fail");
            assert!(!error.to_string().contains("file writer stopped"));

            fs::create_dir_all(root.join("eml")).unwrap();
            stream(&root, jobs).unwrap();
            assert!(fs::read_dir(root.join("eml")).unwrap().count() > 1);
            let error = stream(&root, jobs)
                .map(drop)
                .expect_err("existing message files must fail");
            assert!(error.to_string().contains("ambiguous message ID"));
        }
    }

    #[test]
    fn repeated_message_rows_are_rejected_before_writing() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("rows");
        let batch = || {
            let mut batch = RowBatch::new(1);
            batch.push("msg".to_string(), |_| Ok(())).unwrap();
            batch
        };
        assert!(write_rows(&path, &[batch(), batch()]).is_err());
        assert!(!path.exists());
        assert_eq!(write_rows(&path, &[batch()]).unwrap(), 1);
    }

    #[test]
    fn only_generated_message_ids_become_file_names() {
        assert_eq!(
            eml_name("msg_0123456789abcdef").unwrap(),
            "eml/msg_0123456789abcdef.eml"
        );
        for key in ["", "msg_", "msg_../../etc/passwd", "msg_0123456789abcdeg"] {
            assert!(eml_name(key).is_err());
        }
    }
}
