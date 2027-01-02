//! Provider discovery without running shell initialization or a provider.
use super::Backend;
use crate::agent_home_directory;
use anyhow::{Context, Result};
use std::{
    collections::BTreeSet,
    ffi::{OsStr, OsString},
    fs,
    io::Read,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

fn command_name(backend: Backend) -> &'static str {
    match backend {
        Backend::Codex => "codex",
        Backend::Claude => "claude",
        Backend::Gemini => "agy",
        Backend::Pi => "pi",
    }
}

pub fn configured_provider_path(backend: Backend) -> Result<PathBuf> {
    let variable = match backend {
        Backend::Codex => "SEEDDESK_CODEX_PATH",
        Backend::Claude => "SEEDDESK_CLAUDE_PATH",
        Backend::Gemini => "SEEDDESK_GEMINI_PATH",
        Backend::Pi => "SEEDDESK_PI_PATH",
    };
    if let Some(path) = std::env::var_os(variable) {
        return Ok(path.into());
    }
    let home = agent_home_directory()?;
    let nvm = std::env::var_os("NVM_DIR")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| home.join(".nvm"));
    Ok(discover_provider_path(
        backend,
        &home,
        Some(
            std::env::var_os("PATH")
                .unwrap_or_else(|| OsString::from("/usr/local/bin:/usr/bin:/bin"))
                .as_os_str(),
        ),
        &nvm,
    ))
}

fn executable(path: &Path) -> bool {
    fs::metadata(path)
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

fn node_version(name: &str) -> Option<[u32; 3]> {
    let mut parts = name.strip_prefix('v')?.split('.');
    let version = [
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
    ];
    parts.next().is_none().then_some(version)
}

fn nvm_bins(nvm: &Path) -> Vec<PathBuf> {
    let versions = nvm.join("versions/node");
    let mut installed = fs::read_dir(&versions)
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let name = entry.file_name();
            let version = node_version(name.to_str()?)?;
            Some((version, entry.path().join("bin")))
        })
        .collect::<Vec<_>>();
    installed.sort_by_key(|entry| std::cmp::Reverse(entry.0));
    // Honor a numeric default (major, minor or complete version), then fall
    // back to the newest installation that actually carries the command.
    let default = fs::read_to_string(nvm.join("alias/default")).ok();
    if let Some(prefix) = default.as_deref().map(str::trim) {
        let prefix = prefix.trim_start_matches('v');
        let components = prefix
            .split('.')
            .map(str::parse::<u32>)
            .collect::<Result<Vec<_>, _>>();
        if let Ok(components) = components {
            if !components.is_empty() && components.len() <= 3 {
                installed.sort_by_key(|(version, _)| !version.starts_with(&components));
            }
        }
    }
    installed.into_iter().map(|(_, bin)| bin).collect()
}

fn discover_provider_path(
    backend: Backend,
    home: &Path,
    path: Option<&OsStr>,
    nvm: &Path,
) -> PathBuf {
    let name = command_name(backend);
    let fallback = home.join(".local/bin").join(name);
    let mut candidates = vec![fallback.clone()];
    if let Some(path) = path {
        candidates.extend(
            std::env::split_paths(path)
                .filter(|path| path.is_absolute())
                .map(|directory| directory.join(name)),
        );
    }
    // npm can install any of these CLIs under an nvm-managed Node version.
    candidates.extend(nvm_bins(nvm).into_iter().map(|bin| bin.join(name)));
    // A Pi the sandbox cannot show is chosen only when there is no other, and
    // is then refused by name.
    let usable = |path: &&PathBuf| {
        executable(path) && !(backend == Backend::Pi && is_pi_installers_copy(home, path))
    };
    candidates
        .iter()
        .find(usable)
        .or_else(|| candidates.iter().find(|path| executable(path)))
        .cloned()
        .unwrap_or(fallback)
}

/// Whether `launcher` starts the Pi that Pi's own installer keeps in
/// `~/.pi/agent/install`. A chat's private Pi folder is mounted over
/// `~/.pi/agent`, so that installation does not exist in its sandbox.
pub(super) fn is_pi_installers_copy(home: &Path, launcher: &Path) -> bool {
    const LAUNCHER_HEAD_BYTES: u64 = 4 * 1024;
    let hidden = home.join(".pi/agent");
    let hidden = fs::canonicalize(&hidden).unwrap_or(hidden);
    if fs::canonicalize(launcher).is_ok_and(|resolved| resolved.starts_with(&hidden)) {
        return true;
    }
    // The installer puts a shell script on the command path, which names the
    // installation it starts.
    let mut head = Vec::new();
    let read = fs::File::open(launcher)
        .and_then(|file| file.take(LAUNCHER_HEAD_BYTES).read_to_end(&mut head));
    let head = String::from_utf8_lossy(&head);
    read.is_ok()
        && head
            .lines()
            .next()
            .filter(|line| line.starts_with("#!"))
            .is_some_and(|line| line.split_whitespace().any(|word| word.ends_with("sh")))
        && ["PI_MANAGED_INSTALL_ROOT", ".pi/agent/install"]
            .iter()
            .any(|marker| head.contains(marker))
}

