use super::super::*;
use crate::{
    progress_item, progress_item_model, AgentModel, ChatAgent, ChatMessage, RecordedBackend,
    Speaker, PROGRESS_NOTICE_PREFIX,
};
use anyhow::{bail, ensure, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, VecDeque},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

pub const MAX_RETAINED_TRANSCRIPT_ITEM_BYTES: usize = 512;
/// Append-only log replayed via `apply_transcript_record` (`Created` header is immutable;
/// `at_unix_ms` only marks new messages; retargeting allowed before first agent input). Skip
/// unknown fields on read so version skew never drops the conversation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TranscriptRecord {
    Created {
        schema: u32,
        uuid: String,
        chat: u64,
        /// Absent in older logs that recorded `backend` and `model` separately; keep reading the
        /// legacy spelling for backward compatibility.
        #[serde(default)]
        agent: Option<ChatAgent>,
        #[serde(default, skip_serializing)]
        backend: Option<RecordedBackend>,
        #[serde(default, skip_serializing)]
        model: Option<AgentModel>,
        branch: String,
        worktree: PathBuf,
        base_branch: String,
        base_oid: String,
        /// True when the identity line was published before its named branch
        /// and worktree existed. Older chats default to false because their
        /// creation contract required both Git resources first.
        #[serde(default, skip_serializing_if = "bool_is_false")]
        workspace_deferred: bool,
        /// True when `worktree` is the agent's workspace dir and worktrees open beneath it on
        /// demand. Older chats default to false because their recorded path is directly a Git
        /// worktree.
        #[serde(default, skip_serializing_if = "bool_is_false")]
        worktrees_on_demand: bool,
        created_unix_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        repair: Option<Box<MutatorRepairBinding>>,
        /// Source chat and copied message count (absent on normal chats). Lets a fresh provider
        /// receive the copied history on the first new user message across restarts without reusing
        /// the source's private session identity.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        duplicated_from: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        duplicated_messages: Option<usize>,
        /// Frontend operation ID for isolated-host duplication (absent in-process); lets a
        /// replacement host return the committed duplicate if the first host died before replying.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        duplicate_request_id: Option<String>,
    },
    User {
        /// Absent in histories written before every user message carried a
        /// durable operation identity. Such a message can only ever be a new
        /// one, which is exactly how it was treated then.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        item: Option<String>,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at_unix_ms: Option<u64>,
    },
    Delta {
        item: String,
        text: String,
        /// Which model wrote this, in a mixed chat where more than one does.
        /// Absent in a single-agent chat, whose every answer comes from the
        /// one agent its identity line already names.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<AgentModel>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at_unix_ms: Option<u64>,
    },
    Final {
        item: String,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<AgentModel>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at_unix_ms: Option<u64>,
    },
    Notice {
        item: String,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at_unix_ms: Option<u64>,
    },
    NoticeUpdate {
        item: String,
        text: String,
    },
    /// A new piece of a progress line's text. A progress line starts small and
    /// grows as the provider streams it; unlike `Notice`, each delta records
    /// only what was added.
    NoticeDelta {
        item: String,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at_unix_ms: Option<u64>,
    },
    System {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at_unix_ms: Option<u64>,
    },
    /// Something the reader asked this window to do, and it did not happen.
    /// Recorded rather than shown in passing: a refusal is the one thing a
    /// reader has to be able to come back to.
    Failure {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at_unix_ms: Option<u64>,
    },
    /// Mutator-authored prompt delivered to the agent just like `User`, stored separately so
    /// replaying windows and later mixed-chat models can still tell who actually asked.
    Instruction {
        /// Absent for the same reason as [`TranscriptRecord::User::item`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        item: Option<String>,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at_unix_ms: Option<u64>,
        /// True when the provider received other models' pre-`Solo` history alongside this
        /// instruction; the transcript stores only the message, and no further catch-up is owed
        /// after it.
        #[serde(default, skip_serializing_if = "bool_is_false")]
        solo_catch_up: bool,
    },
    /// Marks transition to a mixed chat where any model can take a turn. Recorded append-only
    /// because `Created` is immutable, so all replaying windows agree on the transition point.
    Mixed {
        /// Model that wrote all prior unlabelled turns before going mixed, preserving their
        /// attribution since single-agent records omit `model`.
        from: AgentModel,
    },
    /// Marks return to a solo model; recorded append-only because `Created` still names the
    /// starting agent, keeping replay consistent across windows.
    Solo {
        model: AgentModel,
        /// Count of recorded messages already in this model's context when becoming solo; later
        /// messages are sent as catch-up on its next turn.
        fed: usize,
    },
    /// Pre-first-input model switch; recorded append-only because `Created` is immutable, so all
    /// windows and replacement hosts converge on the current agent.
    Retargeted {
        /// First-submit UUID plus wire fingerprint so crash recovery distinguishes an exact retry
        /// from UUID reuse.
        item: String,
        from: ChatAgent,
        to: ChatAgent,
    },
}

fn bool_is_false(value: &bool) -> bool {
    !*value
}

impl TranscriptRecord {
    /// Stamp undated records that start a new message; preserve existing timestamps (e.g. pre-saved
    /// question replies) and leave updates/deltas unstamped so streamed answers keep their start
    /// time.
    pub fn stamp_new_message(&mut self, messages: &[ChatMessage], at: u64) {
        let stamp = match self {
            Self::Created { .. }
            | Self::NoticeUpdate { .. }
            | Self::Mixed { .. }
            | Self::Solo { .. }
            | Self::Retargeted { .. } => return,
            Self::User { at_unix_ms, .. }
            | Self::System { at_unix_ms, .. }
            | Self::Failure { at_unix_ms, .. }
            | Self::Instruction { at_unix_ms, .. } => at_unix_ms,
            Self::Delta {
                item, at_unix_ms, ..
            }
            | Self::Final {
                item, at_unix_ms, ..
            } => {
                if message_position(messages, item, Speaker::Agent).is_some() {
                    return;
                }
                at_unix_ms
            }
            Self::Notice {
                item, at_unix_ms, ..
            }
            | Self::NoticeDelta {
                item, at_unix_ms, ..
            } => {
                if message_position(messages, item, Speaker::System).is_some() {
                    return;
                }
                at_unix_ms
            }
        };
        stamp.get_or_insert(at);
    }
}

