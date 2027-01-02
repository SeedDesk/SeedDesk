use crate::{
    is_chat_identity, now_unix_ms, sync_directory, AgentModel, Backend, ChatStore, RecordedBackend,
    CHAT_LOG_SUFFIX,
};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, Write},
    mem,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::OnceLock,
};

/// Provider tool activity and bounded public subagent commentary beside a
/// chat's transcript. Older Mutators keep reading the conversation exactly
/// as before and ignore the optional commentary field.
pub const CHAT_ACTIVITY_SUFFIX: &str = ".activity.jsonl";
pub const CHAT_ACTIVITY_SCHEMA: u32 = 1;
pub const MAX_ACTIVITY_LOG_LINE_BYTES: usize = 32 * 1024;
pub const MAX_ACTIVITY_TAIL_READ_BYTES_PER_POLL: usize = 256 * 1024;
pub const MAX_ACTIVITY_TAIL_RECORDS_PER_POLL: usize = 256;
pub const MAX_RETAINED_ACTIVITIES: usize = 256;
const MAX_ACTIVITY_SUMMARY_BYTES: usize = 128;
const MAX_ACTIVITY_COMMAND_BYTES: usize = 4 * 1024;
const MAX_RETAINED_ACTIVITY_COMMAND_BYTES: usize = 32 * 1024;
const MAX_ACTIVITY_EVENTS_PER_FRAME: usize = 256;
const MAX_ACTIVITY_ARGUMENT_STRINGS: usize = 64;
const MAX_ACTIVITY_ARGUMENT_DEPTH: usize = 6;
const MAX_ACTIVITY_INSPECTED_STRING_BYTES: usize = 8 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivityStatus {
    Started,
    Completed,
    Failed,
    Interrupted,
    #[serde(other)]
    Unknown,
}

