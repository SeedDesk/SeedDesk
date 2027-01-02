use crate::themed;
use crate::Color;
pub use seeddesk_workflow::agent_models::TokenRates;
use seeddesk_workflow::agent_models::PICKER_ROWS;
use seeddesk_workflow::{
    agent_models::{self, ModelSpec},
    merge_manager_protocol::{RecordedRepairBackend, RepairBackend, RepairModel},
    provider_usage::UsageProvider,
};
use serde::{Deserialize, Serialize};

/// The accent a mixed chat is drawn in. It belongs to no backend on purpose:
/// a mixed chat is answered by all of them, so neither vendor's color may
/// stand for the whole conversation.
pub use seeddesk_mutator_paint::mixed_accent_color;
/// Agent backends a Mutator chat can start on. Each is a fixed contract (executable, wire protocol,
/// auth) chosen explicitly at creation; Mutator never falls back or changes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Backend {
    Codex,
    Claude,
    Gemini,
    Pi,
}

/// Every backend identity durable records may name, including retired
/// providers whose stored transcripts, sessions, activity journals, settings,
/// and diagnostic records must still read without offering a launch path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RecordedBackend {
    Codex,
    Claude,
    #[serde(rename = "cursor")]
    RetiredCursor,
    Gemini,
    Pi,
}

impl From<Backend> for RecordedBackend {
    fn from(backend: Backend) -> Self {
        backend.recorded()
    }
}

impl RecordedBackend {
    pub const fn from_recorded_repair_backend(backend: RecordedRepairBackend) -> Self {
        match backend {
            RecordedRepairBackend::Codex => Self::Codex,
            RecordedRepairBackend::Claude => Self::Claude,
            RecordedRepairBackend::RetiredCursor => Self::RetiredCursor,
            RecordedRepairBackend::Gemini => Self::Gemini,
            RecordedRepairBackend::Pi => Self::Pi,
        }
    }

    pub const fn active(self) -> Option<Backend> {
        match self {
            Self::Codex => Some(Backend::Codex),
            Self::Claude => Some(Backend::Claude),
            Self::RetiredCursor => None,
            Self::Gemini => Some(Backend::Gemini),
            Self::Pi => Some(Backend::Pi),
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Codex => "Codex",
            Self::Claude => "Claude",
            Self::RetiredCursor => "Cursor",
            Self::Gemini => "Gemini",
            Self::Pi => "Pi",
        }
    }

    pub const fn diagnostic_name(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Claude => "claude",
            Self::RetiredCursor => "cursor",
            Self::Gemini => "gemini",
            Self::Pi => "pi",
        }
    }

    pub fn accent(self) -> Color {
        match self {
            Self::Codex => themed(|palette| palette.models.codex),
            Self::Claude => themed(|palette| palette.models.claude),
            Self::RetiredCursor => themed(|palette| palette.models.cursor),
            Self::Gemini => themed(|palette| palette.models.gemini),
            Self::Pi => themed(|palette| palette.models.pi),
        }
    }
}

impl Backend {
    pub const ALL: [Backend; 4] = [
        Backend::Codex,
        Backend::Claude,
        Backend::Gemini,
        Backend::Pi,
    ];
    /// Backends with provider accounts and usage polling, which own rows in
    /// the usage panel. Pi uses the person's own endpoint and has neither.
    pub const ACCOUNT_BACKED: [Backend; 3] = [Backend::Codex, Backend::Claude, Backend::Gemini];

    pub const fn from_repair_backend(backend: RepairBackend) -> Self {
        match backend {
            RepairBackend::Codex => Backend::Codex,
            RepairBackend::Claude => Backend::Claude,
            RepairBackend::Gemini => Backend::Gemini,
            RepairBackend::Pi => Backend::Pi,
        }
    }

    pub const fn repair_backend(self) -> RepairBackend {
        match self {
            Backend::Codex => RepairBackend::Codex,
            Backend::Claude => RepairBackend::Claude,
            Backend::Gemini => RepairBackend::Gemini,
            Backend::Pi => RepairBackend::Pi,
        }
    }

    pub const fn recorded(self) -> RecordedBackend {
        match self {
            Backend::Codex => RecordedBackend::Codex,
            Backend::Claude => RecordedBackend::Claude,
            Backend::Gemini => RecordedBackend::Gemini,
            Backend::Pi => RecordedBackend::Pi,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Backend::Codex => "Codex",
            Backend::Claude => "Claude",
            Backend::Gemini => "Gemini",
            Backend::Pi => "Pi",
        }
    }

