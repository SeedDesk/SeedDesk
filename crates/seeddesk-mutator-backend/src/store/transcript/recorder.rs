use super::super::*;
use anyhow::{bail, Context, Result};
use std::{
    fs::File,
    io::{self, Read, Seek, Write},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// Streaming deltas batch data-syncs up to 256 KiB / 1 s while semantic boundaries sync
/// immediately; the host heartbeat calls `sync_pending_if_due` so a final small delta is never
/// stuck in the page cache.
pub const MAX_TRANSCRIPT_UNSYNCED_BYTES: usize = 256 * 1024;
pub const MAX_TRANSCRIPT_UNSYNCED_AGE: Duration = Duration::from_secs(1);
#[derive(Debug)]
pub struct TranscriptRecorder {
    pub path: PathBuf,
    pub file: File,
    /// Stage janitor's lock on `file`'s open file description via a second descriptor, unlocking on
    /// recorder drop rather than when a concurrently forked child closes its inherited copy.
    pub _stage_lock: Option<seeddesk_core::lock_diagnostics::HeldFlock>,
    pub publication: TranscriptPublication,
    /// Whether an append failure has already been reported into the chat, so
    /// a persistently failing disk explains itself once instead of after
    /// every delta.
    pub failure_reported: bool,
    /// Set after an unverified sync or failed partial-line rollback; blocks further appends behind
    /// an uncertain boundary until reopen validates and recovers the file.
    pub poisoned: Option<String>,
    /// True when a complete newline reached disk before sync failed, so the caller still projects
    /// it in memory while awaiting validated reopen.
    pub logical_commit_pending: bool,
    /// Bytes appended since the last successful `sync_data`. Only streaming
    /// deltas and in-place notice updates normally accumulate here.
    pub unsynced_bytes: usize,
    pub last_sync: Instant,
    #[cfg(any(test, feature = "test-support"))]
    pub fault: Option<TranscriptRecorderFault>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TranscriptPublication {
    /// The hidden writer may still be discarded; no durable publication
    /// intent has been established.
    Staged,
    /// A `.ready` intent or an unfenced final link exists. The exact inode is
    /// retained, but provider work must wait for the publication barrier.
    Pending,
    /// The final UUID link and its directory entry are durable.
    Published,
}

#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TranscriptRecorderFault {
    SyncAfterCompleteWrite,
    PartialWriteAndRollbackFailure,
    PartialWriteAndRollback,
    PartialWriteAndRollbackSyncFailure,
    ReadyDirectorySyncFailure,
}

impl TranscriptRecorder {
    pub fn record(&mut self, record: &TranscriptRecord) -> Result<()> {
        if let Some(problem) = &self.poisoned {
            bail!(
                "chat-history recorder for {} is poisoned and must be reopened: {problem}",
                self.path.display()
            );
        }
        let line = crate::encode_content_json(record)
            .with_context(|| format!("encode chat-history record for {}", self.path.display()))?;
        let parent = self.path.parent().context("transcript has no directory")?;
        let store = if parent
            .file_name()
            .is_some_and(|name| name == super::stage::CHAT_STAGE_DIRECTORY_NAME)
        {
            parent.parent().context("transcript stage has no store")?
        } else {
            parent
        };
        let _references = seeddesk_core::lock_diagnostics::diagnostic_reference_publication(
            store
                .parent()
                .context("transcript store has no shared directory")?,
        )?;
        let original_len = self
            .file
            .metadata()
            .with_context(|| format!("inspect chat-history log {}", self.path.display()))?
            .len();
        #[cfg(any(test, feature = "test-support"))]
        if self.fault == Some(TranscriptRecorderFault::PartialWriteAndRollbackFailure) {
            self.fault = None;
            let prefix = line.len().saturating_sub(1).max(1) / 2;
            self.file.write_all(&line.as_slice()[..prefix])?;
            let problem = "injected partial append and rollback failure".to_owned();
            self.poisoned = Some(problem.clone());
            bail!(
                "append chat-history record to {} failed: {problem}",
                self.path.display()
            );
        }
        #[cfg(any(test, feature = "test-support"))]
        let append = if matches!(
            self.fault,
            Some(
                TranscriptRecorderFault::PartialWriteAndRollback
                    | TranscriptRecorderFault::PartialWriteAndRollbackSyncFailure
            )
        ) {
            let prefix = line.len().saturating_sub(1).max(1) / 2;
            self.file.write_all(&line.as_slice()[..prefix])?;
            Err(io::Error::other("injected partial transcript append"))
        } else {
            self.file.write_all(line.as_slice())
        };
        #[cfg(not(any(test, feature = "test-support")))]
        let append = self.file.write_all(line.as_slice());
        if let Err(error) = append {
            // Partial `write_all` before ENOSPC/EIO would permanently halt readers at a malformed
            // line if followed by later appends, so truncate back to `original_len` first.
            let rollback = self.file.set_len(original_len);
            return match rollback {
                Ok(()) => {
                    #[cfg(any(test, feature = "test-support"))]
                    let rollback_sync = if self.fault
                        == Some(TranscriptRecorderFault::PartialWriteAndRollbackSyncFailure)
                    {
                        self.fault = None;
                        Err(io::Error::other("injected rollback sync failure"))
                    } else {
                        self.fault = None;
                        self.file.sync_data()
                    };
                    #[cfg(not(any(test, feature = "test-support")))]
                    let rollback_sync = self.file.sync_data();
                    match rollback_sync {
                        Ok(()) => {
                            self.unsynced_bytes = 0;
                            self.last_sync = seeddesk_core::clock::behaviour();
                            Err(error).with_context(|| {
                                format!("append chat-history record to {}", self.path.display())
                            })
                        }
                        Err(sync_error) => {
                            let problem = format!(
                                "append failed ({error}); its truncation rollback could not be synced ({sync_error})"
                            );
                            self.poisoned = Some(problem.clone());
                            bail!(
                                "append chat-history record to {} failed: {problem}",
                                self.path.display()
                            )
                        }
                    }
                }
                Err(rollback) => {
                    let problem = format!(
                        "append failed ({error}); rolling its partial append back failed too ({rollback})"
                    );
                    self.poisoned = Some(problem.clone());
                    bail!(
                        "append chat-history record to {} failed: {problem}",
                        self.path.display()
                    )
                }
            };
        }
        self.unsynced_bytes = self.unsynced_bytes.saturating_add(line.len());
        let immediate = !matches!(
            record,
            TranscriptRecord::Delta { .. }
                | TranscriptRecord::NoticeUpdate { .. }
                | TranscriptRecord::NoticeDelta { .. }
        );
        if immediate
            || self.unsynced_bytes >= MAX_TRANSCRIPT_UNSYNCED_BYTES
            || seeddesk_core::clock::behaviour_since(self.last_sync) >= MAX_TRANSCRIPT_UNSYNCED_AGE
        {
            self.sync_pending(true)?;
        }
        Ok(())
    }

    /// Deadline for batch-syncing streaming deltas; the host polls this independently so a provider
    /// that stalls after one small delta does not leave it unsynced.
    pub fn sync_deadline(&self) -> Option<std::time::Instant> {
        (self.unsynced_bytes > 0).then_some(self.last_sync + MAX_TRANSCRIPT_UNSYNCED_AGE)
    }

    pub fn sync_pending_if_due(&mut self) -> Result<()> {
        if self.unsynced_bytes > 0
            && seeddesk_core::clock::behaviour_since(self.last_sync) >= MAX_TRANSCRIPT_UNSYNCED_AGE
        {
            self.sync_pending(false)?;
        }
        Ok(())
    }

    fn sync_pending(&mut self, current_record_not_projected: bool) -> Result<()> {
        if self.unsynced_bytes == 0 {
            return Ok(());
        }
        #[cfg(any(test, feature = "test-support"))]
        let sync = if self.fault == Some(TranscriptRecorderFault::SyncAfterCompleteWrite) {
            self.fault = None;
            Err(io::Error::other("injected transcript sync failure"))
        } else {
            self.file.sync_data()
        };
        #[cfg(not(any(test, feature = "test-support")))]
        let sync = self.file.sync_data();
        if let Err(error) = sync {
            // Never truncate after sync_data failure: readers may already see the appended
            // newlines, so truncating would leave them with phantom commits.
            let problem = format!("sync of complete visible records failed: {error}");
            self.poisoned = Some(problem);
            self.logical_commit_pending = current_record_not_projected;
            return Err(error)
                .with_context(|| format!("sync chat-history records to {}", self.path.display()));
        }
        self.unsynced_bytes = 0;
        self.last_sync = seeddesk_core::clock::behaviour();
        Ok(())
    }
}

/// Remove only an unterminated final append left by process death. Complete
/// JSONL records are commit boundaries; no future append may be concatenated
/// onto bytes that never reached one.
pub fn recover_incomplete_chat_tail(file: &mut File, path: &Path) -> Result<()> {
    let metadata = file
        .metadata()
        .with_context(|| format!("inspect chat log {} for tail recovery", path.display()))?;
    if !metadata.is_file() || metadata.uid() != unsafe { libc::geteuid() } {
        bail!(
            "chat log {} must be a regular file owned by this user",
            path.display()
        );
    }
    let len = metadata.len();
    if len == 0 {
        bail!("chat log {} is empty", path.display());
    }
    file.seek(io::SeekFrom::End(-1))?;
    let mut last = [0_u8; 1];
    file.read_exact(&mut last)?;
    if last[0] == b'\n' {
        return Ok(());
    }
    let search = len;
    let search_start = len - search;
    let mut cursor = len;
    let mut chunk = [0_u8; 64 * 1024];
    let committed = loop {
        if cursor == search_start {
            bail!(
                "chat log {} has no complete identity record before its incomplete tail",
                path.display()
            );
        }
        let read_start = cursor.saturating_sub(chunk.len() as u64).max(search_start);
        let read_len = usize::try_from(cursor - read_start)
            .context("chat tail recovery chunk length fits usize")?;
        file.seek(io::SeekFrom::Start(read_start))?;
        file.read_exact(&mut chunk[..read_len])?;
        if let Some(newline) = chunk[..read_len].iter().rposition(|byte| *byte == b'\n') {
            break read_start + newline as u64 + 1;
        }
        cursor = read_start;
    };
    file.set_len(committed)
        .with_context(|| format!("truncate incomplete chat-history tail {}", path.display()))?;
    file.sync_data()
        .with_context(|| format!("sync recovered chat-history tail {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::*;

    #[test]
    fn a_lone_streaming_delta_reaches_the_periodic_sync_deadline() {
        seeddesk_test_seal::seal_test!();
        let (temporary, store) = test_chat_store();
        let clock = seeddesk_core::clock::harness::HarnessClock::install(temporary.path());
        let uuid = "0000000000000000000000000000003d";
        let mut recorder = store
            .create_recorder(&test_created_record(uuid, 1))
            .unwrap();
        recorder.fault = Some(TranscriptRecorderFault::SyncAfterCompleteWrite);
        recorder
            .record(&TranscriptRecord::Delta {
                item: "agent:one-short-delta".to_owned(),
                text: "partial but valuable".to_owned(),
                model: None,
                at_unix_ms: None,
            })
            .unwrap();
        assert!(recorder.unsynced_bytes > 0);
        assert!(recorder.poisoned.is_none());

        let deadline = seeddesk_core::clock::behaviour() + MAX_TRANSCRIPT_UNSYNCED_AGE;
        assert_eq!(recorder.sync_deadline(), Some(deadline));
        let unsynced_bytes = recorder.unsynced_bytes;
        clock.advance(MAX_TRANSCRIPT_UNSYNCED_AGE - Duration::from_nanos(1));
        recorder.sync_pending_if_due().unwrap();
        assert_eq!(recorder.unsynced_bytes, unsynced_bytes);
        assert_eq!(
            recorder.fault,
            Some(TranscriptRecorderFault::SyncAfterCompleteWrite)
        );
        assert!(recorder.poisoned.is_none());

        clock.advance(Duration::from_nanos(1));
        assert_eq!(seeddesk_core::clock::behaviour(), deadline);
        assert!(recorder.sync_pending_if_due().is_err());
        assert!(recorder.poisoned.is_some());
        assert!(
            !recorder.logical_commit_pending,
            "the periodic flush runs after the delta was already projected"
        );
    }

    #[test]
    fn a_failed_partial_rollback_poisons_until_reopen_recovers_the_tail() {
        let (_temporary, store) = test_chat_store();
        let uuid = "00000000000000000000000000000027";
        let mut recorder = store
            .create_recorder(&test_created_record(uuid, 1))
            .unwrap();
        recorder.fault = Some(TranscriptRecorderFault::PartialWriteAndRollbackFailure);
        assert!(recorder
            .record(&TranscriptRecord::System {
                text: "partial poison".to_owned(),
                at_unix_ms: None,
            })
            .is_err());
        assert!(format!(
            "{:#}",
            recorder
                .record(&TranscriptRecord::System {
                    text: "must be refused".to_owned(),
                    at_unix_ms: None,
                })
                .unwrap_err()
        )
        .contains("poisoned"));
        drop(recorder);

        let mut reopened = store.open_recorder(uuid).unwrap();
        reopened
            .record(&TranscriptRecord::System {
                text: "after validated recovery".to_owned(),
                at_unix_ms: None,
            })
            .unwrap();
        drop(reopened);
        let loaded = open_chat_log(&store.log_path(uuid)).unwrap().unwrap();
        assert_eq!(loaded.messages.len(), 1);
        assert_eq!(loaded.messages[0].text, "after validated recovery");
    }

    #[test]
    fn a_partial_append_rollback_is_synced_before_the_record_is_rejected() {
        let (_temporary, store) = test_chat_store();
        let uuid = "0000000000000000000000000000007e";
        let mut recorder = store
            .create_recorder(&test_created_record(uuid, 1))
            .unwrap();
        let original = fs::read(store.log_path(uuid)).unwrap();
        recorder.fault = Some(TranscriptRecorderFault::PartialWriteAndRollback);
        assert!(recorder
            .record(&TranscriptRecord::System {
                text: "must be rolled back durably".to_owned(),
                at_unix_ms: None,
            })
            .is_err());
        assert!(recorder.poisoned.is_none());
        assert_eq!(fs::read(store.log_path(uuid)).unwrap(), original);
        recorder
            .record(&TranscriptRecord::System {
                text: "safe append after rollback".to_owned(),
                at_unix_ms: None,
            })
            .unwrap();
    }

    #[test]
    fn failed_partial_append_rollback_sync_poisons_the_recorder() {
        let (_temporary, store) = test_chat_store();
        let uuid = "0000000000000000000000000000007f";
        let mut recorder = store
            .create_recorder(&test_created_record(uuid, 1))
            .unwrap();
        recorder.fault = Some(TranscriptRecorderFault::PartialWriteAndRollbackSyncFailure);
        let error = recorder
            .record(&TranscriptRecord::System {
                text: "rollback sync is part of rejecting this record".to_owned(),
                at_unix_ms: None,
            })
            .unwrap_err();
        assert!(format!("{error:#}").contains("rollback could not be synced"));
        assert!(recorder.poisoned.is_some());
        assert!(recorder
            .record(&TranscriptRecord::System {
                text: "must not append behind uncertain rollback".to_owned(),
                at_unix_ms: None,
            })
            .is_err());
    }
    #[test]
    fn escape_heavy_maximum_agent_text_round_trips_through_the_journal() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("chat.jsonl");
        let file = OpenOptions::new()
            .create_new(true)
            .append(true)
            .open(&path)
            .unwrap();
        let mut recorder = TranscriptRecorder {
            path: path.clone(),
            file,
            _stage_lock: None,
            publication: TranscriptPublication::Published,
            failure_reported: false,
            poisoned: None,
            logical_commit_pending: false,
            unsynced_bytes: 0,
            last_sync: seeddesk_core::clock::behaviour(),
            fault: None,
        };
        let text = "\u{0001}".repeat(2 * 1024 * 1024 + 1);
        recorder
            .record(&TranscriptRecord::System {
                text: text.clone(),
                at_unix_ms: None,
            })
            .unwrap();
        drop(recorder);
        let mut tail = TranscriptTail::open(&path).unwrap();
        let mut records = Vec::new();
        let mut problem = None;
        while records.is_empty() && problem.is_none() {
            let (batch, next_problem) = tail.take_complete_lines();
            records.extend(batch);
            problem = next_problem;
        }
        assert!(problem.is_none(), "{problem:?}");
        assert!(matches!(
            records.as_slice(),
            [TranscriptRecord::System { text: restored, .. }] if restored == &text
        ));
    }
}