impl ActivityStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Started => "running",
            Self::Completed => "done",
            Self::Failed => "failed",
            Self::Interrupted => "interrupted",
            Self::Unknown => "updated",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivityCategory {
    Shell,
    Inspect,
    Search,
    Edit,
    Test,
    Web,
    Coordinate,
    Other,
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivityTargetScope {
    OwnChatHistory,
    SiblingChatHistory,
    SharedChatHistories,
    OwnChatWorktree,
    SiblingChatWorktree,
    SharedChatWorktrees,
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivityTarget {
    pub scope: ActivityTargetScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat: Option<String>,
}

/// One provider event. Optional descriptive fields let a terminal tool-result
/// update the matching start without repeating (or retaining) its arguments.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivityEvent {
    pub model: AgentModel,
    pub backend: RecordedBackend,
    pub turn: u64,
    /// A one-way digest of the provider's call identity. Provider identifiers
    /// can contain user text; the durable journal never stores them verbatim.
    pub call: String,
    pub status: ActivityStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<ActivityCategory>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// Bounded command for shell executions; unlike arbitrary tool arguments, this is useful
    /// evidence shown beside the call instead of reducing every execution to a generic label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub command_truncated: bool,
    /// The latest bounded public commentary from a Claude subagent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commentary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<ActivityTarget>,
    /// Encoded result size, not result content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_bytes: Option<u64>,
    /// Count of durable transcript messages when the call began; anchors activity between
    /// surrounding messages despite the activity journal being separate from the conversation log.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_transcript_ordinal: Option<usize>,
    pub at_unix_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ActivityRecord {
    Created {
        schema: u32,
        uuid: String,
        created_unix_ms: u64,
    },
    Event {
        #[serde(flatten)]
        event: ActivityEvent,
    },
}

/// The resolved, bounded projection the interface draws.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatActivity {
    pub model: AgentModel,
    pub backend: RecordedBackend,
    pub turn: u64,
    pub call: String,
    pub status: ActivityStatus,
    pub category: ActivityCategory,
    pub tool: String,
    pub summary: String,
    pub command: Option<String>,
    pub command_truncated: bool,
    pub commentary: Option<String>,
    pub target: Option<ActivityTarget>,
    pub result_bytes: Option<u64>,
    pub after_transcript_ordinal: Option<usize>,
    pub started_unix_ms: u64,
    pub updated_unix_ms: u64,
}

impl ChatActivity {
    /// The text the expanded activity exposes, before visual wrapping.
    pub fn search_text(&self) -> String {
        let mut text = format!(
            "{} · {} · {}",
            self.model.full_label(),
            self.summary,
            self.status.label()
        );
        if let Some(detail) = self.commentary.as_deref().or(self.command.as_deref()) {
            text.push('\n');
            text.push_str(detail);
        }
        text
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ActivityView {
    pub total: usize,
    pub retained: Vec<ChatActivity>,
}

impl ActivityView {
    pub fn retained_bytes(&self) -> usize {
        mem::size_of::<ChatActivity>()
            .saturating_mul(self.retained.capacity())
            .saturating_add(self.retained.iter().fold(0_usize, |bytes, activity| {
                bytes
                    .saturating_add(activity.call.capacity())
                    .saturating_add(activity.tool.capacity())
                    .saturating_add(activity.summary.capacity())
                    .saturating_add(activity.commentary.as_ref().map_or(0, String::capacity))
                    .saturating_add(
                        activity
                            .command
                            .as_ref()
                            .map_or(0, |command| command.capacity()),
                    )
                    .saturating_add(
                        activity
                            .target
                            .as_ref()
                            .and_then(|target| target.chat.as_ref())
                            .map_or(0, |chat| chat.capacity()),
                    )
            }))
    }

    pub fn apply(&mut self, event: &ActivityEvent) -> bool {
        if let Some(existing) = self.retained.iter_mut().find(|activity| {
            activity.model == event.model
                && activity.turn == event.turn
                && activity.call == event.call
        }) {
            let before = existing.clone();
            // Duplicate Started updates from Claude/ACP must not revert a completed call.
            if existing.status == ActivityStatus::Started || event.status != ActivityStatus::Started
            {
                existing.status = event.status;
            }
            existing.updated_unix_ms = existing.updated_unix_ms.max(event.at_unix_ms);
            if let Some(category) = event.category {
                existing.category = category;
            }
            if let Some(tool) = &event.tool {
                existing.tool.clone_from(tool);
            }
            if let Some(summary) = &event.summary {
                existing.summary.clone_from(summary);
            }
            if event.command.is_some() {
                existing.command.clone_from(&event.command);
                existing.command_truncated = event.command_truncated;
            }
            if event.commentary.is_some() {
                existing.commentary.clone_from(&event.commentary);
            }
            if event.target.is_some() {
                existing.target.clone_from(&event.target);
            }
            if event.result_bytes.is_some() {
                existing.result_bytes = event.result_bytes;
            }
            if existing.after_transcript_ordinal.is_none()
                && event.after_transcript_ordinal.is_some()
            {
                existing.after_transcript_ordinal = event.after_transcript_ordinal;
            }
            let changed = *existing != before;
            return self.trim_command_projection() || changed;
        }
        // Ignore late updates for calls evicted from the retained window so total is not inflated.
        if event.status != ActivityStatus::Started {
            return false;
        }
        self.total = self.total.saturating_add(1);
        self.retained.push(ChatActivity {
            model: event.model,
            backend: event.model.recorded_backend(),
            turn: event.turn,
            call: event.call.clone(),
            status: event.status,
            category: event.category.unwrap_or(ActivityCategory::Other),
            tool: event.tool.clone().unwrap_or_else(|| "tool".to_owned()),
            summary: event
                .summary
                .clone()
                .unwrap_or_else(|| "Using a provider tool".to_owned()),
            command: event.command.clone(),
            command_truncated: event.command_truncated,
            commentary: event.commentary.clone(),
            target: event.target.clone(),
            result_bytes: event.result_bytes,
            after_transcript_ordinal: event.after_transcript_ordinal,
            started_unix_ms: event.at_unix_ms,
            updated_unix_ms: event.at_unix_ms,
        });
        if self.retained.len() > MAX_RETAINED_ACTIVITIES {
            let excess = self.retained.len() - MAX_RETAINED_ACTIVITIES;
            self.retained.drain(..excess);
        }
        self.trim_command_projection();
        true
    }

    /// Commands and public commentary share a bound across the whole chat as
    /// well as per call. An old row keeps its normalized summary after its
    /// detail falls outside this window.
    fn trim_command_projection(&mut self) -> bool {
        let mut bytes = self.retained.iter().fold(0_usize, |bytes, activity| {
            bytes
                .saturating_add(activity.command.as_ref().map_or(0, String::len))
                .saturating_add(activity.commentary.as_ref().map_or(0, String::len))
        });
        let mut changed = false;
        for activity in &mut self.retained {
            if bytes <= MAX_RETAINED_ACTIVITY_COMMAND_BYTES {
                break;
            }
            if let Some(commentary) = activity.commentary.take() {
                bytes = bytes.saturating_sub(commentary.len());
                changed = true;
            }
            if let Some(command) = activity.command.take() {
                bytes = bytes.saturating_sub(command.len());
                activity.command_truncated = false;
                changed = true;
            }
        }
        changed
    }
}

#[derive(Debug)]
pub struct ActivityRecorder {
    pub path: PathBuf,
    file: File,
    poisoned: Option<String>,
}

impl ActivityRecorder {
    pub fn record(&mut self, event: &ActivityEvent) -> Result<()> {
        if let Some(problem) = &self.poisoned {
            bail!(
                "provider-activity recorder for {} must be reopened: {problem}",
                self.path.display()
            );
        }
        ensure!(
            valid_activity_event(event),
            "refusing an invalid provider activity record for {}",
            self.path.display()
        );
        let record = ActivityRecord::Event {
            event: event.clone(),
        };
        let mut line = serde_json::to_vec(&record)
            .with_context(|| format!("encode provider activity for {}", self.path.display()))?;
        ensure!(
            line.len() <= MAX_ACTIVITY_LOG_LINE_BYTES,
            "provider activity for {} exceeds its {} byte record limit",
            self.path.display(),
            MAX_ACTIVITY_LOG_LINE_BYTES
        );
        line.push(b'\n');
        let original_len = self
            .file
            .metadata()
            .with_context(|| format!("inspect provider activity log {}", self.path.display()))?
            .len();
        if let Err(error) = self.file.write_all(&line) {
            return match self.file.set_len(original_len) {
                Ok(()) => match self.file.sync_data() {
                    Ok(()) => Err(error).with_context(|| {
                        format!("append provider activity to {}", self.path.display())
                    }),
                    Err(sync_error) => {
                        let problem = format!(
                            "append failed ({error}); its rollback could not be synced ({sync_error})"
                        );
                        self.poisoned = Some(problem.clone());
                        bail!(
                            "append provider activity to {} failed: {problem}",
                            self.path.display()
                        )
                    }
                },
                Err(rollback) => {
                    let problem =
                        format!("append failed ({error}); its rollback failed ({rollback})");
                    self.poisoned = Some(problem.clone());
                    bail!(
                        "append provider activity to {} failed: {problem}",
                        self.path.display()
                    )
                }
            };
        }
        if let Err(error) = self.file.sync_data() {
            let problem = format!("sync of a complete visible activity record failed: {error}");
            self.poisoned = Some(problem);
            return Err(error)
                .with_context(|| format!("sync provider activity to {}", self.path.display()));
        }
        Ok(())
    }
}

/// Incremental reader for a journal which may not exist yet. Prepared chats
/// acquire the file only when a provider is about to start, so frontends keep
/// this dormant reader and discover that creation without relisting the chat.
#[derive(Debug)]
pub struct ActivityTail {
    pub path: PathBuf,
    device: Option<u64>,
    inode: Option<u64>,
    committed_position: u64,
    position: u64,
    pending: Vec<u8>,
    header_seen: bool,
    corrupt: bool,
}

impl ActivityTail {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            device: None,
            inode: None,
            committed_position: 0,
            position: 0,
            pending: Vec::new(),
            header_seen: false,
            corrupt: false,
        }
    }

    fn open_file(&mut self) -> Result<Option<File>> {
        let mut file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(&self.path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound && self.device.is_none() => {
                return Ok(None)
            }
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("open provider activity log {}", self.path.display()))
            }
        };
        let metadata = file
            .metadata()
            .with_context(|| format!("inspect provider activity log {}", self.path.display()))?;
        ensure!(
            metadata.is_file() && metadata.uid() == unsafe { libc::geteuid() },
            "provider activity log {} must be an owned regular file",
            self.path.display()
        );
        match (self.device, self.inode) {
            (None, None) => {
                self.device = Some(metadata.dev());
                self.inode = Some(metadata.ino());
            }
            (Some(device), Some(inode)) => ensure!(
                metadata.dev() == device && metadata.ino() == inode,
                "provider activity log {} was replaced",
                self.path.display()
            ),
            _ => unreachable!("activity tail records device and inode together"),
        }
        ensure!(
            metadata.len() >= self.committed_position,
            "provider activity log {} was truncated through a committed record",
            self.path.display()
        );
        if metadata.len() < self.position {
            self.position = self.committed_position;
            self.pending.clear();
        }
        if !self.pending.is_empty()
            && metadata.len()
                >= self
                    .committed_position
                    .saturating_add(self.pending.len() as u64)
        {
            let mut on_disk = vec![0_u8; self.pending.len()];
            let matches = file
                .seek(io::SeekFrom::Start(self.committed_position))
                .and_then(|_| file.read_exact(&mut on_disk))
                .is_ok()
                && on_disk == self.pending;
            if !matches {
                self.position = self.committed_position;
                self.pending.clear();
            }
        }
        Ok(Some(file))
    }

    pub fn take_complete_lines(
        &mut self,
        expected_identity: &str,
        pending_limit: usize,
    ) -> (Vec<ActivityEvent>, Option<String>) {
        if self.corrupt {
            return (Vec::new(), None);
        }
        let mut file = match self.open_file() {
            Ok(Some(file)) => file,
            Ok(None) => return (Vec::new(), None),
            Err(error) => {
                self.corrupt = true;
                return (
                    Vec::new(),
                    Some(format!("Activity history stopped being readable: {error}")),
                );
            }
        };
        if let Err(error) = file.seek(io::SeekFrom::Start(self.position)) {
            self.corrupt = true;
            return (
                Vec::new(),
                Some(format!("Activity history stopped being readable: {error}")),
            );
        }
        let file_len = match file.metadata() {
            Ok(metadata) => metadata.len(),
            Err(error) => {
                self.corrupt = true;
                return (
                    Vec::new(),
                    Some(format!("Activity history stopped being readable: {error}")),
                );
            }
        };
        let pending_limit = pending_limit.min(MAX_ACTIVITY_LOG_LINE_BYTES + 1);
        let mut events = Vec::new();
        let mut chunk = [0_u8; 64 * 1024];
        let mut remaining = MAX_ACTIVITY_TAIL_READ_BYTES_PER_POLL;
        loop {
            let mut consumed = 0;
            while events.len() < MAX_ACTIVITY_TAIL_RECORDS_PER_POLL {
                let Some(relative_newline) = self.pending[consumed..]
                    .iter()
                    .position(|byte| *byte == b'\n')
                else {
                    break;
                };
                let newline = consumed + relative_newline;
                if newline - consumed > MAX_ACTIVITY_LOG_LINE_BYTES {
                    self.corrupt = true;
                    self.pending.clear();
                    return (
                        events,
                        Some("Activity history contains an entry that is too large; later activity is hidden.".to_owned()),
                    );
                }
                let parsed =
                    serde_json::from_slice::<ActivityRecord>(&self.pending[consumed..newline]);
                match parsed {
                    Ok(ActivityRecord::Created { schema, uuid, .. }) if !self.header_seen => {
                        if schema != CHAT_ACTIVITY_SCHEMA || uuid != expected_identity {
                            self.corrupt = true;
                            self.pending.clear();
                            return (
                                events,
                                Some("Activity history has the wrong chat identity or an unsupported version.".to_owned()),
                            );
                        }
                        self.header_seen = true;
                    }
                    Ok(ActivityRecord::Event { event })
                        if self.header_seen && valid_activity_event(&event) =>
                    {
                        events.push(event)
                    }
                    Ok(_) => {
                        self.corrupt = true;
                        self.pending.clear();
                        return (
                            events,
                            Some("Activity history has an invalid record order; later activity is hidden.".to_owned()),
                        );
                    }
                    Err(_) => {
                        self.corrupt = true;
                        self.pending.clear();
                        return (
                            events,
                            Some(
                                "Activity history is damaged; later activity is hidden.".to_owned(),
                            ),
                        );
                    }
                }
                consumed = newline + 1;
            }
            if consumed > 0 {
                self.pending.drain(..consumed);
                self.committed_position = self
                    .committed_position
                    .saturating_add(u64::try_from(consumed).unwrap_or(u64::MAX));
            }
            if events.len() == MAX_ACTIVITY_TAIL_RECORDS_PER_POLL
                || self.pending.len() > MAX_ACTIVITY_LOG_LINE_BYTES
                || remaining == 0
            {
                break;
            }
            let requested = remaining
                .min(chunk.len())
                .min(pending_limit.saturating_sub(self.pending.len()))
                .min(usize::try_from(file_len.saturating_sub(self.position)).unwrap_or(usize::MAX));
            if requested == 0 || self.pending.try_reserve_exact(requested).is_err() {
                break;
            }
            match file.read(&mut chunk[..requested]) {
                Ok(0) => break,
                Ok(read) => {
                    self.pending.extend_from_slice(&chunk[..read]);
                    self.position = self.position.saturating_add(read as u64);
                    remaining -= read;
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => {
                    self.corrupt = true;
                    return (
                        events,
                        Some(format!("Activity history stopped being readable: {error}")),
                    );
                }
            }
        }
        if self.pending.len() > MAX_ACTIVITY_LOG_LINE_BYTES {
            self.corrupt = true;
            self.pending.clear();
            return (
                events,
                Some("Activity history contains an unfinished entry that is too large; later activity is hidden.".to_owned()),
            );
        }
        if self.pending.capacity() > 8 * 1024 && self.pending.len() < 4 * 1024 {
            let _ = crate::try_compact_bytes(&mut self.pending, 4 * 1024);
        }
        (events, None)
    }

    fn unread_bytes(&self) -> Result<u64> {
        match fs::metadata(&self.path) {
            Ok(metadata) => Ok(metadata.len().saturating_sub(self.position)),
            Err(error) if error.kind() == io::ErrorKind::NotFound && self.device.is_none() => Ok(0),
            Err(error) => Err(error.into()),
        }
    }

    pub fn retained_pending_bytes(&self) -> usize {
        self.pending.capacity()
    }

    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    pub fn defer_pending(&mut self) {
        self.position = self.committed_position;
        self.pending = Vec::new();
    }

    pub fn has_immediate_work(&self) -> bool {
        self.pending.contains(&b'\n') || self.unread_bytes().unwrap_or(0) > 0
    }
}