    pub fn diagnostic_name(self) -> &'static str {
        match self {
            Backend::Codex => "codex",
            Backend::Claude => "claude",
            Backend::Gemini => "gemini",
            Backend::Pi => "pi",
        }
    }

    pub const fn usage_provider(self) -> UsageProvider {
        match self {
            Backend::Codex => UsageProvider::Codex,
            Backend::Claude => UsageProvider::Claude,
            Backend::Gemini => UsageProvider::Gemini,
            Backend::Pi => UsageProvider::Pi,
        }
    }

    /// What a person types in a terminal to give this backend's CLI a working
    /// login again. Named in the notice a broken shared credential leaves in
    /// the chat, because SeedDesk only ever reads that credential.
    pub fn login_command(self) -> &'static str {
        match self {
            Backend::Codex => "codex login",
            Backend::Claude => "claude auth login",
            Backend::Gemini => "agy acp --login",
            Backend::Pi => "configure Pi's endpoint in ~/.pi/agent/models.json",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Backend::Codex => "OpenAI Codex CLI",
            Backend::Claude => "Anthropic Claude Code",
            Backend::Gemini => "Google Antigravity CLI",
            Backend::Pi => "Pi coding agent",
        }
    }

    pub fn accent(self) -> Color {
        self.recorded().accent()
    }
}

macro_rules! declare_agent_model {
    ($($variant:ident = $key:literal),* $(,)?) => {
        /// Exact model chosen at chat creation and preserved across restarts.
        /// `src/agent_models.json` is the sole declaration source, read via
        /// [`agent_models::MODELS`].
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
        pub enum AgentModel {
            $(
                #[serde(rename = $key)]
                $variant,
            )*
        }

        impl AgentModel {
            /// All known model identities including superseded picker choices, kept so durable
            /// transcripts, usage waits, spend records, and mixed rosters still resolve.
            pub const DURABLE: [AgentModel; agent_models::MODELS.len()] =
                [$(AgentModel::$variant),*];

            pub const fn repair_model(self) -> RepairModel {
                match self {
                    $(AgentModel::$variant => RepairModel::$variant,)*
                }
            }

            /// Maps a merge-manager `RepairModel` back to `AgentModel`; returns `None` only for
            /// `RepairModel::LegacyUnspecified`, while current submissions always round-trip.
            pub const fn from_repair_model(model: RepairModel) -> Option<Self> {
                match model {
                    $(RepairModel::$variant => Some(Self::$variant),)*
                    RepairModel::LegacyUnspecified => None,
                }
            }
        }
    };
}

seeddesk_workflow::agent_model_variants!(declare_agent_model);

impl AgentModel {
    /// Offered picker models in catalog order (also mixed chat handover order); excludes superseded
    /// or retired models, which remain valid in `DURABLE`.
    pub const ALL: [AgentModel; agent_models::OFFERED.len()] = {
        let mut offered = [AgentModel::DURABLE[0]; agent_models::OFFERED.len()];
        let mut index = 0;
        while index < offered.len() {
            offered[index] = AgentModel::DURABLE[agent_models::OFFERED[index]];
            index += 1;
        }
        offered
    };