/// Locate the unique message for `(speaker, item)` from the end (`rposition`): streaming deltas
/// modify the tail, and forward search made long log replay O(N^2).
pub fn message_position(messages: &[ChatMessage], item: &str, speaker: Speaker) -> Option<usize> {
    let item = retained_transcript_item(item, speaker);
    messages.iter().rposition(|message| {
        message.speaker == speaker && message.item_id.as_deref() == Some(item.as_str())
    })
}

pub fn retained_transcript_item(item: &str, speaker: Speaker) -> String {
    if item.len() <= MAX_RETAINED_TRANSCRIPT_ITEM_BYTES {
        return item.to_owned();
    }
    let mut hash = Sha256::new();
    hash.update(match speaker {
        Speaker::User => b"user".as_slice(),
        Speaker::Agent => b"agent".as_slice(),
        Speaker::System => b"system".as_slice(),
        Speaker::Failure => b"failure".as_slice(),
        Speaker::Instruction => b"instruction".as_slice(),
    });
    hash.update([0]);
    hash.update(item.as_bytes());
    format!("bounded:{}", seeddesk_core::digest::hex(hash.finalize()))
}

/// The same semantic reducer drives live text and the durable reader's
/// compact metadata. Projection methods change storage, never record rules.
pub trait TranscriptProjection {
    fn position(&self, item: &str, speaker: Speaker) -> Option<usize>;
    fn push(
        &mut self,
        speaker: Speaker,
        item: Option<&str>,
        text: &str,
        model: Option<AgentModel>,
        at: Option<u64>,
    ) -> Result<()>;
    fn append(&mut self, index: usize, text: &str) -> Result<bool>;
    fn replace(&mut self, index: usize, text: &str) -> Result<bool>;
    fn coalesce_failure(&mut self, text: &str) -> Result<bool>;
    fn stamp_models(&mut self, model: AgentModel);
}

pub fn reduce_transcript<P: TranscriptProjection>(
    projection: &mut P,
    record: &TranscriptRecord,
) -> Result<bool> {
    match record {
        TranscriptRecord::Created { .. } => Ok(false),
        TranscriptRecord::User {
            item,
            text,
            at_unix_ms,
        }
        | TranscriptRecord::Instruction {
            item,
            text,
            at_unix_ms,
            ..
        } => {
            let speaker = if matches!(record, TranscriptRecord::User { .. }) {
                Speaker::User
            } else {
                Speaker::Instruction
            };
            if item
                .as_deref()
                .is_some_and(|item| projection.position(item, speaker).is_some())
            {
                return Ok(false);
            }
            projection.push(speaker, item.as_deref(), text, None, *at_unix_ms)?;
            Ok(true)
        }
        TranscriptRecord::Delta {
            item,
            text,
            model,
            at_unix_ms,
        }
        | TranscriptRecord::Final {
            item,
            text,
            model,
            at_unix_ms,
        } => {
            if let Some(index) = projection.position(item, Speaker::Agent) {
                if matches!(record, TranscriptRecord::Delta { .. }) {
                    projection.append(index, text)
                } else {
                    projection.replace(index, text)
                }
            } else {
                projection.push(Speaker::Agent, Some(item), text, *model, *at_unix_ms)?;
                Ok(true)
            }
        }
        TranscriptRecord::Notice {
            item,
            text,
            at_unix_ms,
        } => {
            if let Some(index) = projection.position(item, Speaker::System) {
                projection.replace(index, text)
            } else {
                projection.push(Speaker::System, Some(item), text, None, *at_unix_ms)?;
                Ok(true)
            }
        }
        TranscriptRecord::NoticeUpdate { item, text } => {
            if let Some(index) = projection.position(item, Speaker::System) {
                projection.replace(index, text)
            } else {
                Ok(false)
            }
        }
        TranscriptRecord::NoticeDelta {
            item,
            text,
            at_unix_ms,
        } => {
            if let Some(index) = projection.position(item, Speaker::System) {
                projection.append(index, text)
            } else if text.is_empty() {
                Ok(false)
            } else {
                projection.push(Speaker::System, Some(item), text, None, *at_unix_ms)?;
                Ok(true)
            }
        }
        TranscriptRecord::System { text, at_unix_ms } => {
            projection.push(Speaker::System, None, text, None, *at_unix_ms)?;
            Ok(true)
        }
        TranscriptRecord::Failure { text, at_unix_ms } => {
            if !projection.coalesce_failure(text)? {
                projection.push(Speaker::Failure, None, text, None, *at_unix_ms)?;
            }
            Ok(true)
        }
        TranscriptRecord::Mixed { from } => {
            projection.stamp_models(*from);
            Ok(true)
        }
        TranscriptRecord::Solo { .. } | TranscriptRecord::Retargeted { .. } => Ok(true),
    }
}