impl ChatStore {
    pub fn activity_path(&self, identity: &str) -> PathBuf {
        self.directory
            .join(format!("{identity}{CHAT_ACTIVITY_SUFFIX}"))
    }

    /// Open the exact auxiliary journal the owning host writes. Creation is
    /// complete and durable before a provider sandbox is assembled, so the
    /// read-only sibling mount cannot miss the first tool call.
    pub fn open_or_create_activity_recorder(
        &self,
        identity: &str,
    ) -> Result<(ActivityRecorder, ActivityView)> {
        ensure!(is_chat_identity(identity), "invalid activity chat identity");
        let path = self.activity_path(identity);
        let mut created = false;
        let mut file = match OpenOptions::new()
            .create_new(true)
            .read(true)
            .append(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(&path)
        {
            Ok(file) => {
                created = true;
                file
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => OpenOptions::new()
                .read(true)
                .append(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
                .open(&path)
                .with_context(|| format!("open provider activity log {}", path.display()))?,
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("create provider activity log {}", path.display()))
            }
        };
        let opened = file
            .metadata()
            .with_context(|| format!("inspect provider activity log {}", path.display()))?;
        ensure!(
            opened.is_file() && opened.uid() == unsafe { libc::geteuid() },
            "provider activity log {} must be an owned regular file",
            path.display()
        );
        if !created {
            recover_incomplete_activity_tail(&mut file, &path)?;
        }
        if created || file.metadata()?.len() == 0 {
            let header = ActivityRecord::Created {
                schema: CHAT_ACTIVITY_SCHEMA,
                uuid: identity.to_owned(),
                created_unix_ms: now_unix_ms(),
            };
            let mut line = serde_json::to_vec(&header).context("encode activity identity")?;
            line.push(b'\n');
            file.write_all(&line)
                .with_context(|| format!("write activity identity {}", path.display()))?;
            file.sync_all()
                .with_context(|| format!("sync activity identity {}", path.display()))?;
            sync_directory(&self.directory, "provider activity journal")?;
        }

        let mut tail = ActivityTail::new(path.clone());
        let mut view = ActivityView::default();
        loop {
            let (events, problem) =
                tail.take_complete_lines(identity, MAX_ACTIVITY_LOG_LINE_BYTES + 1);
            for event in &events {
                view.apply(event);
            }
            if let Some(problem) = problem {
                bail!("cannot resume provider activity for {identity}: {problem}");
            }
            if events.is_empty() && tail.unread_bytes()? == 0 {
                break;
            }
        }
        ensure!(
            tail.header_seen && tail.pending.is_empty(),
            "provider activity log {} has no complete identity boundary",
            path.display()
        );
        let named = fs::symlink_metadata(&path)
            .with_context(|| format!("reinspect provider activity log {}", path.display()))?;
        let final_metadata = file
            .metadata()
            .with_context(|| format!("reinspect provider activity log {}", path.display()))?;
        ensure!(
            named.is_file()
                && !named.file_type().is_symlink()
                && named.uid() == unsafe { libc::geteuid() }
                && named.dev() == opened.dev()
                && named.ino() == opened.ino()
                && final_metadata.len() == tail.committed_position,
            "provider activity log {} changed while it was validated",
            path.display()
        );
        file.seek(io::SeekFrom::End(0))?;
        file.sync_data()?;
        Ok((
            ActivityRecorder {
                path,
                file,
                poisoned: None,
            },
            view,
        ))
    }
}

fn recover_incomplete_activity_tail(file: &mut File, path: &Path) -> Result<()> {
    let len = file
        .metadata()
        .with_context(|| format!("inspect provider activity log {}", path.display()))?
        .len();
    if len == 0 {
        return Ok(());
    }
    file.seek(io::SeekFrom::End(-1))
        .with_context(|| format!("seek provider activity log {}", path.display()))?;
    let mut last = [0_u8; 1];
    file.read_exact(&mut last)
        .with_context(|| format!("read provider activity log {}", path.display()))?;
    if last[0] == b'\n' {
        return Ok(());
    }
    let search = len.min((MAX_ACTIVITY_LOG_LINE_BYTES + 1) as u64);
    let start = len - search;
    let mut cursor = len;
    let mut chunk = [0_u8; 8 * 1024];
    let committed = loop {
        if cursor == start {
            if start == 0 {
                file.set_len(0).with_context(|| {
                    format!("discard incomplete activity identity {}", path.display())
                })?;
                file.sync_data().with_context(|| {
                    format!("sync recovered activity identity {}", path.display())
                })?;
                return Ok(());
            }
            bail!(
                "provider activity log {} has an unfinished entry larger than its {} byte limit",
                path.display(),
                MAX_ACTIVITY_LOG_LINE_BYTES
            );
        }
        let read_start = cursor.saturating_sub(chunk.len() as u64).max(start);
        let read_len = usize::try_from(cursor - read_start)?;
        file.seek(io::SeekFrom::Start(read_start))
            .with_context(|| format!("seek provider activity log {}", path.display()))?;
        file.read_exact(&mut chunk[..read_len])
            .with_context(|| format!("read provider activity log {}", path.display()))?;
        if let Some(newline) = chunk[..read_len].iter().rposition(|byte| *byte == b'\n') {
            break read_start + newline as u64 + 1;
        }
        cursor = read_start;
    };
    file.set_len(committed)
        .with_context(|| format!("recover provider activity log {}", path.display()))?;
    file.sync_data()
        .with_context(|| format!("sync recovered activity log {}", path.display()))?;
    Ok(())
}

pub fn provider_activity_events(
    model: AgentModel,
    turn: u64,
    own_chat: &str,
    message: &Value,
) -> Vec<ActivityEvent> {
    match model.backend() {
        Some(Backend::Codex) => codex_activity_events(model, turn, own_chat, message),
        Some(Backend::Claude) => claude_activity_events(model, turn, own_chat, message),
        Some(Backend::Gemini) => acp_activity_events(model, turn, own_chat, message),
        Some(Backend::Pi) => Vec::new(),
        None => Vec::new(),
    }
}

fn codex_activity_events(
    model: AgentModel,
    turn: u64,
    own_chat: &str,
    message: &Value,
) -> Vec<ActivityEvent> {
    let Some(method @ ("item/started" | "item/completed")) =
        message.get("method").and_then(Value::as_str)
    else {
        return Vec::new();
    };
    let Some(item) = message.pointer("/params/item") else {
        return Vec::new();
    };
    let Some(kind) = item.get("type").and_then(Value::as_str) else {
        return Vec::new();
    };
    let Some(call_id) = item.get("id").and_then(Value::as_str) else {
        return Vec::new();
    };
    let (arguments, command, category) = match kind {
        "commandExecution" => {
            let command = item.get("command").and_then(Value::as_str);
            (
                item.get("command"),
                command,
                classify_command(command.unwrap_or("")),
            )
        }
        "fileChange" => (item.get("changes"), None, ActivityCategory::Edit),
        "mcpToolCall" => {
            let tool = item.get("tool").and_then(Value::as_str).unwrap_or("tool");
            let arguments = item.get("arguments");
            (
                arguments,
                shell_command_argument(tool, arguments),
                classify_tool(tool),
            )
        }
        "dynamicToolCall" => {
            let tool = item.get("tool").and_then(Value::as_str).unwrap_or("tool");
            let arguments = item.get("arguments");
            (
                arguments,
                shell_command_argument(tool, arguments),
                classify_tool(tool),
            )
        }
        "collabAgentToolCall" => (item.get("tool"), None, ActivityCategory::Coordinate),
        "webSearch" => (item.get("query"), None, ActivityCategory::Web),
        "imageView" => (item.get("path"), None, ActivityCategory::Inspect),
        "imageGeneration" => (None, None, ActivityCategory::Other),
        _ => return Vec::new(),
    };
    let status = if method == "item/started" {
        ActivityStatus::Started
    } else {
        terminal_status(item)
    };
    let result_bytes = (method == "item/completed")
        .then(|| {
            ["aggregatedOutput", "result", "error"]
                .into_iter()
                .filter_map(|field| item.get(field))
                .map(encoded_size)
                .sum::<u64>()
        })
        .filter(|bytes| *bytes > 0);
    vec![described_event(
        model,
        turn,
        own_chat,
        call_id,
        status,
        ToolDescription {
            category,
            arguments,
            command,
        },
        result_bytes,
    )]
}

fn claude_activity_events(
    model: AgentModel,
    turn: u64,
    own_chat: &str,
    message: &Value,
) -> Vec<ActivityEvent> {
    let mut events = Vec::new();
    if message.get("type").and_then(Value::as_str) == Some("assistant") {
        if let Some(parent) = message.get("parent_tool_use_id").and_then(Value::as_str) {
            // Update the launching tool's row instead of adding a speech
            // bubble (or another row) for every child message. Thinking and
            // tool results remain excluded; only public text is retained.
            let mut text = String::new();
            for block in message
                .pointer("/message/content")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if block.get("type").and_then(Value::as_str) != Some("text") {
                    continue;
                }
                if let Some(part) = block.get("text").and_then(Value::as_str) {
                    if !text.is_empty() {
                        text.push('\n');
                    }
                    // Retain enough bytes beyond the ceiling to include one
                    // complete UTF-8 character, so shortening remains visible.
                    text.push_str(inspected_prefix(part, MAX_ACTIVITY_COMMAND_BYTES + 4));
                    if text.len() > MAX_ACTIVITY_COMMAND_BYTES {
                        break;
                    }
                }
            }
            if !text.is_empty() {
                let mut event = described_event(
                    model,
                    turn,
                    own_chat,
                    parent,
                    ActivityStatus::Started,
                    ToolDescription {
                        category: ActivityCategory::Coordinate,
                        arguments: None,
                        command: None,
                    },
                    None,
                );
                event.commentary = bounded_activity_command(Some(&text)).0;
                events.push(event);
            }
        }
    }
    if message.get("type").and_then(Value::as_str) == Some("stream_event")
        && message.pointer("/event/type").and_then(Value::as_str) == Some("content_block_start")
    {
        if let Some(block) = message.pointer("/event/content_block") {
            if block.get("type").and_then(Value::as_str) == Some("tool_use") {
                if let (Some(id), Some(name)) = (
                    block.get("id").and_then(Value::as_str),
                    block.get("name").and_then(Value::as_str),
                ) {
                    events.push(described_event(
                        model,
                        turn,
                        own_chat,
                        id,
                        ActivityStatus::Started,
                        ToolDescription {
                            category: classify_tool(name),
                            arguments: block.get("input"),
                            command: shell_command_argument(name, block.get("input")),
                        },
                        None,
                    ));
                }
            }
        }
    }
    if matches!(
        message.get("type").and_then(Value::as_str),
        Some("assistant")
    ) {
        for block in message
            .pointer("/message/content")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if events.len() >= MAX_ACTIVITY_EVENTS_PER_FRAME {
                break;
            }
            if block.get("type").and_then(Value::as_str) != Some("tool_use") {
                continue;
            }
            if let (Some(id), Some(name)) = (
                block.get("id").and_then(Value::as_str),
                block.get("name").and_then(Value::as_str),
            ) {
                events.push(described_event(
                    model,
                    turn,
                    own_chat,
                    id,
                    ActivityStatus::Started,
                    ToolDescription {
                        category: classify_tool(name),
                        arguments: block.get("input"),
                        command: shell_command_argument(name, block.get("input")),
                    },
                    None,
                ));
            }
        }
    }
    if message.get("type").and_then(Value::as_str) == Some("user") {
        for block in message
            .pointer("/message/content")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if events.len() >= MAX_ACTIVITY_EVENTS_PER_FRAME {
                break;
            }
            if block.get("type").and_then(Value::as_str) != Some("tool_result") {
                continue;
            }
            if let Some(id) = block.get("tool_use_id").and_then(Value::as_str) {
                events.push(ActivityEvent {
                    model,
                    backend: model.recorded_backend(),
                    turn,
                    call: call_digest(model.recorded_backend(), id),
                    status: if block.get("is_error").and_then(Value::as_bool) == Some(true) {
                        ActivityStatus::Failed
                    } else {
                        ActivityStatus::Completed
                    },
                    category: None,
                    tool: None,
                    summary: None,
                    command: None,
                    command_truncated: false,
                    commentary: None,
                    target: None,
                    result_bytes: block.get("content").map(encoded_size),
                    after_transcript_ordinal: None,
                    at_unix_ms: now_unix_ms(),
                });
            }
        }
    }
    events
}