/// The selected launcher's Node installation, including a launcher reached
/// through a stable symlink outside its original bin directory.
fn node_bin(executable: &Path) -> Option<PathBuf> {
    let resolved = fs::canonicalize(executable).ok()?;
    for ancestor in resolved.ancestors().skip(1) {
        let bin = ancestor.join("bin");
        if ancestor.join("lib/node_modules").is_dir() && self::executable(&bin.join("node")) {
            return Some(bin);
        }
    }
    None
}

pub fn provider_search_path(executable: &Path) -> Result<OsString> {
    let mut directories = Vec::new();
    if let Some(bin) = node_bin(executable) {
        directories.push(bin);
    }
    if let Some(parent) = executable.parent().filter(|parent| parent.is_absolute()) {
        directories.push(parent.to_path_buf());
    }
    if let Some(path) = std::env::var_os("PATH") {
        directories.extend(std::env::split_paths(&path).filter(|path| path.is_absolute()));
    }
    directories.extend(["/usr/local/bin", "/usr/bin", "/bin"].map(PathBuf::from));
    let mut seen = BTreeSet::new();
    directories.retain(|path| seen.insert(path.clone()));
    std::env::join_paths(directories).context("prepare the provider's command search path")
}

/// Restore the selected launcher and its resolved installation. Ordinary
/// executable parents are never grants: they may contain unrelated data.
pub fn provider_installation_paths(_home: &Path, executable: &Path) -> Vec<PathBuf> {
    let mut paths = BTreeSet::new();
    if executable.exists() {
        paths.insert(executable.to_path_buf());
    }
    if let Ok(resolved) = fs::canonicalize(executable) {
        paths.insert(resolved);
    }
    if let Some(bin) = node_bin(executable) {
        if let Some(prefix) = bin.parent() {
            let versioned_nvm = prefix
                .file_name()
                .and_then(OsStr::to_str)
                .and_then(node_version)
                .is_some()
                && prefix.parent().is_some_and(|path| {
                    path.file_name().is_some_and(|name| name == "node")
                        && path.parent().is_some_and(|parent| {
                            parent.file_name().is_some_and(|name| name == "versions")
                        })
                });
            if versioned_nvm {
                paths.insert(prefix.to_path_buf());
            } else {
                paths.insert(bin.join("node"));
                if let Ok(resolved) = fs::canonicalize(executable) {
                    if let Some(package) = resolved
                        .ancestors()
                        .find(|path| path.join("package.json").is_file())
                    {
                        paths.insert(package.to_path_buf());
                    }
                }
            }
        }
    }
    paths.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn install(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        seeddesk_atomic_file::write(path, b"#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn the_pi_of_its_own_installer_is_recognised_and_never_preferred() {
        let temporary = tempfile::tempdir().unwrap();
        let home = temporary.path();
        let nvm = home.join(".nvm");
        let managed = home.join(".pi/agent/install/releases/1.12.0/bin/pi");
        install(&managed);
        let launcher = home.join(".local/bin/pi");
        let npm = home.join("npm/bin/pi");
        fs::create_dir_all(launcher.parent().unwrap()).unwrap();
        symlink(&managed, &launcher).unwrap();
        assert!(is_pi_installers_copy(home, &launcher));
        let found = |path: Option<&OsStr>| discover_provider_path(Backend::Pi, home, path, &nvm);
        let npm_bin = npm.parent().map(Path::as_os_str);
        assert_eq!(found(npm_bin), launcher, "no other Pi is installed");
        install(&npm);
        assert!(!is_pi_installers_copy(home, &npm));
        assert_eq!(found(npm_bin), npm);

        // The installer's launcher is a script that names its installation.
        fs::remove_file(&launcher).unwrap();
        seeddesk_atomic_file::write(
            &launcher,
            b"#!/bin/sh\nexport PI_MANAGED_INSTALL_ROOT=\"$HOME/.pi/agent/install\"\nexec pi\n",
        )
        .unwrap();
        fs::set_permissions(&launcher, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(is_pi_installers_copy(home, &launcher));
        assert_eq!(found(npm_bin), npm);
    }

    #[test]
    fn discovery_finds_standard_path_and_numeric_nvm_versions_without_a_fixed_release() {
        let temporary = tempfile::tempdir().unwrap();
        let home = temporary.path();
        let nvm = home.join(".nvm");
        let old = nvm.join("versions/node/v9.9.9/bin/codex");
        let new = nvm.join("versions/node/v100.2.1/bin/codex");
        install(&old);
        install(&new);
        assert_eq!(
            discover_provider_path(Backend::Codex, home, None, &nvm),
            new
        );
        fs::create_dir_all(nvm.join("alias")).unwrap();
        seeddesk_atomic_file::write(nvm.join("alias/default"), b"9\n").unwrap();
        assert_eq!(
            discover_provider_path(Backend::Codex, home, None, &nvm),
            old
        );
        let path_cli = home.join("tools/bin/codex");
        install(&path_cli);
        assert_eq!(
            discover_provider_path(
                Backend::Codex,
                home,
                path_cli.parent().map(Path::as_os_str),
                &nvm
            ),
            path_cli
        );
        let standard = home.join(".local/bin/codex");
        install(&standard);
        assert_eq!(
            discover_provider_path(Backend::Codex, home, None, &nvm),
            standard
        );
    }

    #[test]
    fn automatic_choices_find_installs_and_upgrades_after_startup_while_overrides_stay_fixed() {
        let (temporary, repository) = crate::tests_prelude::test_repository();
        let settings = crate::MutatorSettingsStore::open(&repository).unwrap();
        let home = temporary.path().join("home");
        let nvm = home.join(".nvm");
        let defaults = super::super::AgentExecutables {
            codex: discover_provider_path(Backend::Codex, &home, None, &nvm),
            claude: discover_provider_path(Backend::Claude, &home, None, &nvm),
            gemini: discover_provider_path(Backend::Gemini, &home, None, &nvm),
            pi: discover_provider_path(Backend::Pi, &home, None, &nvm),
            rediscover: true,
        };
        let selected = || {
            defaults
                .selected_with(&settings, |backend| {
                    Ok(discover_provider_path(backend, &home, None, &nvm))
                })
                .unwrap()
        };
        assert_eq!(selected().codex, defaults.codex);
        let first = nvm.join("versions/node/v9.9.9/bin/codex");
        install(&first);
        assert_eq!(selected().codex, first);
        let upgraded = nvm.join("versions/node/v100.2.1/bin/codex");
        install(&upgraded);
        assert_eq!(selected().codex, upgraded);
        settings
            .set_provider_path(Backend::Codex, Some(first.clone()))
            .unwrap();
        assert_eq!(selected().codex, first);
        settings.set_provider_path(Backend::Codex, None).unwrap();
        assert_eq!(selected().codex, upgraded);
        let mut fixed = defaults.clone();
        fixed.rediscover = false;
        assert_eq!(
            fixed
                .selected_with(&settings, |_| panic!("a fixed path must stay fixed"))
                .unwrap()
                .codex,
            defaults.codex
        );
    }

    #[test]
    fn a_system_npm_prefix_is_explicitly_granted_in_an_empty_root() {
        let temporary = tempfile::tempdir().unwrap();
        let home = temporary.path().join("home");
        let prefix = temporary.path().join("usr");
        let cli = prefix.join("lib/node_modules/provider/cli.js");
        let launcher = prefix.join("bin/codex");
        install(&cli);
        install(&prefix.join("bin/node"));
        symlink("../lib/node_modules/provider/cli.js", &launcher).unwrap();
        assert_eq!(
            discover_provider_path(
                Backend::Codex,
                &home,
                Some(prefix.join("bin").as_os_str()),
                &home.join(".nvm")
            ),
            launcher
        );
        let restored = provider_installation_paths(&home, &launcher);
        assert!(restored.contains(&prefix.join("bin/node")));
        assert!(!restored.contains(&prefix));
        assert_eq!(
            std::env::split_paths(&provider_search_path(&launcher).unwrap()).next(),
            Some(prefix.join("bin"))
        );
    }

    #[test]
    fn a_stable_npm_launcher_restores_its_installation_and_node_without_the_whole_home() {
        let temporary = tempfile::tempdir().unwrap();
        let home = temporary.path();
        let prefix = home.join(".nvm/versions/node/v22.1.0");
        let cli = prefix.join("lib/node_modules/provider/cli.js");
        install(&cli);
        install(&prefix.join("bin/node"));
        let link = home.join("provider");
        symlink(&cli, &link).unwrap();
        let restored = provider_installation_paths(home, &link);
        assert!(restored.contains(&link));
        assert!(restored.contains(&prefix));
        assert!(!restored.contains(&home.to_path_buf()));
        assert_eq!(
            std::env::split_paths(&provider_search_path(&link).unwrap()).next(),
            Some(prefix.join("bin"))
        );
    }
}
