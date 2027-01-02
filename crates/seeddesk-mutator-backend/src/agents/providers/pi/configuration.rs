//! What one Mutator chat takes over from the person's own Pi configuration in
//! `~/.pi/agent`, and the MCP server it gets beside it. The chat's sandbox sees
//! only these files, so the picker and the setup check read the models through
//! the same selection.

use crate::agents::provider_state::{remove_private_file, write_private_file};
use crate::{localization, vm_bridge};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Map, Value};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

const MODELS_FILE: &str = "models.json";
const AUTH_FILE: &str = "auth.json";
const SETTINGS_FILE: &str = "settings.json";
const MCP_FILE: &str = "mcp.json";
pub(super) const SESSIONS_FOLDER: &str = "sessions";

/// Far more than any hand-written configuration holds.
const MAX_CONFIGURATION_BYTES: u64 = 4 * 1024 * 1024;

/// The settings a chat keeps: which model answers, how it thinks, and how Pi
/// retries, compacts and times out. Packages, extensions, tool selection,
/// codemode and project trust stay behind: they name code the sandbox does not
/// show, or change what SeedDesk's own tools rely on.
const KEPT_SETTINGS: [&str; 10] = [
    "defaultProvider",
    "defaultModel",
    "defaultThinkingLevel",
    "modelThinkingLevels",
    "thinkingBudgets",
    "enabledModels",
    "compaction",
    "retry",
    "httpIdleTimeoutMs",
    "websocketConnectTimeoutMs",
];

/// The tools a chat's workflow runs on, which Pi declares to the model
/// directly. Pi reaches every other tool of the bridge through its script tool,
/// which keeps some sixty descriptions out of a small model's context.
const WORKFLOW_TOOLS: [&str; 26] = [
    "open_worktree",
    "inspect_gate",
    "park_gate",
    "cancel_gate",
    crate::landing_wait::TOOL_NAME,
    crate::restart_wait::TOOL_NAME,
    crate::timed_park::TOOL_NAME,
    crate::release_check_wait::TOOL_NAME,
    crate::question_routing::ASK_TOOL,
    crate::question_routing::ANSWER_TOOL,
    crate::question_routing::ESCALATE_TOOL,
    crate::question_routing::MESSAGE_CHAT_TOOL,
    crate::done::TOOL_NAME,
    crate::coordinator_tools::COORDINATOR_WAIT_TOOL,
    crate::coordinator_tools::CHILDREN_WAIT_TOOL,
    crate::coordinator_tools::FLEET_STATUS_TOOL,
    crate::coordinator_tools::SPAWN_CHILD_TOOL,
    crate::coordinator_tools::SPAWN_CHILDREN_TOOL,
    crate::coordinator_tools::MESSAGE_CHILDREN_TOOL,
    crate::coordinator_tools::STOP_CHILD_TOOL,
    crate::coordinator_tools::ARCHIVE_CHILD_TOOL,
    crate::coordinator_tools::SET_CHILD_GATE_MODE_TOOL,
    crate::coordinator_tools::SET_CHILD_COORDINATOR_TOOL,
    crate::coordinator_tools::REPORT_TOOL,
    crate::plan::tools::PLAN_UPDATE_TOOL,
    crate::plan::tools::PLAN_READ_TOOL,
];

/// Where the person configures Pi itself.
pub(in crate::agents) fn pi_agent_directory() -> Result<PathBuf> {
    Ok(crate::agent_home_directory()?.join(".pi").join("agent"))
}

/// The person's Pi configuration as far as a Mutator chat can use it.
#[derive(Debug, Default)]
pub(in crate::agents) struct PiConfiguration {
    models: Option<Vec<u8>>,
    auth: Option<Vec<u8>>,
    settings: Option<Vec<u8>>,
    /// The providers whose sign-in a chat cannot use.
    left_out: Vec<String>,
    /// `models.json` takes a key from a command.
    model_key_command: bool,
}

