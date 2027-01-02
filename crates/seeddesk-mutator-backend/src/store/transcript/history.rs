//! Disposable navigation metadata and a bounded text window. Only the
//! filesystem worker owns an index while it is being built or extended.

use super::record::{reduce_transcript, retained_transcript_item, TranscriptProjection};
use super::{parse_chat_log_header, TranscriptRecord};
use crate::{AgentModel, ChatMessage, Speaker};
use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::{File, OpenOptions},
    io::{Read, Seek, SeekFrom},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};

pub const HISTORY_WINDOW_BYTES: usize = 1024 * 1024;
pub const HISTORY_PORTION_BYTES: usize = 64 * 1024;
const WINDOW_MESSAGES: usize = 64;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HistoryAnchor {
    pub message: usize,
    pub byte: usize,
}

/// A recent row resolves by its durable item, or by its occurrence among
/// identical legacy rows. The index still stores their first-record offsets.
#[derive(Clone, Debug)]
pub struct HistoryTarget {
    speaker: Speaker,
    item: Option<String>,
    at: Option<u64>,
    fingerprint: [u8; 32],
    matching_after: usize,
    truncated: bool,
}

impl HistoryTarget {
    pub fn in_messages(messages: &[ChatMessage], rank: usize, truncated: bool) -> Option<Self> {
        let message = messages.get(rank)?;
        let fingerprint = if message.speaker == Speaker::Failure && !truncated {
            FailureIdentity::new(&message.text).base
        } else {
            Sha256::digest(message.text.as_bytes()).into()
        };
        let matching_after = messages[rank + 1..]
            .iter()
            .filter(|row| {
                row.speaker == message.speaker
                    && row.item_id.is_none()
                    && row.at_unix_ms == message.at_unix_ms
                    && (if message.speaker == Speaker::Failure && !truncated {
                        FailureIdentity::new(&row.text).base == fingerprint
                    } else {
                        row.text == message.text
                    })
            })
            .count();
        Some(Self {
            speaker: message.speaker,
            item: message.item_id.clone(),
            at: message.at_unix_ms,
            fingerprint,
            matching_after,
            truncated,
        })
    }
}

#[derive(Clone, Debug)]
struct FailureIdentity {
    base: [u8; 32],
    rendered: [u8; 32],
    repeats: u64,
}

impl FailureIdentity {
    fn new(text: &str) -> Self {
        let rendered = Sha256::digest(text.as_bytes()).into();
        let collapsed = text.rsplit_once(" (repeated ").and_then(|(base, count)| {
            count
                .strip_suffix(" times)")?
                .parse::<u64>()
                .ok()
                .map(|count| (base, count))
        });
        let (base, repeats) = collapsed.map_or((rendered, 1), |(base, count)| {
            (Sha256::digest(base.as_bytes()).into(), count)
        });
        Self {
            base,
            rendered,
            repeats,
        }
    }

    fn repeat(&mut self, text: &str) -> bool {
        let hash: [u8; 32] = Sha256::digest(text.as_bytes()).into();
        if hash == self.rendered {
            // A record may itself contain the former collapsed sentence.
            // That is the new base, exactly as failure_repeat_count sees it.
            self.base = hash;
            self.repeats = 1;
        } else if hash != self.base {
            return false;
        }
        self.repeats = self.repeats.saturating_add(1);
        let mut rendered = Sha256::new();
        rendered.update(text.as_bytes());
        rendered.update(format!(" (repeated {} times)", self.repeats).as_bytes());
        self.rendered = rendered.finalize().into();
        true
    }
}

const CORRUPT_HISTORY: &str =
    "Stored chat history is unreadable here; later entries are not shown.";

fn retained_fingerprint(text: &str, suffix: &str) -> [u8; 32] {
    let mut hash = Sha256::new();
    let length = text.len().saturating_add(suffix.len());
    let mut skip = if length > crate::MAX_RETAINED_MESSAGE_BYTES {
        hash.update(b"[earlier text retained in durable history]\n");
        length.saturating_sub(crate::MAX_RETAINED_MESSAGE_BYTES.saturating_sub(48))
    } else {
        0
    };
    for part in [text, suffix] {
        if skip >= part.len() {
            skip -= part.len();
            continue;
        }
        while !part.is_char_boundary(skip) {
            skip += 1;
        }
        hash.update(&part.as_bytes()[skip..]);
        skip = 0;
    }
    hash.finalize().into()
}

