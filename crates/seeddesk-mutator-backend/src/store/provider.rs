use super::*;
use crate::{AgentModel, CarriedNotice, QueuedMessageRecord, RecordedBackend};
use anyhow::{bail, ensure, Context, Result};
use seeddesk_core::lock_diagnostics::CrossProcessLockPurpose;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fs::OpenOptions,
    io,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::PathBuf,
};

/// Sanitize the notices one queued message carries. A notice is never dropped
/// for being empty the way a queued message is: the message it rides with is
/// still sent, so an empty notice can only mean a damaged sidecar.
fn sanitize_carried_notices(
    carried: Vec<CarriedNotice>,
    path: &std::path::Path,
) -> Result<Vec<CarriedNotice>> {
    carried
        .into_iter()
        .map(|notice| {
            let text = try_sanitize_prepared_message(&notice.text)?;
            ensure!(
                !text.is_empty(),
                "queued messages {} carry an empty notice",
                path.display()
            );
            Ok(CarriedNotice {
                item: notice.item,
                text,
                after_message: notice.after_message,
                prompt: sanitize_provider_prompt(notice.prompt, path)?,
            })
        })
        .collect()
}

/// A queued message's provider-facing text, which may be absent but never
/// empty: an empty one would reach the agent as nothing at all.
fn sanitize_provider_prompt(
    prompt: Option<String>,
    path: &std::path::Path,
) -> Result<Option<String>> {
    prompt
        .map(|prompt| {
            let prompt = try_sanitize_prepared_message(&prompt)?;
            ensure!(
                !prompt.is_empty(),
                "queued messages {} contain an empty provider prompt",
                path.display()
            );
            Ok(prompt)
        })
        .transpose()
}

/// Internal stable identifiers, never message content.
pub const MAX_DURABLE_OUTBOX_ITEM_BYTES: usize = 1_024;
/// User messages accepted while a backend cannot take another turn yet.
pub const CHAT_QUEUED_SUFFIX: &str = ".queued";
/// The sidecar file naming the backend conversation a chat's agent process
/// holds, so a later process can take exactly that conversation up again.
pub const CHAT_SESSION_SUFFIX: &str = ".session";
/// Sidecar tracking per-model backend conversations and transcript feed offsets for mixed chats;
/// single-agent chats use [`CHAT_SESSION_SUFFIX`] instead.
pub const CHAT_MIXED_SUFFIX: &str = ".mixed";
/// The Pi model the person chose for a chat Pi has not answered in yet. Every
/// start until then is given it; afterwards Pi's own session keeps the model.
pub const CHAT_PI_MODEL_SUFFIX: &str = ".pi-model";
/// Compact 22-byte leaf keeps socket paths within SocketAddress length limits.
pub const SOCKET_TOKEN_COMPACT_BYTES: usize = 22;
/// Encode all 128 random UUID bits in an unpadded URL-safe base64 leaf, a
/// short name for guardian and host sockets.
pub fn compact_socket_token(uuid: uuid::Uuid) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let value = uuid.as_u128();
    let mut token = String::with_capacity(SOCKET_TOKEN_COMPACT_BYTES);
    token.push(ALPHABET[((value >> 126) & 0x3) as usize] as char);
    for shift in (0..=120).rev().step_by(6) {
        token.push(ALPHABET[((value >> shift) & 0x3f) as usize] as char);
    }
    debug_assert_eq!(token.len(), SOCKET_TOKEN_COMPACT_BYTES);
    token
}

/// Backend CLI conversation identity, kept separate from SeedDesk's own transcript so a new process
/// can resume the CLI session.
/// Written once when the conversation is first created and never changed afterwards.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentSession {
    pub schema: u32,
    pub backend: RecordedBackend,
    pub id: String,
}

/// The Pi model a chat starts on until Pi has answered in it. Provider and ID
/// identify it exactly; the display name is only for labels.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PiModelSetting {
    pub schema: u32,
    pub provider: String,
    pub id: String,
    #[serde(default)]
    pub name: String,
}

impl PiModelSetting {
    pub const MAX_FIELD_BYTES: usize = 512;

