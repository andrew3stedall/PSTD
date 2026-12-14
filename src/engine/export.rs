//! Direct export shares the canonical record and MIME serializers, without TAR staging.
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::Path;
use std::thread;

use super::metadata::{extract_file_records, MetadataExtractionOutput};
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

fn emit_message(mail: &Path, index: &MailIndex, msg: &MessageRecord) -> PstdResult<&'static str> {
    if let Some(status) = ineligible_status(msg) {
        return Ok(status);
    }
    let bytes = match render_eml(msg, index, &[], true) {
        Ok(bytes) => bytes,
        Err(error) => return Ok(error.status),
    };
    // Only generated IDs can become file names. Reject duplicate names via create_new.
    if !msg
        .message_key
        .strip_prefix("msg_")
        .is_some_and(|id| id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return Err(PstdError::OutputWrite("invalid message ID".into()));
    }
    File::create_new(mail.join(format!("{}.eml", msg.message_key)))?.write_all(&bytes)?;
    Ok("emitted_message_file")
}

#[derive(Default)]
struct MailCounts {
    emitted: usize,
    skipped: usize,
    unavailable: usize,
}

fn write_mail(root: &Path, m: &MetadataExtractionOutput, jobs: usize) -> PstdResult<MailCounts> {
    let mail = root.join("eml");
    fs::create_dir(&mail)?;
    let mut messages: Vec<_> = m
        .messages
        .iter()
        .filter(|msg| msg.item_type != "metadata_status")
        .collect();
    messages.sort_by_key(|msg| &msg.message_key);
    if messages
        .windows(2)
        .any(|pair| pair[0].message_key == pair[1].message_key)
    {
        return Err(PstdError::OutputWrite("ambiguous message ID".into()));
    }
    // External attachments never enter the MIME tree.
    let index = MailIndex::new(
        &m.headers,
        &m.recipients,
        &m.bodies,
        &m.body_payloads,
        &[],
        &[],
    );
    let write_group = |group: &[&MessageRecord]| {
        group
            .iter()
            .map(|msg| emit_message(&mail, &index, msg))
            .collect::<PstdResult<Vec<_>>>()
    };
    let workers = jobs.clamp(1, 4).min(messages.len().div_ceil(128));
    let statuses = if workers <= 1 {
        write_group(&messages)?
    } else {
        thread::scope(|scope| -> PstdResult<_> {
            let mut groups = messages.chunks(messages.len().div_ceil(workers));
            let first = groups.next().unwrap();
            let others = groups
                .map(|group| scope.spawn(move || write_group(group)))
                .collect::<Vec<_>>();
            let mut ordered = write_group(first)?;
            for worker in others {
                ordered.extend(worker.join().expect("EML writer panicked")?);
            }
            Ok(ordered)
        })?
    };
    let mut out = writer(&root.join("message_status.ndjson"))?;
    let mut counts = MailCounts::default();
    for (msg, status) in messages.into_iter().zip(statuses) {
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
    let m = extract_file_records(path, &run_id, &pst_id, jobs)?;
    let parent = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let staging = tempfile::Builder::new()
        .prefix(".pstd-")
        .tempdir_in(parent)?;
    let root = staging.path();
    let content_jobs = (jobs / 4).max(1);
    let attachment_jobs = (jobs / 4).max(1);
    let mail_jobs = jobs.saturating_sub(content_jobs + attachment_jobs).max(1);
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
        let mail_count = write_mail(root, &m, mail_jobs)?;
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