#[derive(Clone, Debug)]
struct HistoryMessage {
    first: u64,
    last: u64,
    speaker: Speaker,
    model: Option<AgentModel>,
    at: Option<u64>,
    bytes: usize,
    failure: Option<FailureIdentity>,
    legacy_fingerprint: [u8; 32],
    retained_fingerprint: [u8; 32],
}

/// Metadata grows with distinct durable messages, never with their text or
/// the number of deltas. Its ordinal is independent of live retention counts.
#[derive(Debug, Default)]
pub struct HistoryIndex {
    pub identity: String,
    pub device: u64,
    pub inode: u64,
    pub horizon: u64,
    pub source_len: u64,
    pub corrupt_at: Option<u64>,
    messages: Vec<HistoryMessage>,
    items: HashMap<String, usize>,
    offset: u64,
    offset_end: u64,
    pub navigation: Option<std::sync::Arc<dyn std::any::Any + Send + Sync>>,
}

impl Drop for HistoryIndex {
    fn drop(&mut self) {
        // An index can name millions of rows. Reclaiming those allocations
        // belongs off the window thread just as building them does.
        if std::thread::current().name() == Some("mutator-history-window") {
            return;
        }
        if self.messages.is_empty() && self.items.is_empty() {
            return;
        }
        let messages = std::mem::take(&mut self.messages);
        let items = std::mem::take(&mut self.items);
        if let Err(error) = std::thread::Builder::new()
            .name("mutator-history-release".to_owned())
            .spawn(move || drop((messages, items)))
        {
            let _ = crate::diagnostic_line(format!(
                "mutator_history_release_start_failed reason={error}\n"
            ));
        }
    }
}

fn item_key(item: &str, speaker: Speaker) -> String {
    format!("{speaker:?}:{}", retained_transcript_item(item, speaker))
}

impl HistoryIndex {
    pub fn first_user_ordinal(&self) -> Option<usize> {
        self.messages
            .iter()
            .position(|row| row.speaker == Speaker::User)
    }

    pub fn geometry_stamp(&self, ordinal: usize) -> (u64, usize) {
        let row = &self.messages[ordinal];
        (row.last, row.bytes)
    }

    pub fn len(&self) -> usize {
        self.messages.len()
    }

    pub fn is_empty(&self) -> bool {
        self.messages.is_empty()
    }

    fn target_anchor(&self, target: &HistoryTarget) -> Option<usize> {
        if let Some(item) = &target.item {
            return self.items.get(&item_key(item, target.speaker)).copied();
        }
        self.messages
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, row)| {
                row.speaker == target.speaker
                    && row.at == target.at
                    && (if target.truncated {
                        row.retained_fingerprint == target.fingerprint
                    } else if target.speaker == Speaker::Failure {
                        row.failure
                            .as_ref()
                            .is_some_and(|failure| failure.base == target.fingerprint)
                    } else {
                        row.legacy_fingerprint == target.fingerprint
                    })
            })
            .nth(target.matching_after)
            .map(|(ordinal, _)| ordinal)
    }

    fn destination(&self, offset: u64, record: &TranscriptRecord) -> Option<usize> {
        let keyed = match record {
            TranscriptRecord::User {
                item: Some(item), ..
            } => Some((item, Speaker::User)),
            TranscriptRecord::Instruction {
                item: Some(item), ..
            } => Some((item, Speaker::Instruction)),
            TranscriptRecord::Delta { item, .. } | TranscriptRecord::Final { item, .. } => {
                Some((item, Speaker::Agent))
            }
            TranscriptRecord::Notice { item, .. }
            | TranscriptRecord::NoticeUpdate { item, .. }
            | TranscriptRecord::NoticeDelta { item, .. } => Some((item, Speaker::System)),
            _ => None,
        };
        if let Some((item, speaker)) = keyed {
            return self.position(item, speaker);
        }
        let index = self
            .messages
            .partition_point(|message| message.first <= offset)
            .checked_sub(1)?;
        let message = &self.messages[index];
        (message.first == offset || (message.speaker == Speaker::Failure && offset <= message.last))
            .then_some(index)
    }
}