    pub fn new(
        provider: impl Into<String>,
        id: impl Into<String>,
        name: impl Into<String>,
    ) -> Self {
        Self {
            schema: CHAT_SIDECAR_SCHEMA,
            provider: provider.into(),
            id: id.into(),
            name: name.into(),
        }
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            self.schema == CHAT_SIDECAR_SCHEMA,
            "chat Pi model records schema {}; this Mutator supports schema {CHAT_SIDECAR_SCHEMA}",
            self.schema
        );
        for (label, value) in [
            ("provider", &self.provider),
            ("id", &self.id),
            ("name", &self.name),
        ] {
            ensure!(
                value.len() <= Self::MAX_FIELD_BYTES,
                "chat Pi model {label} exceeds {} bytes",
                Self::MAX_FIELD_BYTES
            );
            ensure!(
                label == "name" || !value.trim().is_empty(),
                "chat Pi model has an empty {label}"
            );
        }
        Ok(())
    }

    pub fn pi_model(&self) -> crate::agents::PiModel {
        crate::agents::PiModel {
            provider: self.provider.clone(),
            id: self.id.clone(),
            name: if self.name.trim().is_empty() {
                self.id.clone()
            } else {
                self.name.clone()
            },
        }
    }
}

/// Whether the chat's recorded Pi model still decides what Pi uses. Pi writes
/// its session down only once a message reached it, so a start before the first
/// answer, the restart a changed setting causes among them, would otherwise come
/// back on Pi's default model. The answers a duplicate copied are not Pi's.
pub fn pi_model_choice_stands(chat: &crate::ConversationCore) -> bool {
    !chat.has_answered() || chat.pending_duplicate_prefix().is_some()
}

/// Per-model backend CLI context in a mixed chat; handover feeds only transcript entries after
/// `fed` so nothing is duplicated or skipped.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MixedMember {
    pub model: AgentModel,
    /// None until the backend names a thread (Codex only names it after answering).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// How many of the chat's recorded messages this model's context already
    /// holds. Messages are only ever appended, and every window replays the
    /// one log the same way, so this counts the same messages everywhere.
    pub fed: usize,
    /// Outbox op id that advanced fed; closes the crash gap before outbox item removal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_handover: Option<String>,
}

/// Roster of models handed a turn in a mixed chat; an absent model has no context yet and receives
/// the full transcript on first handover.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MixedRoster {
    pub schema: u32,
    pub members: Vec<MixedMember>,
}

impl MixedRoster {
    pub fn empty() -> Self {
        Self {
            schema: CHAT_SIDECAR_SCHEMA,
            members: Vec::new(),
        }
    }

    pub fn member(&self, model: AgentModel) -> Option<&MixedMember> {
        self.members.iter().find(|member| member.model == model)
    }

    pub fn fed(&self, model: AgentModel) -> usize {
        self.member(model).map_or(0, |member| member.fed)
    }

    pub fn session(&self, model: AgentModel) -> Option<AgentSession> {
        let id = self.member(model)?.session.clone()?;
        Some(AgentSession {
            schema: CHAT_SIDECAR_SCHEMA,
            backend: model.recorded_backend(),
            id,
        })
    }

    pub fn entry(&mut self, model: AgentModel) -> &mut MixedMember {
        if let Some(position) = self.members.iter().position(|member| member.model == model) {
            return &mut self.members[position];
        }
        let position = self.members.len();
        self.members.push(MixedMember {
            model,
            session: None,
            fed: 0,
            last_handover: None,
        });
        &mut self.members[position]
    }
}

/// Decode the complete array, reserving its entries fallibly rather than imposing a count limit.
pub fn deserialize_content_array<T: serde::de::DeserializeOwned>(
    bytes: &[u8],
) -> serde_json::Result<Vec<T>> {
    struct ArrayVisitor<T>(std::marker::PhantomData<T>);
    impl<'de, T: serde::Deserialize<'de>> serde::de::Visitor<'de> for ArrayVisitor<T> {
        type Value = Vec<T>;
        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("a JSON array")
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(
            self,
            mut sequence: A,
        ) -> std::result::Result<Vec<T>, A::Error> {
            let mut values = Vec::new();
            while let Some(value) = sequence.next_element()? {
                values.try_reserve(1).map_err(|error| {
                    <A::Error as serde::de::Error>::custom(format!(
                        "Not enough memory to load the saved messages: {error}"
                    ))
                })?;
                values.push(value);
            }
            Ok(values)
        }
    }
    let mut deserializer = serde_json::Deserializer::from_slice(bytes);
    let values = serde::de::Deserializer::deserialize_seq(
        &mut deserializer,
        ArrayVisitor(std::marker::PhantomData),
    )?;
    deserializer.end()?;
    Ok(values)
}
impl ChatStore {
    /// The backend conversation recorded for a chat, or `None` while it has
    /// none — a chat whose agent never reported one has nothing to resume.
    pub fn read_agent_session(&self, identity: &str) -> Result<Option<AgentSession>> {
        let session: Option<AgentSession> = self.read_sidecar(&self.session_path(identity))?;
        match session {
            Some(session) if session.schema != CHAT_SIDECAR_SCHEMA => bail!(
                "chat {identity} records session schema {}; this Mutator supports schema {CHAT_SIDECAR_SCHEMA}",
                session.schema
            ),
            Some(session) if session.id.is_empty() || session.id.len() > 1024 => {
                bail!("chat {identity} records a backend session identity outside 1..=1024 bytes")
            }
            session => Ok(session),
        }
    }