fn acp_activity_events(
    model: AgentModel,
    turn: u64,
    own_chat: &str,
    message: &Value,
) -> Vec<ActivityEvent> {
    if message.get("method").and_then(Value::as_str) != Some("session/update") {
        return Vec::new();
    }
    let Some(update) = message.pointer("/params/update") else {
        return Vec::new();
    };
    let Some(kind @ ("tool_call" | "tool_call_update")) =
        update.get("sessionUpdate").and_then(Value::as_str)
    else {
        return Vec::new();
    };
    let Some(id) = update
        .get("toolCallId")
        .or_else(|| update.get("tool_call_id"))
        .and_then(Value::as_str)
    else {
        return Vec::new();
    };
    let declared_kind = update.get("kind").and_then(Value::as_str);
    let acp_kind = declared_kind.unwrap_or("tool");
    let title = update.get("title").and_then(Value::as_str);
    let arguments = update
        .get("rawInput")
        .or_else(|| update.get("raw_input"))
        .or_else(|| update.get("locations"));
    let command = shell_command_argument(acp_kind, arguments);
    let category = match acp_kind {
        "read" => ActivityCategory::Inspect,
        "search" if title.is_some_and(|t| classify_tool(t) == ActivityCategory::Web) => {
            ActivityCategory::Web
        }
        "search" => ActivityCategory::Search,
        "edit" | "delete" | "move" => ActivityCategory::Edit,
        "execute" => command
            .map(classify_command)
            .unwrap_or(ActivityCategory::Shell),
        "fetch" => ActivityCategory::Web,
        "think" => ActivityCategory::Other,
        _ => title
            .map(classify_tool)
            .unwrap_or_else(|| classify_tool(acp_kind)),
    };
    let status = match update.get("status").and_then(Value::as_str) {
        Some("completed" | "done" | "success") => ActivityStatus::Completed,
        Some("failed" | "error" | "cancelled" | "rejected") => ActivityStatus::Failed,
        Some("pending" | "in_progress" | "running") | None if kind == "tool_call" => {
            ActivityStatus::Started
        }
        _ => ActivityStatus::Started,
    };
    let result = update
        .get("rawOutput")
        .or_else(|| update.get("raw_output"))
        .or_else(|| update.get("content"));
    vec![described_event(
        model,
        turn,
        own_chat,
        id,
        status,
        ToolDescription {
            category,
            arguments,
            command,
        },
        result.map(encoded_size),
    )]
}

fn terminal_status(item: &Value) -> ActivityStatus {
    match item.get("status").and_then(Value::as_str) {
        Some("failed" | "error" | "cancelled" | "declined" | "rejected") => ActivityStatus::Failed,
        _ if item.get("error").is_some_and(|error| !error.is_null()) => ActivityStatus::Failed,
        _ => ActivityStatus::Completed,
    }
}

struct ToolDescription<'a> {
    category: ActivityCategory,
    arguments: Option<&'a Value>,
    command: Option<&'a str>,
}

fn described_event(
    model: AgentModel,
    turn: u64,
    own_chat: &str,
    call_id: &str,
    status: ActivityStatus,
    description: ToolDescription<'_>,
    result_bytes: Option<u64>,
) -> ActivityEvent {
    let target = description
        .arguments
        .and_then(|arguments| classify_target(arguments, own_chat));
    let summary = target
        .as_ref()
        .map(target_summary)
        .unwrap_or_else(|| category_summary(description.category).to_owned());
    let (command, command_truncated) = bounded_activity_command(description.command);
    ActivityEvent {
        model,
        backend: model.recorded_backend(),
        turn,
        call: call_digest(model.recorded_backend(), call_id),
        status,
        category: Some(description.category),
        tool: Some(normalized_tool_label(description.category).to_owned()),
        summary: Some(summary),
        command,
        command_truncated,
        commentary: None,
        target,
        result_bytes,
        after_transcript_ordinal: None,
        at_unix_ms: now_unix_ms(),
    }
}