impl TranscriptProjection for HistoryIndex {
    fn position(&self, item: &str, speaker: Speaker) -> Option<usize> {
        self.items.get(&item_key(item, speaker)).copied()
    }
    fn push(
        &mut self,
        speaker: Speaker,
        item: Option<&str>,
        text: &str,
        model: Option<AgentModel>,
        at: Option<u64>,
    ) -> Result<()> {
        self.messages
            .try_reserve(1)
            .context("reserve history message metadata")?;
        let item = item.map(|item| retained_transcript_item(item, speaker));
        if let Some(item) = &item {
            self.items
                .try_reserve(1)
                .context("reserve history identity lookup")?;
            self.items
                .insert(item_key(item, speaker), self.messages.len());
        }
        self.messages.push(HistoryMessage {
            first: self.offset,
            last: self.offset_end,
            speaker,
            model,
            at,
            bytes: text.len(),
            failure: (speaker == Speaker::Failure).then(|| FailureIdentity::new(text)),
            retained_fingerprint: retained_fingerprint(text, ""),
            legacy_fingerprint: if item.is_none() {
                Sha256::digest(text.as_bytes()).into()
            } else {
                [0; 32]
            },
        });
        Ok(())
    }
    fn append(&mut self, index: usize, text: &str) -> Result<bool> {
        let message = &mut self.messages[index];
        message.bytes = message
            .bytes
            .checked_add(text.len())
            .context("history message length exhausted this machine's address space")?;
        message.last = self.offset_end;
        Ok(!text.is_empty())
    }
    fn replace(&mut self, index: usize, text: &str) -> Result<bool> {
        self.messages[index].bytes = text.len();
        self.messages[index].last = self.offset_end;
        Ok(true)
    }
    fn coalesce_failure(&mut self, text: &str) -> Result<bool> {
        let Some(last) = self.messages.last_mut() else {
            return Ok(false);
        };
        let Some(failure) = last.failure.as_mut() else {
            return Ok(false);
        };
        if !failure.repeat(text) {
            return Ok(false);
        }
        last.last = self.offset_end;
        last.legacy_fingerprint = failure.rendered;
        last.retained_fingerprint =
            retained_fingerprint(text, &format!(" (repeated {} times)", failure.repeats));
        last.bytes = text
            .len()
            .checked_add(format!(" (repeated {} times)", failure.repeats).len())
            .context("history failure length exhausted this machine's address space")?;
        Ok(true)
    }
    fn stamp_models(&mut self, model: AgentModel) {
        for message in &mut self.messages {
            if message.speaker == Speaker::Agent && message.model.is_none() {
                message.model = Some(model);
            }
        }
    }
}

#[derive(Debug)]
pub struct HistoryWindow {
    pub base: usize,
    pub messages: Vec<ChatMessage>,
    /// Original UTF-8 byte ranges, one per materialized message.
    pub portions: Vec<std::ops::Range<usize>>,
    pub lengths: Vec<usize>,
    pub total: usize,
    pub device: u64,
    pub inode: u64,
    pub horizon: u64,
    pub anchor: HistoryAnchor,
    pub corrupt_at: Option<u64>,
    #[cfg(any(test, feature = "test-support"))]
    pub read_horizon: u64,
}

impl HistoryWindow {
    pub fn contains(&self, anchor: HistoryAnchor) -> bool {
        anchor
            .message
            .checked_sub(self.base)
            .and_then(|index| self.portions.get(index))
            .is_some_and(|range| {
                anchor.byte >= range.start
                    && (anchor.byte < range.end || (range.is_empty() && anchor.byte == range.start))
            })
    }

    pub fn next(&self) -> Option<HistoryAnchor> {
        let index = self.messages.len().checked_sub(1)?;
        let range = &self.portions[index];
        if range.end < self.lengths[index] {
            Some(HistoryAnchor {
                message: self.base + index,
                byte: range.end,
            })
        } else if self.base + index + 1 < self.total {
            Some(HistoryAnchor {
                message: self.base + index + 1,
                byte: 0,
            })
        } else {
            None
        }
    }

    pub fn previous(&self) -> Option<HistoryAnchor> {
        let first = self.portions.first()?;
        if first.start > 0 {
            Some(HistoryAnchor {
                message: self.base,
                byte: first.start.saturating_sub(1),
            })
        } else {
            self.base.checked_sub(1).map(|message| HistoryAnchor {
                message,
                byte: usize::MAX,
            })
        }
    }
}

