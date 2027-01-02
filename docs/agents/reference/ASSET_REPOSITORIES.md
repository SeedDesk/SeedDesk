# Asset Repositories: repository and application workflow

An Asset Repository is a Git repository of SeedDesk apps, themes, or both, added on Settings' **Asset Repositories** page. Each is **external** (somebody else's, default) or **co-developed** (the person's own development repository, chosen deliberately):
- Adding a **co-developed** repository consents to build/run every commit of its apps and install its data assets.
- An **external** repository builds and installs nothing until the person approves one exact commit ([Trust](#trust-external-and-co-developed-repositories)).

Configured names, URLs, paths, contents, and commits are private machine configuration: **never record them in any tracked SeedDesk file** (tests, fixtures, comments, or documentation); tools learn the list at runtime. See [ASSET_REPOSITORY_THEMES.md](ASSET_REPOSITORY_THEMES.md) for theme authoring, installation, and mixed previews.

**Naming:** User-facing text uses **Asset Repositories**. On-disk, cross-repo, and IPC names keep the `app repositories` spelling: `app-repositories` configuration file and store directories, `app-repositories/<name>/` path prefix, `SEEDDESK_APP_REPOSITORIES` and the other environment variables, `seeddesk-app-repository.toml`, JSON fields (e.g., a proposal's `app_repositories`), lock purposes, and the `app-repository-build` check-history source.

**Dependency and policy boundaries:** Repositories depend on SeedDesk, never the reverse. Apps use only root `TestJobDefinitions.json`'s `app_api_crates` (via `scripts/app_api.py`'s interface) and `scripts/app.mk`. Each app owns its lockfile. SeedDesk license/dependency policy applies unless the repository explicitly opts out. A repository app never replaces or hides a built-in: SeedDesk refuses to install one with a built-in's identifier or title, or one declaring `unlisted` ([Installing](#installing-a-repositorys-apps)).

## What a repository holds

SeedDesk builds each app separately. Non-hidden top-level package directories hold an app (`seeddesk-app.toml`) or a theme (`seeddesk-asset.toml`), never both:

```text
seeddesk-app-repository.toml      optional policy choices
tjm.json                          mappings for top-level tracked files
README.md, .gitignore, ...
AGENTS.md                         optional repository instructions
<app-id>/
    seeddesk-app.toml
    Cargo.toml, Cargo.lock        independent [workspace]
    Makefile                      includes SEEDDESK_ROOT/scripts/app.mk
    TestJobDefinitions.json
    test-capabilities.json, test-exclusions.json  optional participation
    tjm.json
    src/, third-party/, ...
<theme-id>/
    seeddesk-asset.toml, theme.json   theme file named by asset manifest
    TestJobDefinitions.json, tjm.json
```

**Workspace and package invariants:**
- Each app is its own Cargo workspace: its `Cargo.toml` declares `[workspace]` with no `package.workspace`, and the repository has no top-level `Cargo.toml` or `Cargo.lock`. Violations are refused by `scripts/app_catalog.py` and recorded as a profile problem by `capabilities::inspect_repository_packages`, blocking commit approval.
- Every folder declaring `TestJobDefinitions.json` must be an app or theme; `scripts/test_job_model.py` refuses one with neither manifest.
- Apps follow [docs/agents/reference/APPS.md](APPS.md), unchanged when moved between repositories and SeedDesk. App ID equals its directory name. Source/build identities distinguish own files (`app-repositories/<name>/<id>/...` at the repository commit) from shared files (`crates/apps/...` at the SeedDesk commit). Use `widget_source!`, never written source paths; repositories contain no shared SeedDesk source.
- An app's ID and every title (all languages, case-insensitively) must differ from every built-in and from Terminal and Mutator (`seeddesk_core::repository_apps::OWN_PROGRAM_TITLES`); only its file claims may take over a built-in's. It may not declare `unlisted` (reserved for SeedDesk's check programs).
- No title (any language) or place title may contain characters that draw nothing or reorder text: Unicode general categories `Cf`, `Zl`, `Zp`, every space except `U+0020`, and default-ignorable code points (including bidirectional controls). `scripts/app_catalog.py` refuses them via `unicodedata`; the broker's catalogue check and approval page's manifest reader mirror the same set as range tables (`invisible_text.rs` in `seeddesk-core` and `seeddesk-asset-repositories`), enforced in parity by `tests/vm/test_app_catalog.py`.
- Themes use qualified identities so local names never replace each other or `Original`; theme-only repositories need no app/Cargo build.

**Capabilities (`[capabilities]`):** Closed, optional table in `seeddesk-app.toml` declaring access beyond the app's own data and files the person opens with it:

```toml
[capabilities]
network = "none"                 # default; "internet", or { domains = ["api.example.com"] }
midi = false
recording = false                # microphone, or what other programs play
inspect_desktop = false          # read windows, descriptions and desktop state
control_desktop = false          # operate the desktop and other apps
tray = false                     # publish interactive system tray items
hid = [{ vendor = 0x046d, product = 0xc52b }]
mutator_attention = false
keyring = false
app_ipc = ["clipboard"]
host_access = false              # unconfined access to the whole computer
```

- **`inspect_desktop` and `control_desktop`** are independent. Grant `inspect_desktop` only to apps trusted to see other windows' contents; grant `control_desktop` only to apps trusted as much as the person themselves—it operates other apps without confirmation (changing settings/approvals, starting programs outside its sandbox, changing files), effectively granting the person's full non-root/non-administrator access, includes consequential actions, and can disclose information through results. Settings and the Mutator Quarantine card warn prominently whenever a commit declares or adds `control_desktop`. Neither turns an app call into the person's own input.
- **`tray = true`** publishes icons, tooltips, and menus via shared `tray::Item` and receives presses/menu events. It grants no background execution, desktop, or recording permission. The watcher joins only authorized private launch buses. Keep the window usable on `Event::Unavailable` and drop the item on exit.
- **`desktop_access` service:** Send JSON (`service: "desktop_access"`, `version: 1`, `operation`) via the shared desktop service client. Usable only by the verified portal relay for a sandbox launch; the broker supplies launch grants and the generation checks operation and live target:
  - *Inspection:* `applications`, `actions`, and `windows` return `items` and `next` (pass as `offset` until null). Match `window` IDs, not titles. Native application rows include a bounded list of `aliases` from titles and keywords across languages (match locally; launch by `id`). Windows include `focused`, `maximized`, `fullscreen`, `launched`, `launch` (only a launched window consumed the launch; later windows can share its launch number). `await_launch` with `launch` returns that window or null—a recent service launch can still be pending without a visible placeholder or after focus moves; ignore initial `waiting: true` messages until the result, then close the subscription, and keep it separate from other requests so it can be cancelled (cancellation never closes a window). `watch` streams `input` with `locked`, `muted`, and `dictating` booleans.
  - *Control:* `launch` an application or `run` an action by current `id`; pass `window` for `needs_window: true` actions to reject a focus change. `focus` and `close` require `window`. `dispatched` acknowledges dispatch only. Pass returned `launch` with original `window` to guard a close or window action. Use an action's `launch_app` for its equivalent app ID. `maximize` and `fullscreen` take `desired` (boolean) and `window` to set state instead of toggling; matching state gives `result: "unchanged"`. For voice-driven mutations, pass `require_input: true` to reject if the system microphone is muted or dictation started since the last watch event. With Control Desktop, `open_app_folder` takes a `folder` relative to the calling app's private home (no empty, dot, or parent components) and asks File Explorer to open it (`result: "opened"` means a launch was requested; grants no file or chat access and returns no contents).
  - *`invoke`:* Takes `window` and an `invoke` object in existing App Calls request format (`describe` requires inspection; `command`, `press`, `function` require control). Use the described control revision; read `reply`, `error`, and `effect_unknown` (no picture transfer). Concatenate `part` strings through `last: true` before parsing large replies. Refusals return `result: "refused"` with `reason`. Never infer failure from a lost connection and auto-repeat a mutating call. For file parameters: open accessible regular files in the calling sandbox via `desktop_service::open_call_file`, pass 0-based indices in `arguments` and a top-level `files` array of plain `name` and byte `size` objects in the same order, check `FunctionInfo::check_delivered`, then call `SubscriptionToken::subscribe_with_files`; the portal hands on detached read-only views (neither broker nor receiving app opens a caller path), and the provider checks the current typed declaration before acting.
  - *`disconnect_domains`:* A domain-restricted app may permanently give up its launch proxy after setup (cannot disable unrestricted networking). Wait for `offline: true` before local processing; open tunnels end too, and only a new launch can download again.
- **Validation, risk, and sandbox bounds:**
  - `domains`: 1–32 distinct lowercase ASCII DNS hostnames, ≤253 bytes, ≥2 labels (no IP literal, scheme, port, path, or wildcard). `hid`: ≤16 distinct devices with `vendor` and `product` in `1..=0xFFFF`. `app_ipc`: ≤8 distinct identifiers ≤48 bytes in app-ID syntax. Unknown keys and all other values are refused.
  - `scripts/app_catalog.py` validates `[capabilities]`. Catalog schema 12 carries `capabilities` (omitted when all-default); schemas 7–11 read as all-default and offline. `capabilities::parse_app_manifest_capabilities` reads it from a commit tree without building or running anything. `recording` is written to the catalog and approval records only when true.
  - `classify_risk` yields `RiskLevel`: `unconfined_host` (`host_access`), else `network_access` (any network), else `local_access` (MIDI, recording, desktop inspection/control, HID, Mutator attention, keyring, or app IPC), else `isolated_offline`. A repository's `highest_risk` is its riskiest app's. `background = true` is not a capability, but enabling it counts as an escalation ([Trust](#trust-external-and-co-developed-repositories)).
  - Sound playback and GPU rendering are not capabilities: every sandboxed app may play sound and shares host GPU device nodes (`/dev/dri/renderD*`, `/dev/nvidia*`, `/dev/kfd`) with the desktop (exposing GPU driver surface and GPU-hang/VRAM disruption).
  - Every repository app launches in [the app sandbox](#the-app-sandbox) built from its declarations, bounding filesystem, network, bus, and peripheral-device access; no per-app CPU, RAM, `/tmp`/`/run` tmpfs, or PID quotas are enforced. For external repositories, declarations also bound which commits SeedDesk builds, and the sandbox uses the approved capabilities.

**Jobs, `tjm.json`, and test participation:**
- Each app owns `standard_jobs`, its lock/feature graph, and optional test participation declarations using shared vocabulary, probe kinds, and exact selectors for its sources; `check-app-<id>` validates/audits them, and runners retain shared skips, reporting, and all-skipped failure. Map declarations to owning checks and affected runs ([app participation](TEST_CAPABILITIES.md#an-apps-own-declarations)).
- Every directory with tracked files needs `tjm.json`. Files may name their own repository's jobs and only SeedDesk's `app_facing_jobs` (including `app-catalog` and shared-crate test runs). Job IDs carry the app ID, never another app's or SeedDesk's. No path dependency may leave the app. SeedDesk files cannot name repo-only jobs or VM cases launching repo-only apps—exempting an app being moved out whose repo copy shadows its built-in in the gate's composition ([job model](#a-repository-in-the-job-model)).
- The optional root policy file's mapping names every app's `check-app-<id>` and `osv-app-<id>`. **Read repository `AGENTS.md` completely before edits.** The first move-out into an empty repository creates `.gitignore` (with `target/`), enables both policies, adds top mappings, and writes a short README.
- For stale/missing ignored-test inventories, give every `#[ignore = "..."]` an explicit participation reason (bare ignores and nonparticipation reasons are refused) and run:
  ```sh
  python3 /path/to/SeedDesk/scripts/asset_repository.py declare-tests /path/to/repository/app
  ```
  Generates `test-exclusions.json` and mappings, preserves helper/capability declarations, and validates before writing unstaged files (`--check` writes nothing). Review, commit in the repository, and run workspace `make check`.

## Where everything is

All paths live under `HOME`, shared across that user's SeedDesk checkouts; XDG variables never override them so independently launched writers agree:

| Path | Purpose |
| --- | --- |
| `~/.config/seeddesk/app-repositories.json` | Person's configuration |
| `~/.config/seeddesk/app-repository-credentials.json` | Sign-ins taken out of addresses |
| `~/.config/seeddesk/app-repository-approvals.json` | What each external repository's approved commit asks for |
| `~/.config/seeddesk/app-repository-theme-modules.json` | Which theme programs were approved with it |
| `~/.local/share/seeddesk/app-repositories/<name>/` | Read-only-to-agents clone |
| `~/.local/share/seeddesk/app-repositories/.status.json` | Derived status/reports |
| `~/.local/share/seeddesk/app-repositories/.locks/` | Writer locks |
| `~/.local/share/seeddesk/app-repositories/.holds/<name>/` | Clone retention |
| `~/.local/share/seeddesk/app-repositories/.installed/<name>/` | Installed/last-good builds |
| `~/.local/share/seeddesk/app-repositories/.staging/` | Incomplete/retired clones |
| `~/.local/share/seeddesk/asset-themes/catalog.json` | Installed themes |
| `~/.local/share/seeddesk/asset-themes/preview.json` | Scoped theme overlay |

- `~/.config/seeddesk/` is created `0700`; files in it and `.status.json` are owner-only (`0600`), and every write narrows a copy left readable to others. Names never start with dots.
- `crates/seeddesk-asset-repositories` (app API crate; only SeedDesk deps: `seeddesk-atomic-file`, `seeddesk-asset-approvals`) owns formats, names, locks, and holds, and re-exports `seeddesk-asset-approvals` items under their existing paths.
- `crates/seeddesk-asset-approvals` (app API crate; only deps: `serde`, `serde_json`, `libc`) owns the approvals format/reader, `AppCapabilities`, `ApprovedAppCapabilities`, `RiskLevel`, `CapabilityFact`, `CapabilityEscalation`, `RepositoryName`, `is_valid_commit`, `diff_app_capabilities`, and `installed_build_may_run`. The broker depends only on this crate (never `seeddesk-asset-repositories`), so only approvals format or comparison changes reach the stable boundary.

## The configuration

```json
{
  "schema": 2,
  "repositories": [
    {"name": "our-apps", "url": "https://example.invalid/team/our-apps.git", "trust": "co_dev"},
    {"name": "tools", "url": "git@example.invalid:me/tools.git", "branch": "stable",
     "trust": "external", "approved_commit": "<full commit>"}
  ]
}
```

- **Schema and trust:** Every schema-2 entry requires `trust` (`RepositoryTrust::{External, CoDev}`); omitting it makes the file unreadable rather than guessed. Optional `approved_commit` is a full 40- or 64-digit lowercase commit (`is_valid_commit`), kept only for `external`. Schema-1 files (pre-trust) read as every entry `co_dev` with no `approved_commit` and are written back as schema 2 on the next change.
- **Mutation APIs:** `configuration::add` adds `External`; `add_with_trust` names trust; `set_trust(name, trust, approved_commit)` switches trust (keeping the commit only for `External`); `approve_commit` records a commit for an external entry (returns `false` and writes nothing for co-developed or unlisted names). Settings uses `approve_commit_with_profile` and `set_trust_with_profile`, writing capability approvals ([Trust](#trust-external-and-co-developed-repositories)) *first* under the same lock so a failed approval write leaves the list unchanged. Making a repo co-developed, clearing `approved_commit`, or removing it clears its approval record. Invalid commit → `ChangeError::Commit`; unreadable/unwritable approvals → `ChangeError::Io` naming `capability approvals`. Re-adding a listed address with a sign-in preserves its trust and approval.
- **Names and earlier-data warning:** Names derive from the URL basename without `.git`, lowercased with other runs replaced by `-`; collisions, reserved `seeddesk`, and existing unrelated directories reserve names and take numbered suffixes. Stored names stay stable. Per-name state outlives removal: `~/.local/share/seeddesk/app-data/<name>/`, `~/.local/state/seeddesk/warnings/by-repository/<name>/`, `~/.local/state/seeddesk/warnings/dismissed-by-repository/<name>/`, `~/.local/state/seeddesk-lock-cards/by-repository/<name>/`, and (via sandbox identities carrying `<name>`) opened-file grants; the same repository-name rule covers global shortcuts, default programs, and saved-window data so another repository's app taking the same ID does not inherit them. Because a later repository with that name inherits all of it (useful for forks), Settings **Add** calls `configuration::add_unless_earlier_data` under the config lock: if `configuration::earlier_data` finds `app-data/<name>/`, it adds nothing and returns `Added::EarlierData(name)`. The page replaces **Add** with a warning that the new repository's apps can read/change what an earlier repository of that name saved and opened, offering **Add** (retrying for that exact name) and **Cancel**; without that folder, no warning appears.
- **Earlier-installation refusal:** Under the same lock and *before* the earlier-data check, Settings **Add** refuses any name (for every trust and address) while `.installed/<name>/installation.json` exists or cannot be read (`ChangeError::EarlierInstallation`), preventing leftover builds from running under a new approval. Add calls `installation::uninstall_removed` itself and retries; if the installation lock or broker is busy, it asks the person to retry shortly; broker refusals show their detail; it never sends the person to Mutator. An unreadable record is refused with its reason and folder; because every installer pass skips it (`installer.rs`, `load`), the page gives manual steps:
  1. List the layer: `/var/lib/seeddesk/maintenance/seeddeskctl-account user-applications`
  2. Remove each entry naming the repo: `/var/lib/seeddesk/maintenance/seeddeskctl-account update-user-applications --removed ID` ([HOT_RELOAD.md](HOT_RELOAD.md#the-user-application-layer))
  3. Move the folder out of the store (moving the folder alone is insufficient: entries would return and run under the next approval, and the installer would leave them as another source's apps and never replace them).
- **Addresses, branches, and limits:** **Add** accepts only addresses accepted by `remote::check_address` (Git syntax): `https://`, `ssh://`, scp-like `user@host:path`, `file://`, and local paths. It refuses (`ChangeError::Address`, a `remote::Refusal` localized by Settings) unencrypted `http://`, `git://`, `ftp://`, `ftps://`, any other scheme (case-sensitive as in Git, so `HTTPS://` too), `<helper>::` forms, and any non-HTTPS address with a password in userinfo (`ssh://me:secret@host`, `me:secret@host:path`; `ssh://git@host` stays accepted). `validate_url` refuses option-like and control-character URLs. Reading back a list keeps refused addresses so older configs stay readable; the guardian pauses them with a plain message ([Sign-ins](#sign-ins)). Optional `branch` must be a valid Git name (absent follows remote default). At most **32** repositories may be configured.
- **Sign-in stripping:** Stored addresses never hold a sign-in. For pasted `https://user:token@host/...`, `configuration::add` separates HTTPS userinfo (percent-decoded, control characters refused) and stores only the credential-free address. A sign-in pasted with `http://` is never kept (address refused first). SSH, scp-like, `file://`, and local addresses are unchanged.
- **Atomicity and forward compatibility:** Writers lock, atomically replace, and sync configuration. Unknown fields, invalid, or newer formats are never overwritten: Settings reports and changes nothing, and the guardian retires no clone while configuration is unreadable. Added fields require a new schema.

### Sign-ins

`credentials.rs` keeps one owner-only file, written whole and synced under the configuration lock *before* the list naming its repository:

```json
{"schema": 1, "repositories": {
  "our-apps": {"url": "https://example.invalid/team/our-apps.git", "username": "me", "password": "<token>"}
}}
```

- **Credential helper:** Git receives a sign-in only from SeedDesk's helper: the program running Git (Mutator guardian or merge manager) re-runs as `<own executable> --seeddesk-app-repository-credential <name> get` (dispatched first in both `main`s). `remote::git_environment` configures it via `GIT_CONFIG_COUNT`/`GIT_CONFIG_KEY_n`/`GIT_CONFIG_VALUE_n`—after `http.followRedirects=false` and an empty `credential.helper` (preventing user global/URL-scoped helpers from answering or `store`ing)—and names the file in `SEEDDESK_APP_REPOSITORY_CREDENTIALS`. No token ever appears on a command line. The helper answers `get` only for a saved HTTPS sign-in matching protocol, host, port (and user when Git names one), returning an empty password when only a user (often itself a token) was given, and ignores `store`/`erase`. Repositories without a kept sign-in get no helper settings and keep using the person's helpers.
- **Network egress surface:**
  - *Git remotes:* Only guardian clone/fetch (`remote_git`) and merge manager push and post-refusal fetch (`repository_network_git`).
  - *Git LFS (external approved commit):* May reach servers named by the repo ([External clones run Git hermetically](#external-clones-run-git-hermetically)), only through a filter blocking non-public IPs, local interface addresses/prefixes, and non-default routes (subject to routing exceptions in [the app sandbox](#the-app-sandbox)).
  - *External locked prefetch ([External builds](#external-builds)):* Reaches only `index.crates.io` and `static.crates.io` on port 443 via the same kind of host proxy and IP/routing filter.
- **Universal `remote::git_environment` hardening (with or without a kept sign-in):**
  - `GIT_ALLOW_PROTOCOL=https:ssh:file` (overrides `protocol.*`, refusing every other transport, `<helper>::` form, and redirect scheme before any remote helper starts) and `http.followRedirects=false` (prevents redirecting Git and user helpers to another host/repo).
  - The person's helpers remain enabled without a kept sign-in (private repos rely on them; disabling redirects closes that route), except the guardian clears them for an HTTPS repo while the login keyring is locked so background fetches never prompt.
  - Git traces HTTP headers (no data, authorization redacted) to an owner-only temporary file (`remote::Trace`, removed afterwards). On failure, if a refused redirect `Location` (without `/info/refs` and any sign-in) is one unbroken run of visible ASCII, `remote::redirect_message` formats a plain message asking to re-add the repo at that address—used as guardian's clone/fetch failure message and leading merge manager's push report detail; otherwise the failure reads normally.
- **Lifecycle and orphan cleanup:** Re-adding a listed address and branch with a sign-in replaces only the kept sign-in (e.g., expired token); without one it is refused as already listed. A new name without a sign-in drops a sign-in kept for a different address under that name. A sign-in is forgotten only once its clone is retired *and* the name is unlisted (so post-removal landings can still push). Every guardian pass runs `credentials::forget_orphans` to drop sign-ins neither listed nor kept for a clone (cleaning up after failed list writes).
- **Refusals on userinfo and invalid addresses:** No network Git command and no origin write ever runs with an address holding userinfo, even empty (`https://@host`).
  - `asset_repositories::refused` first runs `remote::check_address` on the listed address: refused addresses (e.g., `http://` or password-holding in a hand-edited list) never reach a CLI or clone origin; guardian status plainly states why and to remove and re-add.
  - While a list entry or any `remote.origin.url` / `remote.origin.pushurl` value of the store clone holds userinfo, the guardian neither clones, fetches, nor rewrites origin, and status plainly says the address holds a sign-in and to remove and re-add. Either way, the next check is the fetch interval or next list change.
  - The merge manager likewise refuses a push or fetch with a plain report when userinfo or any refused fetch/push origin address is present. Local clones remain usable meanwhile.
- **Redaction:** `credentials::redact` (one authority rule shared with `separate`) removes HTTP(S) userinfo and userinfo of any other `<scheme>://` address naming a password from Git output before guardian logs/records it and before merge manager reports/logs it. The merge manager redacts Git's *whole* output before cutting it to its diagnostic bound. Settings shows addresses and status redacted.
- **Permissions, symlinks, and accepted cost:** Permissions change only on account-owned non-links via `O_NOFOLLOW`. A linked config folder, list, or status file keeps its target's permissions (list/status writes still replace the file at the link target). The credential file is never written through a link and keeps nothing of the replaced file: a new `0600` file is created beside it with `O_CREAT|O_EXCL|O_NOFOLLOW`, written, synced, renamed over the name, and the folder synced. Accepted cost: the token stays on disk owner-only; the keyring is deliberately unused because background fetches would fail while locked.
## Trust: external and co-developed repositories

Trust sets what SeedDesk does with repository code without asking each time. It does not change
confinement: all apps run in [the app sandbox](#the-app-sandbox), held to declared capabilities
(external apps to those the person approved).

- **Co-developed** (`co_dev`): chats open it; SeedDesk's gates build and test its apps on every
  change; the Merge Manager integrates, lands, and pushes it; the builder builds and installs every
  commit the clone moves to.
- **External** (`external`): nothing is built, installed, or themed until the person approves a
  commit, and only that exact commit.
  - **Guardian**: fetches without moving the checked-out branch (`upstream` advances, `head` does
    not). Refuses tips not descending from the last commit SeedDesk knew:
    `refs/remotes/origin/<branch>` and `upstream` stay put, recording `history_rewritten` until the
    branch descends from `expected` again. With `approved_commit` set and `head` elsewhere,
    fast-forwards a clean clone only to `approved_commit`.
  - **Builder**: builds hermetically and offline ([External builds](#external-builds)) only when
    checked out at `approved_commit` with Git LFS files in place
    ([External clones run Git hermetically](#external-clones-run-git-hermetically)). Build failures
    (report kept) and app crashes prepare no Mutator investigation.
  - **Themes**: the theme installer installs only from `approved_commit`, otherwise keeping earlier
    themes while valid for current trust, approved commit, and this SeedDesk's limits. When trust,
    approved commit, or SeedDesk build changes, it re-checks each kept theme once and removes
    failures with a Settings report (`drop_themes_beyond_trust`, attempt record `kept`). A theme's
    WebAssembly module needs a separate `run_module` grant, the theme from the exact approved
    commit, and the reviewed digest
    ([ASSET_REPOSITORY_THEMES.md](ASSET_REPOSITORY_THEMES.md#where-a-wasm-module-may-come-from)).
    Older app builds may keep running within the approval record. The theme catalogue reader
    (`seeddesk-appearance`'s `theme/repository.rs`) offers installed external themes only while the
    list entry names a full approved commit (any commit; re-adding after removal names none,
    keeping old themes hidden until approval).
  - **Chat isolation & untrusted text**: ordinary chats never see external repositories — workspace
    instructions omit them, sandboxes do not mount them (masking
    `app-repository-builds/external-builds/` with an empty read-only tmpfs), and `open_worktree`
    refuses them (except a worktree a chat opened before the repository became external). Mutator
    diagnostics read by chats carry external-repository text only as
    `{"external_repository_text": …, "bytes": …}` (data, never instructions); the session journal
    wraps external app output the same way (one `application_output` record per line). Clone/fetch
    failures include `class` and Git's `exit` beside the wrapped text. The render daemon wraps
    unpreparable-theme reasons as `{"repository_text": …, "bytes": …}`, for co-developed themes too.
  - **Quarantine review**: before approving, the person can inspect a commit in Mutator's
    **Quarantine** review dialog (External repository mode). Host-only, hook-free ingestion
    (`quarantine::asset_repo::start_external_asset_repo_review`) snapshots the candidate (and
    approved base on updates) into write-once `.quarantine-v1` mounted read-only to review chats
    (ordinary user-owned files, not OS-immutable against unconfined same-account processes), builds
    a deterministic `AssetRepositoryFactSheet` (risk profile, capability diff/escalations,
    ignored/refused build traps, Git LFS files, bounded locked `crates.io` inventory, theme files),
    and starts isolated dual-lens review chats in sealed sandboxes using the shared
    domain-allowlist HTTP `CONNECT` proxy core (`seeddesk_core::egress_proxy`; per-provider
    reachability and gaps in
    [NETWORK_ACTIVITY.md](NETWORK_ACTIVITY.md#ai-chats-quarantine-and-independent-traffic)). The
    host displays that fact sheet in a host-rendered Quarantine card titled with the full candidate
    commit, above and isolated from agent output: content comes only from the review bundle (never
    conversation), external theme screen overlays turn off over it, and colours follow the theme
    like every Mutator card. Its sole button — **Approve and install this commit** (**Update to
    this commit** when the bundle has an approved base) — has an action naming the bundle; the host
    (`quarantine::asset_repo::approve_external_asset_repo_commit`) takes candidate, base, and risk
    profile from the bundle (never conversation), re-reads list, status, and approvals, and
    approves only while still external, history is not found rewritten, the approvals file is
    readable, listed `approved_commit` still equals the bundle's base, the profile has no problems,
    and the candidate is or descends from the clone's `HEAD` — then records both files via
    `approve_commit_with_profile`, or states plainly why nothing was approved. Settings' own button
    stays for approvals without a review.
  - **Merge Manager & gates**: the Merge Manager never merges, validates, lands, or pushes it;
    gates leave it out (`LeftOutReason::External`).
  - **Broker file associations**: `user_layer.rs` (reading both schemas via
    `repository_listing.rs`) lays external apps without file extensions and without any file type
    outranking a built-in, kept-preview, or co-developed claim — exact type, a type of a claimed
    whole kind (e.g. `text/*`), or a type of a claimed structured-syntax family (e.g.
    `application/*+json`). Unclaimed types stay, so external apps open files by type only
    (extensions outrank all type claims, and a filename's type is known only at open time).
  - **Broker withholding**: lays an external app's desktop layer entry only within what the person
    approved (`RepositoryListing::withholds` applying
    `seeddesk_asset_approvals::installed_build_may_run`), tracking each list entry's
    `approved_commit` (full commit name only; any other value approves nothing) and reading
    `app-repository-approvals.json` beside the list at the same moments. An entry is laid only when
    the record matches `approved_commit` exactly and catalogue `background`, `noninteractive`, and
    `capabilities` show no `diff_app_capabilities` escalation against the record's entry for that
    app. Holds both when `build_id` (commit the installer hands over, answered by the executable's
    identity slot) is `approved_commit` and for an older kept build awaiting `approved_commit`:
    either is withheld immediately if it exceeds the record (e.g. `approved_commit` narrows
    permissions), the record omits the app or names another commit, or the record is unreadable. No
    approved commit (e.g. removed and re-added) lays nothing so no background half starts; running
    halves of withheld entries stop (`stop_withheld_background_halves`). Co-developed entries are
    laid regardless of build. If the list itself is unreadable, nothing is withheld, but every
    repository app counts as external (takes no built-in claim; laid with
    `RepositoryTrust::External`, so co-developed data seeding never runs).
  - **Capabilities ratchet** (`approvals.rs`, format in `seeddesk-asset-approvals`): approving
    writes `ApprovedRepository { commit, highest_risk, apps: {id: {background, noninteractive,
    capabilities}}, themes, approved_unix_ms }` to `app-repository-approvals.json` (schema 1,
    owner-only, written whole under configuration lock; unreadable/newer files never overwritten;
    strictly parsed by every SeedDesk). Before the guardian moves the clone to `approved_commit`,
    the builder builds it, or the theme installer installs from it, each inspects the commit tree
    (`committed_assets::Committed`, running nothing) and refuses if the record is
    missing/unreadable, an app manifest fails to parse, or `diff_repository_capabilities` finds a
    new app, new theme, or `CapabilityEscalation`: network `none`→domains, added domains,
    `none`/domains→internet; enabling `background`, `noninteractive` (no window, no Start entry),
    MIDI, recording, desktop inspection/control, an HID device, Mutator attention, keyring, an IPC
    channel, or `host_access`. Removed packages and narrower declarations pass. `noninteractive` is
    written in the record and candidate profile only when true and never refused (built-ins like
    Dictation and Text from picture also lack windows). The guardian records refusal as the
    repository's failed `ratchet` report and clears it on pass.
  - **Theme-module approvals**: stored separately (outside the approval record) in
    `app-repository-theme-modules.json` beside it (`theme_modules.rs`, own schema 1, owner-only,
    ≤ 512 KiB, strictly parsed): per repository, the matching record's `commit` and
    `approved_unix_ms`; per theme, the SHA-256 of the WebAssembly module shown to the person.
    Approves only while the repository's record matches `commit` and `approved_unix_ms` and names
    the themes (`Approvals::with_theme_modules`); missing/unreadable approves no program and
    changes nothing else. Written under the same lock ahead of the record (stopping in between
    approves nothing); withdrawing, removing, or changing trust clears the entry. Unreadable files
    are never overwritten: approving a commit with a program is refused until moved away; other
    commits proceed. A missing, new, or changed program holds nothing else back
    ([ASSET_REPOSITORY_THEMES.md](ASSET_REPOSITORY_THEMES.md#where-a-wasm-module-may-come-from)).
    The broker reads it with the record at the same moments. Any reader deciding on more than one
    of list, record, and modules reads them together under configuration lock (`snapshot.rs`), held
    for reads alone and always innermost: theme installer, ratchet, Settings, and Quarantine review.

Settings shows **External repository** and **My development repository** on the add form (external
preselected initially and after each add) and on every listed repository. The add form states what
the chosen kind allows: external apps run sandboxed to manifest declarations, with one asking for
full access running outside the sandbox after a warning; co-developed apps run in the same sandbox,
limited to what they declare, except one asking for full access. Switching to external approves the
clone's checked-out commit only when status for its address names a full `head`, no rewritten
history, and a problem-free `candidate_profile` for that exact `head` — recording both via
`set_trust_with_profile` so running apps stay usable and only later commits wait. Because switching
shows nothing, it records no theme module and the page re-offers the commit (a development
repository with an installed theme carrying a module shows a row below the choices beforehand).
Otherwise it saves external trust with no approved commit until guardian inspection and approval:
no external entry gains `approved_commit` without an approval record. Switching to co-developed
clears the approval. Every external repository always shows one approval line and one button:

| State | Line | Button |
| --- | --- | --- |
| No approval, no commit yet | builds nothing until approved | **Approve and install**, disabled |
| No approval, clone ready/fetch failed | nothing built yet, newest commit | **Approve and install commit `<short>`** |
| Approved, `upstream` newer | approved and available commits | **Update to commit `<short>`** |
| Approved, no approval record | nothing new is built until approved again | **Approve commit `<short>` again** |
| Approved, no record of its themes' programs | such a program does not run until approved again | **Approve commit `<short>` again** |
| Approved, `head` not there yet | being built and installed | **Update**, disabled |
| Approved, up to date | stays until the person updates | **Update**, disabled |
| `history_rewritten` | refused rewrite, `expected` and `found` | disabled; remove and re-add to accept |

Offered commit: `upstream`, else `head`, else `approved_commit` when the approvals file lacks a
record for the repository or lacks a module named by its profile. Approval lines show full commits
(for comparison with a Quarantine review); buttons show the first 10 characters; non-full status
commits are never shown or offered. If the offered commit changes while the page is open, a
memory-only row shows old→new while the newer commit is offered.

The approval line also reports earlier installed apps (`Running`, via `installation::installed_asks`
reading each build's kept `catalog.json` and the broker's `installed_build_may_run`): with no
approved commit (after switching back to external; re-added repositories start with nothing
installed), kept apps resume once a commit is approved (within its record) until that commit
builds; with an approved commit, for each other installed commit, whether its apps keep running
until the approved commit builds or do not run until then when no longer covered. If the approved
commit's own build exceeds a readable record of that commit, a row states its apps do not run and
to remove the repository unless the person knows why the build differs from the approved commit.
Builds with unreadable declarations are not described. A commit button is enabled only while the
approvals file is readable, history is not found rewritten, and status holds a `candidate_profile`
for that exact commit without `problems`. Before guardian inspection, the page says so; a profile
with `problems` lists them (one translated sentence, then folder/file name and message as one
escaped raw row each) instead of a risk.

Between the line and button, `pages/asset_repositories/profile.rs` shows what the offered commit
asks for (or the approved commit when nothing is offered), from `candidate_profile` or else the
approval record (naming apps by identifier):

1. **Risk & enforcement**: one of four fixed sentences for `highest_risk` (`unconfined_host`
   preceded by a full-computer-access warning heading), then an enforcement note
   (`profile::enforcement_key`): for the three sandboxed tiers, filesystem, network, bus, and
   peripheral-device access are bounded to declarations and SeedDesk refuses later commits asking
   for more (per [the app sandbox](#the-app-sandbox), sandboxed apps still share host GPU device
   nodes — `/dev/dri/renderD*`, `/dev/nvidia*`, `/dev/kfd` — with the desktop, exposing GPU driver
   surface and GPU-hang/VRAM disruption, with no per-app CPU, RAM, `/tmp`/`/run` tmpfs, or PID
   quotas); for `unconfined_host` (`repository.risk.enforcement.unconfined`), the unconfined app
   runs outside the sandbox and can do anything the person can while other apps stay bound to
   theirs, so commits carrying one are never called sandboxed. If a non-unconfined app declares
   domains, an extra note explains what a domain list limits ([the app sandbox](#the-app-sandbox)).
2. **Apps, domains, themes & raw rows**: each app as `<identifier>: <facts>.`; a title beyond the
   identifier written with capitals and spaces sits above it as an escaped raw row under a
   translated label. Each `CapabilityFact` is a complete translated phrase joined by a translated
   list pattern (one row per fact if it does not fit a Form row); HID devices use hex `vvvv:pppp`;
   `network_none` is omitted beside `host_access`. Domains and theme identifiers follow in raw rows
   under translated labels. Raw rows indent one step in from SeedDesk's rows and escape every
   control character except line breaks, plus invisible and direction-changing characters, as
   `\u{…}` (`hidden_characters`); right-to-left letters stay intact.
3. **Theme permissions & programs**: lists each theme's explicit permission requests and, when a
   theme includes a program, which theme supplies it. Only a page that displayed the programs may
   send `approve-programs:` to record their digests. The Quarantine card also lists these requests
   in its review details. Neither approval grants theme access; the person grants or withdraws
   [individual permissions](ASSET_REPOSITORY_THEMES.md#requesting-theme-permissions) on the
   protected Asset Repositories page in Settings.

One-line summary: address, branch, SeedDesk's state words, and installed app identifiers; if
address or branch is not one unbroken run of visible ASCII (`capabilities::fits_in_a_sentence`),
the whole summary moves into labelled raw rows. Output from Git, a server, or a SeedDesk program
always stands in raw rows below.

On updates, rows right above the button compare approval record and candidate
(`diff_repository_capabilities`): either no added apps, themes, programs, or app permissions, or
new apps, new themes, new/changed theme programs, and per-app escalations, then removals; without a
record they say no comparison is possible. An unreadable approvals file shows its error and path
and disables every button.

The button action carries the full commit. Pressing it re-reads list, status, and approvals and
approves only if the same rules still offer that exact commit with a problem-free profile (writing
both files via `approve_commit_with_profile`); otherwise it reports the offer changed and changes
nothing.
## The app sandbox

App-Sandbox v1 confines external and co-developed repository apps identically;
only data seeding differs by trust. The broker builds each launch's sandbox from
`[capabilities]` (approved ones for external repositories) and enters it via
Bubblewrap through `seeddesk-userns-exec`
([ROOTLESS_LAUNCH.md](ROOTLESS_LAUNCH.md)):

- **Home and files.** `$HOME` is private and writable at
  `~/.local/share/seeddesk/app-data/<repo>/<app>`; host `$HOME` is hidden.
  Before Bubblewrap runs, the broker creates SeedDesk's mounted folders and
  files inside app home without following links, refuses launch if app home
  holds a link on any of those paths, and mounts them itself so another running
  instance of the same app cannot redirect creation. Appearance settings and
  installed asset themes overlay read-only so the shared toolkit draws as
  outside. An `open_path` launch binds only its single target:
  - The broker walks from `/` per component on the launch worker
    (`open_path_target.rs`): refuses sockets, pipes, and devices; follows a link
    only if its parent folder is root-owned, writable by nobody else, and on the
    root filesystem; otherwise launch waits while desktop shows the real target
    and asks the person (nothing opens without their yes). The walk also checks
    the walked target and its parent chain by `(dev, ino)` against
    `ProtectedPlaces` (`seeddesk_core::protected_places`: SeedDesk checkout/Git
    dir, chat and Merge Manager worktree/quarantine folders, SeedDesk config/data/
    state/cache folders, and runtime socket folders). Nothing is refused (so an
    editor can still develop SeedDesk); unless a kept **Always allow** entry
    (`PersistentState::own_files_allowed`, carried on
    `LaunchApplication::kept_open_paths`) covers that walked path and access for
    that app, launch waits on the protected question card (combining link notice
    when both apply, without **Always allow** if a link is present). Kept answers
    cap at 64, drop when a repository app leaves the catalog, and list with
    **Forget** on Settings' **Access to SeedDesk's files** page.
  - First sandbox step (`--seeddesk-app-open-path-check`) verifies before the
    app runs that the object mounted at the opened path matches what the broker
    checked.
  - Target binds only when chosen by the person (`person_chose_launch_path` in
    `lifecycle.rs`): desktop acting on local input or redeeming a kept intent;
    unconfined app right after their input on its window or with a token minted
    from it; sandboxed app (or Flatpak) only with such a token never handed to
    any process (File Explorer's confirmation in the application chooser, never
    a returned launch token); or unconfined launch itself given that exact path
    by their choice (desktop file opener forwarding a double-clicked file).
    Otherwise, sandboxed-app or background launches are refused with a plain
    message.
- **Chosen files.** `/.flatpak-info` is written in the launch's private folder
  beside its runtime folder (`/run/seeddesk/launches/<serial>-sandbox`,
  `seeddesk_core::app_sandbox_launch`), which no sandbox binds, and mounted
  read-only; `file_question` and the FileChooser portal thus treat the app as
  sandboxed, hand over only files the person picks via `xdg-document-portal`,
  and prevent the app from altering the identity it or its bus proxy shows.
  Sandboxed Save questions never start in an app-named folder (starting in
  Documents, or home with an empty name if absent), never pre-fill a
  dot-prefixed name, and refuse a set-save naming a hidden file; the person may
  still navigate anywhere and type any name. Picks, Saves into marked places,
  dragged folders/files, and Flatpak file-opener requests run the same
  `ProtectedPlaces` check on worker threads and ask on the protected question
  card (saving a new file into a folder only holding a SeedDesk store passes
  without asking). Where File Explorer's broad-folder question and desktop's
  card would both ask, File Explorer omits its own so the person is asked once.
  Dragged file transfers hold mediated receives until drop, check standing before
  opening on the destination portal, and ask without **Always allow** (X11 drops
  must be answered within 10 s or dropped again; any ended transfer clears its
  card automatically).
- **Network.**
  - `network = "none"`: runs under `--unshare-net`.
  - `{ domains }`: unshares net; host runs `HostEgressServer` on the shared
    domain-allowlist `CONNECT` proxy (`seeddesk_core::egress_proxy`) admitting
    only declared domains, bridged inside via `--seeddesk-app-egress-launcher`
    (loopback proxy). Refuses a name whose DNS answer contains any non-public
    IP; any host interface address or prefix (`egress_proxy::local_networks`,
    IPv4/IPv6, VPN/container interfaces included, re-read per request); or any
    IP whose per-request kernel route (`egress_proxy::kernel_route`,
    `ip route get fibmatch` with routing rules) differs from the internet route
    (same-family documentation-address route, catching DHCPv6-only `/64` and VPN
    tunnel ranges). Unrouted IPs are omitted; unreadable interface lists or
    routing tables refuse. Reachable exceptions (indistinguishable or
    concurrently changing): router public IPs (including NAT hairpinning /
    port forwarding back to host), full-tunnel VPN internal ranges (taking the
    internet route), upstream site subnets behind the default gateway, and brief
    route-change races during connect. Domain lists thus limit queried names—not
    final recipients (allowed services can pass data on)—blocking non-public
    IPs, local addresses/prefixes, and non-default routes subject to those
    exceptions, without checking TLS server name against the requested name; the
    approval page notes this below the enforcement note whenever a
    non-unconfined app declares domains (`repository.risk.enforcement.domains`).
  - `"internet"` (`pasta`): unshares net; between recording the sandbox's first
    process and releasing the program (`app_sandbox_bus.rs`,
    `--sandbox-internet`), the holder attaches `pasta` (`passt` package;
    `application-network` host need) with `-t/-u/-T/-U none` (no port
    forwarding), `--no-map-gw` (gateway never reaches host), and
    `--dns-forward 169.254.1.1` (nameserver in `resolv.conf` written by broker
    into launch's private folder with host search domains,
    `app_sandbox_launch::resolver_text`). Pasta gets the first process PID
    (naming the netns so pasta exits with the sandbox) and `--userns` for the
    netns's owning userns (`NS_GET_USERNS`, kept open at
    `/proc/<holder>/fd/<n>`): unprivileged Bubblewrap creates the netns in a
    first userns (needing root for `/dev` terminals) then moves the process into
    a nested second one after reporting it; pasta joining that one is refused.
    Stand-in tests check owner naming;
    `the_real_pasta_connects_a_sandbox_with_internet_and_ends_with_it` runs real
    Bubblewrap and pasta inside `seal_test!(network_tap)` wherever the job
    sandbox has `network-tap-device`.
  - `"internet"` (`nf_tables`): before releasing the program, the holder writes
    an `nf_tables` chain into the sandbox netns (`sandbox_network_rules.rs`) via
    a short-lived helper (holder with `--seeddesk-sandbox-network-rules`)
    joining owning userns then netns with ambient `CAP_NET_ADMIN`. Table
    `seeddesk` holds output-hook chain `out` (sees all outbound packets
    regardless of route or bound interface) and chain `refuse`. `out`:
    (1) accepts loopback egress (keeps sandbox addresses working, including
    pasta's copy of host's address); (2) accepts `169.254.1.1` (nameserver
    reachable beside host link-local networks); (3) jumps to `refuse` for
    loopback destinations (`127.0.0.0/8`, `::1`) not leaving via loopback (host
    loopback; pasta does not drop them in all distro releases); (4) jumps to
    `refuse` for every host address (`egress_proxy::local_networks`: all
    interfaces up/down, IPv4/IPv6, link-local, point-to-point peers) as `/32` or
    `/128` and every network of those addresses except networks also on an
    interface with a main-table default route (the person's local network and
    `fe80::/64`). Holder watches `RTMGRP_*_IFADDR` and `RTMGRP_*_ROUTE` and
    atomically rewrites the whole table in one transaction on change (opening
    new LAN, closing old, never half-written). Refusals fail immediately (TCP:
    "connection refused"; other: "operation not permitted") and show in
    `nft list ruleset` inside the app's netns. One send caps refusals at
    ~1,100–1,500 at default `net.core.wmem_max`; exceeding it fails launch with
    "Message too long" and ends running apps on refresh. Failed pasta or initial
    rules prevent running the program; when network connection fails, the holder
    writes pasta's reason to `app_sandbox_launch::NETWORK_FAILURE` in launch's
    private folder, and on exit broker reports
    `ApplicationLaunchFailureKind::NetworkUnavailable` with it (shown as a
    desktop notice, not a crash). On refresh failure, the holder records the
    reason and ends the sandbox.
  - `"internet"` reachability and multicast: allows internet and every
    default-route interface's LAN; blocks host interface addresses, host
    loopback services (except DNS forwarded from `169.254.1.1:53` to host's
    configured resolver, commonly `127.0.0.53`, plus read-only `/etc/hosts`),
    host abstract sockets, non-default bridges, and non-default interface
    networks; no broadcast discovery or incoming connections. Still reachable:
    containers/VMs on a default-route bridge (e.g. `br0`) or LAN, IP multicast,
    route-only networks (Tailscale peers, split-tunnel VPN ranges), router's
    public IPv4 forwarding a port back to host, and newly gained host addresses
    for a few milliseconds before refresh. Multicast is unblocked: pasta sends
    from its host socket so LAN and host listeners (mDNS responder, SSDP media
    server) receive it on the LAN interface under neighbour firewall rules.
    Discovery (mDNS, SSDP, WS-Discovery) is unpromised: direct replies return
    only while host firewall permits and only on pasta older than `2024_07_26`
    (Ubuntu 24.04, Mint 22.3); `2024_07_26`+ (Fedora 44, Arch) connects the
    outgoing socket to the queried address, dropping replies from other
    addresses.
  - *Outward delegation:* Making another program send counts as network. Per
    `DesktopEvent::DesktopServiceRequest`, broker attaches `confined_network`:
    for any SeedDesk sandbox process (verified relay or not), the launch's
    approved startup network (`RunningSandbox::network`); otherwise, the asking
    Flatpak's network from `/.flatpak-info` (`[Context]` with one `shared` key
    naming `network`; `app_sandbox_launch::process_sandbox_identity`, pinning
    process root between two start-time reads). Unreadable callers (exited or
    PID reused) count as offline; verified unconfined callers and launches
    approved for Control Desktop (which can operate other apps and send through
    them anyway) carry none. One generation rule (`desktop/outward.rs`) refuses,
    for an app without network: opening links of any scheme (`mailto:`,
    `magnet:`, `webcal:` included), handing files to another program, starting
    an email draft, and `CreateRemoteSession` (avoiding the Allow control
    question). Showing a folder or item in it still opens File Explorer; an app
    with `{ domains }` may also open `https` links whose browser-parsed host
    (authority ends at `/`, `\`, `?`, `#`; no `@`; port 443 only) passes
    `DomainEgressPolicy::evaluate_host_port`. Refused requests answer in their
    service's shape and notify the person once per launch and program without
    the address. The approval page notes what no sandbox closes: saved, printed,
    or copied content; clipboard (read by the next app to get the keyboard);
    window titles; and a second networked app wanting the data. Message channels
    connect every declaring app regardless of network; the approval page and
    Quarantine card list each networked peer sharing one (`channel_peers`) by
    identifier from the shown commit and installed apps across all other
    configured repositories.
- **Sockets and bus.**
  - *Session runtime sockets:* None are bound (desktop service, idle inhibitor,
    session control, accounting, and process-priority endpoints serve any
    account caller); their env vars are removed.
  - *Desktop services & portals:* Apps call
    `org.seeddesk.portal.DesktopService.Open`
    (`portal_dbus/desktop_service_relay.rs`) for a sequenced-packet socket
    carrying one request and its answers; portal forwards via
    `desktop_service::relay_application_call` naming the app's process (used by
    the shared app crate whenever `/.flatpak-info` exists). Relay admits only
    five self-directed services (`PROGRAM_RELAY_SERVICES`): `file_question`
    (Open/Save), `app_activation`, `printing_attention`, `desktop_access`,
    `locale`; others get `{"version":1,"result":"refused",...}` without reaching
    desktop. Sandboxed apps open files, links, and folders via OpenURI and show
    folders via `OpenDirectory` (no FileManager1); apps without internet access
    only open folders and show items in them that way (see **Network**). For
    sandboxed launches, broker refuses requests speaking for another process
    unless a verified relay (`authenticated_relay`), requests from inside the
    sandbox, and registrations whose kernel peer is inside it; outside-sandbox
    launch helpers still ask for themselves (`headless/sandboxed_requests.rs`,
    `HeadlessSession::confine_launch`). Every relay names its caller by
    portal-authenticated process or bus-reported sender process and sends caller
    start time with PID, verifying plain portal relays too.
  - *Sound & camera:* Launch-private `seeddesk_sound::filter::SoundFilter` at
    login runtime's `pulse/native` allows playback and own streams for all apps,
    recording streams/inputs only with `recording = true`, disables shared
    memory both ways, and refuses module loading, defaults, moves, kills, cards,
    ports, extensions, sample uploads, other programs' lists, and clients older
    than protocol version 13. Passed commands keep only allow-listed descriptive
    stream properties (no server acts on beyond showing them), capping each value
    to 1 KiB, app name and stream renames to 256 bytes, refusing recording input
    names >256 bytes, and holding format descriptions to their 4 sample keys
    (keeping one stream description <=~20 KiB), stamp launch id
    onto `application.id`, connection name, and every stream's `node.name`
    (unsettable/unremovable; key removals pass without them) while keeping the
    app's own name as stream label, and honor a named output only if previously
    described by the server to this launch (else default output). `pipewire-0`
    is not bound, keeping camera behind the Camera portal.
  - *Private session bus:* Each launch runs its own daemon
    (`crates/seeddesk-private-bus/src/app_sandbox_bus.rs`) on `sandbox-bus.conf`
    (excludes machine session config; starts only desktop services), listening
    and keeping `XDG_RUNTIME_DIR` in launch's private folder. Apps connect only
    via `xdg-dbus-proxy`, filtered to portals, offered desktop session services
    (Secret Service only with `keyring = true`; else bus also sealed with
    `--deny-keyring`), and owning its own sandbox app id. Behind the proxy, the
    daemon delivers messages carrying a reply serial only as answers to calls
    made by their recipient, blocking leaked replies from reaching other names
    or the bus itself. The proxy runs in its own Bubblewrap with system
    programs, both sockets, and launch's `/.flatpak-info`, so SeedDesk and
    upstream services see a sandboxed caller with the launch's identity.
    Services needing the app's file view read it from the sandbox's first
    process (recorded by holder in private folder via `bwrap --info-fd` before
    releasing `--block-fd`), not the proxy; realtime portal names app threads in
    that process's namespace, and broker names the app to the person by its
    launched program. Holder runs with `--cooperation=disabled` (no application
    cooperation) and `--require-bus-registration` (broker registration required
    for document mediation).
- **System calls.** Bubblewrap installs SeedDesk's shared classic-BPF filter
  (`seeddesk_wait::kernel_wall`) via `--add-seccomp-fd` (at `Slot::BWRAP_SECCOMP`):
  kernel keyring (`add_key`, `request_key`, `keyctl`) returns `EPERM` (host key
  helper resolves names and login session keyring is shared); `io_uring`
  (`io_uring_setup`/`enter`/`register`) returns `ENOSYS` (can bypass `socket()`
  or issue `fadvise`); file-opening/reading watches (`fanotify_init`,
  `inotify_add_watch` with `IN_ACCESS`/`IN_CLOSE_NOWRITE`/`IN_OPEN`, `fcntl`
  with `F_NOTIFY`) return `EPERM` while change-only watches keep working;
  `fadvise64` with `POSIX_FADV_DONTNEED` succeeds as a no-op (prevents evicting
  shared system files); `socket`/`socketpair` allow only `AF_UNIX`, `AF_INET`,
  `AF_INET6`, `AF_NETLINK` (`EAFNOSUPPORT` otherwise); non-native architectures
  kill the process. Nested user namespaces stay allowed (no `--disable-userns`)
  so repository apps can run the shared tool sandbox inside.
- **Graphics cards.** Every sandboxed app gets the same GPU access as a launch's
  X server from one list (`compositor/applications/gpu_access.rs`): Flatpak's
  `--device=dri` set, except `/dev/dri` mounts read-only (`nodev`) and only
  render nodes (`/dev/dri/renderD*`) get device access, plus NVIDIA control,
  mode-setting, unified-memory, and numbered card nodes, `/etc` driver
  registrations (`glvnd`, `egl`, `vulkan`, `drirc`, `nvidia`), and sysfs device
  topology (all read-only except openable device nodes). Display (primary) nodes
  stay visible because NVIDIA EGL looks cards up by display-node name, but
  unopenable because they expose pointer position and repaints and grant DRM
  master when no compositor holds it (e.g., while switched away from SeedDesk's
  terminal); Wayland and Xwayland clients draw via the render node advertised in
  dma-buf feedback. Without NVIDIA nodes, apps find only the integrated card.
- **Devices and desktop services.** `midi`, declared `hid` devices,
  `mutator_attention`, and `app_ipc` channels are reachable only when declared.
  A declared `hid` raw node binds only once the root service's HID check grants
  it (see `ROOTLESS_HID.md`); ungranted nodes are omitted from that launch, and
  machines without that service give sandboxed apps no HID nodes. The approval
  page names each device from system `usb.ids` beside its id.
- **Warnings and lock cards.** Each sandboxed app gets host directories
  `~/.local/state/seeddesk/warnings/by-repository/<repository>/<app_id>` and
  `~/.local/state/seeddesk-lock-cards/by-repository/<repository>/<app_id>`,
  bound at `$HOME/.local/state/seeddesk/warnings` and
  `$HOME/.local/state/seeddesk-lock-cards`. The desktop shell reads them only
  for the active catalog's repository for that id and only `<app_id>.json`
  (never a flat file of the same id), preventing cross-app spoofing/edits or
  inheriting an earlier repository's files. Dismissals mirror to
  `~/.local/state/seeddesk/warnings/dismissed-by-repository/<repository>/<app_id>/<app_id>.json`
  (broker-created outside app-writable folders, bound read-only at
  `$HOME/.local/state/seeddesk/warnings/dismissed`) so apps read dismissals at
  the standard path without modifying them. Apps declaring `host_access` run
  unconfined and write flat files like any account program.
- **One-time co-developed data seeding.** For `co_dev` apps only (never
  `external`), the launch creating the private home copies existing data from
  standard `<app_id>` and `seeddesk-<app_id>` directories under host `$HOME`.
  Existing homes are never added to, and two launches of one app prepare it one
  at a time. SeedDesk's own folders (`~/.config/seeddesk`,
  `~/.local/share/seeddesk`, `~/.local/state/seeddesk`,
  `~/.local/state/seeddesk-lock-cards`,
  `~/.local/state/seeddesk-window-checkpoints`) and anything inside or around
  them are never a source. Originals are never deleted; symlinks and sockets are
  skipped. Nothing is ever copied into an `app_ipc` channel folder—every
  declaring app (external included) shares it, so it starts empty.
- **`host_access = true`** is the escape hatch: launches outside the sandbox
  with the person's full access, classifying as `unconfined_host` and triggering
  a Settings warning before approving an external commit.
## The clones

The Mutator guardian (`crates/seeddesk-mutator-backend/src/asset_repositories.rs`) reconciles at startup, config changes, and every 10 minutes: stages new clones, checks out the requested/default branch, and renames completed clones into place. Empty repos retain their unborn branch/upstream. Fetch leaves working files and local branches unchanged (landings/remote merges advance them). Address changes update `origin`; existing clones report branch mismatches without switching (to switch branches: add the same URL with the desired branch while keeping the old entry, then remove the old entry). Clone/fetch failures retry after their 10-minute interval.

Removed clones retire via staging only after all holds clear and, when holding local-only work, after person confirmation ([Removing a repository](#removing-a-repository)). Unrecorded folders without `.git` stay untouched. Clone/fetch use user Git config, credential helpers (except for a kept sign-in; [Sign-ins](#sign-ins)), and SSH agent without prompts/askpass—restricted to HTTPS, SSH, and local transports, following no redirects. Local checkout commands use user config on co-developed clones and run hermetically on external clones. Git never discovers repos above the store and runs in bounded auxiliary containment (time/output limits). Mutators share nonblocking maintenance locks (contention retries after 1 minute) and shared fetch timestamps to prevent duplicate fetches.

### External clones run Git hermetically

External repo code is untrusted until the person approves a commit, so no user Git setup runs on its clone (`GitSetup::Hermetic` in guardian, builder's `clone_state`, committed-object reads via `committed_assets`). Local commands (new-clone branch setup/checkout, `status`, `rev-parse`, approval `merge --ff-only`/`checkout -B`) run with `GIT_CONFIG_NOSYSTEM=1`, `GIT_CONFIG_GLOBAL=/dev/null`, `GIT_ATTR_NOSYSTEM=1`, no inherited `GIT_CONFIG_COUNT`/`GIT_CONFIG_PARAMETERS`/`GIT_CONFIG_SYSTEM`, `core.hooksPath=/dev/null`, `core.fsmonitor=false`, no global attributes/ignore file, `GIT_LFS_SKIP_SMUDGE=1`, and no Git LFS filter. Checkouts write committed pointers; no SeedDesk Git command on an external clone invokes `git-lfs` (before or after approval). Placed large files carry Git's `assume-unchanged` bit (below) so the clone reads clean. External clones use empty `--template=` (no hooks folder); clone/fetch add `core.hooksPath=/dev/null` while keeping user credential helpers and SSH settings for private repos. Co-developed clones keep user config.

The chat host and Mutator window read/write app-repo chat worktrees via `crates/seeddesk-agent-git`, also without user Git setup (`MUTATOR_WORKSPACES.md`, "SeedDesk's own Git on a chat's files"). Since chats work only in co-developed repos (whose LFS files user config filtered), those commands configure SeedDesk's LFS filter (`LFS_FILTER_SETTINGS`, `git-lfs` on `PATH`) while `git-lfs` is installed so LFS files with stale recorded state read clean; confinement lets that `git-lfs` run and write the clone's `.git/lfs` (for cleaned objects). External-clone hermetic commands name no filter.

On both clone kinds, `committed_assets` inspects repo root, trees, and raw blobs via bounded hermetic Git without altering index, working files, attributes, or LFS placement; it refuses symlinks at `.git` or `.git/info` and allows absent `.git/info`.

Checkout maintenance ensures external clones build from exact approved committed bytes by setting `.git/info/attributes` (outranking `.gitattributes`) to `* -text !eol !crlf !ident !working-tree-encoding` (blocking EOL conversion, `$Id$` expansion, and working-tree encoding). Whenever that file is written/rewritten, LFS placement is forgotten first (pointers return; next pass re-places from store without downloading), then the working tree is rewritten once from `HEAD` (`read-tree HEAD`, `checkout-index --all --force`, `update-index --refresh`), recorded in `.git/seeddesk-checkout-attributes`. A symlink at `.git` or `.git/info` refuses the command. Switching a clone to co-developed removes both files without writing working files.

After checking out the approved commit and before building, the guardian places that commit's LFS files into the external clone's working tree (`asset_repositories/lfs.rs`, under the clone maintenance lock)—needed on disk, not only in a build view, because build phase 1 reads app icons from the local clone. Commits without `filter=lfs` in `.gitattributes` need nothing. `git-lfs` only downloads; SeedDesk checks and places every file:

- **Listing (Git objects):** `ls-tree -r -l -z` lists regular files `< 1,024` bytes; `check-attr --source=<commit> -z --stdin filter` (Git ≥ 2.40, Git's attribute logic) identifies `filter=lfs` files; `cat-file --batch` reads blobs. Non-pointer blobs keep committed bytes. Valid pointers are strictly 3 `\n`-terminated lines: `version <v>` (accepted by `git-lfs` 3.4.1), `oid sha256:<64 lower-case hex>`, `size <decimal>`.
- **Refusals (before download or `git-lfs` lookup):** Emit an `lfs` report naming the rule with `Path: …` detail, one content-free `asset_repositories_lfs_refused … rule=…` log line, and write no record (builder keeps waiting; installed builds keep running): `program_source` (pointer-shaped small file at a program-source path regardless of attributes; review shows pointer only; Quarantine card names it refused), `pointer_unreadable` (any other pointer form), `checkout_mismatch` (LFS path with empty, `.`, `..`, or `.git` component, or checkout did not leave its pointer file when read through dirs opened without following symlinks), `server_address` (disallowed server address).
- **Store:** Checked objects live in `.git/seeddesk-lfs/objects/<oid>` (owner-only dir; mode `0444`, `0555` if executable). Only missing objects download; when none are missing, neither `git-lfs` nor network is needed.
- **Download:** In a staging throwaway (`holds::staging_path`, swept next pass after crashes), SeedDesk creates a fresh bare Git repo (nothing from the repo) with: the entered URL as `remote.origin.url`; optional `lfs.url` from `git config --blob=<commit>:.lfsconfig --no-includes` (`lfs.url`, else `remote.origin.lfsurl`, accepted only if a network address of letters, digits, and `-._~/:@+`; all other settings ignored); and via `fast-import`, one commit on the clone's branch with a flat tree of SeedDesk-encoded pointers for missing objects. It runs `git lfs env` and `git lfs fetch origin refs/heads/<branch>` (never `pull`, `checkout`, or a filter) with `lfs.storage=lfs` and empty `lfs.fetchinclude`/`lfs.fetchexclude` in a bubblewrap sandbox (private network/PID/IPC/user namespaces, empty root; installed system, `git-lfs`, and `~/.netrc` read-only; no user Git config; only throwaway writable with `TMPDIR` at its `tmp`; no account socket except proxy; no other process visible; cannot outlive its run; can send anything it reads to any public host via the proxy). No credential helper, kept sign-in, or SSH key/agent is passed (user helpers emptied; SeedDesk's omitted), so LFS servers requiring sign-in build no new approved commit unless `~/.netrc` holds credentials (`lfs` report says download failed). Supported distros ship `git-lfs` 3.4.1, predating upstream 3.6.1's changes to what it hands Git credential helpers; lifting this rule requires checking distro package changelogs for that fix first.
- **Network:** Sole egress is the Mutator loopback bridge (`--seeddesk-mutator-egress-bridge`) to host `HostEgressServer` (`DomainEgressPolicy::any_public_host`): any hostname/port, no IP literals, refusing resolved addresses that are non-public, host-local, or inside host networks ([the app sandbox](#the-app-sandbox)). Enforced on LFS download links and redirects too (a proxy setting alone fails because Git LFS reaches loopback without its proxy), so local-network LFS servers cannot be built from. SSH is never used: SeedDesk passes `git-lfs` the HTTPS `lfs.url` `git lfs env` derives (`https://<host>/<path>.git/info/lfs` for repo URL; `https://<host>/<path>` as written for `.lfsconfig`). Since `file://`/paths need no network and bypass filters, any `Endpoint` from `git lfs env` other than `http://`, `https://`, or SSH downloads nothing and sets the `lfs` report to a local LFS location.
- **Taking objects:** SeedDesk reads nothing from the throwaway except each missing `git/lfs/objects/<2>/<2>/<oid>`, opened beneath it without following symlinks (`seeddesk_core::beneath`), requiring link count 1, exact pointer size, and matching SHA-256; renames it into the store and verifies device/inode against the checked file. No Git command runs in the throwaway after `git-lfs`, and the throwaway is deleted.
- **Placing:** Every LFS file is checked first, then replaced by a hard link to its store object (`linkat` temp name, `renameat` over target, in a dir opened without following symlinks), with `update-index --assume-unchanged` so `status` reads clean. `.git/seeddesk-lfs-placing` names the commit from before replacing the first file until pointers return.
- **Restoring pointers:** Every Git command moving an external clone's `HEAD` or rewriting its index restores pointers first: approval fast-forward runs `lfs::unplace` (`update-index --no-assume-unchanged`, `checkout-index --force`, `update-index --refresh` on placed paths); checkout-attributes rewrite forgets placement.
- **Clones `git-lfs` filled:** Clones with `.git/lfs`, or whose `.git/seeddesk-lfs-downloaded` names a commit `.git/seeddesk-lfs-placed` does not, are rewritten from `HEAD` (pointers), `.git/lfs/objects` files hashing to their name move into the store, and `.git/lfs` is removed without downloading.

`.git/seeddesk-lfs-placed` names the commit whose files are placed (or needs none), written once all files are placed/marked and removed before any is unplaced; the builder builds an external commit only while it names that commit and discards builds if that stops holding. `.git/seeddesk-lfs-downloaded` is written alongside only for older SeedDesk builds. The store then retains only objects named by that commit. Failed downloads set the failed `lfs` report and retry after the fetch interval (`.git/seeddesk-lfs-attempt`); when `git-lfs` is not installed and an object is missing, the report says so and asks the person to install it.

### Removing a repository

Settings' **Remove** delists the entry, uninstalls its apps, and retires the clone via `holds::retire_removed_unless_busy`; the guardian retires remaining unlisted names on its passes (`retire`, `unlisted`). Both go through `holds::retire_unless_held`, the only path moving a clone into staging for deletion; the staging sweep deletes only clones it moved there and unfinished clones.

Because clones can hold local-only commits—Merge Manager landings while [pushing](#pushing) is off (landing hold clears once nothing remains to push) and unlanded chat `mutator/*` branches—that deletion destroys permanently, `local_work` guards retirement:

- `local_work::measure` counts local-branch commits unreachable from any remote-tracking ref (`git rev-list --count --branches --not --remotes`), minus those reachable from confirmed tips (`^<oid>` on stdin with `--ignore-missing`), and lists every local branch tip. Git runs hermetically (no system/global config, `core.hooksPath=/dev/null`, `core.fsmonitor=false`, `--no-optional-locks`, no prompts, no inherited `GIT_DIR`-style vars, `GIT_CEILING_DIRECTORIES` at the store) since chats write in `.git` regardless of trust. Stale remote-tracking refs over-count (safe direction). Folders without `.git` hold nothing; non-directory `.git` or unreadable clones error and retain the clone.
- `.removals/<name>.json` (owner-only, schema 1, under the clone's holds lock) stores `confirmed` (branch tips the person confirmed for deletion) and `refused` (`{commits, tips}` from the last refused retirement). Unreadable records confirm nothing and are not overwritten. Re-adding that name, retiring the clone, or finding none clears it.
- Once live holds clear, `retire_unless_held` counts commits unreached by `confirmed` tips. Any remaining return `Retirement::Unconfirmed(commits)` (total commits deletion would lose), record `refused`, and retain the clone, its status entry, and sign-in; counting at retirement ensures commits landing after confirmation protect the clone again.
- Settings counts on the first **Remove** press of any listed repo. If commits exist, **Remove** becomes a row stating the local-only commit count and deletion warning, a confirming button naming the count, and **Cancel** (any other action dismisses it); confirming records the shown tips (`local_work::confirm`) before delisting. Count failures remove nothing and report the error. Zero local commits remove in one press (external repos normally hold none).
- Refused retirements appear on the retiring repo from its record with a button confirming those shown tips. The guardian leaves status `retiring` without a message; Settings explains why in the person's language.

## The status

Schema-4 `.status.json` (owner-only; sign-ins redacted from URLs/texts) maps repo names to: URL, branch, state, timestamps, optional `head`/`upstream`, bounded human `message`/Git `detail`, per-kind `reports` (`build`/`push`/`ratchet`, etc.), optional `history_rewritten` (`HistoryRewritten { expected, found, at_unix_ms }`: branch no longer continues last-known `expected` and points to `found`), and optional `candidate_profile` (`CandidateProfile { commit, profile }`: for external repos without rewritten history, `RepositoryRiskProfile` inspected by guardian from `upstream`, else `head`, without building/running anything; kept while that commit stays, dropped for co-developed repos, problem messages bounded/redacted). Schemas 1–3 still read without omitted fields and without schema-3 profiles (which lacked which themes bring a module and are re-inspected); next writer emits schema 4. States: `cloning`, `ready`, `clone_failed`, `fetch_failed`, `retiring` (removed but held). Unborn branches lack `head`; `upstream` is last fetched. Settings displays all failed reports beside clone state. Readers need no lock; writers use `status::update`. Corrupt derived status may regenerate; newer-schema files stay untouched.

## Locks

Use the crate's `HeldLock` (`HeldFlock` counterpart) for exclusive `flock` locks with typed content-free acquisition records in `.locks/`:

| Lock | Purpose |
| --- | --- |
| `configuration.lock` | `app_repository_configuration_write` |
| `status.lock` | `app_repository_status_write` |
| `<name>.clone.lock` | `app_repository_clone_maintenance`, including landings |
| `<name>.holds.lock` | `app_repository_holds_change`, including retirement and removal record |
| `installation.lock` | `app_repository_installation`, across repositories |

## Holds

Take `holds::hold` before using a clone and `release` afterwards. Records in `.holds/<name>/` use typed kinds (`chat_worktree`, `installation`, `landing`, `gate`) and outlive their creator; process-bound holds expire with their process; unreadable records still retain the clone.

Clones can gather tens of thousands of records (one per gate run), so never read all to query one holder: `has_hold` and `read_hold` inspect only that holder's path; `holders_of_kind` lists holders from record names without reading files. `prune_dead_process_holds` removes dead-process records, reading a bounded count per pass from a cursor in hidden `.prune-cursor`; `hold` runs one pass after each hold, and the clone keeper runs background passes until each round finishes.

Holding/retiring serialize on the holds lock: `hold` retains the clone or returns `NoClone` (also during staged cloning; retry when ready). Holds intentionally work after config removal; callers decide if listing is required.

## The tools

Inspect overlapping work before editing:

```sh
python3 scripts/sibling_changes.py app-repositories/<name>/<path>
```

Absolute paths, symbols, and `--like` also work; surveys include app-only chats and report incomplete coverage ([sibling evidence](MUTATOR_WORKSPACES.md#seeing-what-sibling-chats-are-changing)). Frame comparisons: `make focused CMD='make app-frames REPO=<name> APPS="a b" AGAINST=<app-revision>'`, optional `SEEDDESK_AGAINST=<revision>` ([frame comparison reports](TESTING.md#comparing-repository-app-frames-with-a-revision)).

Build/test/format/notice/dependency tools never discover config or clones. A trusted host supplies `SEEDDESK_APP_REPOSITORIES` pointing to:

```json
{"schema": 1, "repositories": [
  {"name": "our-apps", "checkout": "/home/me/work/our-apps", "base": "<commit>"}
]}
```

`checkout` is absolute; `base` measures that repo's change (without `base`, its jobs compare against nothing; without the var, tools see only SeedDesk built-ins). Test runners unset it so tests never inherit the gate's list. `host_input` writes it; `scripts/app_location.py` reads it.

`host_input::configured_clones` maps config to ordered clean committed checkouts/bases, noting missing, unborn, dirty, or unreadable clones without failing a gate. It excludes every external repo as `LeftOutReason::External` without inspecting its clone, so no gate, Flake Gate, hunt, or Merge Manager validation builds/tests one. Its `hold` retains named clones and excludes concurrently retired ones. Chat worktrees replace matching entries. Merge Manager waits/retries before validation if an integration with work cannot be held or its list written.

### A repository in the job model

Optional root policy file:

```toml
permissive_licenses = true
dependency_policy = true
```

Omitted file/fields keep policies; `false` opts that repo's apps out of license or dependency/advisory/unused-dependency policy.

Composition names files `app-repositories/<name>/<path>` for keys, mappings, reasons, and job `{directory}`. Tools link that prefix to the named checkout (never discover by listing it); different physical checkouts share proofs. Gates try read-only commit snapshots of non-owned clones and report unpinnable sources ([moving sources](TESTING.md#sources-that-move-while-a-gate-runs)).

Each repo compares `HEAD` with its own `base`. Dirty sources disable proofs and runtime retention for jobs they reach or declare. Repository apps remove shadowed built-ins (including jobs/mappings) from the composed model; duplicate IDs across repos are refused. Preview restores the built-in only after the repo stops offering its ID. Shadowing exists only so a move-out's two commits gate and land in either order; the installed desktop never lets a repository app replace a built-in. All mapping rules apply: repo files name only own/app-facing jobs; SeedDesk names none of theirs and tracks nothing under `app-repositories/`. Unused-dependency checks apply only to repos changed by the gated range.

### Building and checking a repository's apps

`scripts/cargo.sh` admits only named repository apps, normalizes paths via their links, and supplies app interface/Clippy policy. Build identity is the repo revision; shared identity is SeedDesk's. Dependency authority is `repository-app`, `<name>/<id>`. Dependency-policy opt-out skips wrapper checks and OSV.

`check-app-<id>` reads notices and validates licenses/workloads like built-ins; only the app's `third-party-license-exceptions.json` excepts its files. License opt-out skips MIT/third-party license checks. Payload/test jobs require repository identity. Payloads reuse runtime-component storage but never enter SeedDesk's composed runtime. Catalogue checks apply composition shadowing and file-claim takeover, and refuse a repository app sharing a built-in's title.

`make fmt`, `make lockfiles`, dependency updates/apply, and notice checks run on named checkouts; one notice scope is `app-repositories/<name>/<id>`. Repository apps commit no notice inventory: evidence is read from each app's lockfile and files, sharing crate evidence by archive SHA-256 in the build cache. Lockfile regeneration skips dependency-policy opt-outs. Desktop upgrade chats open every configured repo and commit changed manifests/locks for combined landing/pushing. Preview classification selects changed packages, all packages for repo-root edits, and all apps for `crates/apps/` changes; moving an app preserves its ID.
## Building a repository's apps

The guardian builds each configured clone's checked-out commit against committed canonical
SeedDesk initially and when either commit moves—for external repos, only when approved
([Trust](#trust-external-and-co-developed-repositories)). Fetch alone triggers no rebuild.
It watches relevant state and otherwise polls every 10 minutes
(`crates/seeddesk-mutator-backend/src/asset_repositories/builder.rs`,
`scripts/asset_repository_build.py`).

Layout under `<git common dir>/seeddesk/app-repository-builds/`:

| Path | Evidence |
| --- | --- |
| `worktree/` | Private detached canonical build checkout |
| `outputs/<name>/` | Co-developed repo host input, schema-2 result or `failure.json` reason, catalogue, progress trace (unreachable by jobs) |
| `worktree/.artifacts/test-jobs/runs/<job>/` | Retained whole job logs |
| `handed-over.json` | Last handed-over SeedDesk/repo commit pair |
| `investigations.json` | Each app's last built pair and active failure |
| `builder.lock` | `app_repository_builder` lock held by the sole active guardian |
| `logs/<name>.log` | Co-developed repo plan, pool waits, job outcomes, failure tails |
| `external-builds/<name>/build.log`, `external-builds/<name>/output/` | External repo build log and output (result, catalogue, `artifacts/`); never visible to chats |

**Symlink-safe cleanup.** Before reusing an output dir, the builder opens every
checkout/output ancestor without following symlinks and removes entries via pinned directory
descriptors: a symlinked parent refuses the build with its path in the diagnostic; a symlink
at or inside the output leaf unlinks normally without touching its target.

**Build and job sandboxes.** The build process runs sandboxed: host/clone read-only; session
shared state and chat worktrees hidden; private home with read-only toolchain and Cargo
caches; writes only to the builder checkout, `outputs/<name>/`, and ordinary gate stores;
SDScheduler socket bound read-only. Its code comes from the checkout commit's immutable
canonical copy bound read-only over every tracked top-level entry; Python runs with `-I` and
loads no tree bytecode. Repo jobs run on SDScheduler's own commit copy; outputs reach the
checkout only under `target/` (SDScheduler exports) and `.artifacts/` (kept job logs).
Nothing repo code runs may write other checkout names: the program binds over them by name,
and Ubuntu/Mint bubblewrap follows symlinks at missing file destinations
([HOST_DISTRIBUTIONS.md](HOST_DISTRIBUTIONS.md)).

**SDScheduler readiness.** Co-developed builds start only once the guardian's `SDScheduler
--service` (private `NOTIFY_SOCKET`) sends `READY=1` via `sdscheduler_readiness.rs` (states:
starting, ready, ended). On SeedDesk restart (starting service and all repo rebuilds
together), the service listens before finishing startup, so builds wait however long startup
takes (journal `asset_repositories_build_waits_for_sdscheduler`, then
`..._sdscheduler_ready`) without querying early and timing out. An ended or unstartable
service fails the build immediately with why (no-verdict). If another service serves the
socket or no private notify socket exists, the guardian hears nothing and builds query as
before.

**Workspaces and payload verification.** Host input names one clone without a base. All repo
builds run concurrently in one checkout, each sandbox mounting its own `app-repositories/`.
Jobs run in SDScheduler execution workspaces on a read-only checkout-commit snapshot with
each named clone's snapshot read-only and linked under `app-repositories/`;
`app_location.link_repositories` remains only for stand-alone `app_location.py link`. Job
sandboxes expose the clone and account `.cargo`/`.rustup` read-only (untrusted third-party
code must not taint caches reused by later builds); `scripts/cargo.sh` keeps its Cargo home
private, storing fetched crates there and in checkout kept crates. The read-only checkout
snapshot blocks script edits/bytecode planting and hides all other repo worktrees (including
chat worktrees on other disks). Repos export payloads into shared checkout `target/`; the
installer refuses anything not a regular file under checkout `target/`. Payloads must
reserve `.seeddesk_build_id` (stamped by `scripts/app.mk`'s build goal) naming the repo
commit: the build-job probe and final export check read it first and refuse missing or
mismatched payloads without executing them. Passing payloads are identity-probed in a
further build-owned sandbox (read-only; no network, scheduler dir, shared state, home dir,
or build connection).

**Proof reuse, queueing, and locality.** For each app with a clean-pair acceptance line in
SDScheduler's `proofs.txt` (SeedDesk commit, repo, app commit, app), the builder installs
that exact accepted payload without rechecking or queuing; if storage lost it, only its
build and prerequisites rerun. Acceptance lines supply the verdict; component storage alone
accepts nothing. Other pairs run declared app jobs/dependencies via gate/pool reusing valid
proofs (build/advisory jobs keep always-run behavior). New repo commits—and commits whose
last handover did not install whole (`installed` in `handed-over.json`; absent counts as
installed)—keep the automatic installer's manager standing on every retry; chat/merge builds
keep their requesting environment. Unchanged-repo automatic rebuilds from canonical movement
alone use their own main-queue category after Normal and before hunt. The builder sets
`SEEDDESK_APP_REPOSITORY_BUILD_NEW_COMMIT=1` for new commits; trusted requester/producer
authority validates actual environment/inputs. Never demote new commits or required
chat/merge builds into the automatic rebuild category or fall back to legacy lowest-class
policy ([queue order](GATE_RESOURCE_SCHEDULING.md)). Every build job runs on this machine
regardless of scheduler servers (installs read checkout `target/`; server outputs stay on
the server).

**Per-app isolation and results.** Each app submits as its own request without keep-going so
failure stops only its jobs
([failures](GATE_RESOURCE_SCHEDULING.md#one-run-serves-every-requester-of-a-key)).
Unreadable app files exclude that app; unreadable repo-wide files exclude the repo. The
catalogue lists only passing apps probed against the repo commit with shared identity
matching the result's SeedDesk commit; results name each app's executable and build-job key
or failure. Successful complete clean-clone app builds record the first SeedDesk commit that
built the repo commit in `repository-builds/`; compatibility diagnostics can name the
canonical commit to merge.

**Concurrency and landed commits.** Each repo builds on its own thread; due builds wait in
the pool concurrently in their own classes (new commits never wait on another repo's
rebuild). Sharing the builder checkout and Cargo target means the checkout advances to
canonical's new commit only while idle; meanwhile new clone commits build against the
checkout's commit and canonical-only rebuilds wait for checkout advancement. Exception: a
landed commit builds only against a SeedDesk commit holding the one its landing was
validated with, recorded by Merge Manager before moving the clone branch
(`repository_pushes_follow` beside the integration's `landing_oid`/`unpushed_oid` in its
`state.json`, read via `seeddesk_workflow::repository_landings`). Because canonical lands
seconds later, the builder waits rather than building a half-merged pair, reading the clone
before that record and canonical again after so concurrent landings count. At canonical's
commit the pair is accepted and installs payloads kept by the landing's gate. If builds hold
the checkout before that commit, the landed commit discards canonical-only rebuilds
(`Request::discard`, due again once the checkout moves) and waits for the rest. A record
whose SeedDesk commit neither canonical nor manager integration holds builds normally.

**Handovers, retries, and investigations.** Handovers follow clone moves in order, account
for every app (omitted IDs uninstall; missing result entries mean failed), and deliver one
at a time on the builder's thread as builds end. Clone movement discards and restarts at the
new commit; dirty clones hand over failure and rebuild when clean. No-verdict, sandbox, and
unkept-install failures retry after 15 minutes or either commit moving, shown on the repo's
`build` report with reason as detail until the next handover replaces it; guardian exit
stops silently. Reason is `outputs/<name>/failure.json` on deliberate
`scripts/asset_repository_build.py` stop (exit 2, max 2 KiB), else exit status plus last
3 KiB printed; journal `asset_repositories_build_inconclusive` and check-history `run`
(`reason`) also keep it (next build overwrites `logs/<name>.log`). External builds record
only exit in labelled form there; their report appends the log tail. An installation hold
retains the clone while building. Nothing enters SeedDesk runtime or `canonical-builds/`;
the installer copies outputs before handover returns. A failed app or co-developed repo
prepares one dormant Mutator investigation per failure (external repos prepare none) with
commits, failure tails, last successful pair, and evidence paths; failing again before it
builds prepares none
([investigations](MUTATOR_WORKSPACES.md#automatic-app-build-failure-investigations)),
tracked in `investigations.json` beside `handed-over.json`.

### External builds

An external repo's approved commit never enters the scheduler job graph or shared
proof/component/compiler caches; pool behavior above does not apply. After the capability
check passes, `builder/external.rs` runs four phases:

0. **Static checks (runs no repo code):** clean `HEAD`; refuse `dependency_policy = false`;
   no `.cargo` symlink or special file, masking every `.cargo` entry in later phases;
   canonical `scripts/app_catalog.py` validates manifests, Cargo metadata, lockfiles, and
   icons. Repo `Makefile`s and `TestJobDefinitions.json` jobs are ignored.
1. **Host prefetch (no `build.rs` or proc-macro):** canonical dependency security policy;
   per-app `CARGO_HOME` via `scripts/app_api.py`; locked prefetch in a `.cargo`-masked
   sandbox with no own network, egressing solely to `index.crates.io` and `static.crates.io`
   port 443 via a host egress proxy through the running Mutator's loopback bridge (each
   refused connection named in build log and failure); third-party notices with a private
   per-repo cache.
2. **Sealed offline (`ToolSandbox`):** no network, cleared env, `RLIMIT_FSIZE`,
   `RLIMIT_CORE=0`, per-process `RLIMIT_CPU`, 1 GiB `/tmp` tmpfs, wall-clock timeout
   (memory, process count `pids.max`, and total `/target` disk usage are not
   cgroup-bounded). Runs `cargo build --release --locked --offline`,
   `cargo test --release --locked --offline --workspace --all-targets`, and canonical
   `scripts/build_identity.py stamp` (including `objcopy` debug compression). Native
   programs read external app executables only inside this sandbox. Read-only: clone,
   SeedDesk, toolchain, notices, `CARGO_HOME`; writable only: app target, scratch dir;
   hidden: home, credentials, scheduler, shared caches, other repos. Build and
   repository tests run behind the same `seeddesk_wait::kernel_wall` syscall filter
   as the app (refusing `io_uring`, kernel keyring, or disallowed socket families,
   while tests using the shared tool sandbox still work).
3. **Host finalization:** copy passing executables to `<output>/artifacts/<app>/<binary>`,
   check build-identity slot before running anything, probe in a no-network/no-write
   sandbox, check frame-stall recording, list in `catalog.json` and schema-2 `result.json`.

External logs and outputs live under `external-builds/<name>/` (repo-controlled output),
seen as empty by ordinary chats and never mounted in build sandboxes; the builder removes
(without following symlinks) any leftovers in `logs/` or `outputs/` (e.g., from prior
co-developed status). Settings shows failure reason from result plus log tail; the person
reads the full log in a host terminal.

### Seeing a build from a chat

Check history records source `app-repository-build` live: started commits/reasons
(first/repo moves, canonical moves, cleaned sources, retries), job
starts/outcomes/proofs/costs, final verdict/handover, and `reason` (max 8 KiB) when no
result was written. Unmatched job starts show the last recorded started jobs; check the
build log for current stage. Acceptance-record installs log no jobs unless a payload is
missing. Recording is best-effort; `asset_repositories_build_unrecorded` never alters build
behavior.

Chat sandboxes expose build evidence and check history read-only and live (except brokered
builds), for co-developed repos only:

```sh
python3 scripts/check_history.py --builds
cat "$(git rev-parse --git-common-dir)/seeddesk/app-repository-builds/handed-over.json"
less "$(git rev-parse --git-common-dir)/seeddesk/app-repository-builds/logs/<name>.log"
```

These show why a landed app is not installed (commit started, waiting/running, failed, or
handed over). Mutator's Test Jobs view shows “asset repository build <name>”; chats cannot
see the pool queue. Final verdicts: passed/failed/error/interrupted; handovers: settled,
waiting, unkept, refused, clone-moved/discarded.

## SeedDesk's own gates

Merge Manager validations, canonical check/test-all/Flake Gate/gate-info, the hunt, and
Release Gate checks compose every usable co-developed clone at its current commit/base,
retaining holds and reporting exclusions. Shared crate group changes rebuild consuming
payloads/tests and run observable consuming tests; unchanged repos add no independent
pending work.

- **Merge Manager:** substitutes integration worktrees, records host inputs beside logs,
  exposes clones read-only to validation. Automatic repairs touching repo license exceptions
  or root policy files stop for the person.
- **Canonical commands:** obtain one per-process host input via
  `scripts/canonical-asset-repositories.sh` and Mutator CLI with process-bound holds. Nested
  commands preserve caller input (even an empty variable). Separate files prevent
  `gate-info` overwriting a running gate's list; stale files clean up later. Exclusion notes
  go to stderr to keep JSON clean. Without capable Mutator support, commands report seeing
  SeedDesk alone. Brokers, manager, and builder supply their own lists.
- **Hunt and Release Gate:** hunt supervisor holds its list (coordinator window refreshes
  ~once/minute). Release Gate writes its list at start and holds it for its supervisor; every
  window that knows of a running check refreshes it once a minute
  ([RELEASE_GATE.md](RELEASE_GATE.md)). Clone movement is `HEAD` movement; failures during
  it are inconclusive.

**Runtime handover and staged payloads.** Runtime handover stays SeedDesk-only: after
composed checks pass, the gate plans/builds runtime without repos (including shadowed
built-ins), keeping canonical builds identical with or without configured repos. Combined
generation/repo previews stage changed repo payloads in
`target/seeddesk-app-preview-repositories/` via `SEEDDESK_GATE_HAND_OVER_REPOSITORY_APPS`,
never in canonical runtime. Merge Manager validation names integrated changed apps similarly
(`changed_repository_apps`); handover builds their `build-app-<app>` payloads, each job
storing its own in the runtime component store under the exact key the builder computes for
the landed pair (regardless of other composed repos or clone location), letting the builder
reuse them without compiling (a failed payload build fails validation). `build-app-*` builds
only when needed; no gate builds repo payloads otherwise.

**VM lab repository apps.** A chat's VM lab runs apps of its opened repos. For
`make vm-build`, the broker names every app of each opened worktree (not only changed ones)
in `SEEDDESK_VM_BUILD_REPOSITORY_APPS` and refuses a worktree with uncommitted changes.
`test_job_gate.py build` builds them with the host list before planning SeedDesk runtime
across every bundle route (including documentation carry-over), clearing prior staging and
staging like preview payloads in `target/seeddesk-app-lab-repositories/` (`release/` plus
one `seeddesk-app-preview-catalog/builds/<commit>.json` per worktree commit). Completing the
bundle, Mutator (`lay_repository_apps_over_vm_lab` in `gate/artifacts/canonical.rs`)
requires the staged set to equal requested apps at those commits, copies each payload
restamped to the bundle catalog's build (guest broker accepts one bundle build), replaces
any same-ID built-in, and rewrites `seeddesk-app-catalog` with entries and repo attribution.
Fault twins stay SeedDesk-only (fault-profile guests list no repo apps). Try, acceptance,
landings, and canonical runtimes never read this staging or a lab bundle.

## Landing, pushing and remote merges

The Merge Manager integrates, validates, lands, pushes, and incorporates remote work. Its
16-hex-digit key (from SeedDesk's common Git directory) separates managers sharing a clone:

| Location | Purpose |
| --- | --- |
| Clone `refs/seeddesk/merge-manager/<key>/integration` | Published integration commit |
| Clone `refs/seeddesk/merge-manager/<key>/proposals/<commit>` | Rooted proposal/repair |
| Clone landing hold `merge-manager-<key>` | Unlanded/unpushed work retention |
| `<git common dir>/seeddesk/merge-manager/app-repositories/<name>/` | Detached integration worktree |

### Proposals

Proposals name SeedDesk base/tip and each repo's worktree/base/tip from the exact accepted
build receipt; app-only proposals name the broker's exact canonical context with an empty
SeedDesk range. Before rooting commits, the manager verifies repo membership, clean exact
tips, base ancestry, and legal regular-tree inputs, and independently classifies all paths
(stable SeedDesk stays stable, all-Markdown ranges are documentation, other repo work is
previewable); Mutator flags and documentation approval must agree.

### Integration

Each repo records integration commit, landing branch/base, and validated commit. SeedDesk
merges first, then repos; record results only after all merges succeed, restoring scratch
worktrees from recorded commits before use. Empty histories accept a first commit; unrelated
histories merge as such. Conflicts preserve all prior integrations and return exact
SeedDesk/repo commits to the chat; resolve by containing both accepted and delegated commits
in each worktree (empty SeedDesk parts merge none). **Merge integration in** uses repo
integration commits, not clone branches. One gate validates all integrations against
recorded bases; any integration change invalidates all validation.

### Landing

Validated repos land before canonical. Under nonblocking clone maintenance locks: verify
branch, clean checkout, and exact base; record `landing_oid`; fast-forward via
`git merge --ff-only` (including unborn branches' first commits). Interrupted landing
recovers from actual clone state; concurrent branch moves require re-integration and
re-gating. Canonical lands last (app-only proposals land at unchanged canonical). A proposal
is landed only after every repo commit reaches its branch. For an unchanged accepted pair,
the guardian installs accepted payloads without rechecking, building a landed commit only
once canonical holds its validated SeedDesk commit
([Building](#building-a-repositorys-apps)).

### Pushing

Push runs only while the person's **Push landed work to origin** setting is on (default off;
see canonical push in [MUTATOR_WORKSPACES.md](MUTATOR_WORKSPACES.md)). While off, nothing
pushes or retries, and an integration whose sole remaining obligation is an unpushed commit
retires with its hold; the next landing after enabling sends the whole branch. Landed work
then exists only in the clone, deleted by repo removal only after the person confirms
deleting it ([Removing a repository](#removing-a-repository)).

Push resolves the immutable branch tip, verifies it contains `unpushed_oid`, and runs
`git push origin <tip-oid>:refs/heads/<branch>` with user credentials or kept sign-in via
SeedDesk's helper, no prompt, and [Sign-ins](#sign-ins) transports/redirects, keeping the
obligation until success. Each landing records its validated SeedDesk commit and pushes repo
work only once SeedDesk's push holds that commit (so repo automation building against
SeedDesk's published branch never sees app work before its SeedDesk); SeedDesk's push wakes
the manager immediately. Work is not held (setting alone decides) when SeedDesk's push
failed (e.g., checkout lacking push rights), its SeedDesk commit will no longer land, or
SeedDesk's push is off because SeedDesk's `origin` is the official repo.

Missing, rewound, or unreadable branches keep integration, hold, and obligation and report
why. Failed pushes change no landed state: fetch/merge remote changes and retry after 10
minutes or next landing (sending the whole branch); Settings shows failures. The landing
hold persists through all land/push obligations, even after repo removal; worktree,
published/rooted refs, and hold retire only when nothing remains. With pushing off, nothing
remains after landing, so the retirement guard—not the hold—protects the commit.

### Remote merges

Clone branch advances merge into integration and become its base; rewinds past base or
branch switches stop for the person. Newly fetched remote commits merge into integration,
validate, and land like local work, including after refused pushes. Conflicts open
`MergeRepository` repair chats at exact SeedDesk and repo integration commits with the
incoming merge already started; results name expected repos and receive ordinary
classification. Repairs use chats.

### Repairs

Every repair (validation, conflict, declined landing) names each integrated repo at its
exact integration commit—a remote conflict's repo first with its incoming commit; its chat
gets a worktree in each and reports each result. Because the gate builds every co-developed
repo's apps, a repair may edit another (e.g., shared lockfile dependency move): any worktree
opened in a co-developed repo joins the repair once Mutator registers it, starting at that
repo's integration commit or else its clone's branch tip, and must build on that start.
Mutator registers every app worktree of the chat and retries a refused set after a hold.
Reused repair chats receive newly required worktrees before instruction, registered only
after validating repo membership and start ancestry. Hand-back with work in an unjoined repo
returns to the chat with what to fix (nothing taken). A joined repo gains an integration
only if the result changed it, based on the repair's start there, so a branch moving
meanwhile merges via synchronization. Repo paths join changed-path classification and the
person's patch. Any model's edit to app license exceptions or repo policy stops for the
person.

### The Mutator's part

Offers classify the whole range. Handover counts only when its proposal names the current
commit in every opened repo, so later app commits get new offers. `park_until_landed` waits
for the newest proposal including repo commits and reports them. Hosted headless
conversations exercise preview approval and landing via the stand-in controller/gate
(implementation details in Mutator manager tests).
## Installing a repository's apps

Guardian installer (`asset_repositories/installer.rs`) publishes over the broker
generation-control socket into the persistent [user application layer](HOT_RELOAD.md),
where repository apps join built-ins across sessions. File claims: co-developed
overrides built-ins; external keeps only types uncovered by built-in/co-developed
claims, no extensions. None stands in for built-ins (desktop starts its own by ID for
system flows—Settings, terminal, File Explorer, the file chooser—grants services by
ID; a person finds apps by name). Installer never offers `unlisted` apps. Broker
(`lay_user_applications`) refuses entries matching the ID of an app the active
generation declares or catalogs as its own, or matching in any language the title of
such a catalogued app or the desktop's own programs (installer also refuses those
title matches), emitting one line each:
`user application "<id>" may not stand beside SeedDesk's own applications: <why>`.
Installer parses them, reports each refused app by ID (never title) with reason on
the repository's install report, and installs the rest. Repository preview entries
(naming their repository) are not built-ins; the installed build replaces them.

### Handing a build over

`installer::hand_over` takes repository name, full commit, catalogue, and explicit
per-app `Built(executable, build-input key)`/`Failed` results or a repository-wide
failure. It validates the whole build and copies outputs before returning, replacing
prior handovers in arrival order (`Settled`: installed as far as possible; `Waiting`:
kept pending broker availability). Unlisted repositories, invalid identities/IDs,
inconsistent catalogues, or missing outputs refuse without change.

Catalogue identity must match commit and successful apps (probe identity = app commit;
shared identity = inspection). Every kept payload copy must carry the commit in its
build identity slot, read from the copy and never by running it; a missing slot or
mismatched build refuses the whole handover (`HandoverRefusal::Invalid`), keeps
nothing of that commit, and explains why in the build report. Broker likewise reads
only the slot (`executable_build_id`) of each laid-out app executable and refuses any
without it.

Entries retain source-repository attribution (built-ins show neither label below,
keeping source clear across lookalike titles/renames): Start's SeedDesk heading groups
built-ins before repository apps and ranks search matches within each source;
repository rows in Start/search (app row and each place) show the repository in
smaller face at the far edge before any bound key (key stays on Start's sheet of
keys); file program lists (File Explorer's Open with, app file-open request, Settings'
Default Applications) show "<repository> · <title>".

### What is kept

`.installed/<name>/installation.json` (atomically synced under installation lock)
records per app: title, last-good commit/input key, kept dir, installed commit/input
key, offered state; `removed`/`removed_inputs` keep ownership for removed apps
awaiting uninstall. `builds/<kept>/` stores catalogues/executables for last-good
builds only. Settings reads unlocked and forgets an unlisted repository's record under
installation lock after removing owned layer entries (`installation::uninstall_removed`).
Both installer and Settings forget such records only via `installation::forget_removed`
and decide ownership via `installation::owns` and `Installation::follow`.

Commit + build-job key identify payloads: rebuilt commits replace only changed keys,
unrelated SeedDesk changes reinstall nothing, and generation-control carries keys and
explicitly refuses incompatible peers.

Nonbusy refusals cache until build/layer change or 1 hour. Before writing, prune
unreferenced then oldest remaining refusals (by timestamp/build key) so exact pretty
JSON + newline stays under 256 KiB. Never drop ownership to fit: if it exceeds the
bound, fail and preserve the prior record. Oversized unreadable records preserve
payloads and ownership during handover.

Failed apps keep prior entries, last-good payloads, and installed versions (external
repositories: broker lays such an older build only while within current approval,
[Trust](#trust-external-and-co-developed-repositories)); absent apps uninstall.
Repository build reports name failures by ID (never title) and whether previous builds
remain.

### Builds made for the running SeedDesk

After SeedDesk starts into another build, broker holds every repository app's
background half until guardian confirms its installed build is made for that build
([HOT_RELOAD.md](HOT_RELOAD.md#the-user-application-layer)). Each handover carries its
built-against SeedDesk commit into `.installed/<name>/made-for.json`: that commit,
built apps + build-input keys, and failed apps (every installed app on whole-build
failure). Handovers predating `made-for.json` count as made for the commit in
builder's `handed-over.json` when they installed every app.

After every handover and keeper pass (`installer/made_for.rs`), installer queries
`broker_identity` and sends `confirm_user_applications` with built apps and failures
for every repository made for that build: built against that commit, one holding it in
canonical's history, or (when canonical does not hold the broker build) canonical's
own commit. Older-SeedDesk records confirm nothing; their canonical rebuild confirms
them on handover. Brokers predating the command refuse it with only a log line
(`asset_repositories_builds_unconfirmed`).

### Keeping the layer in line

Every pass reconciles before retirement (restore lost apps, retry busy brokers,
uninstall removed repositories); unreadable configuration changes nothing. Once no
apps of a removed repository remain installed, delete record/builds, release its
`user-applications` installation hold, and retire its clone.

Removal takes effect before any pass:
- Settings' **Remove** rewrites the list, then outside config lock removes the
  repository's apps if installation lock is free and broker answers
  (`installation::uninstall_removed`, one attempt via app interface's
  generation-control endpoint), and retires the clone and forgets its status entry and
  sign-in unless a chat or landing holds the clone or its maintenance lock is taken
  (`holds::retire_removed_unless_busy`; next pass's sweep deletes the staged clone).
  Mutator's pass finishes what remains.
- Broker withholds the removed repository's layer entries immediately and on every
  later session start, ending their background halves
  ([HOT_RELOAD.md](HOT_RELOAD.md#the-user-application-layer)), and refuses installs
  for unlisted repositories; theme catalogue reader omits its installed themes.
- Settings lists an unlisted name as being removed (still-installed apps/themes shown;
  builder outputs/logs hidden) while its status entry, installation record, kept
  sign-in, or installed themes remain.

Reconcile in person-listed order: earlier IDs, case-insensitive names, and file claims
win; manually installed entries stay untouched and block same-ID repository apps;
`unlisted` apps are rejected (installed ones removed). Remove unwanted owned entries
together first, take the installation hold before installing anything, then install
each repository's apps one build per change.

Refusals beside SeedDesk's own apps cache like any other (retried only after 1 hour or
build/layer change). Busy/armed/preparing/superseded broker refusals retry after 1, 2,
4, 8, then 15 seconds (8 retries); keeper retries after 30 seconds. All changes hold
the installation lock: keeper contention returns after 1 minute; handover waits.

### Limits

48 layer entries, 48 active-catalogue apps, 64 registry entries (including broker
programs). An installed build replacing a previewed app uses no extra active
catalogue/registry slot, but still occupies a layer entry. Installer checks layer
capacity; broker checks active capacity. When newcomers do not fit, update existing
apps, omit newcomers, and report each in plain words. Raising limits is a protocol
decision beyond the installer.

## Chat worktrees

`open_worktree` by configured co-developed name creates `<workspace>/<name>/` on
`mutator/<identity>/chat-N` at clone tip or unborn branch. Children inherit parent's
committed branch tip when present (recorded starts survive interruption); until
opened, a child's gate sees the clone, not parent app work, and gate-info/opening
summaries warn with both exact commits when they differ (opening inherits the branch).
Merging SeedDesk alone imports no app commits.

Clones stay read-only to agents; only private worktrees get narrow write grants.
`chat_worktree` holds persist until archive cleanup (branches remain). Mutator/manager
cleanup removes worktrees, reserved Git dirs, and holds (including archives without a
running Mutator): move the worktree folder out of the chat directory and delete it
there, then remove the chat's private Git dir in the clone so the clone forgets it.
Remove only folders the chat's worktree record says it opened or registered as that
private Git dir's worktree; all other chat-directory files stay. Never ask Git to
remove a path in the chat directory (the chat's agent can write it).

One gate accepts exact SeedDesk + all opened repository commits against their own
branch merge bases (other clones compare with themselves; children follow recorded
parent bases across gate-info, Changes, and conflict forecasts). Dirty worktrees or
base-branch conflicts refuse with the exact commit to merge. App-only chats use the
broker's committed canonical checkout. Offers include ordinary preview/Approve, Merge
untested, documentation, and automatic merge as classified. Single-repository previews
(including move-outs) activate under that repository commit; confirmation requires the
activated accepted build. Manager accepts a proposal's expected commits; after passing
validation, it records the gate-declared pairs for composed co-developed repositories
via SDScheduler's admin socket—each once the host checks the repository still stands
clean at the declared commit—so post-landing builds install those apps without
re-checking.

Repository previews use `activate-scoped-apps` (including removals). Verify
controller/broker capability and installed ownership against installation records
before offering and again on press: missing capability disables Try with **Restart
SeedDesk**; independent same-ID installs disable it with ownership reasons; Shift
exposes Merge untested for the accepted commit. Scoped previews suppress matching
persistent entries without altering kept files or installation records: future
launches use candidate/removal, running apps keep old executable leases, and summaries
retain persistent identities with `laid_over=false`, `preview_suppressed=true`
(installers retain offered state, never adopt previews). Later affected persistent
changes or generation-only previews end suppression and invalidate confirmation
(unrelated updates preserve it); full/canonical activation or broker restart restores
persistent entries. Changes that took effect but failed durability also end affected
suppression and keep the explicit durability failure visible.

Children have no own offer and follow their assigned gate mode; parents merge branches
in every repository and SeedDesk, and only the root proposes combined work. Reports
include repository commits (without a SeedDesk worktree, report accepted context, or
recorded base if gate mode permits unaccepted reports). Mandatory mode needs
acceptance for all exact commits; parents may need that SeedDesk context too. See
[worktree/gate contracts](MUTATOR_WORKSPACES.md#worktrees-in-asset-repositories).

### Working in a repository from a chat

1. Find configured names and read-only paths in generated workspace instructions,
   never SeedDesk tracked files.
2. Call `open_worktree` for the repository (and `SeedDesk` only if changing it too);
   read each repository's complete `AGENTS.md` and work/commit only privately.
3. Before committing, run workspace commands (finish any running gate/diagnostic
   first; they use the local broker checkout at the last gate's SeedDesk commit or
   `make footage-base` target, created at canonical's tip on first use): `make fmt`
   (formats app worktrees in place per each app's rustfmt config, without a SeedDesk
   worktree), `make lockfiles` (regenerates locks; `CHECK=1` checks), `make tree-check`
   (validates mappings), `make flake-gate-info` (lists committed flagged files'
   required proofs), and `make third-party-notices` (assembles notice evidence on
   demand—no inventory to commit/regenerate). Host input refreshes when worktrees open
   or commits move (including first commits mid-turn). Gate-info/flake-gate-info name
   composed sources and explain excluded worktrees. Use `make focused` for
   diagnostics via the runner-relative link `app-repositories/<repo>/<app>` rather than
   a sibling path (`../<repo>/<app>` does not exist on the runner), e.g.
   `make focused CMD='make -C app-repositories/<repo>/<app> SEEDDESK_ROOT="$PWD" debug-test'`;
   Cargo wrapper refuses repositories absent from host input.
4. Commit all worktrees, then run workspace/SeedDesk `make check`. Resolve named
   branch conflicts via `git -C <name> merge <commit>`, conclude, and gate again.
   **Merge canonical in** also merges clone branches.
5. Report the actual accepted offer.

## Moving an app out of SeedDesk

Move app `X` to configured repository `R` in one chat (two worktrees, two commits).
Per maintainer decision, source bytes/modes stay unchanged and `R` starts fresh
history naming the source SeedDesk commit; earlier history remains in SeedDesk.

1. Open `SeedDesk` and `R` (`open_worktree`; `R` may have no commits); read both
   instruction files.
2. Check from workspace (writes nothing; validates SeedDesk-without-X + R-with-X and
   SeedDesk alone using only the named trees, no self-discovered host list):
   `python3 SeedDesk/scripts/asset_repository.py move-out --check X R`
3. Fix refusals in `SeedDesk/apps/X/` (non-app-facing jobs, unoffered SeedDesk crates,
   escaping dependencies, symlinks, submodules) and commit first (copying uses the
   checked-out commit). The helper also lists tracked references to `apps/X`, its
   jobs/executable, and SeedDesk dependencies/VM cases needing it—replace with
   remaining built-ins or remove X-only coverage (shrinking/removing VM coverage needs
   no approval; new coverage needs the person's approval; SeedDesk edits may wait for
   step 5).
4. Run `python3 SeedDesk/scripts/asset_repository.py move-out X R`. Copies committed
   bytes/modes (app notices come from its own lockfile/files wherever it lies), moves
   central capabilities/ignored/helper entries into app-relative
   `test-capabilities.json`/`test-exclusions.json` with mappings (preserving existing
   declarations without duplicate selectors; exclusive probes travel, shared
   vocabulary/probes remain), stages central removals in SeedDesk, adds top files to
   empty repositories or X's checks to existing policy mappings, stages both sides,
   removes ignored leftovers (e.g., X's `target`) to prevent phantom-app rediscovery,
   and prints commit instructions. See
   [participation ownership](TEST_CAPABILITIES.md#an-apps-own-declarations).
5. Commit `R` first with the printed source-commit message, then SeedDesk's removal
   and reference edits. **Record no `R` name, URL, or path in SeedDesk** (commit text,
   replacement tests, comments).
6. Run workspace `make check` (X's jobs run at new paths against this SeedDesk, each
   repository vs. its own base); repair failures in owning worktrees, commit, re-gate.

The pair previews as one replacement of X. Manager integrates/gates both, lands `R`
before canonical, and pushes its work. Post-landing, guardian installs X into the
persistent user layer, replacing preview's X; while the running desktop still has
built-in X, broker refuses the install and installer retries within the hour once a
desktop without it runs.

## Tests

Tests use temporary homes, configured inputs, and local bare remotes; outside sealed
tests, Mutator tests read no real config. Deterministic passes supply time, fixture
runners, and broker layers rather than sleeps.

Tooling: `tests/vm/test_asset_repositories.py`, `test_asset_repository_build.py`,
`test_asset_repository_move_out.py`. Rust ownership tests live beside
`seeddesk-asset-repositories`, Mutator repository maintenance/workspaces, and Merge
Manager repository integration. Hosted frontend/manager tests run complete
conversations. Current test/job ownership: existing job definitions and `tjm.json`.