fn call_digest(backend: RecordedBackend, call_id: &str) -> String {
    let mut hash = Sha256::new();
    hash.update(b"seeddesk-mutator-provider-activity-call-v1\0");
    // Keyed with ephemeral process randomness to block dictionary recovery of low-entropy call IDs;
    // replacement hosts interrupt prior calls first.
    hash.update(activity_call_key());
    hash.update(b"\0");
    hash.update(backend.diagnostic_name().as_bytes());
    hash.update(b"\0");
    hash.update(call_id.as_bytes());
    let digest = hash.finalize();
    let mut text = String::with_capacity(32);
    for byte in digest.iter().take(16) {
        use std::fmt::Write as _;
        let _ = write!(&mut text, "{byte:02x}");
    }
    text
}

fn activity_call_key() -> &'static [u8; 32] {
    static KEY: OnceLock<[u8; 32]> = OnceLock::new();
    KEY.get_or_init(|| {
        let mut key = [0_u8; 32];
        key[..16].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
        key[16..].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
        key
    })
}

fn encoded_size(value: &Value) -> u64 {
    struct Counter(u64);
    impl Write for Counter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0 = self.0.saturating_add(bytes.len() as u64);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut counter = Counter(0);
    serde_json::to_writer(&mut counter, value).map_or(0, |_| counter.0)
}

fn valid_activity_event(event: &ActivityEvent) -> bool {
    if event.backend != event.model.recorded_backend()
        || event.call.len() != 32
        || !event
            .call
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return false;
    }
    if let Some(tool) = &event.tool {
        let Some(category) = event.category else {
            return false;
        };
        if tool != normalized_tool_label(category) {
            return false;
        }
    }
    if let Some(target) = &event.target {
        if target
            .chat
            .as_deref()
            .is_some_and(|chat| !is_chat_identity(chat))
        {
            return false;
        }
    }
    if let Some(summary) = &event.summary {
        let Some(category) = event.category else {
            return false;
        };
        if summary.len() > MAX_ACTIVITY_SUMMARY_BYTES || summary.chars().any(char::is_control) {
            return false;
        }
        let expected = event
            .target
            .as_ref()
            .map(target_summary)
            .unwrap_or_else(|| category_summary(category).to_owned());
        if summary != &expected {
            return false;
        }
    }
    if event.command_truncated
        && !event.command.as_deref().is_some_and(|command| {
            command.ends_with('…')
                && command.len() <= MAX_ACTIVITY_COMMAND_BYTES
                && command.len() >= '…'.len_utf8()
        })
    {
        return false;
    }
    if let Some(command) = &event.command {
        if command.len() > MAX_ACTIVITY_COMMAND_BYTES
            || command
                .chars()
                .any(|character| character != '\n' && character != '\t' && character.is_control())
        {
            return false;
        }
    } else if event.command_truncated {
        return false;
    }
    if let Some(commentary) = &event.commentary {
        if event.backend != RecordedBackend::Claude
            || event.category != Some(ActivityCategory::Coordinate)
            || commentary.len() > MAX_ACTIVITY_COMMAND_BYTES
            || commentary
                .chars()
                .any(|character| character != '\n' && character != '\t' && character.is_control())
        {
            return false;
        }
    }
    if event.status == ActivityStatus::Started {
        event.category.is_some() && event.tool.is_some() && event.summary.is_some()
    } else {
        true
    }
}

fn inspected_prefix(text: &str, limit: usize) -> &str {
    if text.len() <= limit {
        return text;
    }
    let mut end = limit;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// Extracts a command only from the conventional command-bearing field of a shell-classified tool;
/// arbitrary payloads (search queries, patches, paths, MCP) must never be logged as command text.
fn shell_command_argument<'a>(tool: &str, arguments: Option<&'a Value>) -> Option<&'a str> {
    if classify_tool(tool) != ActivityCategory::Shell {
        return None;
    }
    let arguments = arguments?;
    arguments.as_str().or_else(|| {
        ["command", "cmd", "script", "CommandLine"]
            .into_iter()
            .find_map(|field| arguments.get(field).and_then(Value::as_str))
    })
}

/// Preserves commands verbatim (including newlines and tabs) apart from unrenderable control
/// characters and the size ceiling; truncated commands store an inline ellipsis so readers know the
/// report is incomplete.
fn bounded_activity_command(command: Option<&str>) -> (Option<String>, bool) {
    let Some(command) = command else {
        return (None, false);
    };
    let normalized = command
        .chars()
        .map(|character| {
            if character == '\n' || character == '\t' || !character.is_control() {
                character
            } else {
                '\u{fffd}'
            }
        })
        .collect::<String>();
    let truncated = normalized.len() > MAX_ACTIVITY_COMMAND_BYTES;
    let limit = if truncated {
        MAX_ACTIVITY_COMMAND_BYTES.saturating_sub('…'.len_utf8())
    } else {
        MAX_ACTIVITY_COMMAND_BYTES
    };
    let prefix = inspected_prefix(&normalized, limit);
    let mut retained = String::with_capacity(prefix.len() + usize::from(truncated) * 3);
    retained.push_str(prefix);
    if truncated {
        retained.push('…');
    }
    (Some(retained), truncated)
}

fn classify_tool(tool: &str) -> ActivityCategory {
    let lower = inspected_prefix(tool, 256).to_ascii_lowercase();
    if lower.contains("apply_patch") || lower.contains("edit") || lower.contains("write") {
        ActivityCategory::Edit
    } else if lower.contains("exec") || lower.contains("shell") || lower.contains("bash") {
        ActivityCategory::Shell
    } else if lower.contains("web") || lower.contains("fetch") {
        ActivityCategory::Web
    } else if lower.contains("search") || lower.contains("find") || lower == "rg" {
        ActivityCategory::Search
    } else if lower.contains("read") || lower.contains("view") || lower.contains("open") {
        ActivityCategory::Inspect
    } else if lower.contains("agent") || lower.contains("task") {
        ActivityCategory::Coordinate
    } else {
        ActivityCategory::Other
    }
}

fn classify_command(command: &str) -> ActivityCategory {
    let command = inspected_prefix(command.trim_start(), MAX_ACTIVITY_INSPECTED_STRING_BYTES)
        .to_ascii_lowercase();
    if command.contains("apply_patch") || command.starts_with("git apply") {
        ActivityCategory::Edit
    } else if command.contains("cargo test")
        || command.contains("pytest")
        || command.starts_with("make test")
        || command.contains(" make test")
        || command.contains("cargo fmt")
        || command.contains("cargo clippy")
        || command.starts_with("make check")
    {
        ActivityCategory::Test
    } else if command.starts_with("rg ")
        || command.contains(" rg ")
        || command.starts_with("grep ")
        || command.starts_with("find ")
    {
        ActivityCategory::Search
    } else if command.starts_with("git diff")
        || command.starts_with("git status")
        || command.starts_with("git show")
        || command.starts_with("sed ")
        || command.starts_with("head ")
        || command.starts_with("tail ")
        || command.starts_with("cat ")
    {
        ActivityCategory::Inspect
    } else {
        ActivityCategory::Shell
    }
}

fn category_summary(category: ActivityCategory) -> &'static str {
    match category {
        ActivityCategory::Shell => "Running a shell command",
        ActivityCategory::Inspect => "Inspecting source",
        ActivityCategory::Search => "Searching source",
        ActivityCategory::Edit => "Editing files",
        ActivityCategory::Test => "Checking the work",
        ActivityCategory::Web => "Searching the web",
        ActivityCategory::Coordinate => "Coordinating agent work",
        ActivityCategory::Other | ActivityCategory::Unknown => "Using a provider tool",
    }
}

fn normalized_tool_label(category: ActivityCategory) -> &'static str {
    match category {
        ActivityCategory::Shell => "shell",
        ActivityCategory::Inspect => "inspect",
        ActivityCategory::Search => "search",
        ActivityCategory::Edit => "edit",
        ActivityCategory::Test => "test",
        ActivityCategory::Web => "web",
        ActivityCategory::Coordinate => "coordinate",
        ActivityCategory::Other | ActivityCategory::Unknown => "tool",
    }
}

fn classify_target(value: &Value, own_chat: &str) -> Option<ActivityTarget> {
    let mut strings = Vec::new();
    collect_argument_strings(value, 0, &mut strings);
    for text in strings {
        let lower = text.to_ascii_lowercase();
        let history = lower.contains("seeddesk_mutator_chat_logs")
            || lower.contains("mutator-chat")
            || lower.contains(CHAT_ACTIVITY_SUFFIX);
        let worktree = lower.contains("seeddesk_mutator_worktrees")
            || lower.contains(".seeddesk-mutator-worktrees");
        if !history && !worktree {
            continue;
        }
        let chat = find_chat_identity(text, history, worktree);
        let own = chat.as_deref() == Some(own_chat);
        let scope = match (history, worktree, chat.is_some(), own) {
            (true, _, true, true) => ActivityTargetScope::OwnChatHistory,
            (true, _, true, false) => ActivityTargetScope::SiblingChatHistory,
            (true, _, false, _) => ActivityTargetScope::SharedChatHistories,
            (_, true, true, true) => ActivityTargetScope::OwnChatWorktree,
            (_, true, true, false) => ActivityTargetScope::SiblingChatWorktree,
            (_, true, false, _) => ActivityTargetScope::SharedChatWorktrees,
            _ => continue,
        };
        return Some(ActivityTarget { scope, chat });
    }
    None
}