struct WindowProjection {
    base: usize,
    ranges: Vec<std::ops::Range<usize>>,
    requested_ranges: Vec<std::ops::Range<usize>>,
    messages: Vec<ChatMessage>,
    lengths: Vec<usize>,
    failures: Vec<Option<FailureIdentity>>,
    items: HashMap<String, usize>,
}

fn append_portion(
    target: &mut String,
    text: &str,
    text_start: usize,
    requested: &std::ops::Range<usize>,
    wanted: &mut std::ops::Range<usize>,
) -> Result<()> {
    let start = requested.start.saturating_sub(text_start).min(text.len());
    let end = requested.end.saturating_sub(text_start).min(text.len());
    let mut start = start.min(end);
    let mut end = end;
    while start > 0 && !text.is_char_boundary(start) {
        start -= 1;
    }
    while end > start && !text.is_char_boundary(end) {
        end -= 1;
    }
    if requested.start >= text_start && requested.start < text_start + text.len() {
        wanted.start = text_start + start;
    }
    if requested.end >= text_start && requested.end <= text_start + text.len() {
        wanted.end = text_start + end;
    }
    target
        .try_reserve(end - start)
        .context("reserve the requested history text portion")?;
    target.push_str(&text[start..end]);
    Ok(())
}

impl TranscriptProjection for WindowProjection {
    fn position(&self, item: &str, speaker: Speaker) -> Option<usize> {
        self.items.get(&item_key(item, speaker)).copied()
    }
    fn push(
        &mut self,
        speaker: Speaker,
        item: Option<&str>,
        text: &str,
        model: Option<AgentModel>,
        at: Option<u64>,
    ) -> Result<()> {
        let index = self.messages.len();
        ensure!(
            index < self.ranges.len(),
            "history window record order changed"
        );
        let mut portion = String::new();
        append_portion(
            &mut portion,
            text,
            0,
            &self.requested_ranges[index],
            &mut self.ranges[index],
        )?;
        self.messages
            .try_reserve(1)
            .context("reserve history window message")?;
        self.lengths
            .try_reserve(1)
            .context("reserve history window lengths")?;
        self.failures
            .try_reserve(1)
            .context("reserve history failure metadata")?;
        let item = item.map(|item| retained_transcript_item(item, speaker));
        if let Some(item) = &item {
            self.items
                .try_reserve(1)
                .context("reserve history window identities")?;
            self.items.insert(item_key(item, speaker), index);
        }
        self.messages.push(ChatMessage {
            speaker,
            item_id: item,
            text: portion,
            model,
            at_unix_ms: at,
        });
        self.lengths.push(text.len());
        self.failures
            .push((speaker == Speaker::Failure).then(|| FailureIdentity::new(text)));
        Ok(())
    }
    fn append(&mut self, index: usize, text: &str) -> Result<bool> {
        append_portion(
            &mut self.messages[index].text,
            text,
            self.lengths[index],
            &self.requested_ranges[index],
            &mut self.ranges[index],
        )?;
        self.lengths[index] = self.lengths[index]
            .checked_add(text.len())
            .context("history message length exhausted this machine's address space")?;
        Ok(!text.is_empty())
    }
    fn replace(&mut self, index: usize, text: &str) -> Result<bool> {
        self.messages[index].text.clear();
        self.ranges[index] = self.requested_ranges[index].clone();
        append_portion(
            &mut self.messages[index].text,
            text,
            0,
            &self.requested_ranges[index],
            &mut self.ranges[index],
        )?;
        self.lengths[index] = text.len();
        Ok(true)
    }
    fn coalesce_failure(&mut self, text: &str) -> Result<bool> {
        let Some(index) = self.messages.len().checked_sub(1) else {
            return Ok(false);
        };
        let Some(failure) = self.failures[index].as_mut() else {
            return Ok(false);
        };
        if !failure.repeat(text) {
            return Ok(false);
        }
        let suffix = format!(" (repeated {} times)", failure.repeats);
        self.messages[index].text.clear();
        self.ranges[index] = self.requested_ranges[index].clone();
        append_portion(
            &mut self.messages[index].text,
            text,
            0,
            &self.requested_ranges[index],
            &mut self.ranges[index],
        )?;
        append_portion(
            &mut self.messages[index].text,
            &suffix,
            text.len(),
            &self.requested_ranges[index],
            &mut self.ranges[index],
        )?;
        self.lengths[index] = text.len() + suffix.len();
        Ok(true)
    }
    fn stamp_models(&mut self, model: AgentModel) {
        self.messages.stamp_models(model);
    }
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static HISTORY_RECORDS_PARSED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(any(test, feature = "test-support"))]
pub fn history_records_parsed_for_test() -> usize {
    HISTORY_RECORDS_PARSED.get()
}