    pub const fn spec(self) -> &'static ModelSpec {
        &agent_models::MODELS[self as usize]
    }

    pub const fn backend(self) -> Option<Backend> {
        match self.spec().backend {
            Some(backend) => Some(Backend::from_repair_backend(backend)),
            None => None,
        }
    }

    pub fn active_backend(self) -> anyhow::Result<Backend> {
        self.backend().ok_or_else(|| {
            anyhow::anyhow!(
                "{} is no longer supported as a provider",
                self.backend_label()
            )
        })
    }

    pub const fn recorded_backend(self) -> RecordedBackend {
        RecordedBackend::from_recorded_repair_backend(self.spec().recorded_backend())
    }

    pub const fn is_retired_provider(self) -> bool {
        self.spec().is_retired_provider()
    }

    pub const fn backend_label(self) -> &'static str {
        self.spec().backend_label
    }

    pub const fn backend_diagnostic_name(self) -> &'static str {
        self.spec().backend_key
    }

    pub fn accent(self) -> Color {
        self.recorded_backend().accent()
    }

    /// The exact identifier the backend's CLI is given. Nothing derives it
    /// from a label: it is the string the provider names the model by, and a
    /// chat runs on that model or fails to start.
    pub fn id(self) -> &'static str {
        self.spec().provider_id
    }

    /// The reasoning effort the Codex app server is told to run this model
    /// at, or `None` where the Codex CLI's own configuration decides.
    pub fn codex_reasoning_effort(self) -> Option<&'static str> {
        self.repair_model().codex_reasoning_effort()
    }

    pub fn codex_access_program(self) -> Option<&'static str> {
        self.spec().codex_access_program
    }

    /// The access an account needs before it may answer this model, or
    /// `None` for a model every account of its provider answers.
    pub const fn security_offering(self) -> Option<crate::SecurityOffering> {
        self.spec().security_offering()
    }

    pub const fn is_security_model(self) -> bool {
        self.security_offering().is_some()
    }

    /// Backend-qualified identity used wherever conversations meet (storage, transcripts,
    /// diagnostics); provider IDs alone collide across CLIs exposing the same underlying model.
    pub fn context_key(self) -> &'static str {
        self.spec().context_key
    }

    /// What the interface calls the model beside its backend's name, where
    /// repeating the vendor the backend already names would only take room
    /// from the part that tells the two options apart.
    pub fn label(self) -> &'static str {
        self.spec().label
    }

    /// The shortest name that still tells this model from every other on its
    /// backend, which is what a button too narrow for the full label falls
    /// back to.
    pub fn short_label(self) -> &'static str {
        self.spec().short_label
    }

    /// The option's whole name in prose, which is what its picker tile says
    /// across its two lines, what a mixed chat's handover button says, and how
    /// a mixed transcript names whoever wrote a message.
    pub fn full_label(self) -> String {
        self.spec().full_label.to_owned()
    }

    /// Codex uses these rates for all billing; Claude uses them only for unbilled interrupted
    /// turns.
    pub const fn token_rates(self) -> Option<TokenRates> {
        self.spec().rates
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn first_offered(backend: Backend) -> AgentModel {
        AgentModel::ALL
            .into_iter()
            .find(|model| model.backend() == Some(backend))
            .expect("the picker offers a model on every backend")
    }

    /// What this model's tokens cost in the CLI's fast mode, where that mode
    /// changes the price, and its standard rates where it does not.
    pub const fn fast_token_rates(self) -> Option<TokenRates> {
        self.spec().fast_rates
    }
}

pub const TOKENS_PER_RATE_UNIT: f64 = 1_000_000.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ChatAgent {
    Single {
        model: AgentModel,
    },
    /// Models share one transcript in separate contexts and speak only when handed a turn, seeing
    /// others' output as external input.
    /// Mutator wakes/outcomes auto-hand to the responsible model; routed messages hand to the last
    /// active model (or record only if none has spoken).
    Mixed,
}

impl ChatAgent {
    pub const fn chosen(model: AgentModel) -> Self {
        ChatAgent::Single { model }
    }

    /// The one active backend that answers this chat, or `None` in a mixed
    /// chat or a chat recorded on a retired provider.
    pub fn backend(self) -> Option<Backend> {
        match self {
            ChatAgent::Single { model } => model.backend(),
            ChatAgent::Mixed => None,
        }
    }

    pub fn is_retired_provider(self) -> bool {
        matches!(self, ChatAgent::Single { model } if model.is_retired_provider())
    }

    pub fn is_mixed(self) -> bool {
        matches!(self, ChatAgent::Mixed)
    }

    pub fn model(self) -> Option<AgentModel> {
        match self {
            ChatAgent::Single { model } => Some(model),
            ChatAgent::Mixed => None,
        }
    }

    /// The agent's whole name in prose, which is what one line of a prepared
    /// opening's fleet calls the model on it.
    pub fn full_label(self) -> String {
        match self {
            ChatAgent::Single { model } => model.full_label(),
            ChatAgent::Mixed => "Mixed".to_owned(),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ChatAgent::Single { model } => model.label(),
            ChatAgent::Mixed => "Mixed",
        }
    }

