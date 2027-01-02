//! JSONL search input with streaming string decoding. Serde validates/skips
//! arbitrary JSON values without materializing them; only small record metadata
//! reaches the ordinary transcript reducer. Message text goes straight to disk.

use super::{
    disk::{Blob, Disk},
    *,
};
use anyhow::{ensure, Context, Result};
use serde::{
    de::{DeserializeOwned, IgnoredAny},
    Serialize,
};

#[cfg(test)]
thread_local! { static INPUT_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }
#[cfg(test)]
pub(super) fn input_bytes() -> usize {
    INPUT_BYTES.get()
}
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write},
    os::unix::fs::FileExt,
};

pub(super) fn check(current: &mut impl FnMut() -> bool) -> Result<()> {
    ensure!(current(), "search was released");
    Ok(())
}

struct Cancellable<'a, F> {
    file: File,
    current: &'a mut F,
}

impl<F: FnMut() -> bool> Read for Cancellable<'_, F> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        if !(self.current)() {
            return Err(io::Error::other("search was released"));
        }
        let count = self.file.read(bytes)?;
        #[cfg(test)]
        INPUT_BYTES.set(INPUT_BYTES.get() + count);
        Ok(count)
    }
}

impl<F> Seek for Cancellable<'_, F> {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.file.seek(position)
    }
}

// Preserve BufReader's buffer on intra-block rewinds; unconditional Seek rereads the block per
// field.
trait Input: BufRead + Seek {
    fn jump(&mut self, at: u64) -> Result<()>;
}
impl<R: Read + Seek> Input for BufReader<R> {
    fn jump(&mut self, at: u64) -> Result<()> {
        let from = self.stream_position()?;
        self.seek_relative(i64::try_from(i128::from(at) - i128::from(from))?)?;
        Ok(())
    }
}

struct Utf8Output<'a, W> {
    output: &'a mut W,
    pending: Vec<u8>,
}
impl<W: Write> Write for Utf8Output<'_, W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let mut rest = bytes;
        while !self.pending.is_empty() && !rest.is_empty() {
            self.pending.push(rest[0]);
            rest = &rest[1..];
            match std::str::from_utf8(&self.pending) {
                Ok(_) => self.pending.clear(),
                Err(error) if error.error_len().is_none() => {}
                Err(error) => return Err(io::Error::new(io::ErrorKind::InvalidData, error)),
            }
        }
        match std::str::from_utf8(rest) {
            Ok(_) => {}
            Err(error) if error.error_len().is_none() => {
                self.pending.extend_from_slice(&rest[error.valid_up_to()..])
            }
            Err(error) => return Err(io::Error::new(io::ErrorKind::InvalidData, error)),
        }
        self.output.write_all(bytes)?;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        self.output.flush()
    }
}

/// Last committed newline in a captured prefix. A speculative suffix is never
/// decoded or incorporated, including rollback/reuse at the same length.
pub(super) fn complete_end(
    file: &File,
    start: u64,
    mut end: u64,
    current: &mut impl FnMut() -> bool,
) -> Result<u64> {
    let mut bytes = [0; 64 * 1024];
    while end > start {
        check(current)?;
        let amount = (end - start).min(bytes.len() as u64) as usize;
        let at = end - amount as u64;
        file.read_exact_at(&mut bytes[..amount], at)?;
        if let Some(newline) = bytes[..amount].iter().rposition(|byte| *byte == b'\n') {
            return Ok(at + newline as u64 + 1);
        }
        end = at;
    }
    Ok(start)
}

fn byte(input: &mut impl Read) -> Result<u8> {
    let mut byte = [0];
    input.read_exact(&mut byte)?;
    Ok(byte[0])
}

fn whitespace(input: &mut impl BufRead) -> Result<()> {
    loop {
        let bytes = input.fill_buf()?;
        let count = bytes
            .iter()
            .take_while(|byte| byte.is_ascii_whitespace() && **byte != b'\n')
            .count();
        ensure!(
            bytes.first() != Some(&b'\n'),
            "empty or multiline transcript record"
        );
        if count == 0 {
            return Ok(());
        }
        input.consume(count);
    }
}

