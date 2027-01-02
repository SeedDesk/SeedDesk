use super::codex_configuration::declared_mcp_servers_at;
use super::model::Backend;
use crate::{vm_bridge, AgentSession, ChatProcessLease};
use anyhow::Result;
use seeddesk_workflow::quarantine_review_tools::BRIDGE_TOOLS;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Clone, Debug)]
pub struct AgentExecutables {
    pub codex: PathBuf,
    pub claude: PathBuf,
    pub gemini: PathBuf,
    pub pi: PathBuf,
    /// Production paths are discovered again at each check and launch; a
    /// harness may supply fixed paths without consulting the host's installs.
    pub rediscover: bool,
}

impl AgentExecutables {
    /// Read at each launch so an existing guardian and chat host adopt a saved
    /// path without disturbing a provider process already answering a turn.
    pub fn selected(&self, settings: &crate::MutatorSettingsStore) -> anyhow::Result<Self> {
        self.selected_with(settings, super::configured_provider_path)
    }

    pub(super) fn selected_with(
        &self,
        settings: &crate::MutatorSettingsStore,
        mut discover: impl FnMut(Backend) -> anyhow::Result<PathBuf>,
    ) -> anyhow::Result<Self> {
        let mut selected = self.clone();
        let overrides = settings.load()?.provider_paths;
        for backend in Backend::ALL {
            let path = if let Some(path) = overrides.get(&backend) {
                path.clone()
            } else if self.rediscover {
                discover(backend)?
            } else {
                self.path(backend).to_path_buf()
            };
            match backend {
                Backend::Codex => selected.codex = path,
                Backend::Claude => selected.claude = path,
                Backend::Gemini => selected.gemini = path,
                Backend::Pi => selected.pi = path,
            }
        }
        selected.rediscover = false;
        Ok(selected)
    }

    pub fn path(&self, backend: Backend) -> &Path {
        match backend {
            Backend::Codex => &self.codex,
            Backend::Claude => &self.claude,
            Backend::Gemini => &self.gemini,
            Backend::Pi => &self.pi,
        }
    }
}

/// How a chat's agent process is launched across restarts: decides only whether Claude gets a
/// session flag or Codex starts vs. resumes its thread, and nothing else.
#[derive(Clone, Copy, Debug)]
pub enum AgentLaunch<'a> {
    /// The conversation's first process. Claude records the conversation under
    /// the identity the Mutator declares; Codex assigns its thread identity
    /// and reports it back.
    Start,
    Resume(&'a AgentSession),
}

#[derive(Clone, Debug)]
pub struct QuarantineEgressHandle {
    pub socket_path: PathBuf,
    /// Shared allow-list of sign-ins SeedDesk placed into a Claude or Codex
    /// Quarantine cell; `None` for Gemini.
    pub accepted_sign_ins: Option<Arc<crate::quarantine::gateway::AcceptedSignIns>>,
}

pub struct ProviderProcessLaunch<'a> {
    pub subagent_limit: Option<usize>,
    pub lease: ChatProcessLease,
    pub conversation: AgentLaunch<'a>,
    /// Disabled for prepared chats because provider questions close on disconnect before the caller
    /// can answer.
    pub native_questions: bool,
    /// Which coordinator tools the provider is shown, and which of their
    /// paragraphs its preamble carries (`coordination.rs`).
    pub tool_roles: crate::ToolRoles,
    pub coordinator_models: Vec<String>,
    pub egress_socket: Option<QuarantineEgressHandle>,
    /// The model a person chose for this new Pi chat in the New Chat or New
    /// App picker. `None` lets Pi select its own configured default.
    pub initial_pi_model: Option<crate::agents::PiModel>,
}
/// What a Codex chat that keeps its plan through the plan tools is started
/// with: its own `update_plan` tool switched off, so the person watches one
/// plan. Every other chat keeps Codex's own default.
fn codex_plan_tool_arguments(bridge: &vm_bridge::McpBridgeDeclaration) -> Vec<String> {
    if bridge.tool_roles().keeps_a_plan() {
        vec![
            "-c".to_owned(),
            "tools.update_plan.enabled=false".to_owned(),
        ]
    } else {
        Vec::new()
    }
}