    /// The shortest name that still tells the chosen model from every other
    /// on its backend, which a chat row writes in that backend's accent so
    /// the two together name the model; a mixed chat is simply mixed.
    pub fn short_label(self) -> &'static str {
        match self {
            ChatAgent::Single { model, .. } => model.short_label(),
            ChatAgent::Mixed => "Mixed",
        }
    }

    /// What the message field calls whoever a message written here reaches:
    /// the backend, which is the party being addressed, rather than the exact
    /// model it happens to answer on.
    pub fn label_for_addressing(self) -> &'static str {
        match self {
            ChatAgent::Single { model } => model.backend_label(),
            ChatAgent::Mixed => self.label(),
        }
    }

    /// The color this chat is drawn in wherever the whole chat, rather than
    /// one of its messages, is being named.
    pub fn accent(self) -> Color {
        match self {
            ChatAgent::Single { model } => model.accent(),
            ChatAgent::Mixed => mixed_accent_color(),
        }
    }

    pub fn diagnostic_backend(self) -> &'static str {
        match self {
            ChatAgent::Single { model } => model.backend_diagnostic_name(),
            ChatAgent::Mixed => "mixed",
        }
    }

    pub fn diagnostic_model(self) -> &'static str {
        match self {
            ChatAgent::Single { model } => model.context_key(),
            ChatAgent::Mixed => "mixed",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PickerChoice {
    Single(AgentModel),
    Mixed,
}

impl PickerChoice {
    pub const ALL: [PickerChoice; AgentModel::ALL.len() + 1] = {
        let mut all = [PickerChoice::Mixed; AgentModel::ALL.len() + 1];
        let mut index = 0;
        while index < AgentModel::ALL.len() {
            all[index] = PickerChoice::Single(AgentModel::ALL[index]);
            index += 1;
        }
        all
    };
    pub fn agent(self) -> ChatAgent {
        match self {
            PickerChoice::Single(model) => ChatAgent::chosen(model),
            PickerChoice::Mixed => ChatAgent::Mixed,
        }
    }

    pub fn of_agent(agent: ChatAgent) -> Self {
        match agent {
            ChatAgent::Single { model } => PickerChoice::Single(model),
            ChatAgent::Mixed => PickerChoice::Mixed,
        }
    }

    /// What a coordinator setting stores this option by: the model's key in
    /// `src/agent_models.json`, which is never renamed or deleted, or the
    /// mixed option's own key.
    pub fn key(self) -> &'static str {
        match self {
            PickerChoice::Single(model) => model.spec().key,
            PickerChoice::Mixed => crate::COORDINATOR_MIXED_KEY,
        }
    }

    pub fn accent(self) -> Color {
        match self {
            PickerChoice::Single(model) => model.accent(),
            PickerChoice::Mixed => crate::mixed_accent_color(),
        }
    }

    pub fn headline(self) -> &'static str {
        match self {
            PickerChoice::Single(model) => model.backend_label(),
            PickerChoice::Mixed => "Mixed",
        }
    }

    pub fn subhead(self) -> &'static str {
        match self {
            PickerChoice::Single(model) => model.label(),
            PickerChoice::Mixed => "Every model, one handed-over turn each",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            PickerChoice::Single(model) => match model.security_offering() {
                Some(offering) => security_promise(offering),
                None => model
                    .backend()
                    .map_or("Retired provider", Backend::description),
            },
            PickerChoice::Mixed => "Nothing answers until you hand a model the turn",
        }
    }

    pub fn diagnostic_name(self) -> &'static str {
        match self {
            PickerChoice::Single(model) => model.context_key(),
            PickerChoice::Mixed => "mixed",
        }
    }
}

/// What the row of security models promises: a chat on one may move between
/// accounts confirmed to have access, and waits for one rather than
/// continuing on an ordinary account or model.
pub const SECURITY_MODELS_PROMISE: &str =
    "Only accounts with access answer these; they never fall back to an ordinary account";

pub const fn security_promise(offering: crate::SecurityOffering) -> &'static str {
    match offering {
        crate::SecurityOffering::DaybreakBlue => {
            "Only accounts with Daybreak Blue answer it; it never falls back to an ordinary account"
        }
        crate::SecurityOffering::Mythos => {
            "Only accounts with Mythos answer it; it never falls back to an ordinary account"
        }
    }
}

pub fn model_offered(
    model: AgentModel,
    enabled: &std::collections::BTreeSet<Backend>,
    security: crate::SecurityOffer,
) -> bool {
    model
        .backend()
        .is_some_and(|backend| enabled.contains(&backend))
        && security.admits(model)
}