impl TranscriptProjection for Vec<ChatMessage> {
    fn position(&self, item: &str, speaker: Speaker) -> Option<usize> {
        message_position(self, item, speaker)
    }
    fn push(
        &mut self,
        speaker: Speaker,
        item: Option<&str>,
        text: &str,
        model: Option<AgentModel>,
        at: Option<u64>,
    ) -> Result<()> {
        Vec::push(
            self,
            ChatMessage {
                speaker,
                text: text.to_owned(),
                item_id: item.map(|item| retained_transcript_item(item, speaker)),
                model,
                at_unix_ms: at,
            },
        );
        Ok(())
    }
    fn append(&mut self, index: usize, text: &str) -> Result<bool> {
        self[index].text.push_str(text);
        Ok(!text.is_empty())
    }
    fn replace(&mut self, index: usize, text: &str) -> Result<bool> {
        let changed = self[index].text != text;
        self[index].text.clear();
        self[index].text.push_str(text);
        Ok(changed)
    }
    fn coalesce_failure(&mut self, text: &str) -> Result<bool> {
        if let Some(last) = self.last_mut() {
            if last.speaker == Speaker::Failure {
                if let Some(repeats) = failure_repeat_count(&last.text, text) {
                    last.text = repeated_failure_text(text, repeats.saturating_add(1));
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
    fn stamp_models(&mut self, model: AgentModel) {
        for message in self {
            if message.speaker == Speaker::Agent && message.model.is_none() {
                message.model = Some(model);
            }
        }
    }
}

/// Apply a durable record to the transcript's in-memory projection, returning
/// whether it changed. The answer is a pure function of the list and the record,
/// so the owner and every reader converge on the same messages.
pub fn apply_transcript_record(messages: &mut Vec<ChatMessage>, record: &TranscriptRecord) -> bool {
    // This projection has no fallible storage operations; the durable reader
    // uses its fallible projection through the same reducer directly.
    reduce_transcript(messages, record).expect("live transcript projection is infallible")
}

fn repeated_failure_text(base: &str, repeats: u64) -> String {
    format!("{base} (repeated {repeats} times)")
}

/// How many times the standing message already says `base` failed: 1 for the
/// bare sentence, its count for a collapsed run, and `None` for a different
/// failure, which starts its own message.
fn failure_repeat_count(standing: &str, base: &str) -> Option<u64> {
    if standing == base {
        return Some(1);
    }
    standing
        .strip_prefix(base)?
        .strip_prefix(" (repeated ")?
        .strip_suffix(" times)")?
        .parse()
        .ok()
}

/// Checks whether applying `record` would change the projection without cloning it; used before
/// appending so recovery never writes an already-applied operation twice.
pub fn transcript_record_changes(messages: &[ChatMessage], record: &TranscriptRecord) -> bool {
    match record {
        TranscriptRecord::Created { .. } => false,
        TranscriptRecord::User { item, .. } => !item
            .as_deref()
            .is_some_and(|item| message_position(messages, item, Speaker::User).is_some()),
        TranscriptRecord::Delta { item, text, .. } => {
            message_position(messages, item, Speaker::Agent).is_none() || !text.is_empty()
        }
        TranscriptRecord::Final { item, text, .. } => {
            message_position(messages, item, Speaker::Agent)
                .is_none_or(|index| messages[index].text != *text)
        }
        TranscriptRecord::Notice { item, text, .. } => {
            message_position(messages, item, Speaker::System)
                .is_none_or(|index| messages[index].text != *text)
        }
        TranscriptRecord::NoticeUpdate { item, text } => {
            message_position(messages, item, Speaker::System)
                .is_some_and(|index| messages[index].text != *text)
        }
        TranscriptRecord::NoticeDelta { text, .. } => !text.is_empty(),
        TranscriptRecord::System { .. }
        | TranscriptRecord::Failure { .. }
        | TranscriptRecord::Mixed { .. }
        | TranscriptRecord::Solo { .. }
        | TranscriptRecord::Retargeted { .. } => true,
        TranscriptRecord::Instruction { item, .. } => !item
            .as_deref()
            .is_some_and(|item| message_position(messages, item, Speaker::Instruction).is_some()),
    }
}

pub fn duplicated_item_id(destination: &str, domain: &str, source: &str) -> String {
    let mut hash = Sha256::new();
    hash.update(domain.as_bytes());
    hash.update([0]);
    hash.update(source.as_bytes());
    format!(
        "duplicate:{destination}:{domain}:{}",
        seeddesk_core::digest::hex(hash.finalize())
    )
}

/// A copied notice's item in a duplicate. A progress line stays a progress
/// line there, still naming the model that wrote it — which, in a source with
/// one agent, is that agent — so the copy never draws it as the Mutator's own.
fn duplicated_notice_item(
    destination: &str,
    item: &str,
    implicit_model: Option<AgentModel>,
) -> String {
    let copied = duplicated_item_id(destination, "notice", item);
    if !item.starts_with(PROGRESS_NOTICE_PREFIX) {
        return copied;
    }
    progress_item(progress_item_model(item).or(implicit_model), &copied)
}

#[derive(Clone, Copy, Debug)]
struct AttachmentPosition {
    record: usize,
    byte: usize,
}

#[derive(Clone, Copy, Debug)]
struct AttachmentSpan {
    start: AttachmentPosition,
    end: AttachmentPosition,
}

#[derive(Default)]
struct AttachmentMatcher {
    prefix: VecDeque<AttachmentPosition>,
    spans: Vec<AttachmentSpan>,
}

impl AttachmentMatcher {
    fn append(&mut self, pattern: &[u8], failure: &[usize], record: usize, text: &str) {
        for (byte, value) in text.bytes().enumerate() {
            while !self.prefix.is_empty() && pattern[self.prefix.len()] != value {
                let keep = failure[self.prefix.len() - 1];
                while self.prefix.len() > keep {
                    self.prefix.pop_front();
                }
            }
            if pattern[self.prefix.len()] == value {
                self.prefix.push_back(AttachmentPosition { record, byte });
                if self.prefix.len() == pattern.len() {
                    self.spans.push(AttachmentSpan {
                        start: *self.prefix.front().unwrap(),
                        end: AttachmentPosition {
                            record,
                            byte: byte + 1,
                        },
                    });
                    // Literal replacement chooses leftmost, non-overlapping matches.
                    self.prefix.clear();
                }
            }
        }
    }

    fn replace(&self, record: usize, text: String, destination: &str) -> String {
        let first = self.spans.partition_point(|span| span.end.record < record);
        let mut result = String::new();
        let mut copied = 0;
        for span in self.spans[first..]
            .iter()
            .take_while(|span| span.start.record <= record)
        {
            let start = if span.start.record == record {
                span.start.byte
            } else {
                0
            };
            let end = if span.end.record == record {
                span.end.byte
            } else {
                text.len()
            };
            result.push_str(&text[copied..start]);
            if span.start.record == record {
                result.push_str(destination);
            }
            copied = end;
        }
        result.push_str(&text[copied..]);
        result
    }
}

fn attachment_failure_table(pattern: &[u8]) -> Vec<usize> {
    let mut failure = vec![0; pattern.len()];
    for index in 1..pattern.len() {
        let mut prefix = failure[index - 1];
        while prefix > 0 && pattern[index] != pattern[prefix] {
            prefix = failure[prefix - 1];
        }
        if pattern[index] == pattern[prefix] {
            prefix += 1;
        }
        failure[index] = prefix;
    }
    failure
}

type DuplicateSourceStamp = (u64, u64, u64, i64, i64, i64, i64);

fn duplicate_source_stamp(path: &Path) -> Result<DuplicateSourceStamp> {
    let metadata = std::fs::metadata(path)?;
    Ok((
        metadata.dev(),
        metadata.ino(),
        metadata.len(),
        metadata.mtime(),
        metadata.mtime_nsec(),
        metadata.ctime(),
        metadata.ctime_nsec(),
    ))
}

fn duplicate_source_records(
    path: &Path,
    mut visit: impl FnMut(usize, TranscriptRecord) -> Result<()>,
) -> Result<usize> {
    let mut tail = TranscriptTail::open(path)?;
    let mut count = 0;
    loop {
        let (records, problem) = tail.take_complete_lines();
        for record in records {
            visit(count, record)?;
            count += 1;
        }
        if let Some(problem) = problem {
            bail!("cannot duplicate {}: {problem}", path.display());
        }
        if !tail.has_immediate_work()? {
            return Ok(count);
        }
    }
}

/// Stream-copies the full durable journal without loading it all into memory, ensuring the UI's
/// recent-message rendering bound never truncates duplicated history.
pub fn record_duplicated_log(
    source_path: &Path,
    recorder: &mut TranscriptRecorder,
    source_attachments: &Path,
    destination_attachments: &Path,
    destination: &str,
) -> Result<()> {
    record_duplicated_log_with_between_passes(
        source_path,
        recorder,
        source_attachments,
        destination_attachments,
        destination,
        || {},
    )
}

fn record_duplicated_log_with_between_passes(
    source_path: &Path,
    recorder: &mut TranscriptRecorder,
    source_attachments: &Path,
    destination_attachments: &Path,
    destination: &str,
    between_passes: impl FnOnce(),
) -> Result<()> {
    let source_path_text = source_attachments.display().to_string();
    ensure!(
        !source_path_text.is_empty(),
        "source attachment path is empty"
    );
    let stamp = duplicate_source_stamp(source_path)?;
    let pattern = source_path_text.as_bytes();
    let failure = attachment_failure_table(pattern);
    let mut matchers: BTreeMap<String, AttachmentMatcher> = BTreeMap::new();
    let mut fingerprints = Vec::new();
    let count = duplicate_source_records(source_path, |ordinal, record| {
        if ordinal == 0 {
            parse_chat_log_header(&record, source_path)?;
        } else if matches!(record, TranscriptRecord::Created { .. }) {
            bail!(
                "chat history {} carries a second identity line",
                source_path.display()
            );
        }
        fingerprints.push(Sha256::digest(serde_json::to_vec(&record)?));
        match record {
            TranscriptRecord::Delta { item, text, .. }
            | TranscriptRecord::NoticeDelta { item, text, .. } => matchers
                .entry(item)
                .or_default()
                .append(pattern, &failure, ordinal, &text),
            TranscriptRecord::Final { item, text, .. } => {
                let matcher = matchers.entry(item).or_default();
                matcher.prefix.clear();
                matcher.append(pattern, &failure, ordinal, &text);
            }
            _ => {}
        }
        Ok(())
    })?;
    ensure!(
        count > 0,
        "chat history {} has no identity line",
        source_path.display()
    );
    ensure!(
        duplicate_source_stamp(source_path)? == stamp,
        "source history changed while duplicating"
    );
    between_passes();
    ensure!(
        duplicate_source_stamp(source_path)? == stamp,
        "source history changed while duplicating"
    );
    let destination_path_text = destination_attachments.display().to_string();
    // Which model wrote an answer that names none. The source log is the one
    // authority on that: it opens on the agent the chat was started with, and
    // says at the exact line where that stopped being the only one.
    let mut implicit_model = None;
    let replace_text = |text: String| text.replace(&source_path_text, &destination_path_text);
    let mut saw_header = false;
    let copied_count = duplicate_source_records(source_path, |ordinal, record| {
        ensure!(
            fingerprints.get(ordinal) == Some(&Sha256::digest(serde_json::to_vec(&record)?)),
            "source history changed while duplicating"
        );
        if !saw_header {
            implicit_model = match parse_chat_log_header(&record, source_path)?.agent {
                ChatAgent::Single { model } => Some(model),
                ChatAgent::Mixed => None,
            };
            saw_header = true;
            return Ok(());
        }
        let copied = match record {
            TranscriptRecord::Created { .. } => {
                bail!(
                    "chat history {} carries a second identity line",
                    source_path.display()
                )
            }
            TranscriptRecord::User {
                item,
                text,
                at_unix_ms,
            } => TranscriptRecord::User {
                item: item.map(|item| duplicated_item_id(destination, "user", &item)),
                text: replace_text(text),
                at_unix_ms,
            },
            TranscriptRecord::Delta {
                item,
                text,
                model,
                at_unix_ms,
            } => TranscriptRecord::Delta {
                text: matchers[&item].replace(ordinal, text, &destination_path_text),
                item: duplicated_item_id(destination, "agent", &item),
                model: model.or(implicit_model),
                at_unix_ms,
            },
            TranscriptRecord::Final {
                item,
                text,
                model,
                at_unix_ms,
            } => TranscriptRecord::Final {
                text: matchers[&item].replace(ordinal, text, &destination_path_text),
                item: duplicated_item_id(destination, "agent", &item),
                model: model.or(implicit_model),
                at_unix_ms,
            },
            TranscriptRecord::Notice {
                item,
                text,
                at_unix_ms,
            } => TranscriptRecord::Notice {
                item: duplicated_notice_item(destination, &item, implicit_model),
                text: replace_text(text),
                at_unix_ms,
            },
            TranscriptRecord::NoticeUpdate { item, text } => TranscriptRecord::NoticeUpdate {
                item: duplicated_notice_item(destination, &item, implicit_model),
                text: replace_text(text),
            },
            TranscriptRecord::NoticeDelta {
                item,
                text,
                at_unix_ms,
            } => TranscriptRecord::NoticeDelta {
                item: duplicated_notice_item(destination, &item, implicit_model),
                text: matchers[&item].replace(ordinal, text, &destination_path_text),
                at_unix_ms,
            },
            TranscriptRecord::System { text, at_unix_ms } => TranscriptRecord::System {
                text: replace_text(text),
                at_unix_ms,
            },
            TranscriptRecord::Failure { text, at_unix_ms } => TranscriptRecord::Failure {
                text: replace_text(text),
                at_unix_ms,
            },
            // The copy is started on its own model and never solo, so
            // nobody there was owed a catch-up.
            TranscriptRecord::Instruction {
                item,
                text,
                at_unix_ms,
                ..
            } => TranscriptRecord::Instruction {
                item: item.map(|item| duplicated_item_id(destination, "instruction", &item)),
                text: replace_text(text),
                at_unix_ms,
                solo_catch_up: false,
            },
            // Omit `Mixed` in duplicates (which start fresh on the picker model); prior answers
            // already carry their model names and the explanatory system notice is copied.
            TranscriptRecord::Mixed { .. } => {
                implicit_model = None;
                return Ok(());
            }
            // Nor is it becoming solo again, and from that line on the
            // answers name no model because the solo one wrote them all.
            TranscriptRecord::Solo { model, .. } => {
                implicit_model = Some(model);
                return Ok(());
            }
            // A duplicate is also started on the picker model, so the
            // source's pre-input retarget is not copied. It does change
            // which source model wrote any later unlabelled answers.
            TranscriptRecord::Retargeted { to, .. } => {
                implicit_model = match to {
                    ChatAgent::Single { model } => Some(model),
                    ChatAgent::Mixed => None,
                };
                return Ok(());
            }
        };
        recorder.record(&copied)
    })?;
    ensure!(
        copied_count == count && duplicate_source_stamp(source_path)? == stamp,
        "source history changed while duplicating"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::*;

    #[test]
    fn duplication_replaces_every_stream_split_without_reordering_records() {
        let source_path = "/attachments/源/source";
        let destination_path = "/attachments/copy";
        let boundaries = source_path
            .char_indices()
            .map(|(index, _)| index)
            .chain(std::iter::once(source_path.len()));
        for split in boundaries {
            let (_temporary, store) = test_chat_store();
            let source = "0123456789abcdef0123456789abcdef";
            let destination = "fedcba9876543210fedcba9876543210";
            let delta = |item: &str, text: &str| TranscriptRecord::Delta {
                item: item.to_owned(),
                text: text.to_owned(),
                model: Some(AgentModel::ClaudeOpus),
                at_unix_ms: Some(41),
            };
            let mut records = (0..1030)
                .map(|index| TranscriptRecord::User {
                    item: Some(format!("history-{index}")),
                    text: format!("old {index}"),
                    at_unix_ms: Some(index),
                })
                .collect::<Vec<_>>();
            records.extend([
                delta("a", &source_path[..split]),
                delta("b", &source_path[..split]),
                TranscriptRecord::User {
                    item: Some("interleaved".into()),
                    text: source_path.into(),
                    at_unix_ms: Some(40),
                },
                TranscriptRecord::Notice {
                    item: "notice".into(),
                    text: source_path.into(),
                    at_unix_ms: Some(42),
                },
                delta("a", &source_path[split..]),
                delta("b", &source_path[split..]),
                // Final starts a new logical stream; neither this reset nor
                // the incomplete path at EOF completes a preceding prefix.
                delta("reset", &source_path[..source_path.len() - 1]),
                TranscriptRecord::Final {
                    item: "reset".into(),
                    text: "final answer".into(),
                    model: Some(AgentModel::CodexSol),
                    at_unix_ms: Some(43),
                },
                delta("partial", &source_path[..source_path.len() - 1]),
            ]);
            let mut original = store
                .create_recorder(&test_created_record(source, 1))
                .unwrap();
            for record in &records {
                original.record(record).unwrap();
            }
            drop(original);
            let mut recorder = store
                .create_recorder(&test_created_record(destination, 2))
                .unwrap();
            record_duplicated_log(
                &store.log_path(source),
                &mut recorder,
                Path::new(source_path),
                Path::new(destination_path),
                destination,
            )
            .unwrap();
            drop(recorder);
            let mut copied = Vec::new();
            duplicate_source_records(&store.log_path(destination), |ordinal, record| {
                if ordinal > 0 {
                    copied.push(record);
                }
                Ok(())
            })
            .unwrap();
            assert_eq!(
                copied.len(),
                records.len(),
                "split {split}: even emptied deltas remain"
            );
            for (index, (record, actual)) in records.iter().zip(&copied).enumerate() {
                let mut expected = record.clone();
                match &mut expected {
                    TranscriptRecord::Delta { item, text, .. } => {
                        if item == "a" || item == "b" {
                            // At the zero split the empty leading record has
                            // no match start; the replacement goes in its successor.
                            *text = if index == 1030 || index == 1031 {
                                if split == 0 {
                                    String::new()
                                } else {
                                    destination_path.to_owned()
                                }
                            } else if split == 0 {
                                destination_path.to_owned()
                            } else {
                                String::new()
                            };
                        }
                        *item = duplicated_item_id(destination, "agent", item);
                    }
                    TranscriptRecord::Final { item, .. } => {
                        *item = duplicated_item_id(destination, "agent", item)
                    }
                    TranscriptRecord::User { item, text, .. } => {
                        *item = item
                            .as_ref()
                            .map(|item| duplicated_item_id(destination, "user", item));
                        *text = text.replace(source_path, destination_path);
                    }
                    TranscriptRecord::Notice { item, text, .. } => {
                        *item =
                            duplicated_notice_item(destination, item, Some(AgentModel::CodexSol));
                        *text = text.replace(source_path, destination_path);
                    }
                    _ => unreachable!(),
                }
                assert_eq!(actual, &expected, "split {split}, record {index}");
            }
        }
    }

    #[test]
    fn copied_history_replays_character_deltas_repeated_matches_and_fallbacks() {
        let (_temporary, store) = test_chat_store();
        let source = "0123456789abcdef0123456789abcdef";
        let destination = "fedcba9876543210fedcba9876543210";
        let from = "/attachments/源/source";
        let to = "/attachments/copy";
        let mut original = store
            .create_recorder(&test_created_record(source, 1))
            .unwrap();
        for index in 0..1030 {
            original
                .record(&TranscriptRecord::User {
                    item: Some(format!("old-{index}")),
                    text: format!("old {index} {from}"),
                    at_unix_ms: Some(index),
                })
                .unwrap();
        }
        for (item, text) in [
            ("characters", from.to_owned()),
            ("repeated", format!("{from} and {from}{from}")),
            (
                "fallback",
                "/attachments//attachments/源/source .../sourc/attachments/源/source".into(),
            ),
        ] {
            for character in text.chars() {
                original
                    .record(&TranscriptRecord::Delta {
                        item: item.into(),
                        text: character.to_string(),
                        model: None,
                        at_unix_ms: None,
                    })
                    .unwrap();
            }
        }
        drop(original);
        let mut recorder = store
            .create_recorder(&test_created_record(destination, 2))
            .unwrap();
        record_duplicated_log(
            &store.log_path(source),
            &mut recorder,
            Path::new(from),
            Path::new(to),
            destination,
        )
        .unwrap();
        drop(recorder);
        let original = open_chat_log(&store.log_path(source)).unwrap().unwrap();
        let copy = open_chat_log(&store.log_path(destination))
            .unwrap()
            .unwrap();
        assert!(original.transcript_messages_total > 1024);
        assert_eq!(
            copy.transcript_messages_total,
            original.transcript_messages_total
        );
        assert_eq!(copy.messages.len(), original.messages.len());
        for (actual, original) in copy.messages.iter().zip(&original.messages) {
            assert_eq!(actual.text, original.text.replace(from, to));
        }
        assert_eq!(
            copy.messages.last().unwrap().text,
            "/attachments//attachments/copy .../sourc/attachments/copy"
        );
    }

    #[test]
    fn final_replaces_a_stream_but_later_deltas_extend_the_final_text() {
        let (_temporary, store) = test_chat_store();
        let source = "0123456789abcdef0123456789abcdef";
        let destination = "fedcba9876543210fedcba9876543210";
        let from = "/attachments/源/source";
        let prefix = "/attachments/源/sourc";
        let records = [
            TranscriptRecord::Delta {
                item: "delta-first".into(),
                text: prefix.into(),
                model: None,
                at_unix_ms: None,
            },
            TranscriptRecord::Final {
                item: "delta-first".into(),
                text: "e".into(),
                model: None,
                at_unix_ms: None,
            },
            TranscriptRecord::Final {
                item: "final-first".into(),
                text: prefix.into(),
                model: None,
                at_unix_ms: None,
            },
            TranscriptRecord::Delta {
                item: "final-first".into(),
                text: "e".into(),
                model: None,
                at_unix_ms: None,
            },
        ];
        let mut original = store
            .create_recorder(&test_created_record(source, 1))
            .unwrap();
        for record in &records {
            original.record(record).unwrap();
        }
        drop(original);
        let mut recorder = store
            .create_recorder(&test_created_record(destination, 2))
            .unwrap();
        record_duplicated_log(
            &store.log_path(source),
            &mut recorder,
            Path::new(from),
            Path::new("/attachments/copy"),
            destination,
        )
        .unwrap();
        drop(recorder);
        let mut copied = Vec::new();
        duplicate_source_records(&store.log_path(destination), |ordinal, record| {
            if ordinal > 0 {
                copied.push(record);
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(copied.len(), records.len());
        let expected = [prefix, "e", "/attachments/copy", ""];
        for (copy, expected) in copied.iter().zip(expected) {
            let text = |record: &TranscriptRecord| match record {
                TranscriptRecord::Delta { text, .. } | TranscriptRecord::Final { text, .. } => {
                    text.clone()
                }
                _ => unreachable!(),
            };
            assert_eq!(text(copy), expected);
        }
        let original = open_chat_log(&store.log_path(source)).unwrap().unwrap();
        let copy = open_chat_log(&store.log_path(destination))
            .unwrap()
            .unwrap();
        assert_eq!(original.messages.len(), 2);
        assert_eq!(original.messages[0].text, "e");
        assert_eq!(original.messages[1].text, from);
        assert_eq!(copy.messages.len(), original.messages.len());
        for (copy, original) in copy.messages.iter().zip(&original.messages) {
            assert_eq!(copy.text, original.text.replace(from, "/attachments/copy"));
        }
    }

    #[test]
    fn duplication_refuses_a_source_changed_between_its_two_passes() {
        let (_temporary, store) = test_chat_store();
        let source = "0123456789abcdef0123456789abcdef";
        let destination = "fedcba9876543210fedcba9876543210";
        let mut original = store
            .create_recorder(&test_created_record(source, 1))
            .unwrap();
        original
            .record(&TranscriptRecord::Delta {
                item: "a".into(),
                text: "/source".into(),
                model: None,
                at_unix_ms: None,
            })
            .unwrap();
        let mut recorder = store
            .create_recorder(&test_created_record(destination, 2))
            .unwrap();
        let error = record_duplicated_log_with_between_passes(
            &store.log_path(source),
            &mut recorder,
            Path::new("/source"),
            Path::new("/destination"),
            destination,
            || {
                original
                    .record(&TranscriptRecord::System {
                        text: "later".into(),
                        at_unix_ms: None,
                    })
                    .unwrap();
            },
        )
        .unwrap_err();
        assert!(error.to_string().contains("source history changed"));
        drop(recorder);
        assert_eq!(
            duplicate_source_records(&store.log_path(destination), |_, _| Ok(())).unwrap(),
            1
        );
    }

    /// Guards that streamed deltas keep the first chunk's timestamp (one per message, not per line)
    /// and replaying readers observe the exact same timestamps.
    #[test]
    fn a_message_is_dated_once_when_it_first_appears() {
        let (_temporary, store) = test_chat_store();
        let uuid = "00000000000000000000000000000007";
        let mut chat = chat();
        chat.recorder = Some(
            store
                .create_recorder(&test_created_record(uuid, 7))
                .unwrap(),
        );

        let before = now_unix_ms();
        chat.push_user_message("please fix the bug");
        chat.append_assistant_delta("item-1", "Looking");
        let answer_began = chat.messages[1].at_unix_ms;
        chat.append_assistant_delta("item-1", " into it.");
        chat.complete_assistant_item("item-1", "Looked into it.");
        chat.upsert_system_notice("note-1".to_owned(), "first".to_owned());
        chat.upsert_system_notice("note-1".to_owned(), "second".to_owned());
        let after = now_unix_ms();

        for message in &chat.messages {
            let at = message.at_unix_ms.expect("every message carries its time");
            assert!(
                (before..=after).contains(&at),
                "a message was dated {at}, outside the {before}..={after} it appeared in"
            );
        }
        assert_eq!(
            chat.messages[1].at_unix_ms, answer_began,
            "the answer keeps the moment it began while the rest of it streams in"
        );

        let dated = fs::read_to_string(store.log_path(uuid))
            .unwrap()
            .lines()
            .filter(|line| {
                serde_json::from_str::<Value>(line)
                    .unwrap()
                    .get("at_unix_ms")
                    .is_some()
            })
            .count();
        assert_eq!(
            dated, 3,
            "the message, the answer, and the notice are dated once each; \
             the lines that only extend them are not"
        );
        let log = open_chat_log(&store.log_path(uuid)).unwrap().unwrap();
        assert_eq!(log.messages, chat.messages);
    }

    /// Guards that duplicated progress lines retain their original model attribution rather than
    /// rendering as Mutator notices or the duplicate's own model.
    #[test]
    fn a_duplicate_keeps_progress_lines_naming_the_model_that_wrote_them() {
        let (_temporary, store) = test_chat_store();
        let source = "0123456789abcdef0123456789abcdef";
        let destination = "fedcba9876543210fedcba9876543210";
        let mut source_recorder = store
            .create_recorder(&test_created_record_for_agent(
                source,
                1,
                ChatAgent::chosen(AgentModel::ClaudeOpus),
            ))
            .unwrap();
        for (item, text) in [
            (
                progress_item(Some(AgentModel::ClaudeOpus), "msg_A#1"),
                "Reading.",
            ),
            (progress_item(None, "msg_B#1"), "Writing."),
            ("seeddesk-mutator-turn-1-stall".to_owned(), "No activity."),
        ] {
            source_recorder
                .record(&TranscriptRecord::Notice {
                    item,
                    text: text.to_owned(),
                    at_unix_ms: Some(8),
                })
                .unwrap();
        }
        drop(source_recorder);

        let mut recorder = store
            .create_recorder(&test_created_record(destination, 9))
            .unwrap();
        record_duplicated_log(
            &store.log_path(source),
            &mut recorder,
            Path::new("/attachments/source"),
            Path::new("/attachments/destination"),
            destination,
        )
        .unwrap();
        drop(recorder);

        let loaded = open_chat_log(&store.log_path(destination))
            .unwrap()
            .unwrap();
        assert_eq!(loaded.agent, ChatAgent::chosen(AgentModel::CodexSol));
        let duplicate = ConversationCore::new(loaded.agent);
        assert_eq!(
            loaded
                .messages
                .iter()
                .map(|message| (
                    message.text.as_str(),
                    is_progress_line(message).then(|| duplicate.progress_voice_label(message))
                ))
                .collect::<Vec<_>>(),
            [
                ("Reading.", Some(AgentModel::ClaudeOpus.full_label())),
                ("Writing.", Some(AgentModel::ClaudeOpus.full_label())),
                ("No activity.", None),
            ]
        );
        let source_log = open_chat_log(&store.log_path(source)).unwrap().unwrap();
        assert!(
            loaded
                .messages
                .iter()
                .zip(&source_log.messages)
                .all(|(copy, original)| copy.item_id != original.item_id),
            "every copied line has an identity of its own in the duplicate"
        );
    }

    #[test]
    fn notice_deltas_grow_one_system_progress_line_without_rewriting_it() {
        let item = progress_item(Some(AgentModel::ClaudeOpus), "stream");
        let mut messages = Vec::new();
        assert!(apply_transcript_record(
            &mut messages,
            &TranscriptRecord::NoticeDelta {
                item: item.clone(),
                text: "First".to_owned(),
                at_unix_ms: Some(12),
            }
        ));
        assert!(apply_transcript_record(
            &mut messages,
            &TranscriptRecord::NoticeDelta {
                item: item.clone(),
                text: " second".to_owned(),
                at_unix_ms: Some(13),
            }
        ));
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].speaker, Speaker::System);
        assert_eq!(messages[0].text, "First second");
        assert_eq!(messages[0].at_unix_ms, Some(12));
        assert!(!transcript_record_changes(
            &messages,
            &TranscriptRecord::NoticeDelta {
                item,
                text: String::new(),
                at_unix_ms: Some(14),
            }
        ));
    }

    #[test]
    fn a_duplicate_carries_streamed_progress_lines_with_their_model() {
        let (_temporary, store) = test_chat_store();
        let source = "0123456789abcdef0123456789abcdef";
        let destination = "fedcba9876543210fedcba9876543210";
        let streamed = progress_item(Some(AgentModel::ClaudeOpus), "stream");
        let mut source_recorder = store
            .create_recorder(&test_created_record_for_agent(
                source,
                1,
                ChatAgent::chosen(AgentModel::ClaudeOpus),
            ))
            .unwrap();
        for (item, text, at) in [
            (streamed.clone(), "Reading", Some(8)),
            (streamed.clone(), " the file.", None),
        ] {
            source_recorder
                .record(&TranscriptRecord::NoticeDelta {
                    item,
                    text: text.to_owned(),
                    at_unix_ms: at,
                })
                .unwrap();
        }
        drop(source_recorder);

        let mut recorder = store
            .create_recorder(&test_created_record(destination, 9))
            .unwrap();
        record_duplicated_log(
            &store.log_path(source),
            &mut recorder,
            Path::new("/attachments/source"),
            Path::new("/attachments/destination"),
            destination,
        )
        .unwrap();
        drop(recorder);

        let loaded = open_chat_log(&store.log_path(destination))
            .unwrap()
            .unwrap();
        assert_eq!(loaded.agent, ChatAgent::chosen(AgentModel::CodexSol));
        assert_eq!(loaded.messages.len(), 1);
        assert!(crate::is_progress_line(&loaded.messages[0]));
        assert_eq!(loaded.messages[0].text, "Reading the file.");
        assert_eq!(loaded.messages[0].at_unix_ms, Some(8));
        let source_log = open_chat_log(&store.log_path(source)).unwrap().unwrap();
        assert_ne!(loaded.messages[0].item_id, source_log.messages[0].item_id);
        assert_eq!(
            progress_item_model(loaded.messages[0].item_id.as_deref().unwrap()),
            Some(AgentModel::ClaudeOpus)
        );
    }

    /// Guards that consecutive identical poll-retry failures collapse into one counted message
    /// (both live and on replay) while any intervening record ends the run.
    #[test]
    fn a_repeated_failure_collapses_into_one_counted_message() {
        let failure = |text: &str| TranscriptRecord::Failure {
            text: text.to_owned(),
            at_unix_ms: Some(7),
        };
        let mut messages = Vec::new();
        for _ in 0..3 {
            assert!(apply_transcript_record(
                &mut messages,
                &failure("slot taken")
            ));
        }
        assert_eq!(messages.len(), 1, "one refusal, however often it repeated");
        assert_eq!(messages[0].text, "slot taken (repeated 3 times)");
        assert_eq!(
            messages[0].at_unix_ms,
            Some(7),
            "the run keeps the moment it began"
        );

        assert!(apply_transcript_record(
            &mut messages,
            &failure("different")
        ));
        assert!(apply_transcript_record(
            &mut messages,
            &failure("slot taken")
        ));
        assert_eq!(
            messages
                .iter()
                .map(|message| &message.text)
                .collect::<Vec<_>>(),
            ["slot taken (repeated 3 times)", "different", "slot taken"],
            "a different failure starts its own message, and an interleaved \
             repeat counts from its own start"
        );

        assert!(apply_transcript_record(
            &mut messages,
            &TranscriptRecord::System {
                text: "restarted".to_owned(),
                at_unix_ms: None,
            }
        ));
        assert!(apply_transcript_record(
            &mut messages,
            &failure("slot taken")
        ));
        assert_eq!(
            messages.last().map(|message| message.text.as_str()),
            Some("slot taken"),
            "any record in between ends the run"
        );
    }
}