pub fn history_index_source_is_current(index: &HistoryIndex, path: &Path) -> Result<bool> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
        .context("open cached durable history")?;
    let metadata = file
        .metadata()
        .context("read cached durable history metadata")?;
    Ok(metadata.is_file()
        && metadata.uid() == unsafe { libc::geteuid() }
        && index.device == metadata.dev()
        && index.inode == metadata.ino()
        && index.source_len == metadata.len())
}

/// Visit exactly the complete committed prefix captured by this descriptor.
/// A trailing partial record is retained on disk and is not indexed.
fn visit_records(
    file: &mut File,
    start: u64,
    limit: u64,
    is_current: &impl Fn() -> bool,
    mut visit: impl FnMut(u64, u64, TranscriptRecord) -> Result<()>,
) -> Result<(u64, Option<u64>)> {
    file.seek(SeekFrom::Start(start))
        .context("seek durable history")?;
    let mut remaining = limit.checked_sub(start).context("history became shorter")?;
    let mut pending = Vec::new();
    let mut offset = start;
    let mut complete = start;
    let mut chunk = [0_u8; 64 * 1024];
    while remaining > 0 {
        ensure!(is_current(), "history reader was released");
        let amount = usize::try_from(remaining.min(chunk.len() as u64))?;
        let count = file
            .read(&mut chunk[..amount])
            .context("read durable history")?;
        ensure!(count > 0, "durable history became shorter during its read");
        remaining -= count as u64;
        let mut begin = 0;
        while let Some(relative) = chunk[begin..count].iter().position(|byte| *byte == b'\n') {
            let end = begin + relative;
            pending
                .try_reserve(end - begin)
                .context("reserve durable history record")?;
            pending.extend_from_slice(&chunk[begin..end]);
            #[cfg(any(test, feature = "test-support"))]
            HISTORY_RECORDS_PARSED.set(HISTORY_RECORDS_PARSED.get() + 1);
            let record = match serde_json::from_slice(&pending) {
                Ok(record) => record,
                Err(_) => return Ok((complete, Some(offset))),
            };
            let next = offset + pending.len() as u64 + 1;
            visit(offset, next, record)?;
            offset = next;
            complete = offset;
            pending.clear();
            begin = end + 1;
        }
        pending
            .try_reserve(count - begin)
            .context("reserve durable history record suffix")?;
        pending.extend_from_slice(&chunk[begin..count]);
    }
    Ok((complete, None))
}

pub struct HistoryReadResult {
    pub index: Option<HistoryIndex>,
    pub outcome: Result<HistoryWindow>,
}

#[cfg(any(test, feature = "test-support"))]
pub fn read_history_window(
    path: &Path,
    identity: &str,
    cached: Option<HistoryIndex>,
    requested: HistoryAnchor,
    target: Option<&HistoryTarget>,
    is_current: impl Fn() -> bool,
) -> Result<(HistoryIndex, HistoryWindow)> {
    let result =
        read_history_window_retaining_index(path, identity, cached, requested, target, is_current);
    result.outcome.map(|window| {
        (
            result.index.expect("a history window has its index"),
            window,
        )
    })
}

pub fn read_history_window_retaining_index(
    path: &Path,
    identity: &str,
    cached: Option<HistoryIndex>,
    requested: HistoryAnchor,
    target: Option<&HistoryTarget>,
    is_current: impl Fn() -> bool,
) -> HistoryReadResult {
    let mut index = cached;
    let outcome = read_history_window_into(
        path, identity, &mut index, requested, target, true, is_current,
    );
    HistoryReadResult { index, outcome }
}

/// Measure one already-indexed prefix without chasing a concurrently growing
/// suffix. The next navigation refresh extends the index once, separately.
pub fn read_indexed_history_window(
    path: &Path,
    identity: &str,
    index: HistoryIndex,
    requested: HistoryAnchor,
    is_current: impl Fn() -> bool,
) -> HistoryReadResult {
    let mut index = Some(index);
    let outcome = read_history_window_into(
        path, identity, &mut index, requested, None, false, is_current,
    );
    HistoryReadResult { index, outcome }
}