/// Visible picker rows in catalog order: unconfigured backends and empty rows are omitted, security
/// models filter to confirmed access, and Mixed always stands alone in the last row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PickerGrid {
    rows: Vec<PickerGridRow>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PickerGridRow {
    pub heading: &'static str,
    pub choices: Vec<PickerChoice>,
}

/// Maximum tiles shown side by side in one visual picker row so every tile
/// stays readable at the smallest window the Mutator supports.
const MAX_VISUAL_PICKER_COLUMNS: usize = 3;

impl PickerGridRow {
    /// Whether this is the catalog's row of security models, which the picker
    /// heads with what its chats promise.
    pub fn is_security(&self) -> bool {
        !self.choices.is_empty()
            && self.choices.iter().all(
                |choice| matches!(choice, PickerChoice::Single(model) if model.is_security_model()),
            )
    }

    /// Whether this row continues the preceding row's heading (for example,
    /// the second row of a 2x2 wrapped Flagship group).
    pub fn is_continuation(&self) -> bool {
        self.heading.is_empty()
    }
}

impl PickerGrid {
    pub fn offering(enabled: &std::collections::BTreeSet<Backend>) -> Self {
        Self::offering_with_security(enabled, crate::SecurityOffer::default())
    }

    pub fn offering_with_security(
        enabled: &std::collections::BTreeSet<Backend>,
        security: crate::SecurityOffer,
    ) -> Self {
        let mut models = AgentModel::ALL.into_iter();
        let mut rows = Vec::new();
        for row in PICKER_ROWS {
            let choices = models
                .by_ref()
                .take(row.models)
                .filter(|model| model_offered(*model, enabled, security))
                .map(PickerChoice::Single)
                .collect::<Vec<_>>();
            if choices.is_empty() {
                continue;
            }
            let visual_rows = choices.len().div_ceil(MAX_VISUAL_PICKER_COLUMNS);
            let per_row = choices.len().div_ceil(visual_rows);
            for (index, chunk) in choices.chunks(per_row).enumerate() {
                rows.push(PickerGridRow {
                    heading: if index == 0 { row.heading } else { "" },
                    choices: chunk.to_vec(),
                });
            }
        }
        rows.push(PickerGridRow {
            heading: "Every model",
            choices: vec![PickerChoice::Mixed],
        });
        Self { rows }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn every_backend() -> Self {
        Self::offering(&Backend::ALL.into())
    }

    pub fn rows(&self) -> &[PickerGridRow] {
        &self.rows
    }

    pub fn security_rows(&self) -> usize {
        self.rows.iter().filter(|row| row.is_security()).count()
    }

    pub fn continuation_rows(&self) -> usize {
        self.rows.iter().filter(|row| row.is_continuation()).count()
    }

    pub fn without_mixed(mut self) -> Self {
        self.rows
            .retain(|row| !row.choices.contains(&PickerChoice::Mixed));
        self
    }

    pub fn first(&self) -> PickerChoice {
        self.choices().next().unwrap_or(PickerChoice::Mixed)
    }

    pub fn choices(&self) -> impl Iterator<Item = PickerChoice> + '_ {
        self.rows.iter().flat_map(|row| row.choices.iter().copied())
    }

    pub fn cell(&self, choice: PickerChoice) -> Option<(usize, usize)> {
        self.rows.iter().enumerate().find_map(|(row, options)| {
            options
                .choices
                .iter()
                .position(|candidate| *candidate == choice)
                .map(|column| (row, column))
        })
    }

    /// Arrow-key navigation over the grid: horizontal moves wrap within the row, vertical moves
    /// clamp to narrower rows (so Mixed catches any column), and missing choices reset to
    /// `first()`.
    pub fn moved(&self, choice: PickerChoice, columns: i32, rows: i32) -> PickerChoice {
        let Some((row, column)) = self.cell(choice) else {
            return self.first();
        };
        let here = i32::try_from(self.rows[row].choices.len())
            .unwrap_or(1)
            .max(1);
        let height = i32::try_from(self.rows.len()).unwrap_or(1).max(1);
        let column = (i32::try_from(column).unwrap_or(0) + columns).rem_euclid(here);
        let row = usize::try_from((i32::try_from(row).unwrap_or(0) + rows).rem_euclid(height))
            .unwrap_or(0);
        let options = &self.rows[row].choices;
        let column = usize::try_from(column)
            .unwrap_or(0)
            .min(options.len().saturating_sub(1));
        options.get(column).copied().unwrap_or_else(|| self.first())
    }
}