/// Codex configuration overrides applied on every Quarantine launch. A
/// reviewer reads untrusted content while holding the provider's sign-in, so
/// these overrides switch off shell, web search, image generation and other
/// tools, while the generated `environments.toml` takes away the execution
/// environment they would run in. Codex reads text files only through its
/// shell, so with it off the reviewer reads, lists and searches with the
/// read-only file tools of SeedDesk's own tool bridge, which runs in the same
/// sandbox ([`codex_quarantine_tool_arguments`]).
/// Model requests go to SeedDesk's local Quarantine gateway (`127.0.0.1:3128`);
/// `openai_base_url` intentionally ends in `/v1` rather than `/backend-api/codex`
/// so Codex sends requests directly to the gateway instead of replacing the
/// base URL via workspace routing and refusing plain HTTP.
pub const CODEX_QUARANTINE_OVERRIDES: [&str; 23] = [
    "features.shell_tool=false",
    "features.unified_exec=false",
    "web_search=\"disabled\"",
    "features.image_generation=false",
    "features.plugins=false",
    "features.apps=false",
    "features.browser_use=false",
    "features.computer_use=false",
    "features.hooks=false",
    "features.skill_search=false",
    "features.skip_host_skill_discovery=true",
    "analytics.enabled=false",
    "feedback.enabled=false",
    "check_for_update_on_startup=false",
    "sandbox_mode=\"read-only\"",
    "approval_policy=\"never\"",
    "cli_auth_credentials_store=\"file\"",
    "project_doc_max_bytes=0",
    "project_doc_fallback_filenames=[]",
    "project_root_markers=[]",
    "openai_base_url=\"http://127.0.0.1:3128/v1\"",
    "chatgpt_base_url=\"http://127.0.0.1:3128/backend-api/\"",
    "features.enable_request_compression=false",
];

/// Which tools of SeedDesk's bridge a Quarantine Codex sees, and that it runs
/// them, each by its exact name. Codex refuses a server's tool that is not
/// marked read-only when nobody may be asked (`approval_policy="never"`).
fn codex_quarantine_tool_arguments() -> Vec<String> {
    let server = vm_bridge::VM_MCP_SERVER_NAME;
    let names = BRIDGE_TOOLS.map(|tool| format!("\"{tool}\"")).join(",");
    std::iter::once(format!("mcp_servers.{server}.enabled_tools=[{names}]"))
        .chain(
            BRIDGE_TOOLS
                .map(|tool| format!("mcp_servers.{server}.tools.{tool}.approval_mode=\"approve\"")),
        )
        .flat_map(|setting| ["-c".to_owned(), setting])
        .collect()
}

pub fn codex_account_arguments(
    bridge: &vm_bridge::McpBridgeDeclaration,
    profile: &Path,
    file_credentials: bool,
    native_questions: bool,
) -> Result<Vec<String>> {
    let configuration = profile.join("config.toml");
    codex_account_arguments_reading(
        bridge,
        &configuration,
        &configuration,
        file_credentials,
        native_questions,
    )
}

/// [`codex_account_arguments`] with Codex's `config.toml` opened at
/// `configuration`, which messages call `named`: they differ where SeedDesk
/// opens the file through a folder it holds.
pub fn codex_account_arguments_reading(
    bridge: &vm_bridge::McpBridgeDeclaration,
    configuration: &Path,
    named: &Path,
    file_credentials: bool,
    native_questions: bool,
) -> Result<Vec<String>> {
    let quarantine = bridge.tool_roles().quarantine.is_some();
    let mut arguments = bridge.codex_arguments(&declared_mcp_servers_at(configuration, named)?);
    arguments.extend(codex_plan_tool_arguments(bridge));
    if quarantine {
        for override_pair in CODEX_QUARANTINE_OVERRIDES {
            arguments.push("-c".into());
            arguments.push(override_pair.into());
        }
        arguments.extend(codex_quarantine_tool_arguments());
    } else {
        if native_questions {
            arguments.extend([
                "-c".into(),
                "features.default_mode_request_user_input=true".into(),
            ]);
        }
        if file_credentials {
            arguments.extend(["-c".into(), "cli_auth_credentials_store=\"file\"".into()]);
        }
    }
    arguments.push("app-server".into());
    Ok(arguments)
}