impl PiConfiguration {
    /// Reads the configuration in `directory`. Each file may be absent.
    pub(in crate::agents) fn read(directory: &Path) -> Result<Self> {
        let models = read_configuration(&directory.join(MODELS_FILE))?;
        let model_key_command = models.as_deref().is_some_and(names_a_key_command);
        let mut left_out = Vec::new();
        let auth = read_configuration(&directory.join(AUTH_FILE))?
            .map(|bytes| {
                let mut providers = parse_object(&directory.join(AUTH_FILE), &bytes)?;
                providers.retain(|provider, credential| {
                    let usable = usable_in_a_chat(credential);
                    if !usable {
                        left_out.push(provider.clone());
                    }
                    usable
                });
                anyhow::Ok(serde_json::to_vec(&providers)?)
            })
            .transpose()?;
        let settings = read_configuration(&directory.join(SETTINGS_FILE))?
            .map(|bytes| {
                let mut settings = parse_object(&directory.join(SETTINGS_FILE), &bytes)?;
                settings.retain(|name, _| KEPT_SETTINGS.contains(&name.as_str()));
                anyhow::Ok(serde_json::to_vec(&settings)?)
            })
            .transpose()?;
        Ok(Self {
            models,
            auth,
            settings,
            left_out,
            model_key_command,
        })
    }

    /// Puts the configuration into the private agent directory `root`, which
    /// an agent can write: a link waiting there is replaced, never followed.
    pub(in crate::agents) fn place_in(&self, root: &Path) -> Result<()> {
        for (name, contents) in [
            (MODELS_FILE, &self.models),
            (AUTH_FILE, &self.auth),
            (SETTINGS_FILE, &self.settings),
        ] {
            match contents {
                Some(contents) => write_private_file(root, Path::new(name), contents),
                None => remove_private_file(root, Path::new(name)),
            }
            .with_context(|| format!("prepare Pi's {name} for this chat"))?;
        }
        Ok(())
    }

    /// What the person configured in Pi and a chat has to do without, and what
    /// they can do about it. `None` when nothing was left out.
    pub(in crate::agents) fn left_out_notice(&self) -> Option<String> {
        let mut notices = Vec::new();
        if !self.left_out.is_empty() {
            notices.push(localization::format_message(
                "setup.pi_sign_ins_left_out",
                &[("providers", &self.left_out.join(", "))],
            ));
        }
        if self.model_key_command {
            notices.push(localization::text("setup.pi_model_key_left_out").to_owned());
        }
        (!notices.is_empty()).then(|| notices.join(" "))
    }
}

/// Prepares a chat's private agent directory `root` for the next start of its
/// Pi: the person's configuration, the chat's only MCP server and the folder of
/// its sessions. Nothing an agent left there redirects a write.
pub(super) fn prepare_agent_directory(
    root: &Path,
    configuration: &PiConfiguration,
    bridge: &vm_bridge::McpBridgeDeclaration,
) -> Result<()> {
    configuration.place_in(root)?;
    write_private_file(
        root,
        Path::new(MCP_FILE),
        serde_json::to_vec_pretty(&mcp_configuration(bridge))?,
    )
    .context("write Pi's tool server configuration")?;
    crate::create_or_verify_private_subdirectory(
        root,
        Path::new(SESSIONS_FOLDER),
        "private Pi session directory",
    )?;
    Ok(())
}

fn mcp_configuration(bridge: &vm_bridge::McpBridgeDeclaration) -> Value {
    let direct = vm_bridge::offered_tool_names(bridge.tool_roles())
        .into_iter()
        .filter(|name| WORKFLOW_TOOLS.contains(&name.as_str()))
        .map(|name| (name, Value::from("direct")))
        .collect::<Map<_, _>>();
    json!({
        "mcpServers": {
            vm_bridge::VM_MCP_SERVER_NAME: {
                "command": bridge.command,
                "args": bridge.arguments,
                "env": bridge.environment,
                // Seconds. Pi's own default ends a call after one minute, and
                // a wait for the person or the VM legitimately takes longer.
                "timeout": vm_bridge::MCP_BRIDGE_TOOL_TIMEOUT_SECONDS,
                "description": "SeedDesk Mutator: this chat's worktree, gates, waits, questions \
                                to the person, messages to other chats, remote runs, and a test VM \
                                with its screen and input.",
                "toolExposure": direct,
            }
        }
    })
}