fn collect_argument_strings<'a>(value: &'a Value, depth: usize, strings: &mut Vec<&'a str>) {
    if depth > MAX_ACTIVITY_ARGUMENT_DEPTH || strings.len() >= MAX_ACTIVITY_ARGUMENT_STRINGS {
        return;
    }
    match value {
        Value::String(text) => {
            strings.push(inspected_prefix(text, MAX_ACTIVITY_INSPECTED_STRING_BYTES));
        }
        Value::Array(values) => {
            for value in values {
                collect_argument_strings(value, depth + 1, strings);
                if strings.len() >= MAX_ACTIVITY_ARGUMENT_STRINGS {
                    break;
                }
            }
        }
        Value::Object(values) => {
            for value in values.values() {
                collect_argument_strings(value, depth + 1, strings);
                if strings.len() >= MAX_ACTIVITY_ARGUMENT_STRINGS {
                    break;
                }
            }
        }
        _ => {}
    }
}

fn find_chat_identity(text: &str, history: bool, worktree: bool) -> Option<String> {
    let bytes = text.as_bytes();
    bytes.windows(32).enumerate().find_map(|(start, window)| {
        let end = start + window.len();
        let is_hex = |byte: u8| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte);
        (window.iter().copied().all(is_hex)
            && start
                .checked_sub(1)
                .is_none_or(|before| !is_hex(bytes[before]))
            && bytes.get(end).is_none_or(|after| !is_hex(*after))
            && ((history && is_chat_history_path_identity(text, start, end))
                || (worktree && is_chat_worktree_path_identity(text, start, end))))
        .then(|| String::from_utf8_lossy(window).into_owned())
    })
}

/// Retains a chat identity only when it matches the exact durable filename shape in the same shell
/// word as the chat-history root, so unrelated hex tokens in commands are never made durable.
fn is_chat_history_path_identity(text: &str, start: usize, end: usize) -> bool {
    let suffix = &text[end..];
    // A chat's retained gate output sits beside its transcript under the same
    // root, named `<chat>.gate-<attempt>.log`.
    if !suffix.starts_with(CHAT_LOG_SUFFIX)
        && !suffix.starts_with(CHAT_ACTIVITY_SUFFIX)
        && !suffix.starts_with(".gate-")
    {
        return false;
    }
    let token_start = activity_path_token_start(text.as_bytes(), start);
    let prefix = &text[token_start..start];
    let lower = prefix.to_ascii_lowercase();
    let named_from_root =
        lower.contains("seeddesk_mutator_chat_logs") || lower.contains("mutator-chat");
    let filename_boundary = prefix.ends_with('/') || lower.ends_with("source-chat-");
    named_from_root && filename_boundary
}

/// Worktrees have a repository-owned `chat-<number>-<identity>` leaf. Require
/// both that leaf and the shared-worktree root in the same shell word, so an
/// unrelated token cannot be promoted to a chat identity by another argument.
fn is_chat_worktree_path_identity(text: &str, start: usize, end: usize) -> bool {
    let bytes = text.as_bytes();
    if !bytes.get(end).is_none_or(|after| {
        after.is_ascii_whitespace()
            || matches!(*after, b'/' | b'\'' | b'"' | b';' | b'|' | b'&' | b')')
    }) {
        return false;
    }
    let token_start = activity_path_token_start(bytes, start);
    let prefix = &text[token_start..start];
    let lower = prefix.to_ascii_lowercase();
    if !lower.contains("seeddesk_mutator_worktrees")
        && !lower.contains(".seeddesk-mutator-worktrees")
    {
        return false;
    }
    let component = prefix.rsplit('/').next().unwrap_or(prefix);
    let Some(number) = component
        .strip_prefix("chat-")
        .and_then(|component| component.strip_suffix('-'))
    else {
        return false;
    };
    !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
}

fn activity_path_token_start(bytes: &[u8], before: usize) -> usize {
    bytes[..before]
        .iter()
        .rposition(|byte| {
            byte.is_ascii_whitespace() || matches!(*byte, b';' | b'|' | b'&' | b'<' | b'>')
        })
        .map_or(0, |boundary| boundary + 1)
}