    /// Record the backend conversation this chat's agent holds. A chat keeps
    /// one conversation for its whole life, so an already recorded identity is
    /// never replaced with a different one.
    pub fn write_agent_session(&self, identity: &str, session: &AgentSession) -> Result<()> {
        ensure!(
            !session.id.is_empty() && session.id.len() <= 1024,
            "backend session identity must contain 1..=1024 bytes"
        );
        if let Some(recorded) = self.read_agent_session(identity)? {
            if recorded == *session {
                return Ok(());
            }
            bail!(
                "chat {identity} already holds {} session {}; refusing to record {} session {}",
                recorded.backend.label(),
                recorded.id,
                session.backend.label(),
                session.id
            );
        }
        let mut contents =
            serde_json::to_vec(session).context("encode the chat's backend session")?;
        contents.push(b'\n');
        ensure!(
            contents.len() as u64 <= MAX_CHAT_SIDECAR_BYTES,
            "encoded backend session exceeds its {MAX_CHAT_SIDECAR_BYTES} byte sidecar limit"
        );
        self.replace_sidecar(&self.session_path(identity), &contents)
    }

    /// Only call for unspoken chats; clearing a spoken chat loses its backend context.
    pub fn clear_agent_session(&self, identity: &str) -> Result<()> {
        let path = self.session_path(identity);
        self.remove_sidecar(&path, "chat session")
    }

    /// The Pi model chosen for this chat before Pi answered in it, or `None`
    /// when it starts on Pi's own default model.
    pub fn read_pi_model_setting(&self, identity: &str) -> Result<Option<PiModelSetting>> {
        let setting: Option<PiModelSetting> = self.read_sidecar(&self.pi_model_path(identity))?;
        if let Some(setting) = &setting {
            setting.validate()?;
        }
        Ok(setting)
    }

    /// Record the model this chat starts Pi on, in place of an earlier choice.
    pub fn write_pi_model_setting(&self, identity: &str, setting: &PiModelSetting) -> Result<()> {
        setting.validate()?;
        let mut contents =
            serde_json::to_vec(setting).context("encode the chat's Pi model choice")?;
        contents.push(b'\n');
        ensure!(
            contents.len() as u64 <= MAX_CHAT_SIDECAR_BYTES,
            "encoded Pi model choice exceeds its {MAX_CHAT_SIDECAR_BYTES} byte sidecar limit"
        );
        self.replace_sidecar(&self.pi_model_path(identity), &contents)
    }

    /// Forget the chosen Pi model, so the chat starts on Pi's own default.
    pub fn clear_pi_model_setting(&self, identity: &str) -> Result<()> {
        self.remove_sidecar(&self.pi_model_path(identity), "chat Pi model choice")
    }

