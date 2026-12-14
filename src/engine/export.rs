//! Direct export shares the canonical record and MIME serializers, without TAR staging.
use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

use super::eml_archive::{EmlArchive, EmlBatch};
use super::file_queue::{FileQueue, QueuedFile};
use super::metadata::{stream_messages, warnings, DecodedMessages, MessageSink};
use crate::error::{PstdError, PstdResult, StatusRecord};
use crate::output::attachment_store::{write_attachment_file, AttachmentStore, StorageCounts};
use crate::output::ids;
use crate::output::mailbox::{ineligible_status, render_eml, MailIndex, MailboxDecision};
use crate::output::reconstruction::email_content_rows;
use crate::output::sorted_rows::{write_slices, RowBatch, SortedRows};
use crate::pst::capability::InputCapability;
use crate::pst::limits::InputLimits;
use crate::pst::payload_bytes::PayloadBytes;

/// Threads creating EML and attachment files. They mostly wait on the filesystem.
fn file_writers(root: &Path) -> usize {
    #[cfg(target_os = "linux")]
    {
        // Btrfs makes threads creating files wait for the same tree locks. One thread
        // finishes sooner than several do together.
        const BTRFS_MAGIC: u32 = 0x9123_683e;
        if rustix::fs::statfs(root).is_ok_and(|fs| fs.f_type as u32 == BTRFS_MAGIC) {
            return 1;
        }
    }
    let _ = root;
    2
}

/// A file for a writer thread, named relative to the export directory.
enum OutputFile {
    Eml(String, Vec<u8>),
    Attachment(String, PayloadBytes),
}

impl QueuedFile for OutputFile {
    /// Filling one directory at a time keeps the same part of the filesystem's index
    /// in use. Alternating between directories is slower on Btrfs.
    fn goes_first(&self) -> bool {
        matches!(self, Self::Eml(..))
    }

    fn size(&self) -> usize {
        match self {
            Self::Eml(_, bytes) => bytes.len(),
            Self::Attachment(_, bytes) => bytes.len(),
        }
    }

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
    /// Receives the emails instead of one file each.
    archive: Option<EmlArchive>,
    emitted: AtomicUsize,
    skipped: AtomicUsize,
    unavailable: AtomicUsize,
}

impl Collected {
    fn new(root: &Path, options: &Options) -> PstdResult<Self> {
        let archive = options
            .pack_emails
            .then(|| EmlArchive::create(root))
            .transpose()?;
        Ok(Self {
            content: SortedRows::default(),
            statuses: SortedRows::default(),
            attachments: AttachmentStore::new(options.deduplicate_attachments),
            archive,
            emitted: AtomicUsize::new(0),
            skipped: AtomicUsize::new(0),
            unavailable: AtomicUsize::new(0),
        })
    }