// Enforce JSONL line boundaries; raw newlines must not act as JSON container whitespace.
struct LineValue<'a, R>(&'a mut R);
impl<R: BufRead> Read for LineValue<'_, R> {
    fn read(&mut self, target: &mut [u8]) -> io::Result<usize> {
        let bytes = self.0.fill_buf()?;
        let available = bytes.len().min(target.len());
        let count = bytes[..available]
            .iter()
            .position(|byte| *byte == b'\n')
            .unwrap_or(available);
        target[..count].copy_from_slice(&bytes[..count]);
        self.0.consume(count);
        Ok(count)
    }
}

/// Locate one value with serde's allocation-free ignored-value parser. Its
/// byte offset excludes lookahead; seeking back preserves the next delimiter.
fn value(input: &mut impl Input) -> Result<Range<u64>> {
    whitespace(input)?;
    let start = input.stream_position()?;
    let mut stream =
        serde_json::Deserializer::from_reader(LineValue(&mut *input)).into_iter::<IgnoredAny>();
    stream.next().context("missing JSON value")??;
    let end = start + stream.byte_offset() as u64;
    drop(stream);
    input.jump(end)?;
    Ok(start..end)
}

fn bytes(input: &mut impl Input, range: Range<u64>) -> Result<Vec<u8>> {
    input.jump(range.start)?;
    let mut result = vec![0; usize::try_from(range.end - range.start)?];
    input.read_exact(&mut result)?;
    Ok(result)
}

fn hex(input: &mut impl Read) -> Result<u16> {
    let mut result = 0;
    for _ in 0..4 {
        let digit = char::from(byte(input)?)
            .to_digit(16)
            .context("invalid JSON escape")?;
        result = result * 16 + digit as u16;
    }
    Ok(result)
}

/// The value has already passed serde's UTF-8/escape/surrogate validation.
/// Decode it in fixed space, including escape pairs split across input blocks.
fn decode(input: &mut impl Input, range: Range<u64>, output: &mut impl Write) -> Result<()> {
    input.jump(range.start)?;
    let mut output = Utf8Output {
        output,
        pending: Vec::with_capacity(4),
    };
    ensure!(
        byte(input)? == b'"',
        "transcript text must be a JSON string"
    );
    loop {
        let available = input.fill_buf()?;
        let count = available
            .iter()
            .position(|byte| matches!(byte, b'"' | b'\\'))
            .unwrap_or(available.len());
        ensure!(
            count > 0 || !available.is_empty(),
            "unterminated JSON string"
        );
        if count > 0 {
            output.write_all(&available[..count])?;
            input.consume(count);
            continue;
        }
        match byte(input)? {
            b'"' => break,
            b'\\' => match byte(input)? {
                b'"' => output.write_all(b"\"")?,
                b'\\' => output.write_all(b"\\")?,
                b'/' => output.write_all(b"/")?,
                b'b' => output.write_all(&[8])?,
                b'f' => output.write_all(&[12])?,
                b'n' => output.write_all(b"\n")?,
                b'r' => output.write_all(b"\r")?,
                b't' => output.write_all(b"\t")?,
                b'u' => {
                    let first = u32::from(hex(input)?);
                    let scalar = if (0xd800..=0xdbff).contains(&first) {
                        ensure!(
                            byte(input)? == b'\\' && byte(input)? == b'u',
                            "missing JSON surrogate"
                        );
                        0x10000 + ((first - 0xd800) << 10) + {
                            let low = u32::from(hex(input)?);
                            ensure!(
                                (0xdc00..=0xdfff).contains(&low),
                                "invalid low JSON surrogate"
                            );
                            low - 0xdc00
                        }
                    } else {
                        first
                    };
                    let mut utf8 = [0; 4];
                    output.write_all(
                        char::from_u32(scalar)
                            .context("invalid JSON scalar")?
                            .encode_utf8(&mut utf8)
                            .as_bytes(),
                    )?;
                }
                _ => anyhow::bail!("invalid JSON escape"),
            },
            _ => unreachable!(),
        }
    }
    ensure!(
        output.pending.is_empty(),
        "incomplete UTF-8 transcript text"
    );
    ensure!(
        input.stream_position()? == range.end,
        "invalid transcript string boundary"
    );
    Ok(())
}