    /// Reads the mixed-chat roster (empty if absent); a present but untrusted file must error so a
    /// wrong `fed` mark never repeats or skips transcript entries.
    pub fn read_mixed_roster(&self, identity: &str) -> Result<MixedRoster> {
        let roster: Option<MixedRoster> = self.read_sidecar(&self.mixed_path(identity))?;
        let Some(roster) = roster else {
            return Ok(MixedRoster::empty());
        };
        if roster.schema != CHAT_SIDECAR_SCHEMA {
            bail!(
                "chat {identity} records mixed-chat schema {}; this Mutator supports \
                 schema {CHAT_SIDECAR_SCHEMA}",
                roster.schema
            );
        }
        if roster.members.len() > AgentModel::DURABLE.len() {
            bail!("chat {identity} records too many mixed-chat members");
        }
        let mut models = BTreeSet::new();
        for member in &roster.members {
            if !models.insert(member.model) {
                bail!(
                    "chat {identity} records {} more than once in its mixed roster",
                    member.model.id()
                );
            }
            if member
                .session
                .as_ref()
                .is_some_and(|session| session.is_empty() || session.len() > 1024)
            {
                bail!(
                    "chat {identity} records an invalid backend conversation for {}",
                    member.model.id()
                );
            }
            if member
                .last_handover
                .as_ref()
                .is_some_and(|item| item.is_empty() || item.len() > MAX_DURABLE_OUTBOX_ITEM_BYTES)
            {
                bail!(
                    "chat {identity} records an invalid last handover for {}",
                    member.model.id()
                );
            }
        }
        Ok(roster)
    }

    /// Atomically replaces the mixed-chat roster; unlike single-agent sessions, `fed` advances on
    /// every handover.
    pub fn write_mixed_roster(&self, identity: &str, roster: &MixedRoster) -> Result<()> {
        ensure!(
            roster.members.len() <= AgentModel::DURABLE.len(),
            "mixed chat roster carries more members than SeedDesk offers models"
        );
        for member in &roster.members {
            ensure!(
                member
                    .session
                    .as_ref()
                    .is_none_or(|session| !session.is_empty() && session.len() <= 1024),
                "mixed backend session identity must contain 1..=1024 bytes"
            );
            ensure!(
                member.last_handover.as_ref().is_none_or(|item| {
                    !item.is_empty() && item.len() <= MAX_DURABLE_OUTBOX_ITEM_BYTES
                }),
                "mixed last-handover identity must contain 1..={MAX_DURABLE_OUTBOX_ITEM_BYTES} bytes"
            );
        }
        let mut contents = serde_json::to_vec(roster).context("encode the mixed chat's models")?;
        contents.push(b'\n');
        ensure!(
            contents.len() as u64 <= MAX_CHAT_SIDECAR_BYTES,
            "encoded mixed roster exceeds its {MAX_CHAT_SIDECAR_BYTES} byte sidecar limit"
        );
        self.replace_sidecar(&self.mixed_path(identity), &contents)
    }

    /// Only call before any agent input; clearing afterwards loses conversation contexts.
    pub fn clear_mixed_roster(&self, identity: &str) -> Result<()> {
        let path = self.mixed_path(identity);
        self.remove_sidecar(&path, "mixed chat roster")
    }

    pub fn queued_path(&self, identity: &str) -> PathBuf {
        self.directory
            .join(format!("{identity}{CHAT_QUEUED_SUFFIX}"))
    }

    /// An unspent outbox still needs a host after a restart, even if a
    /// provider failure left no live turn or saved wait to restart for it.
    pub fn list_queued_chats(&self) -> Result<Vec<String>> {
        self.list_sidecar_chats(CHAT_QUEUED_SUFFIX)
    }