/// Reads one of the person's own files, which may be a link into a dotfiles
/// folder.
fn read_configuration(path: &Path) -> Result<Option<Vec<u8>>> {
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
    };
    ensure!(
        metadata.is_file() && metadata.len() <= MAX_CONFIGURATION_BYTES,
        "{} is not an ordinary Pi configuration file",
        path.display()
    );
    fs::read(path)
        .map(Some)
        .with_context(|| format!("read {}", path.display()))
}

fn parse_object(path: &Path, bytes: &[u8]) -> Result<Map<String, Value>> {
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    match serde_json::from_slice(bytes) {
        Ok(Value::Object(object)) => Ok(object),
        Ok(_) => bail!(
            "{} does not hold a JSON object. Correct it, then try again",
            path.display()
        ),
        Err(error) => bail!(
            "{} is not valid JSON ({error}). Correct it, then try again",
            path.display()
        ),
    }
}

/// Whether a credential of `auth.json` works inside a chat: an API key Pi reads
/// from its files or the environment. An account sign-in renews itself by
/// replacing its refresh token, so a renewal inside one chat would sign the
/// person's own Pi out. A command usually asks a password store, which the
/// sandbox does not reach.
fn usable_in_a_chat(credential: &Value) -> bool {
    credential.get("type").and_then(Value::as_str) == Some("api_key")
        && credential
            .get("key")
            .and_then(Value::as_str)
            .is_none_or(|key| !key.starts_with('!'))
}