    /// Render everything one batch contributes. Files go to `write` immediately.
    fn add(
        &self,
        batch_number: usize,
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
        let mut packed = EmlBatch::default();
        for msg in &batch.messages {
            if msg.item_type == "metadata_status" {
                // A placeholder for a mailbox without messages, not a message.
                continue;
            }
            let status = match ineligible_status(msg) {
                Some(status) => status,
                None => match render_eml(msg, &index, &[], true) {
                    Ok(bytes) => {
                        let name = eml_name(&msg.message_key)?;
                        if self.archive.is_some() {
                            packed.push(&msg.message_key, &name, &bytes)?;
                        } else {
                            write(OutputFile::Eml(name, bytes))?;
                        }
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
        if let Some(archive) = &self.archive {
            archive.add(batch_number, packed)?;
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

/// Passes decoded batches on, with their files going to `write`.
struct ExportSink<'a, W> {
    collected: &'a Collected,
    write: W,
}

impl<W: Fn(OutputFile) -> PstdResult<()> + Sync> MessageSink for ExportSink<'_, W> {
    fn add(&self, batch: usize, rows: DecodedMessages) -> PstdResult<()> {
        self.collected.add(batch, rows, &self.write)
    }

    fn stop(&self) {
        if let Some(archive) = &self.collected.archive {
            archive.stop();
        }
    }
}

/// What the summary reports.
struct Written {
    issues: Vec<StatusRecord>,
    messages: usize,
    emitted: usize,
    skipped: usize,
    unavailable: usize,
    attachments: StorageCounts,
}

impl Collected {
    /// Write the collected rows in order.
    fn finish(self, root: &Path, issues: Vec<StatusRecord>, jobs: usize) -> PstdResult<Written> {
        if let Some(archive) = self.archive {
            archive.finish(root)?;
        }
        let content = self.content.into_batches();
        let write_content = || write_rows(&root.join("email_content.ndjson"), &content);
        let (messages, attachments) = thread::scope(|scope| -> PstdResult<_> {
            let content = (jobs > 1).then(|| scope.spawn(write_content));
            let statuses = self.statuses.into_batches();
            write_rows(&root.join("message_status.ndjson"), &statuses)?;
            let manifest = File::create_new(root.join("attachments.jsonl"))?;
            let attachments = self.attachments.finish(manifest)?;
            let messages = match content {
                Some(thread) => thread.join().expect("content writer panicked")?,
                None => write_content()?,
            };
            Ok((messages, attachments))
        })?;
        // The command exits next. Freeing the rows first only delays it.
        std::mem::forget(content);
        Ok(Written {
            issues,
            messages,
            emitted: self.emitted.into_inner(),
            skipped: self.skipped.into_inner(),
            unavailable: self.unavailable.into_inner(),
            attachments,
        })
    }
}

/// Decode the mailbox and write everything but the summary. Files are created while
/// later messages are still being read, and rows while the last files are created.
fn write_all(
    path: &str,
    run_id: &str,
    pst_id: &str,
    root: &Path,
    options: &Options,
) -> PstdResult<Written> {
    let jobs = options.jobs;
    let collected = Collected::new(root, options)?;
    if jobs == 1 {
        let sink = ExportSink {
            collected: &collected,
            write: |file: OutputFile| file.write(root),
        };
        let issues = stream_messages(path, run_id, pst_id, jobs, &sink)?;
        return collected.finish(root, issues, jobs);
    }
    let queue = FileQueue::new();
    thread::scope(|scope| {
        let stop = queue.stop_on_drop();
        let writers = (0..file_writers(root))
            .map(|_| scope.spawn(|| queue.write_all(root)))
            .collect::<Vec<_>>();
        let sink = ExportSink {
            collected: &collected,
            write: |file| queue.push(file),
        };
        let written = stream_messages(path, run_id, pst_id, jobs, &sink).and_then(|issues| {
            queue.close();
            collected.finish(root, issues, jobs)
        });
        match &written {
            Ok(_) => std::mem::forget(stop),
            Err(_) => drop(stop),
        }
        // A writer's own error explains a stopped queue, so report it first.
        for writer in writers {
            writer.join().expect("file writer panicked")?;
        }
        written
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

pub(crate) struct Options {
    pub jobs: usize,
    pub deduplicate_attachments: bool,
    /// Write all emails to one TAR file instead of one file each.
    pub pack_emails: bool,
}

pub(crate) fn run(input: &Path, output: &Path, options: &Options) -> PstdResult<serde_json::Value> {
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
    if !options.pack_emails {
        fs::create_dir(root.join("eml"))?;
    }
    let Written {
        issues,
        messages,
        emitted,
        skipped,
        unavailable,
        attachments,
    } = write_all(path, &run_id, &pst_id, root, options)?;
    let limits: Vec<_> = issues
        .iter()
        .filter(|x| x.code.ends_with("_limit_reached"))
        .map(|x| &x.code)
        .collect();
    let mut summary = serde_json::json!({
        "run_id": run_id,
        "pst_id": pst_id,
        "messages": messages,
        "eml_files": emitted,
        "skipped_messages": skipped,
        "unavailable_messages": unavailable,
        "attachment_files": attachments.files,
        "deduplicate_attachments": options.deduplicate_attachments,
        "attachment_files_reused": attachments.reused,
        "attachment_bytes_saved": attachments.bytes_saved,
        "attachment_records": attachments.records,
        "limits": limits,
    });
    let warnings = warnings(&issues);
    if !warnings.is_empty() {
        summary["warnings"] = warnings.into();
    }
    if options.pack_emails {
        summary["eml_archive"] = "eml.tar".into();
    }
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
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/upstream/tika-testPST.pst"
    );

    fn write(root: &Path, jobs: usize) -> PstdResult<Written> {
        let options = Options {
            jobs,
            deduplicate_attachments: false,
            pack_emails: false,
        };
        write_all(FIXTURE, "run", "pst", root, &options)
    }

    #[test]
    fn file_write_errors_stop_the_export() {
        let tmp = tempfile::tempdir().unwrap();
        for jobs in [1, 8] {
            let root = tmp.path().join(jobs.to_string());
            let error = write(&root, jobs)
                .map(drop)
                .expect_err("a missing directory must fail");
            assert!(!error.to_string().contains("file writer stopped"));

            fs::create_dir_all(root.join("eml")).unwrap();
            write(&root, jobs).unwrap();
            assert!(fs::read_dir(root.join("eml")).unwrap().count() > 1);
            for rows in [
                "email_content.ndjson",
                "message_status.ndjson",
                "attachments.jsonl",
            ] {
                fs::remove_file(root.join(rows)).unwrap();
            }
            let error = write(&root, jobs)
                .map(drop)
                .expect_err("existing message files must fail");
            assert!(error.to_string().contains("ambiguous message ID"));
        }
    }

    #[test]
    fn attachment_errors_stop_a_packed_export() {
        for jobs in [1, 8] {
            let tmp = tempfile::tempdir().unwrap();
            // Takes the place of the attachment directory.
            fs::write(tmp.path().join("attachments"), b"").unwrap();
            let options = Options {
                jobs,
                deduplicate_attachments: false,
                pack_emails: true,
            };
            let error = write_all(FIXTURE, "run", "pst", tmp.path(), &options)
                .map(drop)
                .expect_err("attachments cannot be written");
            assert!(!error.to_string().contains("incomplete"), "{error}");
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