    pub fn read_chat_queued(&self, identity: &str) -> Result<Vec<QueuedMessageRecord>> {
        let path = self.queued_path(identity);
        let file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(&path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("open queued messages {}", path.display()));
            }
        };
        let metadata = file
            .metadata()
            .with_context(|| format!("inspect queued messages {}", path.display()))?;
        if !metadata.is_file() || metadata.uid() != unsafe { libc::geteuid() } {
            bail!(
                "queued messages {} must be a regular file owned by the current user",
                path.display()
            );
        }
        let bytes = crate::read_content_bytes(file)
            .with_context(|| format!("read queued messages {}", path.display()))?;
        let records = deserialize_content_array::<QueuedMessageRecord>(&bytes)
            .with_context(|| format!("decode queued messages {}", path.display()))?;
        let mut sanitized = Vec::new();
        sanitized
            .try_reserve_exact(records.len())
            .context("Not enough memory to load the queued messages; they remain saved")?;
        for record in records {
            let record = match record {
                QueuedMessageRecord::User {
                    item,
                    text,
                    recorded,
                    prompt,
                    dispatch_unknown,
                    carried,
                } => {
                    let text = try_sanitize_prepared_message(&text)?;
                    if text.is_empty() {
                        continue;
                    }
                    let carried = sanitize_carried_notices(carried, &path)?;
                    let prompt = sanitize_provider_prompt(prompt, &path)?;
                    QueuedMessageRecord::User {
                        item,
                        text,
                        recorded,
                        prompt,
                        dispatch_unknown,
                        carried,
                    }
                }
                QueuedMessageRecord::Instruction {
                    item,
                    text,
                    recorded,
                    prompt,
                    dispatch_unknown,
                    carried,
                } => {
                    let text = try_sanitize_prepared_message(&text)?;
                    if text.is_empty() {
                        continue;
                    }
                    let carried = sanitize_carried_notices(carried, &path)?;
                    let prompt = sanitize_provider_prompt(prompt, &path)?;
                    QueuedMessageRecord::Instruction {
                        item,
                        text,
                        recorded,
                        prompt,
                        dispatch_unknown,
                        carried,
                    }
                }
                QueuedMessageRecord::Handover {
                    item,
                    text,
                    model,
                    fed,
                    dispatch_unknown,
                } => {
                    let text = try_sanitize_prepared_message(&text)?;
                    if text.is_empty() {
                        continue;
                    }
                    QueuedMessageRecord::Handover {
                        item,
                        text,
                        model,
                        fed,
                        dispatch_unknown,
                    }
                }
            };
            sanitized.push(record);
        }
        let records = sanitized;
        if records.iter().any(|record| {
            record.item().is_none()
                || record
                    .identities()
                    .any(|item| item.is_empty() || item.len() > MAX_DURABLE_OUTBOX_ITEM_BYTES)
        }) {
            bail!(
                "queued messages {} contain a missing or oversized stable identifier",
                path.display()
            );
        }
        let mut identifiers = BTreeSet::new();
        for item in records.iter().flat_map(QueuedMessageRecord::identities) {
            ensure!(
                identifiers.insert(item),
                "queued messages {} repeat stable identifier {item:?}",
                path.display()
            );
        }
        Ok(records)
    }

    pub fn write_chat_queued(&self, identity: &str, queued: &[QueuedMessageRecord]) -> Result<()> {
        self.write_chat_queued_with_claim(identity, queued, None)
    }

    pub fn write_chat_queued_held(
        &self,
        identity: &str,
        queued: &[QueuedMessageRecord],
        claim: &crate::WorkspaceLifecycleClaim,
    ) -> Result<()> {
        self.write_chat_queued_with_claim(identity, queued, Some(claim))
    }

    fn write_chat_queued_with_claim(
        &self,
        identity: &str,
        queued: &[QueuedMessageRecord],
        claim: Option<&crate::WorkspaceLifecycleClaim>,
    ) -> Result<()> {
        crate::validate_chat_identity(identity)?;
        let path = self.queued_path(identity);
        if queued.iter().any(|record| {
            record.item().is_none()
                || record
                    .identities()
                    .any(|item| item.is_empty() || item.len() > MAX_DURABLE_OUTBOX_ITEM_BYTES)
        }) {
            bail!("queued messages require bounded stable identifiers");
        }
        let mut identifiers = BTreeSet::new();
        for record in queued {
            for item in record.identities() {
                ensure!(
                    identifiers.insert(item),
                    "queued messages repeat stable identifier {item:?}"
                );
            }
            ensure!(
                record
                    .carried()
                    .iter()
                    .all(|notice| !sanitize_prepared_message(&notice.text).is_empty()),
                "queued message carries an empty notice"
            );
            let prompts = match record {
                QueuedMessageRecord::User { prompt, .. }
                | QueuedMessageRecord::Instruction { prompt, .. } => prompt.as_deref(),
                QueuedMessageRecord::Handover { .. } => None,
            }
            .into_iter()
            .chain(
                record
                    .carried()
                    .iter()
                    .filter_map(|notice| notice.prompt.as_deref()),
            );
            for prompt in prompts {
                ensure!(
                    !sanitize_prepared_message(prompt).is_empty(),
                    "queued message has an empty provider prompt"
                );
            }
        }
        if queued.is_empty() {
            return self.remove_sidecar(&path, "queued messages");
        }
        let _lifecycle = if claim.is_none() {
            Some(self.claim_retained_chat_write(
                identity,
                CrossProcessLockPurpose::WorkspaceQueuedMessages,
            )?)
        } else {
            None
        };
        self.replace_content_json(&path, &queued)
    }
}