struct ItemDigest(Sha256);
impl Write for ItemDigest {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.update(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

// Keep these field selections in step with TranscriptRecord. Ordinary
// metadata is decoded into its actual protocol type, so huge ignored fields or
// whitespace never become a copied metadata buffer or a new record-size cap.
fn known_field(key: &str) -> bool {
    matches!(
        key,
        "kind"
            | "text"
            | "item"
            | "schema"
            | "uuid"
            | "chat"
            | "agent"
            | "backend"
            | "model"
            | "branch"
            | "worktree"
            | "base_branch"
            | "base_oid"
            | "workspace_deferred"
            | "worktrees_on_demand"
            | "created_unix_ms"
            | "at_unix_ms"
            | "repair"
            | "duplicated_from"
            | "duplicated_messages"
            | "duplicate_request_id"
            | "solo_catch_up"
            | "from"
            | "to"
            | "fed"
    )
}
fn record_field(kind: &str, key: &str) -> bool {
    key == "kind"
        || match kind {
            "created" => !matches!(
                key,
                "text" | "item" | "at_unix_ms" | "solo_catch_up" | "from" | "to" | "fed"
            ),
            "user" => matches!(key, "item" | "text" | "at_unix_ms"),
            "instruction" => matches!(key, "item" | "text" | "at_unix_ms" | "solo_catch_up"),
            "delta" | "final" => matches!(key, "item" | "text" | "model" | "at_unix_ms"),
            "notice" => matches!(key, "item" | "text" | "at_unix_ms"),
            "notice_update" => matches!(key, "item" | "text"),
            "notice_delta" => matches!(key, "item" | "text" | "at_unix_ms"),
            "system" | "failure" => matches!(key, "text" | "at_unix_ms"),
            "mixed" => key == "from",
            "solo" => matches!(key, "model" | "fed"),
            "retargeted" => matches!(key, "item" | "from" | "to"),
            _ => false,
        }
}
fn normalized<T: DeserializeOwned + Serialize>(
    input: &mut impl Input,
    range: Range<u64>,
) -> Result<Vec<u8>> {
    input.jump(range.start)?;
    let parsed: T = serde_json::from_reader(input.take(range.end - range.start))?;
    Ok(serde_json::to_vec(&parsed)?)
}

/// Read a captured complete prefix and deliver one bounded metadata record at
/// a time. `visit` commits the projection only after the whole record parses.
pub(super) fn records(
    file: File,
    start: u64,
    end: u64,
    disk: &Disk,
    current: &mut impl FnMut() -> bool,
    mut visit: impl FnMut(u64, TranscriptRecord, Blob) -> Result<()>,
) -> Result<u64> {
    let mut input = BufReader::with_capacity(64 * 1024, Cancellable { file, current });
    input.jump(start)?;
    let mut committed = start;
    while committed < end {
        let checkpoint = disk.data.len();
        let outcome = (|| -> Result<u64> {
            check(input.get_mut().current)?;
            let whole = value(&mut input)?;
            ensure!(whole.end <= end, "record crossed the captured prefix");
            input.jump(whole.start)?;
            ensure!(
                byte(&mut input)? == b'{',
                "transcript record must be an object"
            );
            // Defer field selection until after reading kind; other record kinds may reuse field
            // names.
            let mut fields = BTreeMap::<String, (Range<u64>, bool)>::new();
            let mut first = true;
            loop {
                whitespace(&mut input)?;
                if input.fill_buf()?.first() == Some(&b'}') {
                    input.consume(1);
                    break;
                }
                if !first {
                    ensure!(
                        byte(&mut input)? == b',',
                        "missing transcript field separator"
                    );
                }
                first = false;
                let key_range = value(&mut input)?;
                let key = if key_range.end - key_range.start <= 256 {
                    serde_json::from_slice::<String>(&bytes(&mut input, key_range)?)?
                } else {
                    String::new()
                };
                whitespace(&mut input)?;
                ensure!(byte(&mut input)? == b':', "missing transcript field colon");
                let range = value(&mut input)?;
                if known_field(&key) {
                    let duplicate = fields.contains_key(&key);
                    fields.insert(key, (range.clone(), duplicate));
                }
                input.jump(range.end)?;
            }
            let (kind_range, duplicate) = fields
                .get("kind")
                .context("missing transcript record kind")?;
            ensure!(
                !duplicate && kind_range.end - kind_range.start <= 256,
                "invalid transcript record kind"
            );
            let kind = serde_json::from_slice::<String>(&bytes(&mut input, kind_range.clone())?)?;
            let mut fields = fields.into_iter().collect::<Vec<_>>();
            fields.sort_by_key(|(_, (range, _))| range.start);
            let mut metadata = b"{".to_vec();
            let mut text = Blob::default();
            for (key, (range, duplicate)) in fields {
                if !record_field(&kind, &key) {
                    continue;
                }
                ensure!(!duplicate, "duplicate transcript field {key}");
                metadata.extend_from_slice(serde_json::to_string(&key)?.as_bytes());
                metadata.push(b':');
                match key.as_str() {
                    "text" => {
                        metadata.extend_from_slice(b"\"\"");
                        let offset = disk.data.len();
                        let mut output = io::BufWriter::with_capacity(64 * 1024, &disk.data);
                        output.get_mut().seek(SeekFrom::Start(offset))?;
                        decode(&mut input, range.clone(), &mut output)?;
                        output.flush()?;
                        text = Blob {
                            start: offset,
                            len: disk.data.len() - offset,
                        };
                    }
                    "item" => {
                        if bytes(&mut input, range.start..(range.start + 1).min(range.end))? == b"n"
                        {
                            metadata.extend_from_slice(b"null");
                        } else {
                            let mut digest = ItemDigest(Sha256::new());
                            decode(&mut input, range.clone(), &mut digest)?;
                            metadata.extend_from_slice(
                                serde_json::to_string(&format!(
                                    "search:{}",
                                    seeddesk_core::digest::hex(digest.0.finalize())
                                ))?
                                .as_bytes(),
                            );
                        }
                    }
                    _ if kind == "created" || key == "kind" => {
                        // Only the existing identity header has a byte allowance;
                        // ordinary records impose no encoded or decoded size cap.
                        ensure!(
                            metadata.len() as u64 + range.end - range.start
                                <= crate::MAX_CHAT_LOG_HEADER_BYTES as u64,
                            "transcript identity exceeds its header allowance"
                        );
                        metadata.extend_from_slice(&bytes(&mut input, range)?);
                    }
                    "model" => {
                        metadata.extend(normalized::<Option<AgentModel>>(&mut input, range)?)
                    }
                    "from" if kind == "mixed" => {
                        metadata.extend(normalized::<AgentModel>(&mut input, range)?)
                    }
                    "from" | "to" => {
                        metadata.extend(normalized::<crate::ChatAgent>(&mut input, range)?)
                    }
                    "at_unix_ms" => metadata.extend(normalized::<Option<u64>>(&mut input, range)?),
                    "fed" => metadata.extend(normalized::<usize>(&mut input, range)?),
                    "solo_catch_up" => metadata.extend(normalized::<bool>(&mut input, range)?),
                    _ => unreachable!("record fields are selected above"),
                }
                metadata.push(b',');
            }
            input.jump(whole.end)?;
            if metadata.last() == Some(&b',') {
                metadata.pop();
            }
            metadata.push(b'}');
            let record = serde_json::from_slice(&metadata)?;
            // JSONL permits whitespace after a record, but never a second value
            // on its line. A missing newline remains speculative.
            loop {
                let next = byte(&mut input)?;
                if next == b'\n' {
                    break;
                }
                ensure!(
                    next.is_ascii_whitespace(),
                    "unexpected text after transcript record"
                );
            }
            let position = input.stream_position()?;
            ensure!(
                position <= end,
                "transcript record crossed its captured prefix"
            );
            visit(position, record, text)?;
            Ok(position)
        })();
        match outcome {
            Ok(position) => committed = position,
            Err(error) => {
                // Every scoped BufWriter has dropped before this rollback.
                disk.data
                    .truncate(checkpoint)
                    .context("discard an uncommitted search record")?;
                return Err(error);
            }
        }
    }
    Ok(committed)
}
