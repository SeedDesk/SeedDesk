//! Creating and extracting the archives File Explorer understands.
//!
//! One system engine handles every archive format, so a ZIP and a 7z archive
//! do not quietly get different safety or error behavior; only the
//! Zstandard compression around a file is read and written here
//! ([`zstandard`]). The engine runs in the
//! shared tool sandbox ([`seeddesk_tool_sandbox`]): no network, no home
//! directory, no `/run`, and nothing of the person's files but what one run
//! reads, read-only. Extraction reads the chosen archive and the other
//! volumes of its multi-volume set, each opened here once, so a damaged
//! archive, or an engine it has subverted, reads nothing else. Compression
//! reads the whole folder the selected items stand in, which is a weaker
//! boundary ([`give_folder`]). The engine writes only in its operation's
//! private workspace, even when an archive contains an absolute name, `..`,
//! or a symbolic link aimed outside its extraction directory, and what it
//! leaves there is checked and published through descriptors held here,
//! never by its name alone. Finished output is published with one
//! no-replace rename; a failed operation leaves neither a partial archive
//! nor a partial destination behind.
//!
//! A large archive takes long enough that a window saying only that it is
//! working looks stopped, so the engine is asked for its own progress and
//! every whole percentage it reaches is handed to the caller as it reaches it.
//!
//! No archive is trusted to be as small as it says. While the engine writes,
//! the destination's filesystem is watched, and the operation stops the way
//! Stop does once what is left there reaches the reserve every operation
//! keeps for other programs ([`crate::space_reserve`]). A crashed run's private
//! directory is removed by the next File Explorer ([`remove_leftover_workspaces`]).