#[allow(clippy::too_many_arguments)]
fn read_history_window_into(
    path: &Path,
    identity: &str,
    cached: &mut Option<HistoryIndex>,
    requested: HistoryAnchor,
    target: Option<&HistoryTarget>,
    refresh: bool,
    is_current: impl Fn() -> bool,
) -> Result<HistoryWindow> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
        .context("open durable history")?;
    let metadata = file.metadata().context("read durable history metadata")?;
    ensure!(
        metadata.is_file() && metadata.uid() == unsafe { libc::geteuid() },
        "durable history is not a regular file owned by this account"
    );
    *cached = Some(
        cached
            .take()
            .filter(|index| {
                index.identity == identity
                    && index.device == metadata.dev()
                    && index.inode == metadata.ino()
                    && index.source_len <= metadata.len()
                    && (index.corrupt_at.is_none() || index.source_len == metadata.len())
            })
            .unwrap_or_else(|| HistoryIndex {
                identity: identity.to_owned(),
                device: metadata.dev(),
                inode: metadata.ino(),
                horizon: 0,
                source_len: 0,
                corrupt_at: None,
                messages: Vec::new(),
                items: HashMap::new(),
                offset: 0,
                offset_end: 0,
                navigation: None,
            }),
    );
    let index = cached.as_mut().expect("history metadata was initialized");
    let start = index.horizon;
    if refresh && index.corrupt_at.is_none() && index.source_len != metadata.len() {
        let prefix = visit_records(
            &mut file,
            start,
            metadata.len(),
            &is_current,
            |offset, end, record| {
                if offset == 0 {
                    ensure!(
                        parse_chat_log_header(&record, path)?.uuid == identity,
                        "durable history belongs to another chat"
                    );
                }
                index.offset = offset;
                index.offset_end = end;
                reduce_transcript(index, &record)?;
                index.horizon = end;
                Ok(())
            },
        );
        let (horizon, corrupt_at) = match prefix {
            Ok(prefix) => prefix,
            Err(error) => {
                index.source_len = index.horizon;
                return Err(error);
            }
        };
        index.horizon = horizon;
        index.corrupt_at = corrupt_at;
        if let Some(offset) = corrupt_at.filter(|_| horizon > 0) {
            index.offset = offset;
            index.push(Speaker::System, None, CORRUPT_HISTORY, None, None)?;
        }
    }
    if refresh {
        index.source_len = metadata.len();
    }
    ensure!(
        index.horizon > 0,
        "durable history has no complete identity record"
    );
    let message = match target {
        Some(target) => index
            .target_anchor(target)
            .context("this recent row's durable identity could not be resolved")?,
        None => requested.message,
    }
    .min(index.len().saturating_sub(1));
    let byte = if requested.byte == usize::MAX {
        index
            .messages
            .get(message)
            .map_or(0, |row| row.bytes.saturating_sub(HISTORY_PORTION_BYTES))
    } else {
        requested.byte
    };
    let anchor = HistoryAnchor { message, byte };
    // Leave room before the target as well as after it. A wheel step can then
    // replace a page without replacing the message anchoring the viewport.
    // A large message before the target contributes its final portion only.
    let mut base = anchor.message;
    let mut preceding_bytes = 0_usize;
    if anchor.byte == 0 {
        while base > 0 && anchor.message - base < WINDOW_MESSAGES / 2 {
            let bytes = index.messages[base - 1].bytes.min(HISTORY_PORTION_BYTES);
            if preceding_bytes.saturating_add(bytes) > HISTORY_WINDOW_BYTES / 2 {
                break;
            }
            preceding_bytes += bytes;
            base -= 1;
            if index.messages[base].bytes > HISTORY_PORTION_BYTES {
                break;
            }
        }
    }
    let mut ranges = Vec::new();
    let mut used = 0;
    for (rank, message) in index
        .messages
        .iter()
        .skip(base)
        .take(WINDOW_MESSAGES)
        .enumerate()
    {
        let ordinal = base + rank;
        let byte = if ordinal < anchor.message {
            message.bytes.saturating_sub(HISTORY_PORTION_BYTES)
        } else if ordinal == anchor.message {
            if requested.byte == usize::MAX {
                anchor.byte.min(message.bytes)
            } else {
                let half = HISTORY_PORTION_BYTES / 2;
                // Reversible overlapping portions: going forward and back
                // selects the same source boundaries rather than drifting a
                // byte (and a wrapped row) on every pass.
                anchor
                    .byte
                    .min(message.bytes)
                    .div_ceil(half)
                    .saturating_mul(half)
                    .saturating_sub(half)
            }
        } else {
            0
        };
        let end = message
            .bytes
            .min(byte.saturating_add(HISTORY_PORTION_BYTES));
        // A UTF-8 character may start up to three bytes before the requested
        // byte. Reserve that widening before admitting any later message.
        let bytes = (end - byte).saturating_add(if byte == 0 { 0 } else { 3 });
        if !ranges.is_empty() && used + bytes > HISTORY_WINDOW_BYTES {
            break;
        }
        ranges
            .try_reserve(1)
            .context("reserve history window ranges")?;
        ranges.push(byte..end);
        used += bytes;
        // A partial message is the end of this window; its next portion is
        // reached before any later message, preserving conversation order.
        if end < message.bytes {
            break;
        }
    }
    let count = ranges.len();
    let mut requested_ranges = Vec::new();
    requested_ranges
        .try_reserve_exact(count)
        .context("reserve history portion requests")?;
    requested_ranges.extend(ranges.iter().cloned());
    let mut window = WindowProjection {
        base,
        ranges,
        requested_ranges,
        messages: Vec::new(),
        lengths: Vec::new(),
        failures: Vec::new(),
        items: HashMap::new(),
    };
    #[cfg(any(test, feature = "test-support"))]
    let mut read_horizon = 0;
    if count > 0 {
        let first = index.messages[base].first;
        let _prefix = visit_records(
            &mut file,
            first,
            index.messages[base..base + count]
                .iter()
                .map(|row| row.last)
                .max()
                .unwrap_or(first)
                .min(index.horizon),
            &is_current,
            |offset, _, record| {
                let apply = matches!(
                    record,
                    TranscriptRecord::Mixed { .. }
                        | TranscriptRecord::Solo { .. }
                        | TranscriptRecord::Retargeted { .. }
                ) || index
                    .destination(offset, &record)
                    .is_some_and(|destination| destination >= base && destination < base + count);
                if apply {
                    reduce_transcript(&mut window, &record)?;
                }
                Ok(())
            },
        )?;
        #[cfg(any(test, feature = "test-support"))]
        {
            read_horizon = _prefix.0;
        }
    }
    if index.corrupt_at.is_some() && base + count == index.len() {
        window.push(Speaker::System, None, CORRUPT_HISTORY, None, None)?;
    }
    ensure!(
        window.messages.len() == count,
        "durable history changed while its window was read"
    );
    for (message, metadata) in window
        .messages
        .iter_mut()
        .zip(&index.messages[base..base + count])
    {
        // A Mixed record before the selected interval also names these rows.
        message.model = metadata.model;
        message.at_unix_ms = metadata.at;
    }
    let mut lengths = Vec::new();
    lengths
        .try_reserve_exact(count)
        .context("reserve history window length metadata")?;
    lengths.extend(
        index.messages[base..base + count]
            .iter()
            .map(|message| message.bytes),
    );
    let window = HistoryWindow {
        base: window.base,
        portions: window.ranges,
        messages: window.messages,
        lengths,
        total: index.len(),
        device: index.device,
        inode: index.inode,
        horizon: index.horizon,
        anchor,
        corrupt_at: index.corrupt_at,
        #[cfg(any(test, feature = "test-support"))]
        read_horizon,
    };
    ensure!(
        window
            .messages
            .iter()
            .map(|message| message.text.len())
            .sum::<usize>()
            <= HISTORY_WINDOW_BYTES,
        "history text window exceeded its cache allowance"
    );
    // A replacement at the path cannot lend this inode's index to the next
    // navigation request. Frontend adoption repeats its own inode fence.
    let current = std::fs::metadata(path).context("recheck durable history identity")?;
    ensure!(
        current.dev() == index.device && current.ino() == index.inode,
        "durable history was replaced while it was read"
    );
    Ok(window)
}

#[cfg(test)]
#[path = "history_tests.rs"]
mod tests;