fn target_summary(target: &ActivityTarget) -> String {
    let short = target
        .chat
        .as_deref()
        .map(|chat| &chat[..chat.len().min(8)]);
    match target.scope {
        ActivityTargetScope::OwnChatHistory => "Inspecting this chat's history".to_owned(),
        ActivityTargetScope::SiblingChatHistory => short.map_or_else(
            || "Inspecting a sibling chat's history".to_owned(),
            |chat| format!("Inspecting sibling chat {chat}'s history"),
        ),
        ActivityTargetScope::SharedChatHistories => "Inspecting shared chat histories".to_owned(),
        ActivityTargetScope::OwnChatWorktree => "Inspecting this chat's worktree".to_owned(),
        ActivityTargetScope::SiblingChatWorktree => short.map_or_else(
            || "Inspecting a sibling chat's worktree".to_owned(),
            |chat| format!("Inspecting sibling chat {chat}'s worktree"),
        ),
        ActivityTargetScope::SharedChatWorktrees => "Inspecting shared chat worktrees".to_owned(),
        ActivityTargetScope::Unknown => "Inspecting shared chat data".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::*;
    use serde_json::json;

    const OWN: &str = "11111111111111111111111111111111";
    const SIBLING: &str = "22222222222222222222222222222222";

    #[test]
    fn codex_activity_keeps_the_bounded_command_but_not_its_output_or_identity() {
        let command_marker = "command-the-reader-needs";
        let output_secret = "do-not-store-this-output";
        let event = provider_activity_events(
            AgentModel::CodexSol,
            7,
            OWN,
            &json!({
                "method": "item/completed",
                "params": {"item": {
                    "type": "commandExecution",
                    "id": "provider-call-carrying-private-text",
                    "command": format!("printf %s {command_marker}"),
                    "status": "completed",
                    "aggregatedOutput": output_secret
                }}
            }),
        );
        assert_eq!(event.len(), 1);
        let encoded = serde_json::to_string(&event).unwrap();
        assert!(encoded.contains(command_marker));
        assert!(!encoded.contains(output_secret));
        assert!(!encoded.contains("provider-call"));
        assert_eq!(event[0].summary.as_deref(), Some("Running a shell command"));
        assert_eq!(
            event[0].command.as_deref(),
            Some("printf %s command-the-reader-needs")
        );
        assert_eq!(event[0].result_bytes, Some(output_secret.len() as u64 + 2));

        let private_tool = "do-not-store-this-tool-name";
        let dynamic = provider_activity_events(
            AgentModel::CodexSol,
            7,
            OWN,
            &json!({"method":"item/started","params":{"item":{
                "type":"dynamicToolCall","id":"dynamic-1",
                "tool":format!("private-{private_tool}-tool"),"arguments":{}
            }}}),
        );
        assert_eq!(dynamic.len(), 1);
        let encoded = serde_json::to_string(&dynamic).unwrap();
        assert!(!encoded.contains(private_tool));
        assert_eq!(dynamic[0].tool.as_deref(), Some("tool"));
    }

    #[test]
    fn every_provider_reports_sibling_history_and_only_commands_keep_their_paths() {
        let path = format!("/state/mutator-chat/{SIBLING}.jsonl");
        let fixtures = [
            (
                AgentModel::CodexSol,
                json!({"method":"item/started","params":{"item":{
                    "type":"commandExecution","id":"c1","command":format!("sed -n 1p {path}")
                }}}),
            ),
            (
                AgentModel::ClaudeOpus,
                json!({"type":"assistant","message":{"content":[{
                    "type":"tool_use","id":"c2","name":"Read","input":{"file_path":path}
                }]}}),
            ),
            (
                AgentModel::GeminiNeon,
                json!({"method":"session/update","params":{"update":{
                    "sessionUpdate":"tool_call","toolCallId":"c3","kind":"read",
                    "rawInput":{"path":path}
                }}}),
            ),
        ];
        for (model, fixture) in fixtures {
            let events = provider_activity_events(model, 1, OWN, &fixture);
            assert_eq!(events.len(), 1, "{model:?}");
            assert_eq!(
                events[0].target.as_ref().map(|target| target.scope),
                Some(ActivityTargetScope::SiblingChatHistory)
            );
            assert_eq!(
                events[0].summary.as_deref(),
                Some("Inspecting sibling chat 22222222's history")
            );
            let encoded = serde_json::to_string(&events).unwrap();
            if model == AgentModel::CodexSol {
                assert!(
                    encoded.contains("/state/"),
                    "the executed command stays visible"
                );
            } else {
                assert!(
                    !encoded.contains("/state/"),
                    "ordinary read arguments remain summarized"
                );
            }
        }
    }

    #[test]
    fn a_commit_oid_beside_the_shared_root_is_not_a_sibling_chat_identity() {
        let target = classify_target(
            &json!({
                "command": format!(
                    "git -C $SEEDDESK_MUTATOR_WORKTREES show {}",
                    "a".repeat(40)
                )
            }),
            OWN,
        )
        .unwrap();
        assert_eq!(target.scope, ActivityTargetScope::SharedChatWorktrees);
        assert!(target.chat.is_none());
    }

    #[test]
    fn a_sibling_chats_retained_gate_output_is_read_as_that_chats_history() {
        let attempt = "3".repeat(32);
        let target = classify_target(
            &json!({
                "command": format!(
                    "grep -n 'error\\[' $SEEDDESK_MUTATOR_CHAT_LOGS/{SIBLING}.gate-{attempt}.log"
                )
            }),
            OWN,
        )
        .unwrap();
        assert_eq!(target.scope, ActivityTargetScope::SiblingChatHistory);
        assert_eq!(target.chat.as_deref(), Some(SIBLING));
        // The attempt identity is not a chat, and a survey of every chat's
        // logs names none.
        let survey = classify_target(
            &json!({"command": "grep -l 'did not pass' $SEEDDESK_MUTATOR_CHAT_LOGS/*.gate-*.log"}),
            OWN,
        )
        .unwrap();
        assert_eq!(survey.scope, ActivityTargetScope::SharedChatHistories);
        assert!(survey.chat.is_none());
    }

    #[test]
    fn a_repository_worktree_leaf_identifies_the_sibling_chat() {
        let target = classify_target(
            &json!({
                "path": format!(
                    "/state/.seeddesk-mutator-worktrees/SeedDesk/chat-3-{SIBLING}/src/main.rs"
                )
            }),
            OWN,
        )
        .unwrap();
        assert_eq!(target.scope, ActivityTargetScope::SiblingChatWorktree);
        assert_eq!(target.chat.as_deref(), Some(SIBLING));
    }

    #[test]
    fn an_unrelated_hexadecimal_filename_is_not_retained_as_a_chat_identity() {
        let secret = "abcdefabcdefabcdefabcdefabcdefab";
        let target = classify_target(
            &json!({
                "command": format!(
                    "ls $SEEDDESK_MUTATOR_CHAT_LOGS && cat /tmp/{secret}.jsonl"
                )
            }),
            OWN,
        )
        .unwrap();
        assert_eq!(target.scope, ActivityTargetScope::SharedChatHistories);
        assert!(target.chat.is_none());
        assert!(!serde_json::to_string(&target).unwrap().contains(secret));
    }

    #[test]
    fn claude_subagent_commentary_updates_one_bounded_durable_activity() {
        let (_temporary, repository) = test_repository();
        let store = ChatStore::open(&repository).unwrap();
        let (mut recorder, mut view) = store.open_or_create_activity_recorder(OWN).unwrap();
        for text in [
            "I'll read the brief.".to_owned(),
            "é".repeat(MAX_ACTIVITY_COMMAND_BYTES),
        ] {
            let events = provider_activity_events(
                AgentModel::ClaudeOpus,
                1,
                OWN,
                &json!({"type": "assistant", "parent_tool_use_id": "child",
                "message": {"id": "message", "content": [
                    {"type": "thinking", "thinking": "private reasoning"},
                    {"type": "text", "text": text}
                ]}}),
            );
            assert_eq!(events.len(), 1);
            recorder.record(&events[0]).unwrap();
            view.apply(&events[0]);
        }
        assert_eq!(view.total, 1);
        let text = view.retained[0].commentary.as_ref().unwrap();
        assert!(text.len() <= MAX_ACTIVITY_COMMAND_BYTES);
        assert!(text.ends_with('…'));
        assert!(view.retained[0].command.is_none());
        assert!(!fs::read_to_string(&recorder.path)
            .unwrap()
            .contains("private reasoning"));
        drop(recorder);
        let (_recorder, restored) = store.open_or_create_activity_recorder(OWN).unwrap();
        assert_eq!(restored, view);

        for child in 0..MAX_RETAINED_ACTIVITIES {
            let events = provider_activity_events(
                AgentModel::ClaudeOpus,
                1,
                OWN,
                &json!({"type": "assistant", "parent_tool_use_id": format!("child-{child}"),
                    "message": {"content": [{"type": "text", "text": "x".repeat(MAX_ACTIVITY_COMMAND_BYTES)}]}}),
            );
            view.apply(&events[0]);
        }
        assert!(
            view.retained
                .iter()
                .map(|activity| activity.commentary.as_ref().map_or(0, String::len))
                .sum::<usize>()
                <= MAX_RETAINED_ACTIVITY_COMMAND_BYTES
        );
    }

    #[test]
    fn claude_result_updates_the_matching_start_without_losing_description() {
        let start = provider_activity_events(
            AgentModel::ClaudeOpus,
            3,
            OWN,
            &json!({"type":"assistant","message":{"content":[{
                "type":"tool_use","id":"same","name":"Bash","input":{"command":"git status"}
            }]}}),
        );
        let finish = provider_activity_events(
            AgentModel::ClaudeOpus,
            3,
            OWN,
            &json!({"type":"user","message":{"content":[{
                "type":"tool_result","tool_use_id":"same","content":"large output"
            }]}}),
        );
        let mut view = ActivityView::default();
        view.apply(&start[0]);
        view.apply(&finish[0]);
        view.apply(&start[0]);
        assert_eq!(view.total, 1);
        assert_eq!(view.retained[0].summary, "Running a shell command");
        assert_eq!(view.retained[0].command.as_deref(), Some("git status"));
        assert_eq!(view.retained[0].status, ActivityStatus::Completed);
    }

    #[test]
    fn every_provider_keeps_the_command_its_shell_execution_reports() {
        let fixtures = [
            (
                AgentModel::CodexSol,
                json!({"method":"item/started","params":{"item":{
                    "type":"commandExecution","id":"codex-command","command":"make check"
                }}}),
            ),
            (
                AgentModel::ClaudeOpus,
                json!({"type":"assistant","message":{"content":[{
                    "type":"tool_use","id":"claude-command","name":"Bash",
                    "input":{"command":"make check"}
                }]}}),
            ),
            (
                AgentModel::GeminiNeon,
                json!({"method":"session/update","params":{"update":{
                    "sessionUpdate":"tool_call","toolCallId":"gemini-command",
                    "kind":"execute","rawInput":{"command":"make check"}
                }}}),
            ),
        ];
        for (model, fixture) in fixtures {
            let events = provider_activity_events(model, 1, OWN, &fixture);
            assert_eq!(events.len(), 1, "{model:?}");
            assert_eq!(
                events[0].command.as_deref(),
                Some("make check"),
                "{model:?}"
            );
            assert!(!events[0].command_truncated, "{model:?}");
        }
    }

    #[test]
    fn an_oversized_command_is_visibly_shortened_inside_the_record_bound() {
        let command = "x".repeat(MAX_ACTIVITY_COMMAND_BYTES + 100);
        let events = provider_activity_events(
            AgentModel::CodexSol,
            1,
            OWN,
            &json!({"method":"item/started","params":{"item":{
                "type":"commandExecution","id":"long-command","command":command
            }}}),
        );
        let retained = events[0].command.as_deref().unwrap();
        assert!(events[0].command_truncated);
        assert!(retained.ends_with('…'));
        assert!(retained.len() <= MAX_ACTIVITY_COMMAND_BYTES);
        assert!(valid_activity_event(&events[0]));
        assert!(
            serde_json::to_vec(&ActivityRecord::Event {
                event: events[0].clone()
            })
            .unwrap()
            .len()
                <= MAX_ACTIVITY_LOG_LINE_BYTES
        );
    }

    #[test]
    fn the_projection_keeps_new_commands_within_one_aggregate_bound() {
        let command = "x".repeat(MAX_ACTIVITY_COMMAND_BYTES);
        let mut view = ActivityView::default();
        for call in 0..10 {
            let event = described_event(
                AgentModel::ClaudeOpus,
                1,
                OWN,
                &format!("command-{call}"),
                ActivityStatus::Started,
                ToolDescription {
                    category: ActivityCategory::Shell,
                    arguments: None,
                    command: Some(&command),
                },
                None,
            );
            view.apply(&event);
        }
        let retained = view
            .retained
            .iter()
            .filter_map(|activity| activity.command.as_ref())
            .map(String::len)
            .sum::<usize>();
        assert!(retained <= MAX_RETAINED_ACTIVITY_COMMAND_BYTES);
        assert!(view.retained.first().unwrap().command.is_none());
        assert!(view.retained.last().unwrap().command.is_some());
    }

    #[test]
    fn a_late_terminal_update_for_an_evicted_call_does_not_add_a_call() {
        let mut view = ActivityView::default();
        for serial in 0..=MAX_RETAINED_ACTIVITIES {
            let event = described_event(
                AgentModel::CodexSol,
                1,
                OWN,
                &format!("call-{serial}"),
                ActivityStatus::Started,
                ToolDescription {
                    category: ActivityCategory::Shell,
                    arguments: None,
                    command: None,
                },
                None,
            );
            assert!(view.apply(&event));
        }
        let total = view.total;
        let terminal = ActivityEvent {
            model: AgentModel::CodexSol,
            backend: RecordedBackend::Codex,
            turn: 1,
            call: call_digest(RecordedBackend::Codex, "call-0"),
            status: ActivityStatus::Completed,
            category: None,
            tool: None,
            summary: None,
            command: None,
            command_truncated: false,
            commentary: None,
            target: None,
            result_bytes: Some(1),
            after_transcript_ordinal: None,
            at_unix_ms: now_unix_ms(),
        };
        assert!(!view.apply(&terminal));
        assert_eq!(view.total, total);
        assert_eq!(view.retained.len(), MAX_RETAINED_ACTIVITIES);
    }

    #[test]
    fn one_provider_frame_cannot_expand_into_unbounded_activity() {
        let blocks = (0..(MAX_ACTIVITY_EVENTS_PER_FRAME + 20))
            .map(|serial| {
                json!({
                    "type": "tool_use",
                    "id": format!("call-{serial}"),
                    "name": "Read",
                    "input": {"path": "src/main.rs"}
                })
            })
            .collect::<Vec<_>>();
        let events = provider_activity_events(
            AgentModel::ClaudeOpus,
            1,
            OWN,
            &json!({"type":"assistant","message":{"content":blocks}}),
        );
        assert_eq!(events.len(), MAX_ACTIVITY_EVENTS_PER_FRAME);
    }

    #[test]
    fn activity_journal_round_trips_and_recovers_an_incomplete_tail() {
        let (_temporary, repository) = test_repository();
        let store = ChatStore::open(&repository).unwrap();
        let (mut recorder, initial) = store.open_or_create_activity_recorder(OWN).unwrap();
        assert_eq!(initial, ActivityView::default());
        let mut start = described_event(
            AgentModel::CodexSol,
            4,
            OWN,
            "call",
            ActivityStatus::Started,
            ToolDescription {
                category: ActivityCategory::Shell,
                arguments: None,
                command: Some("git status --short"),
            },
            None,
        );
        start.after_transcript_ordinal = Some(2);
        let completion = described_event(
            AgentModel::CodexSol,
            4,
            OWN,
            "call",
            ActivityStatus::Completed,
            ToolDescription {
                category: ActivityCategory::Shell,
                arguments: None,
                command: Some("git status --short"),
            },
            Some(42),
        );
        recorder.record(&start).unwrap();
        recorder.record(&completion).unwrap();
        let path = recorder.path.clone();
        drop(recorder);
        OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"{\"kind\":\"event\"")
            .unwrap();

        let (_recorder, restored) = store.open_or_create_activity_recorder(OWN).unwrap();
        assert_eq!(restored.total, 1);
        assert_eq!(restored.retained[0].summary, "Running a shell command");
        assert_eq!(
            restored.retained[0].command.as_deref(),
            Some("git status --short")
        );
        assert_eq!(restored.retained[0].after_transcript_ordinal, Some(2));
        assert_eq!(restored.retained[0].result_bytes, Some(42));
        assert_eq!(fs::read(&path).unwrap().last(), Some(&b'\n'));
    }

    #[test]
    fn oversized_incomplete_tail_does_not_erase_committed_activity() {
        let (_temporary, repository) = test_repository();
        let store = ChatStore::open(&repository).unwrap();
        let (recorder, _) = store.open_or_create_activity_recorder(OWN).unwrap();
        let path = recorder.path.clone();
        drop(recorder);
        let committed = fs::read(&path).unwrap();
        OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(&vec![b'x'; MAX_ACTIVITY_LOG_LINE_BYTES + 2])
            .unwrap();

        assert!(store.open_or_create_activity_recorder(OWN).is_err());
        let after = fs::read(&path).unwrap();
        assert_eq!(&after[..committed.len()], committed);
        assert!(after.len() > committed.len());
    }

    #[test]
    fn an_empty_creation_remnant_is_reinitialized_before_provider_work() {
        let (_temporary, repository) = test_repository();
        let store = ChatStore::open(&repository).unwrap();
        seeddesk_atomic_file::write(store.activity_path(OWN), []).unwrap();
        let (_recorder, restored) = store.open_or_create_activity_recorder(OWN).unwrap();
        assert_eq!(restored, ActivityView::default());
        let first = fs::read_to_string(store.activity_path(OWN)).unwrap();
        let header: ActivityRecord = serde_json::from_str(first.trim()).unwrap();
        assert!(matches!(
            header,
            ActivityRecord::Created { schema: CHAT_ACTIVITY_SCHEMA, uuid, .. } if uuid == OWN
        ));
    }

    #[test]
    fn damaged_activity_never_damages_the_separate_conversation() {
        let (_temporary, repository) = test_repository();
        let store = ChatStore::open(&repository).unwrap();
        let transcript = store.create_recorder(&test_created_record(OWN, 1)).unwrap();
        drop(transcript);
        seeddesk_atomic_file::write(store.activity_path(OWN), b"not json\n").unwrap();

        let loaded = open_chat_log(&store.log_path(OWN)).unwrap();
        assert!(loaded.is_some(), "the transcript is an independent journal");
        assert!(store.open_or_create_activity_recorder(OWN).is_err());
        assert!(open_chat_log(&store.log_path(OWN)).unwrap().is_some());
    }

    #[test]
    fn gemini_acp_tools_classify_pascal_case_commands_and_web_search() {
        let test_run = provider_activity_events(
            AgentModel::GeminiNeon,
            1,
            OWN,
            &json!({"method":"session/update","params":{"update":{
                "sessionUpdate":"tool_call","toolCallId":"gem-test","kind":"execute",
                "title":"run_command","rawInput":{"CommandLine":"cargo test -p seeddesk-mutator"}
            }}}),
        );
        assert_eq!(test_run.len(), 1);
        assert_eq!(test_run[0].category, Some(ActivityCategory::Test));
        assert_eq!(
            test_run[0].command.as_deref(),
            Some("cargo test -p seeddesk-mutator")
        );

        let grep_run = provider_activity_events(
            AgentModel::GeminiNeon,
            1,
            OWN,
            &json!({"method":"session/update","params":{"update":{
                "sessionUpdate":"tool_call","toolCallId":"gem-grep","kind":"execute",
                "title":"run_command","rawInput":{"CommandLine":"grep -rn foo src/"}
            }}}),
        );
        assert_eq!(grep_run.len(), 1);
        assert_eq!(grep_run[0].category, Some(ActivityCategory::Search));

        let web = provider_activity_events(
            AgentModel::GeminiNeon,
            1,
            OWN,
            &json!({"method":"session/update","params":{"update":{
                "sessionUpdate":"tool_call","toolCallId":"gem-web","kind":"other",
                "title":"search_web","rawInput":{"query":"seeddesk"}
            }}}),
        );
        assert_eq!(web.len(), 1);
        assert_eq!(web[0].category, Some(ActivityCategory::Web));
    }

    #[test]
    fn stored_cursor_activity_records_remain_readable_and_valid() {
        let (_temporary, repository) = test_repository();
        let store = ChatStore::open(&repository).unwrap();
        let created = serde_json::to_string(&ActivityRecord::Created {
            schema: CHAT_ACTIVITY_SCHEMA,
            uuid: OWN.to_owned(),
            created_unix_ms: 1_700_000_000_000,
        })
        .unwrap();
        let event_json = json!({
            "kind": "event",
            "model": "cursor-sol",
            "backend": "cursor",
            "turn": 1,
            "call": "0123456789abcdef0123456789abcdef",
            "status": "started",
            "category": "inspect",
            "tool": "inspect",
            "summary": "Inspecting source",
            "at_unix_ms": 1_700_000_000_500_u64
        });
        let completed_json = json!({
            "kind": "event",
            "model": "cursor-sol",
            "backend": "cursor",
            "turn": 1,
            "call": "0123456789abcdef0123456789abcdef",
            "status": "completed",
            "result_bytes": 128,
            "at_unix_ms": 1_700_000_000_900_u64
        });
        seeddesk_atomic_file::write(
            store.activity_path(OWN),
            format!("{created}\n{event_json}\n{completed_json}\n"),
        )
        .unwrap();
        let (_recorder, restored) = store.open_or_create_activity_recorder(OWN).unwrap();
        assert_eq!(restored.total, 1);
        assert_eq!(restored.retained[0].model, AgentModel::CursorSol);
        assert_eq!(restored.retained[0].backend, RecordedBackend::RetiredCursor);
        assert_eq!(restored.retained[0].summary, "Inspecting source");
        assert_eq!(restored.retained[0].result_bytes, Some(128));
    }
}