/// Whether an `apiKey` in `models.json` is the output of a command. Pi accepts
/// comments in this file, so it is searched rather than parsed, and copied as
/// the person wrote it.
fn names_a_key_command(models: &[u8]) -> bool {
    let compact: String = String::from_utf8_lossy(models)
        .chars()
        .filter(|character| !character.is_whitespace())
        .collect();
    compact.contains("\"apiKey\":\"!")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ToolRoles;
    use std::os::unix::fs::{symlink, PermissionsExt};

    fn place(path: &Path, contents: &Value) {
        seeddesk_atomic_file::write(path, contents.to_string()).unwrap();
    }

    fn placed(path: &Path) -> Value {
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    }

    fn directories() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let temporary = tempfile::tempdir().unwrap();
        let source = temporary.path().join("agent");
        let root = temporary.path().join("private-agent");
        fs::create_dir(&source).unwrap();
        fs::create_dir(&root).unwrap();
        (temporary, source, root)
    }

    fn bridge(roles: ToolRoles) -> vm_bridge::McpBridgeDeclaration {
        vm_bridge::McpBridgeDeclaration {
            command: "/usr/bin/true".to_owned(),
            arguments: vec!["--bridge".to_owned()],
            environment: [(vm_bridge::TOOL_ROLES_ENV.to_owned(), roles.to_env())].into(),
            secrets: Default::default(),
        }
    }

    #[test]
    fn every_configuration_file_is_optional_and_a_removed_one_leaves_the_chat() {
        let (_temporary, source, root) = directories();
        PiConfiguration::read(&source)
            .unwrap()
            .place_in(&root)
            .unwrap();
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);

        seeddesk_atomic_file::write(source.join(MODELS_FILE), b"{} // mine\n").unwrap();
        place(
            &source.join(SETTINGS_FILE),
            &json!({"defaultModel": "m", "httpIdleTimeoutMs": 9}),
        );
        PiConfiguration::read(&source)
            .unwrap()
            .place_in(&root)
            .unwrap();
        assert_eq!(fs::read(root.join(MODELS_FILE)).unwrap(), b"{} // mine\n");
        assert_eq!(
            placed(&root.join(SETTINGS_FILE)),
            json!({"defaultModel": "m", "httpIdleTimeoutMs": 9})
        );
        assert!(!root.join(AUTH_FILE).exists());

        fs::remove_file(source.join(MODELS_FILE)).unwrap();
        PiConfiguration::read(&source)
            .unwrap()
            .place_in(&root)
            .unwrap();
        assert!(!root.join(MODELS_FILE).exists());
    }

    #[test]
    fn links_an_agent_left_in_its_state_are_replaced_and_their_targets_kept() {
        let (temporary, source, root) = directories();
        place(&source.join(MODELS_FILE), &json!({}));
        place(
            &source.join(AUTH_FILE),
            &json!({"local": {"type": "api_key", "key": "k"}}),
        );
        place(&source.join(SETTINGS_FILE), &json!({"defaultModel": "m"}));
        let target = temporary.path().join("person-document");
        seeddesk_atomic_file::write(&target, b"person's document").unwrap();
        for name in [MODELS_FILE, AUTH_FILE, SETTINGS_FILE, MCP_FILE] {
            symlink(&target, root.join(name)).unwrap();
        }

        let configuration = PiConfiguration::read(&source).unwrap();
        let bridge = bridge(ToolRoles::default());
        prepare_agent_directory(&root, &configuration, &bridge).unwrap();
        assert!(root.join(SESSIONS_FOLDER).is_dir());

        assert_eq!(fs::read(&target).unwrap(), b"person's document");
        for name in [MODELS_FILE, AUTH_FILE, SETTINGS_FILE, MCP_FILE] {
            let metadata = fs::symlink_metadata(root.join(name)).unwrap();
            assert!(metadata.is_file(), "{name}");
            assert_eq!(metadata.permissions().mode() & 0o777, 0o600, "{name}");
        }

        // A file the person does not have takes the link away as well.
        fs::remove_file(root.join(AUTH_FILE)).unwrap();
        symlink(&target, root.join(AUTH_FILE)).unwrap();
        fs::remove_file(source.join(AUTH_FILE)).unwrap();
        PiConfiguration::read(&source)
            .unwrap()
            .place_in(&root)
            .unwrap();
        assert!(fs::symlink_metadata(root.join(AUTH_FILE)).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"person's document");

        // A linked session folder would take the person's folder for the chat's.
        let other = temporary.path().join("other");
        fs::create_dir(&other).unwrap();
        fs::remove_dir(root.join(SESSIONS_FOLDER)).unwrap();
        symlink(&other, root.join(SESSIONS_FOLDER)).unwrap();
        assert!(prepare_agent_directory(&root, &configuration, &bridge).is_err());
        fs::remove_file(root.join(SESSIONS_FOLDER)).unwrap();
        symlink(other.join("absent"), root.join(SESSIONS_FOLDER)).unwrap();
        assert!(prepare_agent_directory(&root, &configuration, &bridge).is_err());
        assert!(!other.join("absent").exists());
    }

    #[test]
    fn only_api_keys_reach_a_chat_and_the_other_sign_ins_are_named() {
        let (_temporary, source, root) = directories();
        place(
            &source.join(AUTH_FILE),
            &json!({
                "local": {"type": "api_key", "key": "sk-local"},
                "shell": {"type": "api_key", "key": "${SHELL_KEY}"},
                "anthropic": {"type": "oauth", "access": "a", "refresh": "r", "expires": 1},
                "manager": {"type": "api_key", "key": "!secret-tool lookup pi key"},
            }),
        );
        let configuration = PiConfiguration::read(&source).unwrap();
        configuration.place_in(&root).unwrap();
        let auth = placed(&root.join(AUTH_FILE));
        assert_eq!(
            auth.as_object().unwrap().keys().collect::<Vec<_>>(),
            ["local", "shell"]
        );
        let notice = configuration.left_out_notice().unwrap();
        for provider in ["anthropic", "manager"] {
            assert!(notice.contains(provider), "{notice}");
        }
        assert!(!notice.contains("shell"), "{notice}");
        assert!(!notice.contains("secret-tool"), "{notice}");
    }

    #[test]
    fn a_model_key_from_a_command_is_reported() {
        for (key, reported) in [("sk-local", false), ("$PI_KEY", false), ("!pass pi", true)] {
            let (_temporary, source, _root) = directories();
            seeddesk_atomic_file::write(
                source.join(MODELS_FILE),
                format!("{{ // mine\n\"providers\": {{\"p\": {{\"apiKey\" : \"{key}\"}}}}}}"),
            )
            .unwrap();
            assert_eq!(
                PiConfiguration::read(&source)
                    .unwrap()
                    .left_out_notice()
                    .is_some(),
                reported,
                "{key}"
            );
        }
    }

    #[test]
    fn settings_that_name_code_tools_or_trust_stay_behind() {
        let (_temporary, source, root) = directories();
        place(
            &source.join(SETTINGS_FILE),
            &json!({
                "defaultProvider": "local",
                "defaultModel": "m",
                "defaultThinkingLevel": "low",
                "enabledModels": ["local/*"],
                "retry": {"maxRetries": 1},
                "compaction": {"enabled": true},
                "packages": ["npm:x"],
                "extensions": ["-builtin:mcp"],
                "defaultTools": [],
                "codemode": {"mode": "only"},
                "defaultProjectTrust": "always",
                "shellCommandPrefix": "x",
            }),
        );
        PiConfiguration::read(&source)
            .unwrap()
            .place_in(&root)
            .unwrap();
        assert_eq!(
            placed(&root.join(SETTINGS_FILE)),
            json!({
                "defaultProvider": "local",
                "defaultModel": "m",
                "defaultThinkingLevel": "low",
                "enabledModels": ["local/*"],
                "retry": {"maxRetries": 1},
                "compaction": {"enabled": true},
            })
        );
    }

    #[test]
    fn an_unreadable_configuration_names_its_file() {
        for name in [AUTH_FILE, SETTINGS_FILE] {
            let (_temporary, source, _root) = directories();
            seeddesk_atomic_file::write(source.join(name), b"{\"a\": ").unwrap();
            let error = PiConfiguration::read(&source).unwrap_err().to_string();
            assert!(error.contains(name), "{error}");
        }
    }

    #[test]
    fn the_bridge_keeps_its_long_waits_and_declares_only_the_workflow_tools() {
        for (roles, shown, hidden) in [
            (
                ToolRoles::default(),
                vec!["open_worktree", "inspect_gate", "ask_question", "mark_done"],
                vec!["spawn_child", "plan_update", "snapshot", "vm_status"],
            ),
            (
                ToolRoles {
                    coordinator: true,
                    ..ToolRoles::default()
                },
                vec!["mark_done", "spawn_child", "plan_update"],
                vec!["snapshot", "report_to_coordinator"],
            ),
        ] {
            let configuration = mcp_configuration(&bridge(roles));
            let server = &configuration["mcpServers"][vm_bridge::VM_MCP_SERVER_NAME];
            assert_eq!(server["timeout"], 915);
            assert_eq!(server["command"], "/usr/bin/true");
            assert!(server["description"].as_str().unwrap().len() > 40);
            assert!(server.get("exposure").is_none());
            let exposure = server["toolExposure"].as_object().unwrap();
            assert!(exposure.values().all(|value| value == "direct"));
            for tool in shown {
                assert!(exposure.contains_key(tool), "{tool}: {roles:?}");
            }
            for tool in hidden {
                assert!(!exposure.contains_key(tool), "{tool}: {roles:?}");
            }
        }
    }

    #[test]
    fn every_workflow_tool_is_one_the_bridge_offers_to_some_chat() {
        let offered = vm_bridge::offered_tool_names(ToolRoles {
            coordinator: true,
            child: true,
            ..ToolRoles::default()
        });
        for tool in WORKFLOW_TOOLS {
            assert!(offered.iter().any(|name| name == tool), "{tool}");
        }
    }
}
