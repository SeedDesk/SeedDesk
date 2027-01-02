use crate::preflight::host::{check_connected_drm_devices, LOGINCTL_PATH};
use crate::process::command_output;
use anyhow::{bail, Context, Result};
use seeddesk::launcher::parse_proc_stat;
use seeddesk::{SEAT_NAME, VT_NUMBER};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{FileTypeExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use uuid::Uuid;

const ACTIVE_VT_PATH: &str = "/sys/class/tty/tty0/active";
pub(crate) const HOST_SESSION_RECORD_PATH: &str = seeddesk::locations::HOST_SESSION_RECORD_PATH;

const SESSION_PROPERTIES: [&str; 11] = [
    "Id", "User", "Seat", "TTY", "VTNr", "Remote", "Type", "Class", "Active", "State", "Leader",
];

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum GraphicalSessionType {
    X11,
    Wayland,
}

impl GraphicalSessionType {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "x11" => Some(Self::X11),
            "wayland" => Some(Self::Wayland),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::X11 => "x11",
            Self::Wayland => "wayland",
        }
    }
}

impl fmt::Display for GraphicalSessionType {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct HostDesktopSession {
    pub(crate) id: String,
    pub(crate) uid: u32,
    pub(crate) seat: String,
    pub(crate) tty: String,
    pub(crate) vt: u8,
    pub(crate) session_type: GraphicalSessionType,
    pub(crate) leader: u32,
    pub(crate) leader_start_ticks: u64,
}

impl HostDesktopSession {
    fn validate(&self) -> Result<()> {
        if !valid_session_id(&self.id) {
            bail!("the recorded parallel graphical session identity is invalid");
        }
        if self.uid == 0 {
            bail!("the recorded parallel graphical session belongs to root");
        }
        if self.seat != SEAT_NAME {
            bail!(
                "the recorded parallel graphical session is on seat {:?}, not SeedDesk's seat {SEAT_NAME}",
                self.seat
            );
        }
        if self.vt == 0 || self.vt == VT_NUMBER || self.tty != tty_name(self.vt) {
            bail!("the recorded parallel graphical session has an unusable virtual terminal");
        }
        if self.leader <= 1 || self.leader_start_ticks == 0 {
            bail!("the recorded parallel graphical session has no stable process identity");
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct LogindSession {
    id: String,
    uid: u32,
    seat: String,
    tty: String,
    vt: u8,
    remote: bool,
    session_type: Option<GraphicalSessionType>,
    class: String,
    active: bool,
    state: String,
    leader: u32,
    leader_start_ticks: u64,
}

impl LogindSession {
    fn is_eligible_host_desktop(&self, uid: u32, active_vt: u8) -> bool {
        self.uid == uid
            && self.seat == SEAT_NAME
            && self.tty == tty_name(self.vt)
            && self.vt == active_vt
            && self.vt != VT_NUMBER
            && !self.remote
            && self.session_type.is_some()
            && self.class == "user"
            && self.active
            && self.state == "active"
            && self.leader > 1
            && self.leader_start_ticks > 0
    }

    /// Whether the screen shows this login of `uid`'s, of whatever type and on whatever terminal.
    pub(crate) fn is_on_screen(&self, uid: u32, active_vt: u8) -> bool {
        self.uid == uid
            && self.seat == SEAT_NAME
            && self.vt == active_vt
            && !self.remote
            && self.active
    }

    fn to_host_desktop(&self) -> Result<HostDesktopSession> {
        let session = HostDesktopSession {
            id: self.id.clone(),
            uid: self.uid,
            seat: self.seat.clone(),
            tty: self.tty.clone(),
            vt: self.vt,
            session_type: self
                .session_type
                .context("eligible session lost its graphical type")?,
            leader: self.leader,
            leader_start_ticks: self.leader_start_ticks,
        };
        session.validate()?;
        Ok(session)
    }

    pub(crate) fn has_exact_identity(&self, expected: &HostDesktopSession) -> bool {
        self.id == expected.id
            && self.uid == expected.uid
            && self.seat == expected.seat
            && self.tty == expected.tty
            && self.vt == expected.vt
            && self.session_type == Some(expected.session_type)
            && self.class == "user"
            && !self.remote
            && self.leader == expected.leader
            && self.leader_start_ticks == expected.leader_start_ticks
    }
}

pub(crate) fn parse_logind_session(
    expected_id: &str,
    properties: &str,
    leader_start_ticks: u64,
) -> Result<LogindSession> {
    if !valid_session_id(expected_id) {
        bail!("logind listed an invalid session identity");
    }
    let mut values = BTreeMap::new();
    for line in properties.lines() {
        let Some((name, value)) = line.split_once('=') else {
            bail!("logind returned a malformed property for session {expected_id}");
        };
        if values.insert(name.trim(), value.trim()).is_some() {
            bail!("logind repeated property {name:?} for session {expected_id}");
        }
    }
    let value = |name: &str| {
        values
            .get(name)
            .copied()
            .with_context(|| format!("logind omitted {name} for session {expected_id}"))
    };
    if value("Id")? != expected_id {
        bail!("logind answered for a different session than {expected_id}");
    }
    let boolean = |name: &str| -> Result<bool> {
        match value(name)? {
            "yes" => Ok(true),
            "no" => Ok(false),
            other => bail!("logind returned invalid {name} value {other:?}"),
        }
    };
    let session = LogindSession {
        id: expected_id.to_owned(),
        uid: value("User")?
            .parse()
            .with_context(|| format!("logind returned an invalid UID for session {expected_id}"))?,
        seat: value("Seat")?.to_owned(),
        tty: value("TTY")?.to_owned(),
        vt: value("VTNr")?
            .parse()
            .with_context(|| format!("logind returned an invalid VT for session {expected_id}"))?,
        remote: boolean("Remote")?,
        session_type: GraphicalSessionType::parse(value("Type")?),
        class: value("Class")?.to_owned(),
        active: boolean("Active")?,
        state: value("State")?.to_owned(),
        leader: value("Leader")?.parse().with_context(|| {
            format!("logind returned an invalid leader for session {expected_id}")
        })?,
        leader_start_ticks,
    };
    Ok(session)
}

pub(crate) fn select_host_desktop_session(
    uid: u32,
    active_vt: u8,
    sessions: &[LogindSession],
) -> Result<HostDesktopSession> {
    let eligible: Vec<_> = sessions
        .iter()
        .filter(|session| session.is_eligible_host_desktop(uid, active_vt))
        .collect();
    match eligible.as_slice() {
        [session] => session.to_host_desktop(),
        [] => bail!(
            "no eligible parallel graphical session is active for UID {uid} on {SEAT_NAME}. SeedDesk requires one local x11 or wayland session on a VT other than VT{VT_NUMBER}. Start that user's graphical session, switch to it, and try again"
        ),
        sessions => {
            let identities = sessions
                .iter()
                .map(|session| session.id.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            bail!(
                "logind reports multiple eligible parallel graphical sessions ({identities}) for UID {uid} on {}. SeedDesk cannot choose one safely",
                tty_name(active_vt)
            )
        }
    }
}

pub(crate) fn discover_host_desktop_session(uid: u32) -> Result<HostDesktopSession> {
    let active_vt = read_active_vt()?;
    let sessions = logind_session_ids()?
        .into_iter()
        .filter_map(|id| match query_logind_session_if_present(&id) {
            Ok(Some(session)) => Some(Ok(session)),
            Ok(None) => None,
            Err(error) => Some(Err(error)),
        })
        .collect::<Result<Vec<_>>>()?;
    select_host_desktop_session(uid, active_vt, &sessions)
}

/// Whether the computer's screen shows login `id` of `uid`'s. One that has ended is not there.
pub(crate) fn session_is_on_screen(id: &str, uid: u32) -> Result<bool> {
    match query_logind_session_if_present(id)? {
        Some(session) => Ok(session.is_on_screen(uid, read_active_vt()?)),
        None => Ok(false),
    }
}

pub(crate) fn persist_host_desktop_session(session: &HostDesktopSession) -> Result<()> {
    session.validate()?;
    let path = Path::new(HOST_SESSION_RECORD_PATH);
    let temporary = PathBuf::from(format!("{HOST_SESSION_RECORD_PATH}.{}.tmp", Uuid::new_v4()));
    let result = (|| -> Result<()> {
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&temporary)
            .context("create the private parallel-session record")?;
        serde_json::to_writer(&mut file, session)
            .context("write the selected parallel graphical session")?;
        file.write_all(b"\n")?;
        file.flush()?;
        fs::rename(&temporary, path).context("publish the selected parallel graphical session")?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

pub(crate) fn verify_host_desktop_session(
    expected: &HostDesktopSession,
    require_active: bool,
) -> Result<()> {
    expected.validate()?;
    let observed = query_logind_session_if_present(&expected.id)?.with_context(|| {
        format!(
            "the selected parallel graphical session {} is no longer available",
            expected.id
        )
    })?;
    if !observed.has_exact_identity(expected) {
        bail!(
            "the selected parallel graphical session changed identity; SeedDesk left VT{VT_NUMBER} untouched"
        );
    }
    if !matches!(observed.state.as_str(), "active" | "online") {
        bail!(
            "the selected parallel graphical session is {}; SeedDesk cannot safely return to it",
            observed.state
        );
    }
    if require_active {
        let active_vt = read_active_vt()?;
        if !observed.active || observed.state != "active" || active_vt != expected.vt {
            bail!(
                "the selected parallel graphical session is no longer active on {}; SeedDesk left VT{VT_NUMBER} untouched",
                expected.tty
            );
        }
    }
    Ok(())
}

/// Proves the person who asked for this launch is still at the parallel
/// graphical session it was typed in, and that the terminals and displays it
/// is about to use are still there.
pub(crate) fn verify_physical_state(expected: &HostDesktopSession) -> Result<()> {
    verify_physical_state_on_vt(expected, expected.vt)
}

/// The caller must separately prove ownership of a standing SeedDesk login
/// before asking to prepare on VT9 while its return session is online.
pub(crate) fn verify_physical_state_on_vt(
    expected: &HostDesktopSession,
    required_vt: u8,
) -> Result<()> {
    if required_vt != expected.vt && required_vt != VT_NUMBER {
        bail!("the launch names a VT outside its selected sessions");
    }
    let active_vt = read_active_vt()?;
    if active_vt != required_vt {
        bail!(
            "physical state changed: {} is on screen rather than {}; VT{VT_NUMBER} remains untouched",
            tty_name(active_vt),
            tty_name(required_vt)
        );
    }
    verify_host_desktop_session(expected, required_vt == expected.vt)?;
    for vt in [expected.vt, VT_NUMBER] {
        let path = PathBuf::from(format!("/dev/tty{vt}"));
        if !fs::metadata(&path).is_ok_and(|metadata| metadata.file_type().is_char_device()) {
            bail!(
                "physical state changed: {} is no longer a character device; VT{VT_NUMBER} remains untouched",
                path.display()
            );
        }
    }
    let mut failures = Vec::new();
    check_connected_drm_devices(&mut failures);
    if !failures.is_empty() {
        bail!(
            "physical graphics state changed; VT{VT_NUMBER} remains untouched:\n{}",
            failures.join("\n")
        );
    }
    Ok(())
}

pub(crate) fn logind_session_ids_on_vt(vt: u8) -> Result<BTreeSet<String>> {
    let mut matches = BTreeSet::new();
    for id in logind_session_ids()? {
        let output = crate::process::output(
            Command::new(LOGINCTL_PATH).args([
                "show-session",
                &id,
                "--property=TTY",
                "--property=VTNr",
                "--no-pager",
            ]),
            "inspect the VT occupied by a logind session",
        )
        .with_context(|| format!("inspect the VT occupied by logind session {id}"))?;
        if !output.status.success() {
            if !logind_session_ids()?.iter().any(|listed| listed == &id) {
                continue;
            }
            bail!(
                "inspect the VT occupied by logind session {id} failed with {}: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            );
        }
        if logind_session_claims_vt(&id, &String::from_utf8_lossy(&output.stdout), vt)? {
            matches.insert(id);
        }
    }
    Ok(matches)
}

pub(crate) fn logind_session_claims_vt(id: &str, properties: &str, vt: u8) -> Result<bool> {
    let mut values = BTreeMap::new();
    for line in properties.lines() {
        let (name, value) = line
            .split_once('=')
            .with_context(|| format!("logind returned malformed VT ownership for session {id}"))?;
        if values.insert(name.trim(), value.trim()).is_some() {
            bail!("logind repeated VT ownership property {name:?} for session {id}");
        }
    }
    let tty = values
        .get("TTY")
        .with_context(|| format!("logind omitted TTY for session {id}"))?;
    let observed_vt = values
        .get("VTNr")
        .with_context(|| format!("logind omitted VTNr for session {id}"))?
        .parse::<u32>()
        .with_context(|| format!("logind returned an invalid VTNr for session {id}"))?;
    Ok(*tty == tty_name(vt) || observed_vt == u32::from(vt))
}

pub(crate) fn read_active_vt() -> Result<u8> {
    let active = fs::read_to_string(ACTIVE_VT_PATH).context("read the active virtual terminal")?;
    parse_tty_vt(active.trim()).with_context(|| {
        format!(
            "the kernel returned an invalid active virtual terminal {:?}",
            active.trim()
        )
    })
}

fn parse_tty_vt(tty: &str) -> Option<u8> {
    let vt = tty.strip_prefix("tty")?.parse::<u8>().ok()?;
    (vt > 0).then_some(vt)
}

fn tty_name(vt: u8) -> String {
    format!("tty{vt}")
}

fn valid_session_id(id: &str) -> bool {
    id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn logind_session_ids() -> Result<Vec<String>> {
    let output = command_output(
        Command::new(LOGINCTL_PATH).args(["list-sessions", "--no-legend", "--no-pager"]),
        "list logind sessions",
    )?;
    output
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .map(|id| {
            if valid_session_id(id) {
                Ok(id.to_owned())
            } else {
                bail!("logind listed an invalid session identity")
            }
        })
        .collect()
}

fn query_logind_session_if_present(id: &str) -> Result<Option<LogindSession>> {
    if !valid_session_id(id) {
        bail!("refusing to query an invalid logind session identity");
    }
    let mut arguments = vec!["show-session", id];
    for property in SESSION_PROPERTIES {
        arguments.push("--property");
        arguments.push(property);
    }
    arguments.push("--no-pager");
    let output = crate::process::output(
        Command::new(LOGINCTL_PATH).args(arguments),
        "inspect the logind session",
    )
    .with_context(|| format!("inspect logind session {id}"))?;
    if !output.status.success() {
        if !logind_session_ids()?.iter().any(|listed| listed == id) {
            return Ok(None);
        }
        bail!(
            "inspect logind session {id} failed with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let output = String::from_utf8_lossy(&output.stdout);
    let leader = output
        .lines()
        .find_map(|line| line.strip_prefix("Leader="))
        .with_context(|| format!("logind omitted Leader for session {id}"))?
        .parse::<i32>()
        .with_context(|| format!("logind returned an invalid leader for session {id}"))?;
    let start_ticks = fs::read_to_string(format!("/proc/{leader}/stat"))
        .ok()
        .and_then(|stat| parse_proc_stat(leader, &stat).ok())
        .map_or(0, |process| process.start_time);
    parse_logind_session(id, &output, start_ticks).map(Some)
}