use crate::explorer_locale as ui;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{Read, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use rustix::fs::{renameat_with, AtFlags, Mode, OFlags, RenameFlags};
use seeddesk_tool_sandbox::ToolSandbox;

use crate::conflict::{Operation, Resolver};
use crate::files;
use crate::recovery::{History, Journal};
use crate::space_reserve::{self, Reserve};

#[path = "archive/workspaces.rs"]
pub(crate) mod workspaces;
#[path = "archive/zstandard.rs"]
mod zstandard;

/// Ubuntu/Arch wrap /usr/lib/7zip/7z via /usr/bin/7z; Fedora puts codecs in /usr/libexec/7zip (all
/// under /usr in sandbox).
pub const SEVEN_ZIP_PATH: &str = "/usr/bin/7z";
/// The already-required process sandbox. Archive contents are untrusted input,
/// so merely asking 7-Zip to use an output directory is not the write boundary.
pub const BUBBLEWRAP_PATH: &str = seeddesk_tool_sandbox::BUBBLEWRAP;

/// Where the engine sees its operation's private workspace, the one directory
/// it may write.
const WORKSPACE: &str = "/workspace";

/// The name the engine reads the folder being compressed by, below
/// `/input`. 7-Zip stores each item it is given by an absolute name under the
/// item's own name, so this name never reaches an archive.
const COMPRESSED_FOLDER: &str = "folder";

/// How much child-process detail is retained long enough to classify a
/// failure. It is never shown or logged: archive member names are user
/// content, and a hostile archive could otherwise make an unbounded reply.
const MAXIMUM_ERROR_BYTES: usize = 64 * 1024;

/// Shared refusal for both 7-Zip's escaping-link check and the independent finished-tree check
/// (kept for formats/versions lacking their own refusal), hiding which layer caught it.
#[cfg(test)]
const ESCAPING_LINK: &str = "It contains a link that points outside the extracted directory.";

/// Longest suffix first, because `.tar.gz` is one archive kind rather than a
/// file called `.tar` with an unrelated final suffix.
const EXTRACTABLE_SUFFIXES: [&str; 19] = [
    ".tar.bz2", ".tar.zst", ".7z.001", ".tar.gz", ".tar.xz", ".tbz2", ".tzst", ".zipx", ".7z",
    ".tbz", ".tgz", ".txz", ".zip", ".tar", ".rar", ".bz2", ".zst", ".gz", ".xz",
];

/// The endings offered as a press while naming a new archive, most widely read first.
pub const CREATION_PRESETS: [&str; 4] = [".zip", ".7z", ".tar.gz", ".tar.zst"];

/// Every ending [`creation_format`] takes, longest first.
const CREATION_SUFFIXES: [&str; 12] = [
    ".tar.bz2", ".tar.zst", ".tar.gz", ".tar.xz", ".tbz2", ".tzst", ".tbz", ".tgz", ".txz", ".zip",
    ".tar", ".7z",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Extraction {
    /// The complete new directory, atomically published.
    Done(PathBuf),
    /// Finished, and then left out because the person kept what has its name.
    Skipped,
    /// The archive is encrypted, or the supplied passphrase was not right.
    PasswordNeeded,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CreationFormat {
    Direct(&'static str),
    Tarred(&'static str),
    /// A tar 7-Zip packs and this process compresses.
    TarredZstandard,
}

pub fn is_archive(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(OsStr::to_str) else {
        return false;
    };
    let lower = name.to_lowercase();
    EXTRACTABLE_SUFFIXES
        .iter()
        .any(|suffix| lower.ends_with(suffix))
}

pub fn extraction_name(path: &Path) -> String {
    let name = path
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or("Extracted archive");
    let lower = name.to_lowercase();
    let stem = EXTRACTABLE_SUFFIXES
        .iter()
        .find_map(|suffix| {
            lower
                .ends_with(suffix)
                .then(|| &name[..name.len() - suffix.len()])
        })
        .filter(|stem| !stem.is_empty())
        .unwrap_or("Extracted archive");
    stem.to_owned()
}

/// A useful ZIP name for one selection. The dialog accepts another supported
/// suffix when 7z, tar, or a compressed tarball is wanted instead.
pub fn creation_name(paths: &[PathBuf]) -> String {
    let Some(path) = paths.first().filter(|_| paths.len() == 1) else {
        return "Archive.zip".to_owned();
    };
    let name = path
        .file_name()
        .and_then(OsStr::to_str)
        .filter(|name| !name.is_empty())
        .unwrap_or("Archive");
    let stem = path
        .file_stem()
        .and_then(OsStr::to_str)
        .filter(|stem| !stem.is_empty())
        .unwrap_or(name);
    format!("{stem}.zip")
}

/// Where the archive ending of `name` begins: at its end when it has none.
pub fn creation_stem(name: &str) -> usize {
    let lower = name.to_ascii_lowercase();
    CREATION_SUFFIXES
        .iter()
        .find(|suffix| lower.ends_with(*suffix))
        .map_or(name.len(), |suffix| name.len() - suffix.len())
}

/// `name` with another of the [`CREATION_PRESETS`] in place of the ending it has.
pub fn with_creation_preset(name: &str, preset: &str) -> String {
    format!("{}{preset}", &name[..creation_stem(name)])
}

/// The first of `name`, `name 2`, `name 3` and on that nothing in `folder` has, counted in front
/// of byte `numbered_before`, where an archive's ending begins. `None` when the folder cannot say.
pub fn free_name(folder: &Path, name: &str, numbered_before: usize) -> Option<String> {
    let (stem, ending) = name.split_at_checked(numbered_before)?;
    (1..1000)
        .map(|number| match number {
            1 => name.to_owned(),
            number => format!("{stem} {number}{ending}"),
        })
        .find_map(
            |candidate| match folder.join(&candidate).symlink_metadata() {
                Ok(_) => None,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(Some(candidate)),
                Err(_) => Some(None),
            },
        )?
}

fn creation_format(name: &str) -> Result<CreationFormat, ui::Presented> {
    if let Some(message) = files::name_complaint(name) {
        return Err(message.into());
    }
    let lower = name.to_lowercase();
    if lower.ends_with(".7z") {
        Ok(CreationFormat::Direct("7z"))
    } else if lower.ends_with(".zip") {
        Ok(CreationFormat::Direct("zip"))
    } else if lower.ends_with(".tar") {
        Ok(CreationFormat::Direct("tar"))
    } else if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
        Ok(CreationFormat::Tarred("gzip"))
    } else if lower.ends_with(".tar.bz2") || lower.ends_with(".tbz") || lower.ends_with(".tbz2") {
        Ok(CreationFormat::Tarred("bzip2"))
    } else if lower.ends_with(".tar.xz") || lower.ends_with(".txz") {
        Ok(CreationFormat::Tarred("xz"))
    } else if lower.ends_with(".tar.zst") || lower.ends_with(".tzst") {
        Ok(CreationFormat::TarredZstandard)
    } else {
        Err(ui::Presented::from(ui::owned("archive.create.ending", &[])))
    }
}

pub fn check_creation_name(name: &str) -> Result<(), String> {
    check_creation_name_presented(name).map_err(|error| error.text)
}
pub fn check_creation_name_presented(name: &str) -> Result<(), ui::Presented> {
    creation_format(name).map(|_| ())
}

/// Entries beside `destination` are passed after 7-Zip's `--` marker so filenames like `-sdel` or
/// `@...` are treated as data rather than switches or list files.
pub fn create(
    paths: &[PathBuf],
    destination: &Path,
    progress: &mut crate::Progress<'_>,
) -> Result<PathBuf, String> {
    create_presented(paths, destination, progress).map_err(|error| error.text)
}
pub(crate) fn create_presented(
    paths: &[PathBuf],
    destination: &Path,
    progress: &mut crate::Progress<'_>,
) -> Result<PathBuf, ui::Presented> {
    create_cancellable_presented(paths, destination, progress, &AtomicBool::new(false))
}

/// Stop is checked during engine waits, between stages and before publication.
/// Once the no-replace rename succeeds, the completed output remains published.
pub fn create_cancellable_presented(
    paths: &[PathBuf],
    destination: &Path,
    progress: &mut crate::Progress<'_>,
    cancelled: &AtomicBool,
) -> Result<PathBuf, ui::Presented> {
    let parent = destination.parent().ok_or_else(|| {
        ui::Presented::from(ui::owned("The root directory cannot be an archive.", &[]))
    })?;
    let folder = hold_folder(parent, OFlags::PATH)?;
    create_using(
        paths,
        destination,
        &folder,
        progress,
        &mut Engine {
            cancelled,
            invoke: &mut run,
            reserve: Reserve::of(&folder),
        },
    )
}

/// Uses the held `folder` fd (from [`hold_folder`]) for the workspace, 7-Zip input, and
/// publication; only pre-workspace checks look up `destination`'s folder by name.
fn create_using(
    paths: &[PathBuf],
    destination: &Path,
    folder: &OwnedFd,
    progress: &mut crate::Progress<'_>,
    engine: &mut Engine<'_>,
) -> Result<PathBuf, ui::Presented> {
    engine.check()?;
    if paths.is_empty() {
        return Err(ui::Presented::from(ui::owned(
            "Choose at least one item to compress.",
            &[],
        )));
    }
    let name = destination
        .file_name()
        .and_then(OsStr::to_str)
        .ok_or_else(|| {
            ui::Presented::from(ui::owned("Give the archive an ordinary file name.", &[]))
        })?;
    let format = creation_format(name)?;
    let parent = destination.parent().ok_or_else(|| {
        ui::Presented::from(ui::owned("The root directory cannot be an archive.", &[]))
    })?;
    ensure_new_destination(destination, name)?;
    for path in paths {
        engine.check()?;
        if path.parent() != Some(parent) || path.file_name().is_none() {
            return Err(ui::Presented::from(ui::owned(
                "Only items in this directory can go into this archive.",
                &[],
            )));
        }
        path.symlink_metadata().map_err(|error| {
            ui::format_presented(
                "Could not read {name}: {error}",
                &[
                    ("name", &(files::display_name(path)).to_string()),
                    ("error", &(error).to_string()),
                ],
                "File operation failed",
                format!("{}\n{}", files::display_name(path), error),
            )
        })?;
    }

    // A filesystem already at its reserve is refused before anything is
    // written to it.
    engine.reserve.check()?;
    let scratch = Scratch::beside(folder, parent, "compress")?;
    let made = scratch.path.join(name);
    let mut reported = Reported::to(progress);
    match format {
        CreationFormat::Direct(kind) => {
            engine.create_one(
                kind,
                Items::Selected { folder, paths },
                &made,
                &scratch,
                &mut |percent| {
                    reported.step(0, 100, percent);
                },
            )?;
        }
        // Tarring and then compressing that tar are two passes over the same
        // bytes, so each one is half of what the person is waiting for.
        CreationFormat::Tarred(_) | CreationFormat::TarredZstandard => {
            let inner_name = tar_name(name);
            let inner = scratch.path.join(&inner_name);
            engine.create_one(
                "tar",
                Items::Selected { folder, paths },
                &inner,
                &scratch,
                &mut |percent| {
                    reported.step(0, 50, percent);
                },
            )?;
            let items = Items::Made(&inner);
            let mut second = |percent| reported.step(50, 100, percent);
            if let CreationFormat::Tarred(kind) = format {
                engine.create_one(kind, items, &made, &scratch, &mut second)?;
            } else {
                engine.compress_zstandard(items, &made, &scratch, &mut second)?;
            }
        }
    }
    engine.check()?;
    let unfinished = || {
        ui::format_presented(
            "Could not finish {name}. 7-Zip did not leave a finished archive.",
            &[("name", name)],
            "File operation failed",
            name.to_owned(),
        )
    };
    let archive = scratch.take(name, Made::File).map_err(|_| unfinished())?;
    scratch.publish(name, &archive, folder, name, unfinished)?;
    reported.say(100);
    Ok(destination.to_path_buf())
}

/// Write passphrase to child stdin, never CLI args, so other processes cannot read it from /proc.
pub fn extract(
    archive: &Path,
    destination: &Path,
    password: Option<&str>,
    progress: &mut crate::Progress<'_>,
) -> Result<Extraction, String> {
    extract_presented(archive, destination, password, progress).map_err(|error| error.text)
}
pub(crate) fn extract_presented(
    archive: &Path,
    destination: &Path,
    password: Option<&str>,
    progress: &mut crate::Progress<'_>,
) -> Result<Extraction, ui::Presented> {
    extract_cancellable_presented(
        archive,
        destination,
        password,
        progress,
        &AtomicBool::new(false),
    )
}

pub fn extract_cancellable_presented(
    archive: &Path,
    destination: &Path,
    password: Option<&str>,
    progress: &mut crate::Progress<'_>,
    cancelled: &AtomicBool,
) -> Result<Extraction, ui::Presented> {
    extract_resolved(
        archive,
        destination,
        password,
        progress,
        cancelled,
        &mut Resolver::unasked(Operation::Extract),
        &mut Journal::new(&mut History::default()),
    )
}

/// [`extract_cancellable_presented`], asking `resolver` when something already has the name. The
/// question is put once everything is extracted and checked, so that a passphrase is never asked
/// for after it, and each file inside a folder merged into can be compared with the one there.
pub fn extract_resolved(
    archive: &Path,
    destination: &Path,
    password: Option<&str>,
    progress: &mut crate::Progress<'_>,
    cancelled: &AtomicBool,
    resolver: &mut Resolver<'_>,
    journal: &mut Journal<'_>,
) -> Result<Extraction, ui::Presented> {
    let parent = destination.parent().ok_or_else(|| {
        ui::Presented::from(ui::owned(
            "The root directory cannot hold extracted files.",
            &[],
        ))
    })?;
    // Open RDONLY rather than O_PATH so multi-volume discovery can list the directory.
    let folder = hold_folder(parent, OFlags::RDONLY)?;
    extract_within(
        archive,
        destination,
        &folder,
        password,
        progress,
        &mut Engine {
            cancelled,
            invoke: &mut run,
            reserve: Reserve::of(&folder),
        },
        resolver,
        journal,
    )
}

#[cfg(test)]
fn extract_using(
    archive: &Path,
    destination: &Path,
    folder: &OwnedFd,
    password: Option<&str>,
    progress: &mut crate::Progress<'_>,
    engine: &mut Engine<'_>,
) -> Result<Extraction, ui::Presented> {
    extract_within(
        archive,
        destination,
        folder,
        password,
        progress,
        engine,
        &mut Resolver::unasked(Operation::Extract),
        &mut Journal::new(&mut History::default()),
    )
}

/// Like [`create_using`], reaches the workspace and published output through the held `folder` fd
/// (from [`hold_folder`]); only pre-workspace checks look up the folder by name.
#[allow(clippy::too_many_arguments)]
fn extract_within(
    archive: &Path,
    destination: &Path,
    folder: &OwnedFd,
    password: Option<&str>,
    progress: &mut crate::Progress<'_>,
    engine: &mut Engine<'_>,
    resolver: &mut Resolver<'_>,
    journal: &mut Journal<'_>,
) -> Result<Extraction, ui::Presented> {
    engine.check()?;
    if password.is_some_and(|password| password.contains('\n') || password.contains('\r')) {
        return Err(ui::Presented::from(ui::owned(
            "An archive passphrase cannot contain a line break.",
            &[],
        )));
    }
    let name = files::display_name(archive);
    let parent = destination.parent().ok_or_else(|| {
        ui::Presented::from(ui::owned(
            "The root directory cannot hold extracted files.",
            &[],
        ))
    })?;
    if archive.parent() != Some(parent) {
        return Err(ui::Presented::from(ui::owned(
            "This archive is no longer in the open directory.",
            &[],
        )));
    }
    let destination_name = destination
        .file_name()
        .and_then(OsStr::to_str)
        .ok_or_else(|| {
            ui::Presented::from(ui::owned(
                "Give the extracted directory an ordinary name.",
                &[],
            ))
        })?;
    if let Some(message) = files::name_complaint(destination_name) {
        return Err(message.into());
    }
    if !resolver.asks() {
        ensure_new_destination(destination, destination_name)?;
    }
    if !is_archive(archive) {
        return Err(ui::format_presented(
            "{name} is not a supported archive.",
            &[("name", &(name).to_string())],
            "File operation failed",
            name.to_string(),
        ));
    }
    let volumes = Volumes::open(folder, archive, &name)?;

    engine.reserve.check()?;
    let scratch = Scratch::beside(folder, parent, "extract")?;
    let could_not_prepare = |error: rustix::io::Errno| {
        ui::format_presented(
            "Could not prepare extraction: {error}",
            &[("error", &(error).to_string())],
            "File operation failed",
            format!("{}", error),
        )
    };
    // Create contents with 0o777 via held fd so umask sets the published directory's permissions.
    let contents = scratch.path.join("contents");
    rustix::fs::mkdirat(&scratch.directory, "contents", Mode::from_raw_mode(0o777))
        .map_err(could_not_prepare)?;
    let mut reported = Reported::to(progress);
    if is_compressed_tar(archive) {
        let outer = scratch.path.join("outer");
        rustix::fs::mkdirat(&scratch.directory, "outer", Mode::from_raw_mode(0o700))
            .map_err(could_not_prepare)?;
        // Uncompressing the tarball and then unpacking the tar inside it are
        // two passes, so each one is half of the wait.
        let mut first = |percent| reported.step(0, 50, percent);
        if is_zstandard(archive) {
            let inner = outer.join("archive.tar");
            engine.decompress_zstandard(&volumes, &inner, 0o600, &scratch, &name, &mut first)?;
        } else {
            match engine.extract_one(
                Packed::Chosen(&volumes),
                &outer,
                password,
                &scratch,
                &name,
                &mut first,
            )? {
                ExtractionStep::Done => {}
                ExtractionStep::PasswordNeeded => return Ok(Extraction::PasswordNeeded),
            }
        }
        engine.check()?;
        let inner = one_regular_file(&scratch, "outer").ok_or_else(|| {
            ui::format_presented(
                "{name} does not contain the single tar archive its name describes.",
                &[("name", &(name).to_string())],
                "File operation failed",
                name.to_string(),
            )
        })?;
        match engine.extract_one(
            Packed::Made(&inner),
            &contents,
            password,
            &scratch,
            &name,
            &mut |percent| {
                reported.step(50, 100, percent);
            },
        )? {
            ExtractionStep::Done => {}
            ExtractionStep::PasswordNeeded => return Ok(Extraction::PasswordNeeded),
        }
    } else if is_zstandard(archive) {
        // One compressed file, under the name it had before its ending.
        let file = contents.join(extraction_name(archive));
        let mut whole = |percent| reported.step(0, 100, percent);
        engine.decompress_zstandard(&volumes, &file, 0o666, &scratch, &name, &mut whole)?;
    } else {
        match engine.extract_one(
            Packed::Chosen(&volumes),
            &contents,
            password,
            &scratch,
            &name,
            &mut |percent| {
                reported.step(0, 100, percent);
            },
        )? {
            ExtractionStep::Done => {}
            ExtractionStep::PasswordNeeded => return Ok(Extraction::PasswordNeeded),
        }
    }
    let unchecked = || {
        ui::format_presented(
            "Could not check the files extracted from {archive_name} before finishing.",
            &[("archive_name", name.as_str())],
            "File operation failed",
            name.clone(),
        )
    };
    let extracted = scratch
        .take("contents", Made::Directory)
        .map_err(|_| unchecked())?;
    validate_extracted_tree_cancellable(&extracted, &name, engine.cancelled)?;
    engine.check()?;
    // An archive of one folder already has a folder around everything in it,
    // so that one takes the new name rather than standing alone in another.
    let inner = single_folder(&extracted).map_err(|_| unchecked())?;
    if resolver.asks() {
        let workspace = scratch.directory.try_clone().map_err(|_| unchecked())?;
        let (from, name, held) = match inner {
            Some((inner, held)) => (fs::File::from(extracted), inner, held),
            None => (workspace, OsString::from("contents"), extracted),
        };
        let held = fs::File::from(held);
        let into = fs::File::from(folder.try_clone().map_err(|_| unchecked())?);
        let placed = crate::moving::place_extracted(
            &crate::moving::Extracted {
                from: &from,
                name: &name,
                held: &held,
                archive,
            },
            &into,
            parent,
            OsStr::new(destination_name),
            resolver,
            journal,
            engine.cancelled,
        )?;
        reported.say(100);
        return Ok(match placed {
            crate::moving::Moved::Skipped => Extraction::Skipped,
            crate::moving::Moved::To(place) | crate::moving::Moved::Merged { into: place, .. } => {
                Extraction::Done(place)
            }
        });
    }
    match inner {
        Some((inner, held)) => publish(
            &extracted,
            &inner,
            &held,
            folder,
            destination_name,
            unchecked,
        )?,
        None => scratch.publish("contents", &extracted, folder, destination_name, unchecked)?,
    }
    reported.say(100);
    Ok(Extraction::Done(destination.to_path_buf()))
}

type Invocation<'a> = dyn FnMut(
        Command,
        Option<&str>,
        &mut crate::Progress<'_>,
        &AtomicBool,
        &mut Reserve<'_>,
    ) -> std::io::Result<Option<CommandOutput>>
    + 'a;

struct Engine<'a> {
    cancelled: &'a AtomicBool,
    invoke: &'a mut Invocation<'a>,
    /// The destination filesystem's free space, watched while the engine runs.
    reserve: Reserve<'a>,
}

/// Pins `folder` once with `open` (following symlinks in `folder`'s own path) so all later steps
/// use this fd and never re-resolve its name.
fn hold_folder(folder: &Path, access: OFlags) -> Result<OwnedFd, ui::Presented> {
    rustix::fs::open(
        folder,
        access | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|error| {
        let name = files::display_name(folder);
        ui::format_presented(
            "Could not read {name}: {error}",
            &[("name", &name), ("error", &error.to_string())],
            "File operation failed",
            format!("{name}\n{error}"),
        )
    })
}

fn stopped() -> ui::Presented {
    ui::Presented::from(ui::owned("Archive operation stopped.", &[]))
}

fn check_cancelled(cancelled: &AtomicBool) -> Result<(), ui::Presented> {
    if cancelled.load(Ordering::Relaxed) {
        Err(stopped())
    } else {
        Ok(())
    }
}

impl Engine<'_> {
    fn check(&self) -> Result<(), ui::Presented> {
        check_cancelled(self.cancelled)
    }

    /// Whether work done in this process has to end: Stop, or the free space that is left.
    fn interrupted(&mut self) -> bool {
        self.cancelled.load(Ordering::Relaxed) || self.reserve.check().is_err()
    }

    /// Why [`Self::interrupted`] work ended.
    fn interruption(&self) -> ui::Presented {
        self.reserve.stopped().cloned().unwrap_or_else(stopped)
    }

    fn run(
        &mut self,
        command: Command,
        password: Option<&str>,
        progress: &mut crate::Progress<'_>,
    ) -> Result<CommandOutput, ui::Presented> {
        self.check()?;
        let output = (self.invoke)(
            command,
            password,
            progress,
            self.cancelled,
            &mut self.reserve,
        )
        .map_err(could_not_start)?;
        self.check()?;
        // An engine retired for the reserve says why, rather than that the
        // person stopped it.
        output.ok_or_else(|| self.interruption())
    }

    fn create_one(
        &mut self,
        kind: &str,
        items: Items<'_>,
        output: &Path,
        scratch: &Scratch,
        progress: &mut crate::Progress<'_>,
    ) -> Result<(), ui::Presented> {
        let mut sandbox = engine_sandbox(Path::new(SEVEN_ZIP_PATH), scratch)?;
        // 7-Zip stores absolute /input/folder/<item> paths under just the item's own name.
        let mut names = Vec::new();
        match items {
            Items::Selected { folder, paths } => {
                let inside = give_folder(&mut sandbox, folder)?;
                for path in paths {
                    let file_name = path.file_name().ok_or_else(|| {
                        ui::Presented::from(ui::owned(
                            "An item without a name cannot be compressed.",
                            &[],
                        ))
                    })?;
                    names.push(inside.join(file_name));
                }
            }
            Items::Made(path) => names.push(scratch.inside(path)),
        }
        sandbox
            .arg("a")
            // Route progress to stdout (-bsp1) and errors to stderr (-bse2) without -bso0 noise;
            // omit -bd so progress stays enabled.
            .args([
                "-bb0", "-bso0", "-bsp1", "-bse2", "-y", "-sse", "-snl", "-snh", "-spd",
            ])
            .arg(format!("-t{kind}"))
            .arg(work_directory())
            .arg(scratch.inside(output))
            .arg("--")
            .args(names);
        let command = sandbox.command().map_err(could_not_start)?;
        let output = self.run(command, None, progress)?;
        if output.status.success() {
            Ok(())
        } else {
            Err(explain_failure(ArchiveOperation::Create, &output.details))
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExtractionStep {
    Done,
    PasswordNeeded,
}

impl Engine<'_> {
    fn extract_one(
        &mut self,
        packed: Packed<'_>,
        output: &Path,
        password: Option<&str>,
        scratch: &Scratch,
        name: &str,
        progress: &mut crate::Progress<'_>,
    ) -> Result<ExtractionStep, ui::Presented> {
        let mut sandbox = engine_sandbox(Path::new(SEVEN_ZIP_PATH), scratch)?;
        let archive = match packed {
            Packed::Chosen(volumes) => volumes.give(&mut sandbox).map_err(could_not_start)?,
            Packed::Made(path) => scratch.inside(path),
        };
        let mut output_switch = OsString::from("-o");
        output_switch.push(scratch.inside(output));
        sandbox
            .arg("x")
            // As in `create_one`: percentages on standard output, refusals on
            // standard error, and no progress indicator to switch off.
            .args(["-bb0", "-bso0", "-bsp1", "-bse2", "-y", "-aoa", "-snl"])
            .arg(work_directory())
            .arg(output_switch)
            .arg(archive)
            .arg("--");
        let command = sandbox.command().map_err(could_not_start)?;
        let output = self.run(command, password, progress)?;
        if output.status.success() {
            Ok(ExtractionStep::Done)
        } else if needs_password(&output) {
            Ok(ExtractionStep::PasswordNeeded)
        } else if refused_a_dangerous_link(&output) {
            Err(ui::format_presented("Could not extract {name}. It contains a link that points outside the extracted directory.", &[("name", name)], "File operation failed", name.to_string()))
        } else {
            let heading = ui::format_presented(
                "Could not extract {name}.",
                &[("name", name)],
                "File operation failed",
                name.to_owned(),
            );
            Err(ui::combine(
                heading,
                explain_failure(ArchiveOperation::Read, &output.details),
            ))
        }
    }
}

fn could_not_start(error: std::io::Error) -> ui::Presented {
    ui::format_presented(
        "Could not start 7-Zip: {error}",
        &[("error", &error.to_string())],
        "File operation failed",
        error.to_string(),
    )
}

#[derive(Clone, Copy)]
enum Items<'a> {
    /// The person's selection, every item of it in `folder`, the
    /// operation's held folder.
    Selected {
        folder: &'a OwnedFd,
        paths: &'a [PathBuf],
    },
    /// A file an earlier run of the same operation made in its workspace.
    Made(&'a Path),
}

#[derive(Clone, Copy)]
enum Packed<'a> {
    Chosen(&'a Volumes),
    /// A file an earlier run of the same operation made in its workspace.
    Made(&'a Path),
}

/// Binds the held `scratch` fd (never by name, preventing parent-dir TOCTOU swaps) as the sole
/// writable directory and cwd at [`WORKSPACE`]; callers attach read-only inputs.
fn engine_sandbox(program: &Path, scratch: &Scratch) -> Result<ToolSandbox, ui::Presented> {
    if !scratch.path.is_absolute() {
        return Err(ui::Presented::from(ui::owned(
            "Archive handling needs an absolute directory path.",
            &[],
        )));
    }
    let mut sandbox = ToolSandbox::new(program);
    sandbox
        .held_output_directory(&scratch.directory, WORKSPACE)
        .map_err(could_not_start)?
        .env("HOME", WORKSPACE)
        .env("LANG", "C.UTF-8");
    Ok(sandbox)
}

/// Bind the parent folder instead of individual items so symlinks are not bind-resolved to targets
/// and 7-Zip stores them via -snl.
fn give_folder(sandbox: &mut ToolSandbox, folder: &OwnedFd) -> Result<PathBuf, ui::Presented> {
    sandbox
        .input(folder, COMPRESSED_FOLDER)
        .map_err(could_not_start)
}

/// Holds fds for the chosen archive and its multi-volume siblings opened from `folder`, bound
/// read-only under their own names so 7-Zip finds next volumes without exposing the whole parent
/// folder (e.g. home).
struct Volumes {
    chosen: (OwnedFd, OsString),
    others: Vec<(OwnedFd, OsString)>,
}

impl Volumes {
    fn open(folder: &OwnedFd, archive: &Path, name: &str) -> Result<Self, ui::Presented> {
        let could_not_read = |error: std::io::Error| {
            ui::format_presented(
                "Could not read {name}: {error}",
                &[("name", name), ("error", &error.to_string())],
                "File operation failed",
                format!("{name}\n{error}"),
            )
        };
        let Some(chosen) = archive.file_name() else {
            return Err(could_not_read(std::io::ErrorKind::InvalidInput.into()));
        };
        // The chosen archive, like every volume found beside it, is never
        // opened through a link: a link could lead anywhere, so the person
        // extracts in the folder it points to instead.
        let archive = rustix::fs::openat(
            folder,
            chosen,
            OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|error| could_not_read(error.into()))?;
        let kind = rustix::fs::FileType::from_raw_mode(
            rustix::fs::fstat(&archive)
                .map_err(|error| could_not_read(error.into()))?
                .st_mode,
        );
        if kind == rustix::fs::FileType::Symlink {
            return Err(chosen_link_refusal(name));
        }
        if kind != rustix::fs::FileType::RegularFile {
            return Err(ui::format_presented(
                "{name} is not a file that can be extracted.",
                &[("name", name)],
                "File operation failed",
                name.to_owned(),
            ));
        }
        let mut others = Vec::new();
        let mut entries =
            rustix::fs::Dir::read_from(folder).map_err(|error| could_not_read(error.into()))?;
        while let Some(entry) = entries.read() {
            let entry = entry.map_err(|error| could_not_read(error.into()))?;
            let volume = OsStr::from_bytes(entry.file_name().to_bytes());
            if is_volume_of(chosen, volume) {
                if let Some(opened) = open_volume(folder, volume).map_err(could_not_read)? {
                    others.push((opened, volume.to_owned()));
                }
            }
        }
        if let Some(set) = ZipSet::of(chosen.as_bytes()) {
            let first = set.volume(1);
            if !others.iter().any(|(_, name)| name.as_bytes() == first) {
                let start = OsString::from_vec(set.self_extracting_start());
                if let Some(opened) = open_volume(folder, &start).map_err(could_not_read)? {
                    others.push((opened, start));
                }
            }
        }
        Ok(Self {
            chosen: (archive, chosen.to_owned()),
            others,
        })
    }

    fn give(&self, sandbox: &mut ToolSandbox) -> std::io::Result<PathBuf> {
        let (archive, name) = &self.chosen;
        let chosen = sandbox.input(archive, name)?;
        for (volume, name) in &self.others {
            sandbox.input(volume, name)?;
        }
        Ok(chosen)
    }
}

/// The refusal of an archive the person chose that is itself a symbolic
/// link. It names no target: the person opens the folder the link points to
/// and extracts there.
pub fn chosen_link_refusal(name: &str) -> ui::Presented {
    ui::format_presented(
        "{name} is a link. Open the folder it points to and extract the archive there.",
        &[("name", name)],
        "File operation failed",
        name.to_owned(),
    )
}

fn open_volume(folder: &OwnedFd, name: &OsStr) -> std::io::Result<Option<OwnedFd>> {
    let opened = match rustix::fs::openat(
        folder,
        name,
        OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(opened) => opened,
        // Gone since the folder was listed, or never there: no volume.
        Err(rustix::io::Errno::NOENT) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    Ok(is_regular_file(&opened)?.then_some(opened))
}

fn is_regular_file(opened: &OwnedFd) -> std::io::Result<bool> {
    let status = rustix::fs::fstat(opened)?;
    Ok(rustix::fs::FileType::from_raw_mode(status.st_mode) == rustix::fs::FileType::RegularFile)
}

/// Matches the exact follow-on volume names 7-Zip opens (`Zip/ZipIn.cpp`, `Rar/RarVol.h`,
/// `SplitHandler.cpp`) and no others; other formats File Explorer extracts are single-volume.
fn is_volume_of(archive: &OsStr, candidate: &OsStr) -> bool {
    let (archive, candidate) = (archive.as_bytes(), candidate.as_bytes());
    if let Some(set) = ZipSet::of(archive) {
        set.has_volume(candidate)
    } else if let Some(set) = RarSet::of(archive) {
        set.has_volume(candidate)
    } else if let Some(base) = split_base(archive) {
        // `x.7z.002` to `x.7z.999`, then `x.7z.1000` and on.
        candidate.strip_prefix(base).is_some_and(|number| {
            number.len() >= 3
                && number.iter().all(u8::is_ascii_digit)
                && (number.len() == 3 || number[0] != b'0')
                && !matches!(number, b"000" | b"001")
        })
    } else {
        false
    }
}

/// The name of a split 7z archive's first part `x.7z.001` through its last dot.
fn split_base(archive: &[u8]) -> Option<&[u8]> {
    let base = archive.strip_suffix(b"001")?;
    let ending = base.len().checked_sub(4)?;
    base[ending..].eq_ignore_ascii_case(b".7z.").then_some(base)
}

/// The volumes of a ZIP set, which 7-Zip reads before the chosen `x.zip`,
/// its last: `x.z01` to `x.z09`, then `x.z10` and on. A capital first letter
/// of the chosen archive's extension makes them `x.Z01` and on.
struct ZipSet<'a> {
    /// The chosen archive's name through the dot before its extension.
    base: &'a [u8],
    upper: bool,
}

impl<'a> ZipSet<'a> {
    fn of(archive: &'a [u8]) -> Option<Self> {
        let dot = archive.iter().rposition(|byte| *byte == b'.')?;
        let extension = &archive[dot + 1..];
        extension.eq_ignore_ascii_case(b"zip").then(|| Self {
            base: &archive[..=dot],
            upper: extension[0].is_ascii_uppercase(),
        })
    }

    /// Volume `number`, counted from 1, as 7-Zip names it.
    fn volume(&self, number: u32) -> Vec<u8> {
        let mut name = self.base.to_vec();
        name.push(if self.upper { b'Z' } else { b'z' });
        name.extend(format!("{number:02}").bytes());
        name
    }

    fn has_volume(&self, candidate: &[u8]) -> bool {
        let letter = if self.upper { b'Z' } else { b'z' };
        candidate
            .strip_prefix(self.base)
            .and_then(|rest| rest.strip_prefix(&[letter]))
            .and_then(|number| std::str::from_utf8(number).ok()?.parse::<u32>().ok())
            .is_some_and(|number| number >= 1 && self.volume(number) == candidate)
    }

    /// What 7-Zip reads as the first volume when there is no `x.z01`: the
    /// self-extracting `x.exe` such a set may begin with.
    fn self_extracting_start(&self) -> Vec<u8> {
        let mut name = self.base.to_vec();
        name.extend_from_slice(if self.upper { b"EXE" } else { b"exe" });
        name
    }
}

/// RAR multi-volume naming follows 7-Zip's two schemes (since the archive chooses which): old-style
/// `x.r00`..`x.r99` then `x.s00`+, or new-style incrementing the last digit run keeping width until
/// overflow (e.g. `part09`->`part10`, `part99`->`part100`, `x1-backup`->`x2-backup`).
struct RarSet<'a> {
    /// The chosen archive's name before the dot of its extension.
    base: &'a [u8],
    /// That extension as the name writes it, dot included.
    extension: &'a [u8],
}

impl<'a> RarSet<'a> {
    fn of(archive: &'a [u8]) -> Option<Self> {
        let dot = archive.iter().rposition(|byte| *byte == b'.')?;
        archive[dot + 1..]
            .eq_ignore_ascii_case(b"rar")
            .then(|| Self {
                base: &archive[..dot],
                extension: &archive[dot..],
            })
    }

    fn has_volume(&self, candidate: &[u8]) -> bool {
        self.older(candidate) || self.newer(candidate)
    }

    fn older(&self, candidate: &[u8]) -> bool {
        let Some(extension) = candidate
            .strip_prefix(self.base)
            .and_then(|rest| rest.strip_prefix(b"."))
            .and_then(|rest| std::str::from_utf8(rest).ok())
        else {
            return false;
        };
        // 7-Zip counts on from `r00` by raising each character in turn, the
        // letter as well once the digits carry past 99.
        let mut characters = extension.chars();
        matches!(
            (characters.next(), characters.next(), characters.next(), characters.next()),
            (Some(letter), Some(tens), Some(ones), None)
                if letter >= 'r' && tens.is_ascii_digit() && ones.is_ascii_digit()
        )
    }

    fn newer(&self, candidate: &[u8]) -> bool {
        let Some(last) = self.base.iter().rposition(u8::is_ascii_digit) else {
            return false;
        };
        let end = last + 1;
        let start = self.base[..end]
            .iter()
            .rposition(|byte| !byte.is_ascii_digit())
            .map_or(0, |before| before + 1);
        let (before, counter, after) = (
            &self.base[..start],
            &self.base[start..end],
            &self.base[end..],
        );
        let Some(count) = candidate
            .strip_prefix(before)
            .and_then(|rest| rest.strip_suffix(self.extension))
            .and_then(|rest| rest.strip_suffix(after))
        else {
            return false;
        };
        // Later counts only: the same width and greater, or wider without a
        // leading zero, as a count that overflowed is.
        count.iter().all(u8::is_ascii_digit)
            && match count.len().cmp(&counter.len()) {
                std::cmp::Ordering::Equal => count > counter,
                std::cmp::Ordering::Greater => count[0] != b'0',
                std::cmp::Ordering::Less => false,
            }
    }
}

/// 7-Zip's own temporary files go in the workspace's `work` directory.
fn work_directory() -> OsString {
    let mut argument = OsString::from("-w");
    argument.push(Path::new(WORKSPACE).join("work"));
    argument
}

struct CommandOutput {
    status: ExitStatus,
    details: Vec<u8>,
}

/// Pipes/stdin are nonblocking so a stalled child cannot block Stop; waits wake periodically since
/// the atomic cancel flag has no fd.
fn run(
    mut command: Command,
    password: Option<&str>,
    progress: &mut crate::Progress<'_>,
    cancelled: &AtomicBool,
    reserve: &mut Reserve<'_>,
) -> std::io::Result<Option<CommandOutput>> {
    if cancelled.load(Ordering::Relaxed) {
        return Ok(None);
    }
    command
        .stdin(if password.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn()?;
    run_started(&mut child, password, progress, cancelled, reserve)
}

fn run_started(
    child: &mut std::process::Child,
    password: Option<&str>,
    progress: &mut crate::Progress<'_>,
    cancelled: &AtomicBool,
    reserve: &mut Reserve<'_>,
) -> std::io::Result<Option<CommandOutput>> {
    run_started_waiting(
        child,
        password,
        progress,
        cancelled,
        reserve,
        &mut engine_ready,
    )
}

fn engine_ready(
    fds: &[(std::os::fd::BorrowedFd<'_>, crate::wait::Interest)],
) -> std::io::Result<Option<usize>> {
    crate::wait::first_ready(fds, &crate::wait::Once::after(Duration::from_millis(50)))
}

fn run_started_waiting(
    child: &mut std::process::Child,
    password: Option<&str>,
    progress: &mut crate::Progress<'_>,
    cancelled: &AtomicBool,
    reserve: &mut Reserve<'_>,
    wait: &mut impl FnMut(
        &[(std::os::fd::BorrowedFd<'_>, crate::wait::Interest)],
    ) -> std::io::Result<Option<usize>>,
) -> std::io::Result<Option<CommandOutput>> {
    // Keep ReapChild alive across pipes/staging; killing the bwrap PID-namespace owner terminates
    // all descendants.
    let child = crate::child::ReapChild(child);
    let process = crate::wait::Process::of_child(child.0)?;
    let mut stdout = child.0.stdout.take();
    let mut stderr = child.0.stderr.take();
    let mut stdin = child.0.stdin.take();
    for pipe in [
        stdout.as_ref().map(AsFd::as_fd),
        stderr.as_ref().map(AsFd::as_fd),
        stdin.as_ref().map(AsFd::as_fd),
    ]
    .into_iter()
    .flatten()
    {
        rustix::fs::fcntl_setfl(
            pipe,
            rustix::fs::fcntl_getfl(pipe)? | rustix::fs::OFlags::NONBLOCK,
        )?;
    }
    let mut password_bytes = password.unwrap_or_default().as_bytes();
    let mut newline = password.is_some();
    if password.is_none() {
        stdin = None;
    }
    let mut status = None;
    let mut details = Vec::new();
    let mut percentages = Percentages::default();
    loop {
        if cancelled.load(Ordering::Relaxed) {
            return Ok(None);
        }
        if let Some(status) = status.filter(|_| stdout.is_none() && stderr.is_none()) {
            return Ok(Some(CommandOutput { status, details }));
        }
        let mut fds = Vec::with_capacity(4);
        let output_index = stdout.as_ref().map(|pipe| {
            fds.push((pipe.as_fd(), crate::wait::Interest::Readable));
            fds.len() - 1
        });
        let error_index = stderr.as_ref().map(|pipe| {
            fds.push((pipe.as_fd(), crate::wait::Interest::Readable));
            fds.len() - 1
        });
        let input_index = stdin.as_ref().map(|pipe| {
            fds.push((pipe.as_fd(), crate::wait::Interest::Writable));
            fds.len() - 1
        });
        let process_index = status.is_none().then(|| {
            fds.push((process.as_fd(), crate::wait::Interest::Readable));
            fds.len() - 1
        });
        let ready = wait(&fds)?;
        drop(fds);
        if cancelled.load(Ordering::Relaxed) || reserve.check().is_err() {
            return Ok(None);
        }
        let Some(ready) = ready else { continue };
        if output_index == Some(ready) {
            if !read_chunk(stdout.as_mut().unwrap(), |bytes| {
                percentages.read(bytes, progress)
            })? {
                stdout = None;
            }
        } else if error_index == Some(ready) {
            if !read_chunk(stderr.as_mut().unwrap(), |bytes| {
                let room = MAXIMUM_ERROR_BYTES.saturating_sub(details.len());
                details.extend_from_slice(&bytes[..bytes.len().min(room)]);
            })? {
                stderr = None;
            }
        } else if input_index == Some(ready) {
            let bytes = if password_bytes.is_empty() {
                &b"\n"[..usize::from(newline)]
            } else {
                password_bytes
            };
            match stdin.as_mut().unwrap().write(bytes) {
                Ok(0) => stdin = None,
                Ok(count) => {
                    if password_bytes.is_empty() {
                        newline = false;
                    } else {
                        password_bytes = &password_bytes[count..];
                    }
                    if password_bytes.is_empty() && !newline {
                        stdin = None;
                    }
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::Interrupted | std::io::ErrorKind::WouldBlock
                    ) => {}
                // An engine may finish or refuse before reading its input.
                Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => stdin = None,
                Err(error) => return Err(error),
            }
        } else if process_index == Some(ready) {
            status = Some(child.0.wait()?);
            stdin = None;
        }
    }
}

/// Consume at most one ready chunk, retrying an interrupted read. False is
/// EOF; WouldBlock means another readiness wait, never a blocking read.
fn read_chunk(reader: &mut impl Read, consume: impl FnOnce(&[u8])) -> std::io::Result<bool> {
    let mut bytes = [0_u8; 4096];
    loop {
        match reader.read(&mut bytes) {
            Ok(0) => return Ok(false),
            Ok(count) => {
                consume(&bytes[..count]);
                return Ok(true);
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => return Ok(true),
            Err(error) => return Err(error),
        }
    }
}

/// Accept digits only after stream start, whitespace, or backspace so filenames like "50% off" are
/// not parsed as progress.
struct Percentages {
    /// The digits gathered so far, once they began where a percentage may.
    value: Option<u32>,
    /// Whether what came last could stand in front of a percentage.
    began: bool,
    /// The last percentage reported, so the same one is not said twice.
    reported: Option<u8>,
}

impl Default for Percentages {
    /// The start of the stream is a place a percentage may stand.
    fn default() -> Self {
        Self {
            value: None,
            began: true,
            reported: None,
        }
    }
}

impl Percentages {
    fn read(&mut self, bytes: &[u8], progress: &mut crate::Progress<'_>) {
        for byte in bytes {
            match byte {
                b'0'..=b'9' => {
                    if self.value.is_some() || self.began {
                        let digit = u32::from(byte - b'0');
                        // Bounded rather than exact: anything past three
                        // digits is not a percentage whatever it adds up to.
                        let value = self.value.unwrap_or(0).saturating_mul(10) + digit;
                        self.value = Some(value.min(1000));
                    }
                    self.began = false;
                }
                b'%' => {
                    if let Some(value) = self.value.take() {
                        if let Ok(percent) = u8::try_from(value) {
                            if percent <= 100 && self.reported != Some(percent) {
                                self.reported = Some(percent);
                                progress(percent);
                            }
                        }
                    }
                    self.began = false;
                }
                b' ' | b'\t' | b'\r' | b'\n' | 0x08 => {
                    self.value = None;
                    self.began = true;
                }
                _ => {
                    self.value = None;
                    self.began = false;
                }
            }
        }
    }
}

/// Aggregates multi-run operations (e.g. two-pass tarballs, where each run reports 0-100%) into one
/// monotonic stream, deduplicating across step boundaries and completion.
struct Reported<'a, 'b> {
    to: &'a mut crate::Progress<'b>,
    last: Option<u8>,
}

impl<'a, 'b> Reported<'a, 'b> {
    fn to(progress: &'a mut crate::Progress<'b>) -> Self {
        Self {
            to: progress,
            last: None,
        }
    }

    fn step(&mut self, from: u8, to: u8, percent: u8) {
        let span = u32::from(to.saturating_sub(from));
        let within = span * u32::from(percent.min(100)) / 100;
        self.say(from.saturating_add(u8::try_from(within).unwrap_or(u8::MAX)));
    }

    fn say(&mut self, percent: u8) {
        if self.last != Some(percent) {
            self.last = Some(percent);
            (self.to)(percent);
        }
    }
}

fn needs_password(output: &CommandOutput) -> bool {
    let details = String::from_utf8_lossy(&output.details).to_lowercase();
    details.contains("wrong password")
        || details.contains("password is required")
        || details.contains("encrypted archive")
        // 7-Zip exits 255 ("break signaled") when its password prompt hits EOF without a
        // passphrase.
        || (output.status.code() == Some(255) && details.contains("break signaled"))
}

/// 7-Zip's own refusal to restore a link aimed outside its output directory.
/// It skips that one entry and finishes unsuccessfully, so the reason is in
/// the retained output rather than in the exit status alone.
fn refused_a_dangerous_link(output: &CommandOutput) -> bool {
    String::from_utf8_lossy(&output.details)
        .to_lowercase()
        .contains("dangerous link path")
}

#[derive(Clone, Copy)]
enum ArchiveOperation {
    Create,
    Read,
}
fn explain_failure(action: ArchiveOperation, errors: &[u8]) -> ui::Presented {
    if errors
        .split(|byte| *byte == b'\n')
        .any(|line| line == seeddesk_tool_sandbox::CHANGED.as_bytes())
    {
        return ui::Presented::from(ui::owned(
            "The folder changed while the archive was being prepared; nothing was written.",
            &[],
        ));
    }
    let errors = String::from_utf8_lossy(errors).to_lowercase();
    // 7-Zip's own words begin the line; a name from the archive can only follow them.
    let says = |start: &str| {
        errors
            .lines()
            .any(|line| line.trim_start().starts_with(start))
    };
    let could_not_start = || {
        ui::Presented::from(ui::owned("The protected archive workspace could not start. Close and reopen File Explorer, then try again.", &[]))
    };
    if errors.contains("no space left on device") {
        space_reserve::not_enough_space()
    } else if says("bwrap:") {
        // Before the permissions: one that Bubblewrap lacks is not one of the archive's.
        could_not_start()
    } else if errors.contains("permission denied") {
        ui::owned(
            match action {
                ArchiveOperation::Create => {
                    "File Explorer does not have permission to create the archive."
                }
                ArchiveOperation::Read => {
                    "File Explorer does not have permission to read the archive."
                }
            },
            &[],
        )
        .into()
    } else if seeddesk_tool_sandbox::sandbox_starts().is_err() {
        // bwrap launch failure looks like a damaged-archive exit; probe sandbox_starts() to
        // distinguish them.
        could_not_start()
    } else {
        let reason = if says("error: unsupported method") {
            "archive.unsupported"
        } else if errors
            .lines()
            .any(|line| line.contains("errno=36 :") && line.trim_start().starts_with("error: "))
        {
            match action {
                ArchiveOperation::Create => "archive.create.name_too_long",
                ArchiveOperation::Read => "archive.name_too_long",
            }
        } else if says("unexpected end of archive") || says("error: unexpected end of data") {
            "archive.incomplete"
        } else if says("error: crc failed") || says("error: data error") || says("headers error") {
            "archive.damaged"
        } else {
            "The archive is damaged, incomplete, or uses a method this machine does not support."
        };
        ui::owned(reason, &[]).into()
    }
}

fn ensure_new_destination(path: &Path, name: &str) -> Result<(), ui::Presented> {
    match path.symlink_metadata() {
        Ok(_) => Err(ui::format_presented(
            "Something here is already called {name}.",
            &[("name", name)],
            "File operation failed",
            name.to_string(),
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(ui::format_presented(
            "Could not inspect {name}: {error}",
            &[("name", name), ("error", &(error).to_string())],
            "File operation failed",
            format!("{}\n{}", name, error),
        )),
    }
}

fn is_compressed_tar(path: &Path) -> bool {
    let lower = path
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or_default()
        .to_lowercase();
    [
        ".tar.gz", ".tgz", ".tar.bz2", ".tbz", ".tbz2", ".tar.xz", ".txz", ".tar.zst", ".tzst",
    ]
    .iter()
    .any(|suffix| lower.ends_with(suffix))
}

fn is_zstandard(path: &Path) -> bool {
    path.extension().is_some_and(|extension| {
        extension.eq_ignore_ascii_case("zst") || extension.eq_ignore_ascii_case("tzst")
    })
}

fn tar_name(name: &str) -> String {
    with_creation_preset(name, ".tar")
}

/// The one folder that is everything `contents` holds, held open. A link or anything else that
/// is no real folder does not count, nor does a folder its owner may not change: the kernel moves
/// none such into another place.
fn single_folder(contents: &OwnedFd) -> std::io::Result<Option<(OsString, OwnedFd)>> {
    let mut only = None;
    let mut entries = rustix::fs::Dir::read_from(contents)?;
    while let Some(entry) = entries.read() {
        let entry = entry?;
        let name = entry.file_name();
        if name == c"." || name == c".." {
            continue;
        }
        if only.is_some() {
            return Ok(None);
        }
        only = Some(OsStr::from_bytes(name.to_bytes()).to_owned());
    }
    let Some(name) = only else {
        return Ok(None);
    };
    let held = match rustix::fs::openat(
        contents,
        &name,
        OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(held) => held,
        Err(rustix::io::Errno::NOTDIR | rustix::io::Errno::LOOP) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let changeable = rustix::fs::fstat(&held)?.st_mode & 0o700 == 0o700;
    Ok(changeable.then_some((name, held)))
}

fn one_regular_file(scratch: &Scratch, name: &str) -> Option<PathBuf> {
    let directory = scratch.take(name, Made::Directory).ok()?;
    let mut entries = rustix::fs::Dir::read_from(&directory).ok()?;
    let mut found = None;
    while let Some(entry) = entries.read() {
        let entry = entry.ok()?;
        let file = entry.file_name();
        if file == c"." || file == c".." {
            continue;
        }
        if found.is_some() {
            return None;
        }
        let status = rustix::fs::statat(&directory, file, AtFlags::SYMLINK_NOFOLLOW).ok()?;
        if rustix::fs::FileType::from_raw_mode(status.st_mode) != rustix::fs::FileType::RegularFile
        {
            return None;
        }
        found = Some(OsStr::from_bytes(file.to_bytes()).to_owned());
    }
    Some(scratch.path.join(name).join(found?))
}

/// Rejects symlinks escaping `root` (keeping valid or broken in-tree relative links) and any
/// non-file/dir/link object (defense-in-depth against future engines creating devices or sockets).
#[cfg(test)]
fn validate_extracted_tree(root: &Path, archive_name: &str) -> Result<(), ui::Presented> {
    let root = rustix::fs::open(
        root,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .expect("a test tree");
    validate_extracted_tree_cancellable(&root, archive_name, &AtomicBool::new(false))
}

/// The walk reaches every directory through `root`, the held extracted
/// directory, by its path below it, and only beneath it without crossing a
/// link or a mount, so nothing it reads is outside the tree it publishes.
fn validate_extracted_tree_cancellable(
    root: &OwnedFd,
    archive_name: &str,
    cancelled: &AtomicBool,
) -> Result<(), ui::Presented> {
    use rustix::fs::{FileType, ResolveFlags};
    let unchecked = || {
        ui::format_presented(
            "Could not check the files extracted from {archive_name} before finishing.",
            &[("archive_name", archive_name)],
            "File operation failed",
            archive_name.to_owned(),
        )
    };
    let mut topology = std::collections::HashMap::new();
    let mut directories = vec![PathBuf::new()];
    while let Some(relative) = directories.pop() {
        check_cancelled(cancelled)?;
        let directory = rustix::fs::openat2(
            root,
            if relative.as_os_str().is_empty() {
                Path::new(".")
            } else {
                &relative
            },
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
            ResolveFlags::BENEATH
                | ResolveFlags::NO_SYMLINKS
                | ResolveFlags::NO_MAGICLINKS
                | ResolveFlags::NO_XDEV,
        )
        .map_err(|_| unchecked())?;
        let mut entries = rustix::fs::Dir::read_from(&directory).map_err(|_| unchecked())?;
        while let Some(entry) = entries.read() {
            check_cancelled(cancelled)?;
            let entry = entry.map_err(|_| unchecked())?;
            let name = entry.file_name();
            if name == c"." || name == c".." {
                continue;
            }
            let status = rustix::fs::statat(&directory, name, AtFlags::SYMLINK_NOFOLLOW)
                .map_err(|_| unchecked())?;
            let path = relative.join(OsStr::from_bytes(name.to_bytes()));
            match FileType::from_raw_mode(status.st_mode) {
                FileType::Directory => {
                    topology.insert(path.clone(), ExtractedNode::Directory);
                    directories.push(path);
                }
                FileType::RegularFile => {
                    topology.insert(path, ExtractedNode::File);
                }
                FileType::Symlink => {
                    let target = rustix::fs::readlinkat(&directory, name, Vec::new())
                        .map_err(|_| {
                            ui::format_presented(
                                "Could not check a link extracted from {archive_name} before finishing.",
                                &[("archive_name", archive_name)],
                                "File operation failed",
                                archive_name.to_owned(),
                            )
                        })?;
                    let target = PathBuf::from(OsString::from_vec(target.into_bytes()));
                    topology.insert(path, ExtractedNode::Link(target));
                }
                _ => {
                    return Err(ui::format_presented("Could not extract {archive_name}. It contains an unsupported kind of filesystem item.", &[("archive_name", archive_name)], "File operation failed", archive_name.to_owned()));
                }
            }
        }
    }
    for (link, node) in &topology {
        check_cancelled(cancelled)?;
        if let ExtractedNode::Link(target) = node {
            if !relative_link_stays_inside(Path::new(""), link, target, &topology) {
                return Err(ui::format_presented("Could not extract {archive_name}. It contains a link that points outside the extracted directory.", &[("archive_name", archive_name)], "File operation failed", archive_name.to_string()));
            }
        }
    }
    Ok(())
}

enum ExtractedNode {
    Directory,
    File,
    Link(PathBuf),
}

fn relative_link_stays_inside(
    root: &Path,
    link: &Path,
    target: &Path,
    topology: &std::collections::HashMap<PathBuf, ExtractedNode>,
) -> bool {
    use std::path::Component;
    let Some(parent) = link.parent().and_then(|p| p.strip_prefix(root).ok()) else {
        return false;
    };
    let mut resolved = parent.to_path_buf();
    let mut remaining: std::collections::VecDeque<_> = target.components().collect();
    // The link being validated is the first expansion of this lookup.
    let mut expansions = 1;
    let mut lexical = false;
    while let Some(component) = remaining.pop_front() {
        match component {
            Component::Normal(name) => {
                let next = resolved.join(name);
                if !lexical {
                    match topology.get(&next) {
                        Some(ExtractedNode::Link(target)) => {
                            expansions += 1;
                            if expansions > 40 {
                                // Like kernel ELOOP: a broken link cannot escape.
                                return true;
                            }
                            for part in target.components().rev() {
                                remaining.push_front(part);
                            }
                            continue;
                        }
                        Some(ExtractedNode::Directory) => {}
                        Some(ExtractedNode::File) | None => lexical = true,
                    }
                }
                resolved = next;
            }
            Component::CurDir => {}
            Component::ParentDir => {
                if !resolved.pop() {
                    return false;
                }
            }
            Component::RootDir | Component::Prefix(_) => return false,
        }
    }
    true
}

/// Cleans up leftover archive workspaces and move stages from crashed, killed, or power-lost runs
/// without touching live ones; must run once at startup off every window's thread.
pub fn remove_leftover_workspaces() {
    if let Some(records) = workspaces::records() {
        workspaces::remove_leftovers(&records);
    }
}

/// One operation's private directory in its held folder, and the claim on its
/// record that tells every other File Explorer it is in use.
struct Scratch {
    path: PathBuf,
    /// The directory itself, held since it was made. What the engine left
    /// in it is taken through this, never through the workspace's name.
    directory: fs::File,
    claim: Option<workspaces::Claim>,
}

impl Scratch {
    fn beside(folder: &OwnedFd, parent: &Path, purpose: &str) -> Result<Self, ui::Presented> {
        let records = workspaces::records().ok_or_else(|| {
            ui::Presented::from(ui::owned(
                "The session has no place to keep track of archive workspaces.",
                &[],
            ))
        })?;
        let prepare_failed = |error: std::io::Error| {
            ui::format_presented(
                "Could not prepare archive workspace: {error}",
                &[("error", &(error).to_string())],
                "File operation failed",
                format!("{}", error),
            )
        };
        let duplicate = fs::File::from(folder.try_clone().map_err(prepare_failed)?);
        let mut claim = workspaces::Claim::in_folder(&records, purpose, duplicate, parent)
            .map_err(|error| {
                if error.kind() == std::io::ErrorKind::AlreadyExists {
                    ui::Presented::from(ui::owned(
                        "Could not find a private name for the archive workspace.",
                        &[],
                    ))
                } else {
                    prepare_failed(error)
                }
            })?;
        // The record names this directory before it exists, so a run that
        // ends anywhere from here on leaves nothing no later run can find.
        let path = claim.workspace().to_owned();
        let held = match claim.make() {
            Ok(held) => held,
            Err(error) => {
                // A record of a directory certainly not made, or of a name
                // something else took, is no use to anyone and goes with the
                // claim; one of a directory that may have been made stays.
                if claim.may_hold_workspace() {
                    claim.keep();
                }
                return Err(prepare_failed(error));
            }
        };
        // Build Scratch guard before fallible setup so drop removes the new directory on error.
        let scratch = Self {
            path,
            directory: held,
            claim: Some(claim),
        };
        // On a drive whose mount decides every permission, `make` took a
        // workspace no other account can write in; no chmod changes its mode.
        let kept = seeddesk_atomic_file::Permissions::of(&scratch.directory)
            .unwrap_or(seeddesk_atomic_file::Permissions::Kept)
            == seeddesk_atomic_file::Permissions::Kept;
        if kept {
            scratch
                .directory
                .set_permissions(fs::Permissions::from_mode(0o700))
                .map_err(|error| {
                    ui::format_presented(
                        "Could not protect archive workspace: {error}",
                        &[("error", &(error).to_string())],
                        "File operation failed",
                        format!("{}", error),
                    )
                })?;
        }
        rustix::fs::mkdirat(
            &scratch.directory,
            "work",
            rustix::fs::Mode::from_raw_mode(0o700),
        )
        .map_err(|error| prepare_failed(error.into()))?;
        Ok(scratch)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Made {
    File,
    Directory,
}

impl Scratch {
    /// Opens `name` in the workspace without following symlinks and verifies it matches `made`;
    /// subsequent checks and publication use this held fd so a subverted engine cannot swap in a
    /// link or wrong type.
    fn take(&self, name: &str, made: Made) -> std::io::Result<OwnedFd> {
        let flags = match made {
            Made::File => OFlags::PATH,
            Made::Directory => OFlags::RDONLY | OFlags::DIRECTORY,
        };
        let held = rustix::fs::openat(
            &self.directory,
            name,
            flags | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        let kind = rustix::fs::FileType::from_raw_mode(rustix::fs::fstat(&held)?.st_mode);
        let wanted = match made {
            Made::File => rustix::fs::FileType::RegularFile,
            Made::Directory => rustix::fs::FileType::Directory,
        };
        if kind != wanted {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        Ok(held)
    }

    /// [`publish`] of something that stands in the workspace itself.
    fn publish(
        &self,
        name: &str,
        held: &OwnedFd,
        folder: &OwnedFd,
        shown: &str,
        replaced: impl FnOnce() -> ui::Presented,
    ) -> Result<(), ui::Presented> {
        publish(
            &self.directory,
            OsStr::new(name),
            held,
            folder,
            shown,
            replaced,
        )
    }
    fn inside(&self, host: &Path) -> PathBuf {
        let relative = host
            .strip_prefix(&self.path)
            .expect("only paths in the workspace are handed to the engine");
        Path::new(WORKSPACE).join(relative)
    }
}

/// Atomically no-replace-renames `name` in `from` into the held `folder` fd as `shown` only while
/// `name` still refers to `held` (else `replaced`), surviving concurrent renames or moves of
/// `folder`.
fn publish(
    from: &impl AsFd,
    name: &OsStr,
    held: &OwnedFd,
    folder: &OwnedFd,
    shown: &str,
    replaced: impl FnOnce() -> ui::Presented,
) -> Result<(), ui::Presented> {
    let identity = |status: rustix::fs::Stat| (status.st_dev, status.st_ino);
    let named = rustix::fs::statat(from, name, AtFlags::SYMLINK_NOFOLLOW)
        .map(identity)
        .ok();
    if named.is_none() || named != rustix::fs::fstat(held).map(identity).ok() {
        return Err(replaced());
    }
    renameat_with(from, name, folder, shown, RenameFlags::NOREPLACE).map_err(|error| {
        if error == rustix::io::Errno::EXIST {
            ui::format_presented(
                "Something here is already called {name}.",
                &[("name", shown)],
                "File operation failed",
                shown.to_owned(),
            )
        } else {
            ui::format_presented(
                "Could not finish {name}: {error}",
                &[("name", shown), ("error", &error.to_string())],
                "File operation failed",
                format!("{shown}\n{error}"),
            )
        }
    })
}

impl Drop for Scratch {
    fn drop(&mut self) {
        // Only the directory this run made goes, whatever it holds; the
        // record goes with it. One that could not be removed now is tried
        // again by the next File Explorer.
        if let Some(claim) = self.claim.take() {
            if claim.remove().is_err() {
                claim.keep();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        check_creation_name, create, creation_name, extract, extraction_name, is_archive,
        Extraction, Percentages, BUBBLEWRAP_PATH, SEVEN_ZIP_PATH,
    };
    use std::ffi::OsStr;
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Output, Stdio};
    use std::sync::atomic::AtomicBool;

    struct TestDirectory {
        path: PathBuf,
    }
    impl TestDirectory {
        fn new(name: &str) -> Self {
            Self {
                path: crate::test_scratch_directory("archive", name),
            }
        }
    }
    impl Drop for TestDirectory {
        fn drop(&mut self) {
            crate::remove_test_scratch(&self.path);
        }
    }

    fn percentages_in(chunks: &[&str]) -> Vec<u8> {
        let (mut seen, mut p) = (Vec::new(), Percentages::default());
        for c in chunks {
            p.read(c.as_bytes(), &mut |pct| seen.push(pct));
        }
        seen
    }
    fn put(path: impl AsRef<Path>, body: impl AsRef<[u8]>) {
        seeddesk_atomic_file::write(path.as_ref(), body.as_ref()).unwrap();
    }
    fn pack(sources: &[PathBuf], archive: &Path) -> Result<PathBuf, String> {
        create(sources, archive, &mut crate::ignore_progress)
    }
    fn unpack(archive: &Path, dest: &Path, pw: Option<&str>) -> Result<Extraction, String> {
        extract(archive, dest, pw, &mut crate::ignore_progress)
    }
    fn names_in(dir: &Path) -> Vec<std::ffi::OsString> {
        let mut names: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        names.sort();
        names
    }
    fn assert_ok(ran: &Output) {
        assert!(
            ran.status.success(),
            "{}{}",
            String::from_utf8_lossy(&ran.stdout),
            String::from_utf8_lossy(&ran.stderr)
        );
    }
    fn hold(path: &Path) -> std::os::fd::OwnedFd {
        super::hold_folder(path, rustix::fs::OFlags::RDONLY).unwrap()
    }
    fn find_workspace(dir: &Path, prefix: &str) -> PathBuf {
        fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| p.file_name().unwrap().to_string_lossy().starts_with(prefix))
            .expect("workspace")
    }

    #[test]
    fn archive_names_formats_volumes_tools_and_changed_marker() {
        const ARCHIVES: &str = "things.zip things.ZIP things.7z things.tar things.tar.gz things.tgz things.tar.bz2 things.tbz2 things.tar.xz things.txz things.rar things.tar.zst things.TZST things.zst things.7z.001";
        for n in ARCHIVES.split_whitespace() {
            assert!(is_archive(Path::new(n)), "{n}");
        }
        for n in [
            "things",
            "things.txt",
            "things.zip.txt",
            "things.7z.002",
            "things.001",
        ] {
            assert!(!is_archive(Path::new(n)), "{n}");
        }
        assert_eq!(extraction_name(Path::new("holiday.tar.gz")), "holiday");
        assert_eq!(extraction_name(Path::new("backup.7z")), "backup");
        assert_eq!(extraction_name(Path::new("backup.7z.001")), "backup");
        assert_eq!(extraction_name(Path::new("backup.tar.zst")), "backup");
        assert_eq!(extraction_name(Path::new("notes.txt.zst")), "notes.txt");

        const CREATE_OK: &str = "Archive.zip Archive.7z Archive.tar Archive.tar.gz Archive.tgz Archive.tar.bz2 Archive.tbz2 Archive.tar.xz Archive.txz Archive.tar.zst Archive.tzst";
        for n in CREATE_OK.split_whitespace() {
            check_creation_name(n).unwrap_or_else(|e| panic!("{n}: {e}"));
        }
        let err = check_creation_name("Archive.rar").expect_err("RAR creation refused");
        assert!(err.contains(".zip") && err.contains(".7z"), "{err}");
        assert!(check_creation_name("../Archive.zip").is_err());
        for (name, preset, want) in [
            ("Archive.zip", ".tar.zst", "Archive.tar.zst"),
            ("v1.2.TAR.GZ", ".7z", "v1.2.7z"),
            ("notes", ".zip", "notes.zip"),
            ("Ünïcode.tzst", ".tar.gz", "Ünïcode.tar.gz"),
        ] {
            assert_eq!(super::with_creation_preset(name, preset), want);
            check_creation_name(want).unwrap();
        }
        assert_eq!(creation_name(&[PathBuf::from("report.txt")]), "report.zip");
        assert_eq!(creation_name(&[PathBuf::from("Photos")]), "Photos.zip");
        assert_eq!(
            creation_name(&[PathBuf::from("one"), PathBuf::from("two")]),
            "Archive.zip"
        );

        let vol = |a: &str, c: &str| super::is_volume_of(OsStr::new(a), OsStr::new(c));
        const VOL_YES: &[(&str, &str)] = &[
            (
                "x.part1.rar",
                "x.part2.rar x.part9.rar x.part10.rar x.part1.r00",
            ),
            (
                "x.part01.rar",
                "x.part02.rar x.part10.rar x.part99.rar x.part100.rar",
            ),
            ("x.part07.RAR", "x.part08.RAR"),
            (
                "set1-backup.rar",
                "set2-backup.rar set10-backup.rar set1-backup.r00",
            ),
            ("x.rar", "x.r00 x.r01 x.r99 x.s00 x.z99 x.{00"),
            ("X.RAR", "X.r00"),
            ("x.zip", "x.z01 x.z09 x.z10 x.z100"),
            ("X.ZIP", "X.Z01 X.Z12"),
            ("x.Zip", "x.Z01"),
            ("x.7z.001", "x.7z.002 x.7z.010 x.7z.999 x.7z.1000"),
            ("x.7Z.001", "x.7Z.002"),
        ];
        const VOL_NO: &[(&str, &str)] = &[
            ("x.part1.rar", "x.part1.rar x.part0.rar x.part0002.rar x.part02.rar x.part.rar x.partA.rar y.part2.rar x.part2.RAR x.part2.zip x.part2.rar.txt"),
            ("x.part01.rar", "x.part01.rar x.part00.rar x.part2.rar x.part002.rar x.part010.rar"),
            ("x.part07.rar", "x.part06.rar x.part1.rar"),
            ("set1-backup.rar", "set0-backup.rar set2-backup.RAR set2.rar set2-other.rar"),
            ("x.rar", "x.r0 x.r000 x.R00 x.q00 x.r0a x.rar.r00 xx.r00 x1.rar secret"),
            ("x.zip", "x.z00 x.z1 x.z001 x.z010 x.z+5 x.Z01 x.zip.001 x.zx01 y.z01 .ssh"),
            ("X.ZIP", "X.z01"),
            ("x.zipx", "x.z01 x.zx01 x.zx1"),
            ("x.7z", "x.7z.001 x.7z.002 x.001"),
            ("x.tar.gz", "x.tar.gz.001 x.tar"),
            ("x.7z.001", "x.7z.001 x.7z.000 x.7z.02 x.7z.0002 x.7z.00a x.7z y.7z.002 x.7Z.002"),
            ("x.001", "x.002"),
        ];
        for (list, want) in [(VOL_YES, true), (VOL_NO, false)] {
            for &(archive, cands) in list {
                for c in cands.split_whitespace() {
                    assert_eq!(vol(archive, c), want, "{c} beside {archive}");
                }
            }
        }

        let changed = format!("{}\n", seeddesk_tool_sandbox::CHANGED);
        let msg = "The folder changed while the archive was being prepared; nothing was written.";
        for action in [
            super::ArchiveOperation::Create,
            super::ArchiveOperation::Read,
        ] {
            assert_eq!(super::explain_failure(action, changed.as_bytes()).text, msg);
        }
        let s = TestDirectory::new("free-names");
        let free = |name: &str| super::free_name(&s.path, name, super::creation_stem(name));
        assert_eq!(free("Photos.tar.zst").as_deref(), Some("Photos.tar.zst"));
        put(s.path.join("Photos.tar.zst"), "taken");
        symlink("nowhere", s.path.join("Photos 2.tar.zst")).unwrap();
        assert_eq!(free("Photos.tar.zst").as_deref(), Some("Photos 3.tar.zst"));
        assert_eq!(free("Photos.zip").as_deref(), Some("Photos.zip"));
        assert_eq!(
            super::free_name(&s.path.join("gone/Photos.tar.zst"), "a", 9),
            None
        );

        for (said, key) in [
            ("ERROR: Unsupported Method : a.txt", "archive.unsupported"),
            (
                "ERROR: Cannot open output file : errno=36 : File name too long : a",
                "archive.name_too_long",
            ),
            (
                "Open ERROR: Cannot open the file as [7z] archive\n\nERRORS:\nUnexpected end of archive",
                "archive.incomplete",
            ),
            ("ERROR: CRC Failed : a.txt", "archive.damaged"),
            (
                "bwrap: setting up uid map: Permission denied",
                "The protected archive workspace could not start. Close and reopen File Explorer, then try again.",
            ),
            (
                "ERROR: Cannot open input file : errno=13 : Permission denied : bwrap: a.txt",
                "File Explorer does not have permission to read the archive.",
            ),
            (
                "ERROR: Something new : unsupported method errno=36 crc failed.txt",
                "The archive is damaged, incomplete, or uses a method this machine does not support.",
            ),
        ] {
            assert_eq!(
                super::explain_failure(super::ArchiveOperation::Read, said.as_bytes()).text,
                crate::explorer_locale::text(key),
                "{said}"
            );
        }
        assert_eq!(
            (SEVEN_ZIP_PATH, BUBBLEWRAP_PATH),
            ("/usr/bin/7z", "/usr/bin/bwrap")
        );
        assert!(Path::new(SEVEN_ZIP_PATH).is_file() && Path::new(BUBBLEWRAP_PATH).is_file());
    }

    #[test]
    fn archive_round_trips_wildcards_tarballs_links_and_refusals() {
        for suffix in ["zip", "7z"] {
            let s = TestDirectory::new(&format!("round-trip-{suffix}"));
            let files = [
                ("notes.txt", "remember this"),
                ("-sdel", "only a name"),
                ("@manifest", "not a list file"),
                ("Pictures/photo.txt", "pixels"),
            ];
            fs::create_dir(s.path.join("Pictures")).unwrap();
            for (rel, body) in files {
                put(s.path.join(rel), body);
            }
            let srcs = ["notes.txt", "-sdel", "@manifest", "Pictures"].map(|n| s.path.join(n));
            let archive = s.path.join(format!("bundle.{suffix}"));
            pack(&srcs, &archive).unwrap();
            let dest = s.path.join("unpacked");
            assert_eq!(
                unpack(&archive, &dest, None).unwrap(),
                Extraction::Done(dest.clone())
            );
            for (rel, body) in files {
                assert_eq!(
                    fs::read_to_string(dest.join(rel)).unwrap(),
                    body,
                    "{suffix}:{rel}"
                );
            }
        }

        for suffix in ["zip", "7z", "tar.gz"] {
            let s = TestDirectory::new(&format!("wildcards-links-{}", suffix.replace('.', "-")));
            let selected = ["star*.txt", "question?.txt"];
            for n in selected
                .into_iter()
                .chain(["star-extra.txt", "questionX.txt"])
            {
                put(s.path.join(n), n);
            }
            let archive = s.path.join(format!("bundle.{suffix}"));
            pack(&selected.map(|n| s.path.join(n)), &archive).unwrap();
            let dest = s.path.join("unpacked");
            assert_eq!(
                unpack(&archive, &dest, None).unwrap(),
                Extraction::Done(dest.clone())
            );
            assert_eq!(names_in(&dest), ["question?.txt", "star*.txt"], "{suffix}");
            for n in selected {
                assert_eq!(fs::read_to_string(dest.join(n)).unwrap(), n);
            }

            fs::create_dir(s.path.join("reports")).unwrap();
            put(s.path.join("reports/june.txt"), "june");
            symlink("reports", s.path.join("latest")).unwrap();
            symlink("reports/june.txt", s.path.join("june")).unwrap();
            let link_archive = s.path.join(format!("links.{suffix}"));
            pack(&[s.path.join("latest"), s.path.join("june")], &link_archive).unwrap();
            let link_dest = s.path.join("unpacked-links");
            unpack(&link_archive, &link_dest, None).unwrap();
            for (link, target) in [("latest", "reports"), ("june", "reports/june.txt")] {
                assert_eq!(
                    fs::read_link(link_dest.join(link)).unwrap(),
                    Path::new(target),
                    "{suffix}"
                );
            }
            assert!(!link_dest.join("reports").exists(), "{suffix}");
        }

        for suffix in ["tar.gz", "tar.bz2", "tar.xz", "tar.zst", "tzst"] {
            let s = TestDirectory::new(&format!("tarball-{}", suffix.replace('.', "-")));
            let src = s.path.join("entry.txt");
            put(&src, "inside");
            let archive = s.path.join(format!("bundle.{suffix}"));
            pack(&[src], &archive).unwrap();
            let dest = s.path.join("unpacked");
            assert_eq!(
                unpack(&archive, &dest, None).unwrap(),
                Extraction::Done(dest.clone())
            );
            assert_eq!(
                fs::read_to_string(dest.join("entry.txt")).unwrap(),
                "inside"
            );
            assert!(!dest.join("bundle.tar").exists());
        }

        let s = TestDirectory::new("refusals");
        let damaged = s.path.join("damaged.zip");
        put(&damaged, "this is not an archive");
        let dest = s.path.join("unpacked");
        assert!(unpack(&damaged, &dest, None).is_err() && !dest.exists());
        assert_eq!(
            names_in(&s.path)
                .into_iter()
                .filter(|n| n.to_string_lossy().starts_with(".seeddesk-"))
                .count(),
            0
        );

        let (src, taken) = (s.path.join("source.txt"), s.path.join("taken.zip"));
        put(&src, "source");
        put(&taken, "keep me");
        assert!(pack(&[src], &taken).is_err() && fs::read_to_string(&taken).unwrap() == "keep me");
    }

    #[test]
    fn password_protected_archives_ask_and_take_the_secret_on_stdin() {
        for suffix in ["7z", "zip"] {
            let s = TestDirectory::new(&format!("password-{suffix}"));
            put(s.path.join("private.txt"), "private contents");
            let archive = s.path.join(format!("private.{suffix}"));
            let mut cmd = Command::new(SEVEN_ZIP_PATH);
            cmd.args(["a", "-bd", "-bb0"])
                .arg(format!("-t{suffix}"))
                .arg("-pnot-a-real-secret");
            if suffix == "7z" {
                cmd.arg("-mhe=on");
            }
            let st = cmd
                .arg(&archive)
                .arg("private.txt")
                .current_dir(&s.path)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .unwrap();
            assert!(st.success());
            assert_eq!(
                unpack(&archive, &s.path.join("without-password"), None).unwrap(),
                Extraction::PasswordNeeded,
                "{suffix}"
            );
            assert_eq!(
                unpack(
                    &archive,
                    &s.path.join("wrong-password"),
                    Some("not this one")
                )
                .unwrap(),
                Extraction::PasswordNeeded,
                "{suffix}"
            );
            let dest = s.path.join("with-password");
            assert_eq!(
                unpack(&archive, &dest, Some("not-a-real-secret")).unwrap(),
                Extraction::Done(dest.clone()),
                "{suffix}"
            );
            assert_eq!(
                fs::read_to_string(dest.join("private.txt")).unwrap(),
                "private contents"
            );
        }
    }

    #[test]
    fn extracted_link_validation_and_escape_refusal() {
        let (root, empty) = (
            Path::new("/temporary/output"),
            std::collections::HashMap::new(),
        );
        for (link, target, ok) in [
            ("documents/latest", "../current/report.txt", true),
            ("latest", "current/report.txt", true),
            ("documents/latest", "../../outside", false),
            ("latest", "/outside", false),
        ] {
            assert_eq!(
                super::relative_link_stays_inside(
                    root,
                    &root.join(link),
                    Path::new(target),
                    &empty
                ),
                ok,
                "{link} -> {target}"
            );
        }

        let escape_sets: [&[(&str, &str)]; 4] = [
            &[("d", "."), ("l", "d/../outside")],
            &[("a/b/d2", "."), ("a/b/l2", "d2/../../../outside")],
            &[("d", "."), ("g", "d/.."), ("g2", "g/..")],
            &[("l", "missing/../../outside")],
        ];
        for links in escape_sets {
            let s = TestDirectory::new("topology-escape");
            fs::create_dir_all(s.path.join("a/b")).unwrap();
            for &(name, target) in links {
                symlink(target, s.path.join(name)).unwrap();
            }
            assert!(super::validate_extracted_tree(&s.path, "test")
                .unwrap_err()
                .text
                .contains(super::ESCAPING_LINK));
        }

        use std::os::unix::ffi::OsStrExt;
        let s = TestDirectory::new("topology-safe");
        fs::create_dir(s.path.join("inside")).unwrap();
        for (name, target) in [
            ("d", "inside"),
            ("safe", "d/../missing"),
            ("dangling", "missing/child"),
            ("chain", "dangling"),
            ("cycle1", "cycle2"),
            ("cycle2", "cycle1"),
        ] {
            symlink(target, s.path.join(name)).unwrap();
        }
        symlink(OsStr::from_bytes(b"inside/\xff"), s.path.join("raw")).unwrap();
        for n in 0..45 {
            symlink(format!("long{}", n + 1), s.path.join(format!("long{n}"))).unwrap();
        }
        assert!(super::validate_extracted_tree(&s.path, "test").is_ok());

        let s = TestDirectory::new("links");
        let (target, inside) = (s.path.join("target.txt"), s.path.join("inside-link"));
        put(&target, "linked contents");
        symlink("target.txt", &inside).unwrap();
        let safe_archive = s.path.join("safe.7z");
        pack(&[target, inside], &safe_archive).unwrap();
        let safe_dest = s.path.join("safe");
        unpack(&safe_archive, &safe_dest, None).unwrap();
        assert_eq!(
            fs::read_link(safe_dest.join("inside-link")).unwrap(),
            Path::new("target.txt")
        );

        let escaping = s.path.join("escaping-link");
        symlink("../outside.txt", &escaping).unwrap();
        let unsafe_archive = s.path.join("unsafe.7z");
        pack(&[escaping], &unsafe_archive).unwrap();
        let unsafe_dest = s.path.join("unsafe");
        let err = unpack(&unsafe_archive, &unsafe_dest, None).expect_err("escaping link refused");
        assert!(
            err.contains("points outside") && !unsafe_dest.exists(),
            "{err}"
        );
    }

    #[test]
    fn progress_parsing_interrupted_reads_and_callback_retirement() {
        const PCT_CASES: &[(&[&str], &[u8])] = &[
            (
                &["  0M Scan\u{8}\u{8}  0%\u{8}\u{8}\u{8} 33%\u{8} 67%\u{8}100%"],
                &[0, 33, 67, 100],
            ),
            (&[" 12% 12% 12%"], &[12]),
            (&[" 4", "2%"], &[42]),
            (&[" 25% 3 - holiday50% off.txt"], &[25]),
            (&["report99%.txt"], &[]),
            (&[" 140% 999%"], &[]),
        ];
        for (chunks, expected) in PCT_CASES {
            assert_eq!(percentages_in(chunks), *expected, "{chunks:?}");
        }

        use std::io::{self, Read};
        struct InterruptedOnce<R>(bool, R);
        impl<R: Read> Read for InterruptedOnce<R> {
            fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
                if std::mem::take(&mut self.0) {
                    return Err(io::ErrorKind::Interrupted.into());
                }
                self.1.read(bytes)
            }
        }
        let (bytes, mut kept) = (b"wrong password", Vec::new());
        assert!(
            super::read_chunk(&mut InterruptedOnce(true, &bytes[..]), |b| kept
                .extend_from_slice(b))
            .unwrap()
        );
        assert_eq!(kept, bytes);

        let mut child = Command::new("/bin/sh")
            .args(["-c", "printf '%s' ' 1%'; exec /usr/bin/sleep infinity"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let fail = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let stop = AtomicBool::new(false);
            super::run_started(
                &mut child,
                None,
                &mut |_| panic!("callback failed"),
                &stop,
                &mut super::Reserve::unmeasured(),
            )
        }));
        let retired = child.try_wait();
        let _ = child.kill();
        let _ = child.wait();
        assert!(fail.is_err() && retired.unwrap().is_some());

        let s = TestDirectory::new("progress");
        let sources: Vec<_> = (0..8)
            .map(|i| {
                let p = s.path.join(format!("part-{i}.txt"));
                put(&p, "something worth compressing ".repeat(4096));
                p
            })
            .collect();
        let archive = s.path.join("parts.zip");
        let (mut creating, mut extracting) = (Vec::new(), Vec::new());
        create(&sources, &archive, &mut |p| creating.push(p)).unwrap();
        assert_eq!(creating.last(), Some(&100), "{creating:?}");
        extract(&archive, &s.path.join("unpacked"), None, &mut |p| {
            extracting.push(p)
        })
        .unwrap();
        assert_eq!(extracting.last(), Some(&100), "{extracting:?}");
        assert!(
            extracting.windows(2).all(|p| p[0] != p[1]) && extracting.iter().all(|p| *p <= 100)
        );

        let tb_src = s.path.join("entry.txt");
        put(&tb_src, "inside".repeat(4096));
        let tb = s.path.join("bundle.tar.gz");
        pack(&[tb_src], &tb).unwrap();
        let mut tb_pct = Vec::new();
        extract(&tb, &s.path.join("tb-unpacked"), None, &mut |p| {
            tb_pct.push(p)
        })
        .unwrap();
        assert_eq!(
            (tb_pct.last(), tb_pct.iter().filter(|p| **p == 100).count()),
            (Some(&100), 1),
            "{tb_pct:?}"
        );
    }

    fn rar_set(folder: &Path, names: &[&str], newer: bool) {
        fn block(kind: u8, flags: u16, body: &[u8], data: &[u8]) -> Vec<u8> {
            let mut h = vec![kind];
            h.extend(flags.to_le_bytes());
            h.extend(u16::try_from(7 + body.len()).unwrap().to_le_bytes());
            h.extend(body);
            let mut out = ((crate::deflate::crc32(&h) & 0xffff) as u16)
                .to_le_bytes()
                .to_vec();
            out.extend(h);
            out.extend(data);
            out
        }
        for (i, name) in names.iter().enumerate() {
            let flags = 0x0001 | if newer { 0x0010 } else { 0 } | if i == 0 { 0x0100 } else { 0 };
            let (data, file) = (
                format!("volume {}", i + 1).into_bytes(),
                format!("file{}.txt", i + 1).into_bytes(),
            );
            let size = u32::try_from(data.len()).unwrap();
            let mut body = Vec::new();
            body.extend(size.to_le_bytes());
            body.extend(size.to_le_bytes());
            body.push(3);
            body.extend(crate::deflate::crc32(&data).to_le_bytes());
            body.extend(0x21_u32.to_le_bytes());
            body.extend([29, 0x30]);
            body.extend(u16::try_from(file.len()).unwrap().to_le_bytes());
            body.extend(0o100_644_u32.to_le_bytes());
            body.extend(&file);
            let mut vol = b"Rar!\x1a\x07\x00".to_vec();
            vol.extend(block(0x73, flags, &[0; 6], &[]));
            vol.extend(block(0x74, 0x8000, &body, &data));
            vol.extend(block(0x7b, u16::from(i + 1 < names.len()), &[], &[]));
            put(folder.join(name), vol);
        }
    }

    struct Vol(
        &'static str,
        &'static str,
        fn(&Path),
        &'static [&'static str],
    );

    /// Pack `what`, which lies below `s`, and unpack it into a folder of its own.
    fn repacked(s: &TestDirectory, archive: &str, what: &[&str]) -> PathBuf {
        let sources: Vec<_> = what.iter().map(|name| s.path.join(name)).collect();
        let archive = s.path.join(archive);
        pack(&sources, &archive).unwrap();
        let destination = s
            .path
            .join(format!("out of {}", archive.file_name().unwrap().display()));
        assert_eq!(
            unpack(&archive, &destination, None).unwrap(),
            Extraction::Done(destination.clone())
        );
        destination
    }

    #[test]
    fn an_archive_of_one_folder_is_that_folder_and_every_other_gets_one_around_it() {
        use std::os::unix::fs::PermissionsExt;
        let s = TestDirectory::new("single-root");
        fs::create_dir_all(s.path.join("project/src")).unwrap();
        put(s.path.join("project/src/main.rs"), "fn main() {}");
        put(s.path.join("notes.txt"), "beside it");
        symlink("project", s.path.join("link")).unwrap();
        for ending in ["zip", "7z", "tar.gz", "tar.zst"] {
            let one = repacked(&s, &format!("one.{ending}"), &["project"]);
            assert_eq!(names_in(&one), ["src"], "{ending}");
            assert_eq!(
                fs::read_to_string(one.join("src/main.rs")).unwrap(),
                "fn main() {}"
            );
            let two = repacked(&s, &format!("two.{ending}"), &["project", "notes.txt"]);
            assert_eq!(names_in(&two), ["notes.txt", "project"], "{ending}");
            let file = repacked(&s, &format!("file.{ending}"), &["notes.txt"]);
            assert_eq!(names_in(&file), ["notes.txt"], "{ending}");
            let link = repacked(&s, &format!("link.{ending}"), &["link"]);
            assert_eq!(names_in(&link), ["link"], "{ending}");
            assert!(link.join("link").is_symlink());
        }
        // The kernel moves no folder its owner may not write to, so such a one stays inside.
        let holder = s.path.join("holder");
        fs::create_dir_all(holder.join("locked")).unwrap();
        let found = || {
            super::single_folder(&hold(&holder))
                .unwrap()
                .map(|(name, _)| name)
        };
        assert_eq!(found().as_deref(), Some(OsStr::new("locked")));
        fs::set_permissions(holder.join("locked"), fs::Permissions::from_mode(0o555)).unwrap();
        assert_eq!(found(), None);

        let taken = s.path.join("taken");
        fs::create_dir(&taken).unwrap();
        assert!(unpack(&s.path.join("one.zip"), &taken, None).is_err());
        assert!(names_in(&taken).is_empty());
    }

    #[test]
    fn a_single_compressed_file_keeps_its_name_and_a_damaged_one_leaves_nothing() {
        let s = TestDirectory::new("zstandard-file");
        put(s.path.join("notes.txt"), "remember this");
        pack(&[s.path.join("notes.txt")], &s.path.join("bundle.tar.zst")).unwrap();
        // The tar around the file is what a plain `.zst` of it would hold.
        fs::rename(s.path.join("bundle.tar.zst"), s.path.join("inner.bin.zst")).unwrap();
        let destination = s.path.join("plain");
        unpack(&s.path.join("inner.bin.zst"), &destination, None).unwrap();
        assert_eq!(names_in(&destination), ["inner.bin"]);

        let whole = fs::read(s.path.join("inner.bin.zst")).unwrap();
        let text = crate::explorer_locale::text;
        for (bytes, reason) in [
            (&whole[..whole.len() / 2], "archive.incomplete"),
            (b"this is not an archive".as_slice(), "archive.damaged"),
        ] {
            put(s.path.join("broken.tar.zst"), bytes);
            let destination = s.path.join("broken");
            let refused = unpack(&s.path.join("broken.tar.zst"), &destination, None).unwrap_err();
            assert!(refused.contains("broken.tar.zst"), "{refused}");
            assert!(refused.contains(text(reason)), "{refused}");
            assert!(!destination.exists());
        }
        assert!(names_in(&s.path)
            .iter()
            .all(|name| !name.to_string_lossy().starts_with(".seeddesk-")));
    }

    #[test]
    fn a_split_archive_is_read_from_every_part_and_a_missing_one_is_said() {
        let s = TestDirectory::new("split-7z");
        let body: Vec<u8> = (0_u32..40_000)
            .flat_map(|index| index.wrapping_mul(0x9e37_79b9).to_le_bytes())
            .collect();
        put(s.path.join("data"), &body);
        let packed = Command::new(SEVEN_ZIP_PATH)
            .args(["a", "-mx0", "-v60k", "split.7z", "data"])
            .current_dir(&s.path)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert_ok(&packed);
        assert!(s.path.join("split.7z.003").is_file());
        let destination = s.path.join("whole");
        unpack(&s.path.join("split.7z.001"), &destination, None).unwrap();
        assert_eq!(fs::read(destination.join("data")).unwrap(), body);

        fs::remove_file(s.path.join("split.7z.002")).unwrap();
        let refused = unpack(&s.path.join("split.7z.001"), &s.path.join("part"), None).unwrap_err();
        assert!(
            refused.contains(crate::explorer_locale::text("archive.incomplete")),
            "{refused}"
        );
    }

    #[test]
    fn multi_volume_zip_sets_extract_from_their_volumes_beside_them() {
        let sets = [
            Vol("zip", "set.zip", spanned_zip, &["first.txt", "second.txt"]),
            Vol(
                "zip-self-extracting",
                "set.zip",
                |f| {
                    spanned_zip(f);
                    fs::rename(f.join("set.z01"), f.join("set.exe")).unwrap();
                },
                &["first.txt", "second.txt"],
            ),
        ];
        for Vol(kind, chosen, make, files) in sets {
            assert_multi_volume_extraction(kind, chosen, make, files);
        }
    }

    #[test]
    fn stored_rar4_multi_volume_sets_extract_from_their_volumes_beside_them() {
        let sets = [
            Vol(
                "rar-newer",
                "set.part1.rar",
                |f| rar_set(f, &["set.part1.rar", "set.part2.rar"], true),
                &["file1.txt", "file2.txt"],
            ),
            Vol(
                "rar-newer-inner",
                "set1-backup.rar",
                |f| rar_set(f, &["set1-backup.rar", "set2-backup.rar"], true),
                &["file1.txt", "file2.txt"],
            ),
            Vol(
                "rar-older",
                "set.rar",
                |f| rar_set(f, &["set.rar", "set.r00"], false),
                &["file1.txt", "file2.txt"],
            ),
        ];
        for Vol(kind, chosen, make, files) in sets {
            assert_multi_volume_extraction(kind, chosen, make, files);
        }
    }

    fn assert_multi_volume_extraction(kind: &str, chosen: &str, make: fn(&Path), files: &[&str]) {
        let s = TestDirectory::new(&format!("multi-volume-{kind}"));
        make(&s.path);
        let dest = s.path.join("unpacked");
        assert_eq!(
            unpack(&s.path.join(chosen), &dest, None).unwrap_or_else(|e| panic!("{kind}: {e}")),
            Extraction::Done(dest.clone())
        );
        assert_eq!(names_in(&dest), files, "{kind}");
    }

    fn spanned_zip(folder: &Path) {
        fn hdr(sig: u32, name: &[u8], data: &[u8], disk: u16, offset: u32) -> Vec<u8> {
            let central = sig == 0x0201_4b50;
            let mut b = sig.to_le_bytes().to_vec();
            if central {
                b.extend(20_u16.to_le_bytes());
            }
            for f in [10_u16, 0, 0, 0, 0x21] {
                b.extend(f.to_le_bytes());
            }
            b.extend(crate::deflate::crc32(data).to_le_bytes());
            let size = u32::try_from(data.len()).unwrap();
            b.extend(size.to_le_bytes());
            b.extend(size.to_le_bytes());
            b.extend(u16::try_from(name.len()).unwrap().to_le_bytes());
            b.extend(0_u16.to_le_bytes());
            if central {
                for f in [0_u16, disk, 0] {
                    b.extend(f.to_le_bytes());
                }
                b.extend(0_u32.to_le_bytes());
                b.extend(offset.to_le_bytes());
            }
            b.extend(name);
            if !central {
                b.extend(data);
            }
            b
        }
        let f1: (&[u8], &[u8]) = (b"first.txt", b"from the first volume");
        let f2: (&[u8], &[u8]) = (b"second.txt", b"from the last volume");
        let mut z01 = 0x0807_4b50_u32.to_le_bytes().to_vec();
        z01.extend(hdr(0x0403_4b50, f1.0, f1.1, 0, 0));
        let mut zip = hdr(0x0403_4b50, f2.0, f2.1, 0, 0);
        let dir_off = u32::try_from(zip.len()).unwrap();
        let mut dir = hdr(0x0201_4b50, f1.0, f1.1, 0, 4);
        dir.extend(hdr(0x0201_4b50, f2.0, f2.1, 1, 0));
        zip.extend(&dir);
        zip.extend(0x0605_4b50_u32.to_le_bytes());
        for f in [1_u16, 1, 1, 2] {
            zip.extend(f.to_le_bytes());
        }
        zip.extend(u32::try_from(dir.len()).unwrap().to_le_bytes());
        zip.extend(dir_off.to_le_bytes());
        zip.extend(0_u16.to_le_bytes());
        put(folder.join("set.z01"), z01);
        put(folder.join("set.zip"), zip);
    }

    fn run_where_extraction_runs(archive: &Path, script: &str, args: &[&OsStr]) -> Output {
        let parent = archive.parent().unwrap();
        let folder = hold(parent);
        let scratch = super::Scratch::beside(&folder, parent, "extract").unwrap();
        let volumes = super::Volumes::open(&folder, archive, "archive").unwrap();
        let mut sb = super::engine_sandbox(Path::new("/usr/bin/bash"), &scratch).unwrap();
        sb.args(["-c", script, "sandboxed"]);
        let inside = volumes.give(&mut sb).unwrap();
        sb.arg(inside).args(args);
        sb.command()
            .unwrap()
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .unwrap()
    }

    #[test]
    fn sandbox_isolation_read_only_and_command_bindings() {
        // Engine reads only volumes and reaches no host home, /run, or network.
        let s = TestDirectory::new("engine-isolation");
        spanned_zip(&s.path);
        put(s.path.join("secret.txt"), "private");
        put(s.path.join("other.zip"), "another archive");
        fs::create_dir(s.path.join("set.z03")).unwrap();
        symlink("secret.txt", s.path.join("set.z02")).unwrap();
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|h| h.is_absolute() && h != Path::new("/"))
            .unwrap_or_else(|| "/home".into());
        let bus = PathBuf::from(format!(
            "/run/user/{}/bus",
            rustix::process::getuid().as_raw()
        ));
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port().to_string();
        assert_ok(&run_where_extraction_runs(
            &s.path.join("set.zip"),
            r#"[ "$1" = /input/set.zip ] || { echo "the archive is $1"; exit 1; }
               [ "$(cd /input && echo *)" = "set.z01 set.zip" ] || { echo "inputs: $(ls -A /input)"; exit 1; }
               for name in "$2" "$3" "$4" /home /run /root /var; do
                   if [ -e "$name" ]; then echo "visible: $name"; exit 1; fi
               done
               if (exec 3<>"/dev/tcp/127.0.0.1/$5") 2>/dev/null; then echo "reached the network"; exit 1; fi
               exit 0"#,
            &[
                s.path.as_os_str(),
                home.as_os_str(),
                bus.as_os_str(),
                OsStr::new(&port),
            ],
        ));
        let accepted = listener.accept();
        assert!(
            matches!(&accepted, Err(e) if e.kind() == std::io::ErrorKind::WouldBlock),
            "{accepted:?}"
        );

        let original = fs::read(s.path.join("set.zip")).unwrap();
        assert_ok(&run_where_extraction_runs(
            &s.path.join("set.zip"),
            r#"for volume in /input/set.zip /input/set.z01; do
                   if (exec 3<>"$volume") 2>/dev/null; then echo "opened $volume for writing"; exit 1; fi
                   if (true >> "$volume") 2>/dev/null; then echo "appended to $volume"; exit 1; fi
                   if rm -f "$volume" 2>/dev/null && [ ! -e "$volume" ]; then echo "removed $volume"; exit 1; fi
               done
               if (true > /input/new) 2>/dev/null; then echo "added an input"; exit 1; fi
               true > /workspace/written"#,
            &[],
        ));
        assert_eq!(fs::read(s.path.join("set.zip")).unwrap(), original);

        let item = s.path.join("item.txt");
        put(&item, "the person's own words");
        let held = hold(&s.path);
        let ws = super::Scratch::beside(&held, &s.path, "compress").unwrap();
        let mut sb = super::engine_sandbox(Path::new("/usr/bin/bash"), &ws).unwrap();
        sb.args([
            "-c",
            r#"[ "$(cat "$1/item.txt")" = "the person's own words" ] || { echo unreadable; exit 1; }
               if (true > "$1/item.txt") 2>/dev/null; then echo "truncated the item"; exit 1; fi
               if (true > "$1/added") 2>/dev/null; then echo "added to the folder"; exit 1; fi
               if rm -f "$1/item.txt" 2>/dev/null; then echo "removed the item"; exit 1; fi
               exit 0"#,
            "sandboxed",
        ]);
        let folder = super::give_folder(&mut sb, &held).unwrap();
        sb.arg(folder);
        assert_ok(&sb.command().unwrap().output().unwrap());
        assert_eq!(fs::read_to_string(&item).unwrap(), "the person's own words");
        assert!(!s.path.join("added").exists());

        // Extraction command binds only system paths by name and uses descriptors for inputs/workspace.
        let (mut seen, stopped) = (Vec::new(), AtomicBool::new(false));
        let mut invoke = |cmd: Command,
                          _: Option<&str>,
                          _: &mut crate::Progress<'_>,
                          _: &AtomicBool,
                          _: &mut super::Reserve<'_>| {
            seen.push(
                cmd.get_args()
                    .map(|a| a.to_string_lossy().into_owned())
                    .collect::<Vec<_>>(),
            );
            Ok(None)
        };
        let _ = super::extract_using(
            &s.path.join("set.zip"),
            &s.path.join("unpacked"),
            &held,
            None,
            &mut crate::ignore_progress,
            &mut super::Engine {
                cancelled: &stopped,
                invoke: &mut invoke,
                reserve: super::Reserve::unmeasured(),
            },
        );
        let [args] = seen.try_into().unwrap();
        let bound = |opt: &str| {
            args.windows(3)
                .filter(|b| b[0] == opt)
                .map(|b| (b[1].clone(), b[2].clone()))
                .collect::<Vec<_>>()
        };
        let mut inputs: Vec<_> = bound("--ro-bind-fd").into_iter().map(|(_, i)| i).collect();
        inputs.sort();
        assert_eq!(inputs, ["/input/set.z01", "/input/set.zip"]);
        assert_eq!(bound("--bind"), []);
        let [(_, inside)] = bound("--bind-fd").try_into().unwrap();
        assert_eq!(inside, "/workspace");
        for (host, _) in bound("--ro-bind") {
            assert!(
                [
                    "/usr",
                    "/bin",
                    "/lib",
                    "/lib64",
                    "/etc/ld.so.cache",
                    "/etc/alternatives"
                ]
                .contains(&host.as_str()),
                "{host}"
            );
        }
        assert!(args.iter().any(|a| a == "--unshare-all"));
        let prog = args.iter().position(|a| a == SEVEN_ZIP_PATH).unwrap();
        assert!(args[prog..]
            .iter()
            .all(|a| !a.contains(s.path.to_str().unwrap())));
    }

    #[test]
    fn workspace_exchange_and_removal_before_engine_start_redirect_nothing() {
        use rustix::fs::{renameat_with, RenameFlags, CWD};
        for suffix in ["zip", "tar.gz"] {
            let s =
                TestDirectory::new(&format!("exchanged-workspace-{}", suffix.replace('.', "-")));
            let src = s.path.join("member.txt");
            put(&src, "the archive's member");
            let archive = s.path.join(format!("bundle.{suffix}"));
            pack(&[src], &archive).unwrap();
            let (elsewhere, moved) = (s.path.join("elsewhere"), s.path.join("moved"));
            fs::create_dir(&elsewhere).unwrap();
            let (mut runs, stopped) = (0, AtomicBool::new(false));
            let mut invoke = |cmd: Command,
                              pw: Option<&str>,
                              pr: &mut crate::Progress<'_>,
                              c: &AtomicBool,
                              r: &mut super::Reserve<'_>| {
                runs += 1;
                let ws = find_workspace(&s.path, ".seeddesk-extract-");
                if fs::symlink_metadata(&ws).unwrap().is_dir() {
                    symlink(&elsewhere, &moved).unwrap();
                    renameat_with(CWD, &moved, CWD, &ws, RenameFlags::EXCHANGE).unwrap();
                }
                super::run(cmd, pw, pr, c, r)
            };
            let dest = s.path.join("unpacked");
            let extracted = super::extract_using(
                &archive,
                &dest,
                &hold(&s.path),
                None,
                &mut crate::ignore_progress,
                &mut super::Engine {
                    cancelled: &stopped,
                    invoke: &mut invoke,
                    reserve: super::Reserve::unmeasured(),
                },
            );
            assert!(
                matches!(extracted, Ok(Extraction::Done(_))),
                "{suffix}: {:?}",
                extracted.err().map(|e| e.text)
            );
            assert_eq!(runs, if suffix == "zip" { 1 } else { 2 }, "{suffix}");
            assert_eq!(
                fs::read_to_string(dest.join("member.txt")).unwrap(),
                "the archive's member",
                "{suffix}"
            );
            assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0, "{suffix}");
        }

        // Removing workspace and planting a ` (deleted)` symlink redirects nothing.
        let s = TestDirectory::new("removed-workspace");
        let (src, elsewhere) = (s.path.join("member.txt"), s.path.join("elsewhere"));
        put(&src, "the archive's member");
        fs::create_dir(&elsewhere).unwrap();
        let stopped = AtomicBool::new(false);
        let mut invoke = |cmd: Command,
                          pw: Option<&str>,
                          pr: &mut crate::Progress<'_>,
                          c: &AtomicBool,
                          r: &mut super::Reserve<'_>| {
            let ws = find_workspace(&s.path, ".seeddesk-compress-");
            fs::remove_dir_all(&ws).unwrap();
            let mut left = ws.into_os_string();
            left.push(" (deleted)");
            symlink(&elsewhere, &left).unwrap();
            super::run(cmd, pw, pr, c, r)
        };
        let dest = s.path.join("bundle.zip");
        let refused = super::create_using(
            &[src],
            &dest,
            &hold(&s.path),
            &mut crate::ignore_progress,
            &mut super::Engine {
                cancelled: &stopped,
                invoke: &mut invoke,
                reserve: super::Reserve::unmeasured(),
            },
        )
        .expect_err("engine does not start");
        assert!([
            "The folder changed while the archive was being prepared; nothing was written.",
            "The protected archive workspace could not start. Close and reopen File Explorer, then try again.",
        ].contains(&refused.text.as_str()), "{}", refused.text);
        assert!(fs::read_dir(&elsewhere).unwrap().count() == 0 && !dest.exists());
    }

    #[test]
    fn a_folder_swapped_after_it_was_held_is_the_one_compressed_and_extracted_in() {
        use rustix::fs::OFlags;
        // Simulates TOCTOU swap: `F` is held, moved to `F.real`, and replaced by a symlink `F` to a
        // decoy folder with same-named items; post-check steps must use `F.real` and leave the
        // decoy untouched.
        for (extracting, access, prefix) in [
            (false, OFlags::PATH, ".seeddesk-compress-"),
            (true, OFlags::RDONLY, ".seeddesk-extract-"),
        ] {
            let s = TestDirectory::new(&format!("swapped-before-start-{extracting}"));
            let (folder, real, other) = (
                s.path.join("F"),
                s.path.join("F.real"),
                s.path.join("other"),
            );
            fs::create_dir(&folder).unwrap();
            fs::create_dir(&other).unwrap();
            put(folder.join("a"), "the held folder's a");
            put(other.join("a"), "the other folder's a");
            if extracting {
                pack(&[folder.join("a")], &folder.join("photos.zip")).unwrap();
                fs::remove_file(folder.join("a")).unwrap();
                pack(&[other.join("a")], &other.join("photos.zip")).unwrap();
            }
            let before = |path: &Path| {
                names_in(path)
                    .into_iter()
                    .map(|name| (fs::read(path.join(&name)).unwrap(), name))
                    .collect::<Vec<_>>()
            };
            let other_before = before(&other);
            let held = super::hold_folder(&folder, access).unwrap();
            fs::rename(&folder, &real).unwrap();
            symlink(&other, &folder).unwrap();

            let (mut runs, stopped) = (0, AtomicBool::new(false));
            let mut invoke = |cmd: Command,
                              pw: Option<&str>,
                              pr: &mut crate::Progress<'_>,
                              c: &AtomicBool,
                              r: &mut super::Reserve<'_>| {
                runs += 1;
                find_workspace(&real, prefix);
                assert!(names_in(&other)
                    .iter()
                    .all(|name| !name.to_string_lossy().starts_with(".seeddesk-")));
                super::run(cmd, pw, pr, c, r)
            };
            let mut engine = super::Engine {
                cancelled: &stopped,
                invoke: &mut invoke,
                reserve: super::Reserve::unmeasured(),
            };
            let result = if extracting {
                super::extract_using(
                    &folder.join("photos.zip"),
                    &folder.join("photos"),
                    &held,
                    None,
                    &mut crate::ignore_progress,
                    &mut engine,
                )
                .map(|_| ())
            } else {
                super::create_using(
                    &[folder.join("a")],
                    &folder.join("bundle.zip"),
                    &held,
                    &mut crate::ignore_progress,
                    &mut engine,
                )
                .map(|_| ())
            };
            drop(engine);
            result.unwrap_or_else(|error| panic!("{extracting}: {}", error.text));
            assert_eq!(runs, 1, "{extracting}");
            let unpacked = if extracting {
                real.join("photos")
            } else {
                let unpacked = real.join("unpacked");
                unpack(&real.join("bundle.zip"), &unpacked, None).unwrap();
                unpacked
            };
            assert_eq!(
                fs::read_to_string(unpacked.join("a")).unwrap(),
                "the held folder's a",
                "{extracting}"
            );
            assert_eq!(before(&other), other_before, "{extracting}");
            assert!(names_in(&real)
                .iter()
                .all(|name| !name.to_string_lossy().starts_with(".seeddesk-")));
        }
    }
}

#[cfg(test)]
#[path = "archive/cancellation_tests.rs"]
mod cancellation_tests;
