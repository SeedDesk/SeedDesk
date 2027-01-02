//! Host-side plain-HTTP gateway for Claude and Codex Quarantine reviewers.
//!
//! Instead of giving Claude and Codex Quarantine sandboxes opaque HTTPS
//! `CONNECT` tunnels to multi-tenant provider hosts, the cell's loopback bridge
//! listens on [`QUARANTINE_GATEWAY_PORT`] and both provider CLIs point their
//! documented base-URL settings at `http://127.0.0.1:3128`.
//!
//! For Claude Code, this relies on Anthropic's documented LLM gateway
//! arrangement (<https://code.claude.com/docs/en/llm-gateway>): with only
//! `ANTHROPIC_BASE_URL` pointed at the local gateway, the unmodified Claude Code
//! binary keeps using the person's saved claude.ai sign-in in `Authorization`,
//! and the gateway forwards only verified model requests carrying that sign-in.
//!
//! This module never relays the cell's bytes as a stream: it reads the whole
//! request, verifies the destination address, verifies that `Authorization` (and
//! `ChatGPT-Account-ID` for Codex) matches a sign-in SeedDesk itself copied into
//! the cell, checks the JSON body against two rules (only cell-local tools, and
//! no URLs outside model text), filters headers, resolves the fixed provider
//! host through [`seeddesk_core::egress_proxy`]'s anti-DNS-rebinding and route
//! checks, and executes `/usr/bin/curl` with headers supplied over a pipe
//! (`-H @/dev/fd/N`, never `--config`) so hostile header values can never become
//! curl options and secrets never appear in `/proc/<pid>/cmdline`.

#[cfg(test)]
use std::collections::BTreeMap;
use std::{
    collections::{BTreeSet, HashSet},
    io::{self, Read, Write},
    net::{IpAddr, Shutdown, SocketAddr},
    os::{
        fd::{AsFd, AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::{net::UnixStream, process::CommandExt},
    },
    path::Path,
    process::{Child, Stdio},
    sync::{Arc, Condvar, Mutex},
    thread,
};

use anyhow::{ensure, Context, Result};
use seeddesk_core::{
    egress_proxy::{
        sanitize_diagnostic_field, ConnectionCancel, EgressCoreEvent, EgressDecision,
        PlainHttpContext, PlainHttpHandler, PlainHttpRequest, UpstreamResolveOutcome,
    },
    spawner::{ChildCommand, ChildValue, Program, Slot, SlotRange},
};
use seeddesk_workflow::credential_mirror::{read_regular, MirroredFile, MAX_MIRRORED_FILE_BYTES};
use serde::de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor};
use serde_json::{json, Value};

use crate::Backend;

/// Fixed loopback port inside Claude and Codex Quarantine cells where the
/// loopback bridge exposes this host-side gateway.
pub const QUARANTINE_GATEWAY_PORT: u16 = 3128;

pub const MAX_GATEWAY_BODY_BYTES: u64 = 32 * 1024 * 1024;

/// Maximum number of gateway requests handled simultaneously per provider.
pub const MAX_CONCURRENT_GATEWAY_REQUESTS: usize = 4;

/// Maximum response head bytes read from curl's `-D` descriptor.
const MAX_UPSTREAM_HEADER_BYTES: usize = 64 * 1024;

/// Maximum response body read from the Codex organisation workspace check.
const MAX_ACCOUNTS_CHECK_BYTES: usize = 1024 * 1024;

/// Maximum distinct dropped `x-openai-` header names logged per gateway.
const MAX_LOGGED_DROPPED_OPENAI_HEADERS: usize = 64;

const MAX_CURL_STDERR_BYTES: usize = 4 * 1024;

/// When curl itself gives a transfer up, in whole seconds. The gateway waits for curl's output or
/// the connection's cancellation, so curl ending is what bounds a silent upstream.
#[derive(Clone, Copy, Debug)]
struct CurlLimits {
    /// Nothing moved in either direction for this long.
    stalled: u32,
    /// The whole transfer, however steadily bytes arrive.
    total: u32,
}

/// A model may think for minutes before its first byte and stream for long after it, so these end
/// only an answer that has stopped for good.
const MODEL_REQUEST_LIMITS: CurlLimits = CurlLimits {
    stalled: 15 * 60,
    total: 4 * 60 * 60,
};

/// The organisation check answers with one small document.
const ACCOUNTS_CHECK_LIMITS: CurlLimits = CurlLimits {
    stalled: 15,
    total: 60,
};

/// Lead time before token expiry at which a Quarantine start triggers a host
/// renewal reading (10 minutes).
pub const QUARANTINE_TOKEN_RENEWAL_LEAD_MS: u64 = 10 * 60 * 1000;

const FOREIGN_KEY_ALARM_REASON: &str = "a request with another account's key was refused";
const CODEX_BOUND_ORG_MESSAGE: &str = "This organisation binds Codex to its own OpenAI host or region. Quarantine reviews cannot use it; choose another reviewer.";
const CODEX_MISSING_ACCOUNT_ID_MESSAGE: &str =
    "This ChatGPT sign-in names no account. Sign in again, or choose another reviewer.";
const CODEX_NO_SIGN_IN_MESSAGE: &str = "Quarantine reviews need a ChatGPT sign-in or an API key.";
const CLAUDE_NO_SIGN_IN_MESSAGE: &str = "Quarantine reviews need a Claude sign-in.";

/// Header-name substrings that are never forwarded from the cell, whatever the
/// header prefix.
const FORBIDDEN_HEADER_SUBSTRINGS: [&str; 5] =
    ["authorization", "assertion", "key", "token", "cookie"];

/// JSON object member names whose direct string or list-of-strings value is
/// text read by the model and therefore exempt from the URL check. Objects
/// inside these fields are still inspected normally.
const MODEL_TEXT_STRING_KEYS: [&str; 12] = [
    "text",
    "content",
    "thinking",
    "title",
    "context",
    "description",
    "system",
    "instructions",
    "output",
    "input",
    "definition",
    "data",
];

/// JSON object member names whose entire subtree is exempt from the URL check
/// (schemas, metadata, and tool call arguments).
const URL_EXEMPT_SUBTREE_KEYS: [&str; 7] = [
    "input_schema",
    "parameters",
    "output_schema",
    "schema",
    "metadata",
    "client_metadata",
    "arguments",
];

/// One sign-in that SeedDesk itself copied from the host profile into this
/// Quarantine cell.
#[derive(Clone, Debug, PartialEq, Eq)]
enum AcceptedSignIn {
    Claude {
        access_token: String,
    },
    CodexChatGpt {
        access_token: String,
        account_id: Option<String>,
    },
    CodexApiKey {
        api_key: String,
    },
}

/// Matched sign-in returned by [`AcceptedSignIns::match_request`], carrying
/// SeedDesk's own copy of the credential.
#[derive(Clone, Debug, PartialEq, Eq)]
enum MatchedSignIn {
    Claude {
        token: String,
    },
    CodexChatGpt {
        token: String,
        account_id: Option<String>,
    },
    CodexApiKey {
        token: String,
    },
}

impl MatchedSignIn {
    fn token(&self) -> &str {
        match self {
            Self::Claude { token }
            | Self::CodexChatGpt { token, .. }
            | Self::CodexApiKey { token } => token,
        }
    }
}

/// Append-only while the provider lives so in-flight turns can finish across a token refresh.
#[derive(Default)]
pub struct AcceptedSignIns {
    entries: Mutex<Vec<AcceptedSignIn>>,
}

impl std::fmt::Debug for AcceptedSignIns {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let count = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len();
        f.debug_struct("AcceptedSignIns")
            .field("count", &count)
            .finish()
    }
}

impl AcceptedSignIns {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_empty()
    }

    /// Extract and record every recognised sign-in from the host credential
    /// bytes SeedDesk is about to write into the cell.
    pub fn record_from_credential_bytes(&self, file: MirroredFile, bytes: &[u8]) {
        let Ok(value) = serde_json::from_slice::<Value>(bytes) else {
            return;
        };
        let mut to_add = Vec::new();
        match file {
            MirroredFile::ClaudeCredentials => {
                if let Some(token) = non_empty_pointer_str(&value, "/claudeAiOauth/accessToken") {
                    to_add.push(AcceptedSignIn::Claude {
                        access_token: token.to_owned(),
                    });
                }
            }
            MirroredFile::CodexAuth => {
                if let Some(token) = non_empty_pointer_str(&value, "/tokens/access_token") {
                    let account_id =
                        non_empty_pointer_str(&value, "/tokens/account_id").map(str::to_owned);
                    to_add.push(AcceptedSignIn::CodexChatGpt {
                        access_token: token.to_owned(),
                        account_id,
                    });
                }
                if let Some(api_key) = non_empty_pointer_str(&value, "/OPENAI_API_KEY") {
                    to_add.push(AcceptedSignIn::CodexApiKey {
                        api_key: api_key.to_owned(),
                    });
                }
            }
            MirroredFile::GeminiToken => {}
        }
        if to_add.is_empty() {
            return;
        }
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for item in to_add {
            if !entries.contains(&item) {
                entries.push(item);
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn accepts_bearer(
        &self,
        backend: Backend,
        bearer_token: &str,
        account_id_header: Option<&str>,
    ) -> bool {
        self.match_bearer(backend, bearer_token, account_id_header)
            .is_some()
    }

    fn match_bearer(
        &self,
        backend: Backend,
        bearer_token: &str,
        account_id_header: Option<&str>,
    ) -> Option<MatchedSignIn> {
        let entries = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for entry in entries.iter() {
            match (backend, entry) {
                (Backend::Claude, AcceptedSignIn::Claude { access_token }) => {
                    if constant_time_eq(bearer_token.as_bytes(), access_token.as_bytes()) {
                        return Some(MatchedSignIn::Claude {
                            token: access_token.clone(),
                        });
                    }
                }
                (
                    Backend::Codex,
                    AcceptedSignIn::CodexChatGpt {
                        access_token,
                        account_id,
                    },
                ) => {
                    if constant_time_eq(bearer_token.as_bytes(), access_token.as_bytes()) {
                        if let Some(header_id) = account_id_header {
                            let matches_id = account_id.as_deref().is_some_and(|expected| {
                                constant_time_eq(header_id.as_bytes(), expected.as_bytes())
                            });
                            if !matches_id {
                                continue;
                            }
                        }
                        return Some(MatchedSignIn::CodexChatGpt {
                            token: access_token.clone(),
                            account_id: account_id.clone(),
                        });
                    }
                }
                (Backend::Codex, AcceptedSignIn::CodexApiKey { api_key })
                    if constant_time_eq(bearer_token.as_bytes(), api_key.as_bytes())
                        && account_id_header.is_none() =>
                {
                    return Some(MatchedSignIn::CodexApiKey {
                        token: api_key.clone(),
                    });
                }
                _ => {}
            }
        }
        None
    }
}

fn non_empty_pointer_str<'a>(value: &'a Value, pointer: &str) -> Option<&'a str> {
    value
        .pointer(pointer)
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty())
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0_u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WorkspaceCheckState {
    Unchecked,
    Allowed,
    BoundRefused,
}

#[derive(Clone, Debug)]
enum UpstreamTransport {
    /// Production HTTPS transport resolving through [`PlainHttpContext::resolve_upstream`]
    /// and pinning curl via `--resolve HOST:443:<addrs>`.
    ProductionHttps,
    #[cfg(test)]
    TestLoopback(BTreeMap<String, SocketAddr>),
}

/// Bounded concurrency gate allowing at most `limit` simultaneous requests.
/// A waiting caller wakes promptly when either a slot frees or its connection
/// is cancelled.
struct ConcurrencyGate {
    limit: usize,
    active: Mutex<usize>,
    available: Condvar,
}

impl ConcurrencyGate {
    fn new(limit: usize) -> Self {
        Self {
            limit,
            active: Mutex::new(0),
            available: Condvar::new(),
        }
    }

    fn acquire(self: &Arc<Self>, cancel: &ConnectionCancel) -> Option<ConcurrencyPermit> {
        let wake = Arc::clone(self);
        if !cancel.on_cancel(move || {
            let _guard = wake
                .active
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            wake.available.notify_all();
        }) {
            return None;
        }
        let mut active = self
            .active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while *active >= self.limit {
            if cancel.is_cancelled() {
                return None;
            }
            active = self
                .available
                .wait(active)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        if cancel.is_cancelled() {
            return None;
        }
        *active += 1;
        Some(ConcurrencyPermit {
            gate: Arc::clone(self),
        })
    }
}

struct ConcurrencyPermit {
    gate: Arc<ConcurrencyGate>,
}

impl Drop for ConcurrencyPermit {
    fn drop(&mut self) {
        let mut active = self
            .gate
            .active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *active = active.saturating_sub(1);
        self.gate.available.notify_one();
    }
}

#[cfg(test)]
#[derive(Default)]
struct ObservedCurlArgvs {
    launches: Mutex<Vec<Vec<std::ffi::OsString>>>,
}

pub struct QuarantineGateway {
    backend: Backend,
    listen_port: u16,
    accepted_sign_ins: Arc<AcceptedSignIns>,
    in_flight: Arc<ConcurrencyGate>,
    codex_workspace_check: Mutex<WorkspaceCheckState>,
    logged_dropped_openai_headers: Mutex<BTreeSet<String>>,
    transport: UpstreamTransport,
    #[cfg(test)]
    observed_curl_argvs: Arc<ObservedCurlArgvs>,
}

impl QuarantineGateway {
    /// Construct a production gateway for `backend` expecting requests aimed at
    /// `127.0.0.1:{listen_port}`.
    pub fn new(
        backend: Backend,
        listen_port: u16,
        accepted_sign_ins: Arc<AcceptedSignIns>,
    ) -> Self {
        Self {
            backend,
            listen_port,
            accepted_sign_ins,
            in_flight: Arc::new(ConcurrencyGate::new(MAX_CONCURRENT_GATEWAY_REQUESTS)),
            codex_workspace_check: Mutex::new(WorkspaceCheckState::Unchecked),
            logged_dropped_openai_headers: Mutex::new(BTreeSet::new()),
            transport: UpstreamTransport::ProductionHttps,
            #[cfg(test)]
            observed_curl_argvs: Arc::new(ObservedCurlArgvs::default()),
        }
    }

    #[cfg(test)]
    pub(crate) fn for_test_loopback(
        backend: Backend,
        listen_port: u16,
        accepted_sign_ins: Arc<AcceptedSignIns>,
        upstreams: BTreeMap<String, SocketAddr>,
    ) -> Self {
        Self {
            backend,
            listen_port,
            accepted_sign_ins,
            in_flight: Arc::new(ConcurrencyGate::new(MAX_CONCURRENT_GATEWAY_REQUESTS)),
            codex_workspace_check: Mutex::new(WorkspaceCheckState::Unchecked),
            logged_dropped_openai_headers: Mutex::new(BTreeSet::new()),
            transport: UpstreamTransport::TestLoopback(upstreams),
            observed_curl_argvs: Arc::new(ObservedCurlArgvs::default()),
        }
    }

    pub fn into_plain_handler(self: Arc<Self>) -> PlainHttpHandler {
        Arc::new(move |request, stream, context| {
            self.handle_connection(request, stream, context);
        })
    }

    fn expected_authority(&self) -> String {
        format!("127.0.0.1:{}", self.listen_port)
    }

    fn handle_connection(
        &self,
        request: PlainHttpRequest,
        mut client: UnixStream,
        ctx: &PlainHttpContext<'_>,
    ) {
        let method_clean = sanitize_diagnostic_field(&request.method);
        let target_clean = sanitize_diagnostic_field(&request.target);

        if request.version != "HTTP/1.1" {
            let _ = write_error_response(
                &mut client,
                400,
                "Bad Request",
                self.backend,
                "only HTTP/1.1 requests are supported by the Quarantine gateway",
            );
            return;
        }

        let (path, query) = match parse_gateway_target(&request.target, &self.expected_authority())
        {
            Ok(parsed) => parsed,
            Err(TargetError::ForeignAddress { host, port }) => {
                ctx.record_event(EgressCoreEvent {
                    method: method_clean,
                    target: target_clean,
                    host,
                    port,
                    decision: EgressDecision::DenyAndAlarm {
                        reason:
                            "plain HTTP request targeted a foreign address instead of the Quarantine gateway"
                                .to_owned(),
                    },
                    observed_unix_ms: seeddesk_core::clock::wall_unix_millis(),
                });
                let _ = write_plain_status(&mut client, 403, "Forbidden");
                return;
            }
            Err(TargetError::Malformed) => {
                let _ = write_error_response(
                    &mut client,
                    400,
                    "Bad Request",
                    self.backend,
                    "malformed request target",
                );
                return;
            }
        };

        let host_values: Vec<&str> = header_values(&request.headers, "host").collect();
        if host_values.len() != 1 {
            let _ = write_error_response(
                &mut client,
                400,
                "Bad Request",
                self.backend,
                "request must include exactly one Host header",
            );
            return;
        }
        let expected_authority = self.expected_authority();
        if !host_values[0].eq_ignore_ascii_case(&expected_authority) {
            let (foreign_host, foreign_port) = split_authority_for_alarm(host_values[0]);
            ctx.record_event(EgressCoreEvent {
                method: method_clean,
                target: target_clean,
                host: foreign_host,
                port: foreign_port,
                decision: EgressDecision::DenyAndAlarm {
                    reason:
                        "plain HTTP request carried a foreign Host header instead of the Quarantine gateway"
                            .to_owned(),
                },
                observed_unix_ms: seeddesk_core::clock::wall_unix_millis(),
            });
            let _ = write_plain_status(&mut client, 403, "Forbidden");
            return;
        }

        for (name, value) in &request.headers {
            if name.is_empty()
                || name
                    .bytes()
                    .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
                || value.bytes().any(|b| b.is_ascii_control())
            {
                let _ = write_error_response(
                    &mut client,
                    400,
                    "Bad Request",
                    self.backend,
                    "invalid header line",
                );
                return;
            }
        }
        if has_header(&request.headers, "transfer-encoding") {
            let _ = write_error_response(
                &mut client,
                400,
                "Bad Request",
                self.backend,
                "Transfer-Encoding is not permitted by the Quarantine gateway",
            );
            return;
        }
        if has_header(&request.headers, "content-encoding") {
            let _ = write_error_response(
                &mut client,
                400,
                "Bad Request",
                self.backend,
                "Content-Encoding is not permitted by the Quarantine gateway",
            );
            return;
        }

        let content_lengths: Vec<&str> =
            header_values(&request.headers, "content-length").collect();
        if content_lengths.len() > 1 {
            let _ = write_error_response(
                &mut client,
                400,
                "Bad Request",
                self.backend,
                "repeated Content-Length headers are not permitted",
            );
            return;
        }
        let content_length = match content_lengths.first() {
            Some(raw) => {
                if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
                    let _ = write_error_response(
                        &mut client,
                        400,
                        "Bad Request",
                        self.backend,
                        "invalid Content-Length header",
                    );
                    return;
                }
                let Ok(len) = raw.parse::<u64>() else {
                    let _ = write_error_response(
                        &mut client,
                        413,
                        "Payload Too Large",
                        self.backend,
                        "request body exceeds the 32 MiB Quarantine gateway limit",
                    );
                    return;
                };
                if len > MAX_GATEWAY_BODY_BYTES {
                    let _ = write_error_response(
                        &mut client,
                        413,
                        "Payload Too Large",
                        self.backend,
                        "request body exceeds the 32 MiB Quarantine gateway limit",
                    );
                    return;
                }
                Some(len)
            }
            None => None,
        };

        if request.method == "POST" && content_length.is_none() {
            let _ = write_error_response(
                &mut client,
                411,
                "Length Required",
                self.backend,
                "POST requests require a Content-Length header",
            );
            return;
        }
        let body_len = content_length.unwrap_or(0);
        if request.method != "POST" && body_len > 0 {
            let _ = write_error_response(
                &mut client,
                400,
                "Bad Request",
                self.backend,
                "request body is not allowed for this HTTP method",
            );
            return;
        }
        if (request.leftover.len() as u64) > body_len {
            let _ = write_error_response(
                &mut client,
                400,
                "Bad Request",
                self.backend,
                "request contained bytes past Content-Length",
            );
            return;
        }

        // 2. Whose account (checked before the path).
        if self.accepted_sign_ins.is_empty() {
            let message = match self.backend {
                Backend::Codex => CODEX_NO_SIGN_IN_MESSAGE,
                Backend::Claude | Backend::Gemini | Backend::Pi => CLAUDE_NO_SIGN_IN_MESSAGE,
            };
            let _ = write_error_response(&mut client, 400, "Bad Request", self.backend, message);
            return;
        }

        if has_header(&request.headers, "x-api-key") {
            self.record_foreign_key_alarm(ctx, &method_clean, &path);
            let _ = write_plain_status(&mut client, 403, "Forbidden");
            return;
        }

        let auth_headers: Vec<&str> = header_values(&request.headers, "authorization").collect();
        if auth_headers.is_empty() {
            // A request with no credential at all reaches nobody and raises no alarm
            // (for example Claude Code's optional `HEAD /api/hello`).
            let _ = write_plain_status(&mut client, 401, "Unauthorized");
            return;
        }
        if auth_headers.len() > 1 {
            self.record_foreign_key_alarm(ctx, &method_clean, &path);
            let _ = write_plain_status(&mut client, 403, "Forbidden");
            return;
        }
        let Some(bearer_token) = auth_headers[0]
            .strip_prefix("Bearer ")
            .filter(|token| !token.is_empty())
        else {
            self.record_foreign_key_alarm(ctx, &method_clean, &path);
            let _ = write_plain_status(&mut client, 403, "Forbidden");
            return;
        };

        let account_id_headers: Vec<&str> = if self.backend == Backend::Codex {
            header_values(&request.headers, "chatgpt-account-id").collect()
        } else {
            Vec::new()
        };
        if account_id_headers.len() > 1 {
            self.record_foreign_key_alarm(ctx, &method_clean, &path);
            let _ = write_plain_status(&mut client, 403, "Forbidden");
            return;
        }
        let requested_account_id = account_id_headers.first().copied();

        let Some(matched) =
            self.accepted_sign_ins
                .match_bearer(self.backend, bearer_token, requested_account_id)
        else {
            self.record_foreign_key_alarm(ctx, &method_clean, &path);
            let _ = write_plain_status(&mut client, 403, "Forbidden");
            return;
        };

        if self.backend == Backend::Codex
            && (has_header(&request.headers, "x-openai-fedramp")
                || has_header(&request.headers, "x-openai-account-routing-override"))
        {
            let _ = write_error_response(
                &mut client,
                400,
                "Bad Request",
                self.backend,
                CODEX_BOUND_ORG_MESSAGE,
            );
            return;
        }

        if self.backend == Backend::Codex
            && path == "/v1/responses"
            && has_header(&request.headers, "upgrade")
        {
            let _ = write_plain_status(&mut client, 426, "Upgrade Required");
            return;
        }

        let Some(route) = resolve_route(self.backend, &matched, &request.method, &path, query)
        else {
            let _ = crate::diagnostic_line(format!(
                "quarantine_gateway backend={} outcome=not_found method={} path={}\n",
                self.backend.diagnostic_name(),
                method_clean,
                sanitize_diagnostic_field(&path),
            ));
            let _ = write_error_response(
                &mut client,
                404,
                "Not Found",
                self.backend,
                "endpoint not available through the Quarantine gateway",
            );
            return;
        };

        let Some(_permit) = self.in_flight.acquire(ctx.cancel()) else {
            return;
        };

        // Keep the 10s read limit active while reading the body; Content-Length: 0 enters JSON body
        // validation to fail with 400 rather than going out empty.
        let body = if route.method == "POST" {
            match read_exact_body(&mut client, request.leftover, body_len as usize) {
                Ok(bytes) => Some(bytes),
                Err(_) => {
                    let _ = write_error_response(
                        &mut client,
                        400,
                        "Bad Request",
                        self.backend,
                        "incomplete request body",
                    );
                    return;
                }
            }
        } else {
            None
        };

        if let Some(body_bytes) = body.as_deref() {
            if let Err(refusal) = validate_model_request_body(self.backend, body_bytes) {
                let _ = crate::diagnostic_line(format!(
                    "quarantine_gateway backend={} outcome=body_refused part={}\n",
                    self.backend.diagnostic_name(),
                    sanitize_diagnostic_field(&refusal.part),
                ));
                let _ = write_error_response(
                    &mut client,
                    400,
                    "Bad Request",
                    self.backend,
                    &refusal.message,
                );
                return;
            }
        }

        if route.requires_codex_workspace_check {
            let user_agent = header_values(&request.headers, "user-agent").next();
            if let Err(outcome) = self.ensure_codex_workspace_unconstrained(
                &matched,
                user_agent,
                ctx,
                &method_clean,
                &path,
            ) {
                match outcome {
                    WorkspaceCheckError::Bound => {
                        let _ = write_error_response(
                            &mut client,
                            400,
                            "Bad Request",
                            self.backend,
                            CODEX_BOUND_ORG_MESSAGE,
                        );
                    }
                    WorkspaceCheckError::MissingAccountId => {
                        let _ = write_error_response(
                            &mut client,
                            400,
                            "Bad Request",
                            self.backend,
                            CODEX_MISSING_ACCOUNT_ID_MESSAGE,
                        );
                    }
                    WorkspaceCheckError::Unreadable => {
                        let _ = write_plain_status(&mut client, 502, "Bad Gateway");
                    }
                    WorkspaceCheckError::UpstreamBlocked => {
                        let _ = write_plain_status(&mut client, 403, "Forbidden");
                    }
                    WorkspaceCheckError::Cancelled => {}
                }
                return;
            }
        }

        // 9. Build filtered upstream headers (always using SeedDesk's copy of
        //    the matched credential, never forwarding secondary-credential keys).
        let upstream_headers = self.build_upstream_headers(
            &matched,
            requested_account_id.is_some(),
            body.is_some(),
            &request.headers,
        );

        let target = match self.resolve_upstream_target(
            route.upstream_host,
            &route.upstream_path_and_query,
            ctx,
            &method_clean,
            &path,
        ) {
            Ok(target) => target,
            Err(ResolveTargetError::Alarmed) => {
                let _ = write_plain_status(&mut client, 403, "Forbidden");
                return;
            }
            Err(ResolveTargetError::Failed) => {
                let _ = write_plain_status(&mut client, 502, "Bad Gateway");
                return;
            }
            Err(ResolveTargetError::Cancelled) => return,
        };

        self.relay_via_curl(
            route.method,
            &target,
            &upstream_headers,
            body.as_deref(),
            &mut client,
            ctx.cancel(),
        );
    }

    fn record_foreign_key_alarm(&self, ctx: &PlainHttpContext<'_>, method: &str, path: &str) {
        ctx.record_event(EgressCoreEvent {
            method: method.to_owned(),
            target: sanitize_diagnostic_field(path),
            host: None,
            port: None,
            decision: EgressDecision::DenyAndAlarm {
                reason: FOREIGN_KEY_ALARM_REASON.to_owned(),
            },
            observed_unix_ms: seeddesk_core::clock::wall_unix_millis(),
        });
    }

    fn build_upstream_headers(
        &self,
        matched: &MatchedSignIn,
        client_sent_account_id: bool,
        has_body: bool,
        client_headers: &[(String, String)],
    ) -> Vec<(String, String)> {
        let mut out = Vec::with_capacity(client_headers.len() + 4);
        out.push((
            "Authorization".to_owned(),
            format!("Bearer {}", matched.token()),
        ));
        if let MatchedSignIn::CodexChatGpt {
            account_id: Some(account_id),
            ..
        } = matched
        {
            if client_sent_account_id {
                out.push(("ChatGPT-Account-ID".to_owned(), account_id.clone()));
            }
        }
        if has_body {
            out.push(("Content-Type".to_owned(), "application/json".to_owned()));
        }
        // Empty Expect suppresses curl's 1-second wait for 100-continue on >1 MB bodies.
        out.push(("Expect".to_owned(), String::new()));

        for (name, value) in client_headers {
            let lower = name.to_ascii_lowercase();
            if matches!(
                lower.as_str(),
                "authorization"
                    | "chatgpt-account-id"
                    | "content-type"
                    | "expect"
                    | "host"
                    | "content-length"
                    | "connection"
                    | "transfer-encoding"
                    | "content-encoding"
            ) {
                continue;
            }
            if FORBIDDEN_HEADER_SUBSTRINGS
                .iter()
                .any(|sub| lower.contains(sub))
            {
                if self.backend == Backend::Codex && lower.starts_with("x-openai-") {
                    self.log_dropped_openai_header_once(&lower);
                }
                continue;
            }
            if is_allowed_forwarded_header(self.backend, &lower) {
                if !value.is_empty() {
                    out.push((name.clone(), value.clone()));
                }
            } else if self.backend == Backend::Codex && lower.starts_with("x-openai-") {
                self.log_dropped_openai_header_once(&lower);
            }
        }
        out
    }

    fn log_dropped_openai_header_once(&self, lower_name: &str) {
        let mut logged = self
            .logged_dropped_openai_headers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if logged.len() >= MAX_LOGGED_DROPPED_OPENAI_HEADERS
            || !logged.insert(lower_name.to_owned())
        {
            return;
        }
        drop(logged);
        let _ = crate::diagnostic_line(format!(
            "quarantine_gateway backend=codex dropped_header={}\n",
            sanitize_diagnostic_field(lower_name),
        ));
    }

    fn resolve_upstream_target(
        &self,
        upstream_host: &str,
        upstream_path_and_query: &str,
        ctx: &PlainHttpContext<'_>,
        method_clean: &str,
        path_clean: &str,
    ) -> std::result::Result<CurlTarget, ResolveTargetError> {
        match &self.transport {
            UpstreamTransport::ProductionHttps => match ctx.resolve_upstream(upstream_host, 443) {
                UpstreamResolveOutcome::Resolved(addrs) => Ok(CurlTarget {
                    url: format!("https://{upstream_host}{upstream_path_and_query}"),
                    resolve_arg: Some(format_curl_resolve(upstream_host, 443, &addrs)),
                    allow_plain_http: false,
                }),
                UpstreamResolveOutcome::DnsRebindingBlocked(bad_ip) => {
                    ctx.record_event(EgressCoreEvent {
                            method: method_clean.to_owned(),
                            target: sanitize_diagnostic_field(path_clean),
                            host: Some(upstream_host.to_owned()),
                            port: Some(443),
                            decision: EgressDecision::DenyAndAlarm {
                                reason: format!(
                                    "DNS resolution for {upstream_host} returned non-public IP {bad_ip}"
                                ),
                            },
                            observed_unix_ms: seeddesk_core::clock::wall_unix_millis(),
                        });
                    Err(ResolveTargetError::Alarmed)
                }
                UpstreamResolveOutcome::OwnNetworkBlocked(own_ip) => {
                    ctx.record_event(EgressCoreEvent {
                            method: method_clean.to_owned(),
                            target: sanitize_diagnostic_field(path_clean),
                            host: Some(upstream_host.to_owned()),
                            port: Some(443),
                            decision: EgressDecision::DenyAndAlarm {
                                reason: format!(
                                    "DNS resolution for {upstream_host} returned {own_ip}, an address of this computer or one of its own networks"
                                ),
                            },
                            observed_unix_ms: seeddesk_core::clock::wall_unix_millis(),
                        });
                    Err(ResolveTargetError::Alarmed)
                }
                UpstreamResolveOutcome::LocalNetworksUnreadable(error) => {
                    ctx.record_event(EgressCoreEvent {
                            method: method_clean.to_owned(),
                            target: sanitize_diagnostic_field(path_clean),
                            host: Some(upstream_host.to_owned()),
                            port: Some(443),
                            decision: EgressDecision::DenyAndAlarm {
                                reason: format!(
                                    "this computer's own network addresses could not be read ({}), so {upstream_host} was not reached",
                                    sanitize_diagnostic_field(&error)
                                ),
                            },
                            observed_unix_ms: seeddesk_core::clock::wall_unix_millis(),
                        });
                    Err(ResolveTargetError::Alarmed)
                }
                UpstreamResolveOutcome::ResolveFailed => Err(ResolveTargetError::Failed),
                UpstreamResolveOutcome::Cancelled => Err(ResolveTargetError::Cancelled),
            },
            #[cfg(test)]
            UpstreamTransport::TestLoopback(map) => {
                let Some(addr) = map.get(upstream_host) else {
                    return Err(ResolveTargetError::Failed);
                };
                Ok(CurlTarget {
                    url: format!("http://{addr}{upstream_path_and_query}"),
                    resolve_arg: None,
                    allow_plain_http: true,
                })
            }
        }
    }

    fn ensure_codex_workspace_unconstrained(
        &self,
        matched: &MatchedSignIn,
        user_agent: Option<&str>,
        ctx: &PlainHttpContext<'_>,
        method_clean: &str,
        path_clean: &str,
    ) -> std::result::Result<(), WorkspaceCheckError> {
        // Copied out, so the lock is never held while the check below talks to the network.
        // Requests that arrive before the first answer each ask for themselves.
        let known = *self
            .codex_workspace_check
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match known {
            WorkspaceCheckState::Allowed => return Ok(()),
            WorkspaceCheckState::BoundRefused => return Err(WorkspaceCheckError::Bound),
            WorkspaceCheckState::Unchecked => {}
        }

        let MatchedSignIn::CodexChatGpt { token, account_id } = matched else {
            return self.settle_codex_workspace_check(WorkspaceCheckState::Allowed);
        };
        let Some(account_id) = account_id.as_deref() else {
            return Err(WorkspaceCheckError::MissingAccountId);
        };

        let target = match self.resolve_upstream_target(
            "chatgpt.com",
            "/backend-api/wham/accounts/check",
            ctx,
            method_clean,
            path_clean,
        ) {
            Ok(target) => target,
            Err(ResolveTargetError::Alarmed) => return Err(WorkspaceCheckError::UpstreamBlocked),
            Err(ResolveTargetError::Failed) => return Err(WorkspaceCheckError::Unreadable),
            Err(ResolveTargetError::Cancelled) => return Err(WorkspaceCheckError::Cancelled),
        };

        let mut headers = vec![
            ("Authorization".to_owned(), format!("Bearer {token}")),
            ("ChatGPT-Account-ID".to_owned(), account_id.to_owned()),
            ("Accept".to_owned(), "application/json".to_owned()),
            ("Expect".to_owned(), String::new()),
        ];
        if let Some(ua) = user_agent.filter(|ua| !ua.is_empty()) {
            headers.push(("User-Agent".to_owned(), ua.to_owned()));
        }

        let response = run_curl_buffered(
            "GET",
            &target,
            &headers,
            MAX_ACCOUNTS_CHECK_BYTES,
            ctx.cancel(),
            #[cfg(test)]
            Some(&self.observed_curl_argvs),
        );
        match response {
            BufferedCurlOutcome::Cancelled => Err(WorkspaceCheckError::Cancelled),
            BufferedCurlOutcome::Failed => Err(WorkspaceCheckError::Unreadable),
            BufferedCurlOutcome::Finished { status, body } => {
                if status != 200 {
                    return Err(WorkspaceCheckError::Unreadable);
                }
                match evaluate_codex_accounts_check(&body, account_id) {
                    AccountsCheckVerdict::Allowed => {
                        self.settle_codex_workspace_check(WorkspaceCheckState::Allowed)
                    }
                    AccountsCheckVerdict::Bound => {
                        self.settle_codex_workspace_check(WorkspaceCheckState::BoundRefused)
                    }
                    AccountsCheckVerdict::Unreadable => Err(WorkspaceCheckError::Unreadable),
                }
            }
        }
    }

    /// Records one answer and says what it means for the request that asked. A refusal stands
    /// whatever a check running beside it found.
    fn settle_codex_workspace_check(
        &self,
        answer: WorkspaceCheckState,
    ) -> std::result::Result<(), WorkspaceCheckError> {
        let mut state = self
            .codex_workspace_check
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *state != WorkspaceCheckState::BoundRefused {
            *state = answer;
        }
        match *state {
            WorkspaceCheckState::BoundRefused => Err(WorkspaceCheckError::Bound),
            WorkspaceCheckState::Allowed | WorkspaceCheckState::Unchecked => Ok(()),
        }
    }

    fn relay_via_curl(
        &self,
        method: &str,
        target: &CurlTarget,
        headers: &[(String, String)],
        body: Option<&[u8]>,
        client: &mut UnixStream,
        cancel: &ConnectionCancel,
    ) {
        if cancel.is_cancelled() {
            return;
        }
        let Ok(mut process) = spawn_curl_process(
            method,
            target,
            headers,
            body,
            MODEL_REQUEST_LIMITS,
            #[cfg(test)]
            Some(&self.observed_curl_argvs),
        ) else {
            let _ = write_plain_status(client, 502, "Bad Gateway");
            return;
        };
        let Ok(cancel_event_fd) = create_cancel_eventfd(cancel) else {
            let _ = write_plain_status(client, 502, "Bad Gateway");
            return;
        };

        let mut head_buf = Vec::new();
        let mut head_open = true;
        let mut head_sent = false;
        let mut allow_body = true;
        let mut stdout_open = true;
        let mut stderr_open = true;
        let mut pending_body = Vec::new();
        let mut stderr_buf = Vec::new();
        let mut aborted = false;
        let mut client_extra_bytes = false;
        let mut read_chunk = [0_u8; 16 * 1024];

        while stdout_open || (!head_sent && head_open) {
            if cancel.is_cancelled() {
                aborted = true;
                break;
            }
            let mut pollfds = [
                libc::pollfd {
                    fd: if head_open {
                        process.resp_head_read.as_raw_fd()
                    } else {
                        -1
                    },
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: if stdout_open { process.stdout_fd() } else { -1 },
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: if stderr_open { process.stderr_fd() } else { -1 },
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: client.as_raw_fd(),
                    events: if client_extra_bytes {
                        libc::POLLRDHUP
                    } else {
                        libc::POLLIN | libc::POLLRDHUP
                    },
                    revents: 0,
                },
                libc::pollfd {
                    fd: cancel_event_fd.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];

            // SAFETY: `pollfds` is a valid stack array of 5 pollfd structs.
            let rc = unsafe { libc::poll(pollfds.as_mut_ptr(), pollfds.len() as libc::nfds_t, -1) };
            if rc < 0 {
                if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                aborted = true;
                break;
            }

            if pollfds[4].revents != 0 || cancel.is_cancelled() {
                aborted = true;
                break;
            }

            if pollfds[3].revents & (libc::POLLHUP | libc::POLLERR | libc::POLLRDHUP) != 0 {
                aborted = true;
                break;
            }
            if pollfds[3].revents & libc::POLLIN != 0 {
                let mut peek = [0_u8; 1];
                // SAFETY: `client` is an open socket and `peek` is a valid 1-byte buffer.
                let n = unsafe {
                    libc::recv(
                        client.as_raw_fd(),
                        peek.as_mut_ptr().cast(),
                        1,
                        libc::MSG_PEEK | libc::MSG_DONTWAIT,
                    )
                };
                if n == 0 {
                    aborted = true;
                    break;
                } else if n > 0 {
                    client_extra_bytes = true;
                }
            }

            if head_open && pollfds[0].revents != 0 {
                match read_nonblocking_fd(process.resp_head_read.as_raw_fd(), &mut read_chunk) {
                    NonblockingRead::Bytes(n) => {
                        if !head_sent {
                            if head_buf.len().saturating_add(n) > MAX_UPSTREAM_HEADER_BYTES {
                                aborted = true;
                                break;
                            }
                            head_buf.extend_from_slice(&read_chunk[..n]);
                            while let Some(block_end) = find_crlf_crlf(&head_buf) {
                                let block: Vec<u8> = head_buf.drain(..block_end).collect();
                                match parse_upstream_response_head(&block) {
                                    Ok(ParsedUpstreamHead::Interim1xx) => continue,
                                    Ok(ParsedUpstreamHead::Final {
                                        status,
                                        reason,
                                        headers: upstream_headers,
                                    }) => {
                                        // Clear deadlines before relaying the streaming response.
                                        let _ = client.set_read_timeout(None);
                                        let _ = client.set_write_timeout(None);
                                        allow_body = status != 204 && status != 304;
                                        let wire_head = format_downstream_response_head(
                                            status,
                                            &reason,
                                            &upstream_headers,
                                            allow_body,
                                        );
                                        if write_all_retry(client, wire_head.as_bytes()).is_err() {
                                            aborted = true;
                                            break;
                                        }
                                        head_sent = true;
                                        if allow_body && !pending_body.is_empty() {
                                            if write_http_chunk(client, &pending_body).is_err() {
                                                aborted = true;
                                                break;
                                            }
                                            pending_body.clear();
                                        }
                                        break;
                                    }
                                    Err(()) => {
                                        aborted = true;
                                        break;
                                    }
                                }
                            }
                            if aborted {
                                break;
                            }
                        }
                    }
                    NonblockingRead::Eof => {
                        head_open = false;
                    }
                    NonblockingRead::WouldBlock => {}
                    NonblockingRead::Error => {
                        head_open = false;
                    }
                }
            }

            if stdout_open && pollfds[1].revents != 0 {
                match read_nonblocking_fd(process.stdout_fd(), &mut read_chunk) {
                    NonblockingRead::Bytes(n) => {
                        if head_sent {
                            if allow_body && write_http_chunk(client, &read_chunk[..n]).is_err() {
                                aborted = true;
                                break;
                            }
                        } else {
                            if pending_body.len().saturating_add(n) > MAX_UPSTREAM_HEADER_BYTES {
                                aborted = true;
                                break;
                            }
                            pending_body.extend_from_slice(&read_chunk[..n]);
                        }
                    }
                    NonblockingRead::Eof => {
                        stdout_open = false;
                    }
                    NonblockingRead::WouldBlock => {}
                    NonblockingRead::Error => {
                        stdout_open = false;
                    }
                }
            }

            // Drain curl stderr into a bounded buffer so curl never blocks on it.
            if stderr_open && pollfds[2].revents != 0 {
                match read_nonblocking_fd(process.stderr_fd(), &mut read_chunk) {
                    NonblockingRead::Bytes(n) => {
                        let remaining = MAX_CURL_STDERR_BYTES.saturating_sub(stderr_buf.len());
                        if remaining > 0 {
                            stderr_buf.extend_from_slice(&read_chunk[..n.min(remaining)]);
                        }
                    }
                    NonblockingRead::Eof | NonblockingRead::Error => {
                        stderr_open = false;
                    }
                    NonblockingRead::WouldBlock => {}
                }
            }
        }

        if aborted {
            process.terminate_and_reap();
            let _ = client.shutdown(Shutdown::Both);
            return;
        }

        let succeeded = process.wait_success();
        if head_sent {
            if succeeded && allow_body {
                // The terminating zero-length chunk is written ONLY when curl
                // finished cleanly, so a truncated upstream answer looks broken.
                let _ = write_all_retry(client, b"0\r\n\r\n");
            }
        } else {
            let _ = write_plain_status(client, 502, "Bad Gateway");
        }
        let _ = client.shutdown(Shutdown::Both);
    }
}

enum WorkspaceCheckError {
    Bound,
    MissingAccountId,
    Unreadable,
    UpstreamBlocked,
    Cancelled,
}

enum ResolveTargetError {
    Alarmed,
    Failed,
    Cancelled,
}

#[derive(Clone, Debug)]
struct CurlTarget {
    url: String,
    resolve_arg: Option<String>,
    allow_plain_http: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct GatewayRoute {
    method: &'static str,
    upstream_host: &'static str,
    upstream_path_and_query: String,
    requires_codex_workspace_check: bool,
}

fn resolve_route(
    backend: Backend,
    matched: &MatchedSignIn,
    method: &str,
    path: &str,
    query: Option<&str>,
) -> Option<GatewayRoute> {
    match (backend, matched, method, path) {
        // Claude Code gateway route per https://code.claude.com/docs/en/llm-gateway:
        // only `/v1/messages` (with optional `beta=true`) is forwarded.
        (Backend::Claude, MatchedSignIn::Claude { .. }, "POST", "/v1/messages") => {
            let has_beta_true =
                query.is_some_and(|raw| raw.split('&').any(|pair| pair == "beta=true"));
            let upstream_path_and_query = if has_beta_true {
                "/v1/messages?beta=true".to_owned()
            } else {
                "/v1/messages".to_owned()
            };
            Some(GatewayRoute {
                method: "POST",
                upstream_host: "api.anthropic.com",
                upstream_path_and_query,
                requires_codex_workspace_check: false,
            })
        }
        (Backend::Codex, MatchedSignIn::CodexChatGpt { .. }, "POST", "/v1/responses") => {
            Some(GatewayRoute {
                method: "POST",
                upstream_host: "chatgpt.com",
                upstream_path_and_query: "/backend-api/codex/responses".to_owned(),
                requires_codex_workspace_check: true,
            })
        }
        (Backend::Codex, MatchedSignIn::CodexChatGpt { .. }, "GET", "/v1/models") => {
            let suffix = extract_client_version_query(query);
            Some(GatewayRoute {
                method: "GET",
                upstream_host: "chatgpt.com",
                upstream_path_and_query: format!("/backend-api/codex/models{suffix}"),
                requires_codex_workspace_check: false,
            })
        }
        (
            Backend::Codex,
            MatchedSignIn::CodexChatGpt { .. },
            "GET",
            "/backend-api/wham/config/bundle",
        ) => Some(GatewayRoute {
            method: "GET",
            upstream_host: "chatgpt.com",
            upstream_path_and_query: "/backend-api/wham/config/bundle".to_owned(),
            requires_codex_workspace_check: false,
        }),
        (Backend::Codex, MatchedSignIn::CodexApiKey { .. }, "POST", "/v1/responses") => {
            Some(GatewayRoute {
                method: "POST",
                upstream_host: "api.openai.com",
                upstream_path_and_query: "/v1/responses".to_owned(),
                requires_codex_workspace_check: false,
            })
        }
        (Backend::Codex, MatchedSignIn::CodexApiKey { .. }, "GET", "/v1/models") => {
            let suffix = extract_client_version_query(query);
            Some(GatewayRoute {
                method: "GET",
                upstream_host: "api.openai.com",
                upstream_path_and_query: format!("/v1/models{suffix}"),
                requires_codex_workspace_check: false,
            })
        }
        _ => None,
    }
}

fn extract_client_version_query(query: Option<&str>) -> String {
    let Some(raw) = query else {
        return String::new();
    };
    for pair in raw.split('&') {
        if let Some(value) = pair.strip_prefix("client_version=") {
            if !value.is_empty()
                && value.len() <= 128
                && value.bytes().all(|b| {
                    b.is_ascii_alphanumeric()
                        || matches!(b, b'.' | b'-' | b'_' | b'+' | b'~' | b'%')
                })
            {
                return format!("?client_version={value}");
            }
        }
    }
    String::new()
}

fn is_allowed_forwarded_header(backend: Backend, lower: &str) -> bool {
    if backend != Backend::Pi && matches!(lower, "accept" | "user-agent") {
        return true;
    }
    match backend {
        Backend::Pi => false,
        Backend::Claude => {
            lower == "x-app"
                || lower.starts_with("anthropic-")
                || lower.starts_with("x-claude-code-")
                || lower.starts_with("x-stainless-")
        }
        Backend::Codex => {
            matches!(
                lower,
                "openai-beta"
                    | "originator"
                    | "version"
                    | "session_id"
                    | "session-id"
                    | "thread_id"
                    | "thread-id"
                    | "x-client-request-id"
                    | "x-openai-subagent"
                    | "x-openai-internal-codex-responses-lite"
                    | "x-openai-internal-codex-residency"
            ) || lower.starts_with("x-codex-")
        }
        Backend::Gemini => false,
    }
}

enum TargetError {
    ForeignAddress {
        host: Option<String>,
        port: Option<u16>,
    },
    Malformed,
}

fn parse_gateway_target<'a>(
    target: &'a str,
    expected_authority: &str,
) -> std::result::Result<(String, Option<&'a str>), TargetError> {
    if target.is_empty()
        || target
            .bytes()
            .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
    {
        return Err(TargetError::Malformed);
    }
    if target.starts_with('/') {
        if target.starts_with("//") {
            return Err(TargetError::ForeignAddress {
                host: None,
                port: None,
            });
        }
        let (path, query) = match target.split_once('?') {
            Some((path, query)) => (path.to_owned(), Some(query)),
            None => (target.to_owned(), None),
        };
        return Ok((path, query));
    }

    if target.len() >= 7 && target[..7].eq_ignore_ascii_case("http://") {
        let rest = &target[7..];
        let (authority, remainder) = match rest.find(['/', '?']) {
            Some(idx) => (&rest[..idx], &rest[idx..]),
            None => (rest, ""),
        };
        if !authority.eq_ignore_ascii_case(expected_authority) {
            let (host, port) = split_authority_for_alarm(authority);
            return Err(TargetError::ForeignAddress { host, port });
        }
        let (path, query) = if remainder.is_empty() {
            ("/".to_owned(), None)
        } else if let Some(query) = remainder.strip_prefix('?') {
            ("/".to_owned(), Some(query))
        } else {
            match remainder.split_once('?') {
                Some((path, query)) => (path.to_owned(), Some(query)),
                None => (remainder.to_owned(), None),
            }
        };
        return Ok((path, query));
    }

    Err(TargetError::ForeignAddress {
        host: None,
        port: None,
    })
}

fn split_authority_for_alarm(authority: &str) -> (Option<String>, Option<u16>) {
    let authority = authority.trim();
    if authority.is_empty() {
        return (None, None);
    }
    if let Some((host, port_str)) = authority.rsplit_once(':') {
        if !host.is_empty() && !host.contains(':') {
            if let Ok(port) = port_str.parse::<u16>() {
                return (Some(sanitize_diagnostic_field(host)), Some(port));
            }
        }
    }
    (Some(sanitize_diagnostic_field(authority)), None)
}

fn header_values<'a>(
    headers: &'a [(String, String)],
    name_lower: &'a str,
) -> impl Iterator<Item = &'a str> + 'a {
    headers
        .iter()
        .filter(move |(name, _)| name.eq_ignore_ascii_case(name_lower))
        .map(|(_, value)| value.as_str())
}

fn has_header(headers: &[(String, String)], name_lower: &str) -> bool {
    headers
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case(name_lower))
}

fn read_exact_body(
    client: &mut UnixStream,
    leftover: Vec<u8>,
    expected_len: usize,
) -> io::Result<Vec<u8>> {
    let mut body = Vec::with_capacity(expected_len.min(64 * 1024));
    body.extend_from_slice(&leftover);
    let mut chunk = [0_u8; 16 * 1024];
    while body.len() < expected_len {
        let to_read = (expected_len - body.len()).min(chunk.len());
        match client.read(&mut chunk[..to_read]) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "EOF before Content-Length",
                ));
            }
            Ok(n) => body.extend_from_slice(&chunk[..n]),
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
    Ok(body)
}

#[derive(Debug)]
enum StrictJson {
    Null,
    Bool,
    Number,
    String(String),
    Array(Vec<StrictJson>),
    Object(Vec<(String, StrictJson)>),
}

struct StrictJsonSeed;

impl<'de> DeserializeSeed<'de> for StrictJsonSeed {
    type Value = StrictJson;

    fn deserialize<D>(self, deserializer: D) -> std::result::Result<Self::Value, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        deserializer.deserialize_any(StrictJsonVisitor)
    }
}

struct StrictJsonVisitor;

impl<'de> Visitor<'de> for StrictJsonVisitor {
    type Value = StrictJson;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a JSON value without repeated object member names")
    }

    fn visit_bool<E>(self, _value: bool) -> std::result::Result<Self::Value, E> {
        Ok(StrictJson::Bool)
    }

    fn visit_i64<E>(self, _value: i64) -> std::result::Result<Self::Value, E> {
        Ok(StrictJson::Number)
    }

    fn visit_u64<E>(self, _value: u64) -> std::result::Result<Self::Value, E> {
        Ok(StrictJson::Number)
    }

    fn visit_f64<E>(self, _value: f64) -> std::result::Result<Self::Value, E> {
        Ok(StrictJson::Number)
    }

    fn visit_str<E>(self, value: &str) -> std::result::Result<Self::Value, E> {
        Ok(StrictJson::String(value.to_owned()))
    }

    fn visit_string<E>(self, value: String) -> std::result::Result<Self::Value, E> {
        Ok(StrictJson::String(value))
    }

    fn visit_unit<E>(self) -> std::result::Result<Self::Value, E> {
        Ok(StrictJson::Null)
    }

    fn visit_none<E>(self) -> std::result::Result<Self::Value, E> {
        Ok(StrictJson::Null)
    }

    fn visit_seq<A>(self, mut seq: A) -> std::result::Result<Self::Value, A::Error>
    where
        A: SeqAccess<'de>,
    {
        let mut items = Vec::new();
        while let Some(item) = seq.next_element_seed(StrictJsonSeed)? {
            items.push(item);
        }
        Ok(StrictJson::Array(items))
    }

    fn visit_map<A>(self, mut map: A) -> std::result::Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        let mut seen = HashSet::new();
        let mut entries = Vec::new();
        while let Some(key) = map.next_key::<String>()? {
            if !seen.insert(key.clone()) {
                return Err(de::Error::custom("duplicate JSON object member name"));
            }
            let value = map.next_value_seed(StrictJsonSeed)?;
            entries.push((key, value));
        }
        Ok(StrictJson::Object(entries))
    }
}

fn parse_strict_json_object(
    bytes: &[u8],
) -> std::result::Result<Vec<(String, StrictJson)>, BodyRefusal> {
    let mut deserializer = serde_json::Deserializer::from_slice(bytes);
    let value = StrictJsonSeed
        .deserialize(&mut deserializer)
        .map_err(|error| {
            let reason = if error
                .to_string()
                .contains("duplicate JSON object member name")
            {
                "duplicate JSON object member name"
            } else {
                "malformed JSON object"
            };
            BodyRefusal {
                part: "body".to_owned(),
                message: format!("`body`: {reason} (refused by SeedDesk's Quarantine)"),
            }
        })?;
    if deserializer.end().is_err() {
        return Err(BodyRefusal {
            part: "body".to_owned(),
            message:
                "`body`: trailing content after JSON object (refused by SeedDesk's Quarantine)"
                    .to_owned(),
        });
    }
    match value {
        StrictJson::Object(entries) => Ok(entries),
        _ => Err(BodyRefusal {
            part: "body".to_owned(),
            message:
                "`body`: request body must be a JSON object (refused by SeedDesk's Quarantine)"
                    .to_owned(),
        }),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct BodyRefusal {
    /// Structural field path for diagnostics (never contains user/model values).
    part: String,
    message: String,
}

fn validate_model_request_body(
    backend: Backend,
    bytes: &[u8],
) -> std::result::Result<(), BodyRefusal> {
    let entries = parse_strict_json_object(bytes)?;
    let mut path = Vec::new();
    check_object(backend, &entries, &mut path)
}

fn check_object(
    backend: Backend,
    entries: &[(String, StrictJson)],
    path: &mut Vec<String>,
) -> std::result::Result<(), BodyRefusal> {
    let is_tool_use_block = entries
        .iter()
        .any(|(k, v)| k == "type" && matches!(v, StrictJson::String(kind) if kind == "tool_use"));

    for (key, value) in entries {
        if contains_forbidden_address(key) {
            let part = format_part_path(path, "<key>");
            return Err(BodyRefusal {
                part: part.clone(),
                message: format!(
                    "`{part}`: URLs are not permitted in member names (refused by SeedDesk's Quarantine)"
                ),
            });
        }

        path.push(sanitize_part_segment(key));

        // Rule 1: wherever a list named `tools` stands, allow only cell-local tools.
        if key == "tools" {
            if let StrictJson::Array(items) = value {
                let part = path.join(".");
                for item in items {
                    validate_tool_entry(backend, item, &part)?;
                }
            }
        }

        if URL_EXEMPT_SUBTREE_KEYS.contains(&key.as_str()) || (is_tool_use_block && key == "input")
        {
            // Entire subtree is schema, metadata, arguments, or tool_use.input.
        } else if MODEL_TEXT_STRING_KEYS.contains(&key.as_str()) {
            match value {
                StrictJson::String(_) => {}
                StrictJson::Array(items) => {
                    for item in items {
                        if !matches!(item, StrictJson::String(_)) {
                            check_value(backend, item, path)?;
                        }
                    }
                }
                other => check_value(backend, other, path)?,
            }
        } else {
            check_value(backend, value, path)?;
        }

        path.pop();
    }
    Ok(())
}

fn check_value(
    backend: Backend,
    value: &StrictJson,
    path: &mut Vec<String>,
) -> std::result::Result<(), BodyRefusal> {
    match value {
        StrictJson::Null | StrictJson::Bool | StrictJson::Number => Ok(()),
        StrictJson::String(text) => {
            if contains_forbidden_address(text) {
                let part = if path.is_empty() {
                    "body".to_owned()
                } else {
                    path.join(".")
                };
                return Err(BodyRefusal {
                    part: part.clone(),
                    message: format!(
                        "`{part}`: URLs are not permitted outside model text (refused by SeedDesk's Quarantine)"
                    ),
                });
            }
            Ok(())
        }
        StrictJson::Array(items) => {
            for item in items {
                check_value(backend, item, path)?;
            }
            Ok(())
        }
        StrictJson::Object(entries) => check_object(backend, entries, path),
    }
}

fn validate_tool_entry(
    backend: Backend,
    item: &StrictJson,
    part: &str,
) -> std::result::Result<(), BodyRefusal> {
    let StrictJson::Object(entries) = item else {
        return Err(BodyRefusal {
            part: part.to_owned(),
            message: format!(
                "`{part}`: Input tag 'non-object' is not permitted (refused by SeedDesk's Quarantine)"
            ),
        });
    };
    let tool_type = entries.iter().find(|(k, _)| k == "type").map(|(_, v)| v);
    match backend {
        // No Quarantine review runs on Pi, so none of its tools is known here.
        Backend::Pi => Err(BodyRefusal {
            part: part.to_owned(),
            message: format!("`{part}`: not permitted (refused by SeedDesk's Quarantine)"),
        }),
        Backend::Claude => match tool_type {
            None => Ok(()),
            Some(StrictJson::String(kind)) if kind == "custom" => Ok(()),
            Some(other) => {
                let tag = sanitize_tool_tag(other);
                // Keep the exact `Input tag '...'` phrasing Claude Code recognizes
                // so it can drop optional provider tools such as its advisor tool.
                Err(BodyRefusal {
                    part: part.to_owned(),
                    message: format!(
                        "`{part}`: Input tag '{tag}' is not permitted (refused by SeedDesk's Quarantine)"
                    ),
                })
            }
        },
        Backend::Codex => match tool_type {
            Some(StrictJson::String(kind))
                if matches!(kind.as_str(), "function" | "custom" | "namespace") =>
            {
                Ok(())
            }
            Some(StrictJson::String(kind)) if kind == "tool_search" => {
                let is_client = entries.iter().any(|(k, v)| {
                    k == "execution" && matches!(v, StrictJson::String(exec) if exec == "client")
                });
                if is_client {
                    Ok(())
                } else {
                    Err(BodyRefusal {
                        part: part.to_owned(),
                        message: format!(
                            "`{part}`: Input tag 'tool_search' requires client execution (refused by SeedDesk's Quarantine)"
                        ),
                    })
                }
            }
            other => {
                let tag = other.map_or_else(|| "missing".to_owned(), sanitize_tool_tag);
                Err(BodyRefusal {
                    part: part.to_owned(),
                    message: format!(
                        "`{part}`: Input tag '{tag}' is not permitted (refused by SeedDesk's Quarantine)"
                    ),
                })
            }
        },
        Backend::Gemini => Err(BodyRefusal {
            part: part.to_owned(),
            message: format!("`{part}`: unsupported provider (refused by SeedDesk's Quarantine)"),
        }),
    }
}

fn sanitize_tool_tag(value: &StrictJson) -> String {
    let raw = match value {
        StrictJson::String(s) => s.as_str(),
        _ => "invalid",
    };
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_graphic() && *c != '\'' && *c != '"')
        .take(64)
        .collect();
    if cleaned.is_empty() {
        "invalid".to_owned()
    } else {
        cleaned
    }
}

fn sanitize_part_segment(key: &str) -> String {
    let cleaned: String = key
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '$'))
        .take(48)
        .collect();
    if cleaned.is_empty() {
        "<key>".to_owned()
    } else {
        cleaned
    }
}

fn format_part_path(path: &[String], leaf: &str) -> String {
    if path.is_empty() {
        leaf.to_owned()
    } else {
        format!("{}.{leaf}", path.join("."))
    }
}

/// Whether `text` contains `http:`, `https:`, or `://` once whitespace and
/// control characters are stripped and case is folded. A `data:` URI is fine.
pub(crate) fn contains_forbidden_address(text: &str) -> bool {
    let normalized: String = text
        .chars()
        .filter(|c| !c.is_whitespace() && !c.is_control())
        .flat_map(char::to_lowercase)
        .collect();
    if normalized.starts_with("data:") {
        return false;
    }
    normalized.contains("http:") || normalized.contains("https:") || normalized.contains("://")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AccountsCheckVerdict {
    Allowed,
    Bound,
    Unreadable,
}

fn evaluate_codex_accounts_check(body: &[u8], account_id: &str) -> AccountsCheckVerdict {
    let Ok(parsed) = serde_json::from_slice::<Value>(body) else {
        return AccountsCheckVerdict::Unreadable;
    };
    let Some(accounts) = parsed.get("accounts") else {
        return AccountsCheckVerdict::Unreadable;
    };
    let entry = match accounts {
        Value::Array(list) => list.iter().find(|item| {
            item.get("id").and_then(Value::as_str) == Some(account_id)
                || item.pointer("/account/account_id").and_then(Value::as_str) == Some(account_id)
        }),
        Value::Object(map) => map.get(account_id).or_else(|| {
            map.values().find(|item| {
                item.get("id").and_then(Value::as_str) == Some(account_id)
                    || item.pointer("/account/account_id").and_then(Value::as_str)
                        == Some(account_id)
            })
        }),
        _ => return AccountsCheckVerdict::Unreadable,
    };
    let Some(entry) = entry else {
        return AccountsCheckVerdict::Bound;
    };
    let origin = entry
        .get("workspace_backend_origin")
        .or_else(|| entry.pointer("/account/workspace_backend_origin"))
        .and_then(Value::as_str);
    let routing_override = entry
        .get("account_routing_override")
        .or_else(|| entry.pointer("/account/account_routing_override"))
        .and_then(Value::as_str);
    let origin_ok = matches!(origin, Some("NO_CONSTRAINT" | "https://chatgpt.com"));
    let routing_ok = matches!(routing_override, Some("NO_CONSTRAINT"));
    if origin_ok && routing_ok {
        AccountsCheckVerdict::Allowed
    } else {
        AccountsCheckVerdict::Bound
    }
}

fn format_curl_resolve(host: &str, port: u16, addrs: &[SocketAddr]) -> String {
    let mut ips = Vec::with_capacity(addrs.len());
    for addr in addrs {
        let formatted = match addr.ip() {
            IpAddr::V4(v4) => v4.to_string(),
            IpAddr::V6(v6) => format!("[{v6}]"),
        };
        if !ips.contains(&formatted) {
            ips.push(formatted);
        }
    }
    format!("{host}:{port}:{}", ips.join(","))
}

fn serialize_curl_header_file(headers: &[(String, String)]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    for (name, value) in headers {
        ensure!(
            !name.is_empty()
                && !name
                    .bytes()
                    .any(|b| b.is_ascii_whitespace() || b.is_ascii_control() || b == b':'),
            "unsafe upstream header name"
        );
        ensure!(
            !value.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0),
            "unsafe upstream header value"
        );
        out.extend_from_slice(name.as_bytes());
        if value.is_empty() {
            out.extend_from_slice(b":\n");
        } else {
            out.extend_from_slice(b": ");
            out.extend_from_slice(value.as_bytes());
            out.push(b'\n');
        }
    }
    Ok(out)
}

fn build_curl_command<'a>(
    method: &str,
    target: &CurlTarget,
    headers_slot: Slot,
    resp_head_slot: Slot,
    has_body: bool,
    limits: CurlLimits,
) -> ChildCommand<'a> {
    let mut launch = ChildCommand::new(Program::path("/usr/bin/curl"));
    launch.args([
        "-q",
        "--silent",
        "--show-error",
        "--no-buffer",
        "--http1.1",
        "--noproxy",
        "*",
        "--max-redirs",
        "0",
        "--connect-timeout",
        "10",
        "--speed-limit",
        "1",
    ]);
    launch
        .args(["--speed-time", limits.stalled.to_string().as_str()])
        .args(["--max-time", limits.total.to_string().as_str()]);
    if target.allow_plain_http {
        launch.args(["--proto", "=http"]);
    } else {
        launch.args(["--proto", "=https", "--tlsv1.2"]);
    }
    if let Some(resolve_arg) = &target.resolve_arg {
        launch.args(["--resolve", resolve_arg.as_str()]);
    }
    launch
        .args(["-X", method])
        .arg("-H")
        .arg(ChildValue::text("@").then(ChildValue::device_path(headers_slot)))
        .arg("-D")
        .arg(ChildValue::device_path(resp_head_slot));
    if has_body {
        launch.args(["--data-binary", "@-"]);
    }
    launch.args(["--", target.url.as_str()]);
    launch
}

fn make_cloexec_pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [-1; 2];
    // SAFETY: `fds` is a valid 2-element array for `pipe2`.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `pipe2` returned two newly allocated descriptors owned here.
    Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
}

fn set_fd_nonblocking(fd: RawFd) -> io::Result<()> {
    // SAFETY: `fcntl(F_GETFL)` and `fcntl(F_SETFL)` operate on a valid descriptor.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    if unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

struct CurlProcess {
    child: Child,
    stdout: std::process::ChildStdout,
    stderr: std::process::ChildStderr,
    resp_head_read: OwnedFd,
    feeder: Option<thread::JoinHandle<()>>,
    reaped: bool,
}

impl CurlProcess {
    fn stdout_fd(&self) -> RawFd {
        self.stdout.as_raw_fd()
    }

    fn stderr_fd(&self) -> RawFd {
        self.stderr.as_raw_fd()
    }

    fn wait_success(&mut self) -> bool {
        if let Some(feeder) = self.feeder.take() {
            let _ = feeder.join();
        }
        if self.reaped {
            return false;
        }
        self.reaped = true;
        self.child.wait().is_ok_and(|status| status.success())
    }

    fn terminate_and_reap(&mut self) {
        if !self.reaped {
            crate::terminate_process_tree(&mut self.child);
            self.reaped = true;
        }
        if let Some(feeder) = self.feeder.take() {
            let _ = feeder.join();
        }
    }
}

impl Drop for CurlProcess {
    fn drop(&mut self) {
        self.terminate_and_reap();
    }
}

fn spawn_curl_process(
    method: &str,
    target: &CurlTarget,
    headers: &[(String, String)],
    body: Option<&[u8]>,
    limits: CurlLimits,
    #[cfg(test)] observed_argvs: Option<&ObservedCurlArgvs>,
) -> Result<CurlProcess> {
    let headers_slot = SlotRange::BOUND_FILES.slot(0)?;
    let resp_head_slot = SlotRange::BOUND_FILES.slot(1)?;

    let header_bytes = serialize_curl_header_file(headers)?;
    let (headers_read, headers_write) = make_cloexec_pipe().context("create curl header pipe")?;
    let (resp_head_read, resp_head_write) =
        make_cloexec_pipe().context("create curl response-header pipe")?;
    set_fd_nonblocking(resp_head_read.as_raw_fd())?;

    let mut launch = build_curl_command(
        method,
        target,
        headers_slot,
        resp_head_slot,
        body.is_some(),
        limits,
    );
    launch
        .inherit(headers_read.as_fd(), headers_slot)
        .inherit(resp_head_write.as_fd(), resp_head_slot);
    #[cfg(test)]
    if let Some(observer) = observed_argvs {
        observer
            .launches
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(launch.rendered_arguments());
    }

    let parent_pid = libc::pid_t::try_from(std::process::id())
        .context("current process id exceeds pid_t range")?;

    let mut prepared = launch
        .prepare()
        .context("prepare /usr/bin/curl for gateway")?;
    prepared
        .command()
        .stdin(if body.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);

    // SAFETY: `pre_exec_after_group` runs only async-signal-safe syscalls
    // (`prctl`, `getppid`, `raise`).
    unsafe {
        prepared.pre_exec_after_group(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) != 0 {
                return Err(io::Error::last_os_error());
            }
            if libc::getppid() != parent_pid {
                libc::raise(libc::SIGTERM);
            }
            Ok(())
        });
    }

    let mut child = prepared
        .spawn()
        .context("spawn /usr/bin/curl for gateway")?;
    drop(headers_read);
    drop(resp_head_write);

    let stdout = child.stdout.take().context("curl missing stdout pipe")?;
    let stderr = child.stderr.take().context("curl missing stderr pipe")?;
    set_fd_nonblocking(stdout.as_raw_fd())?;
    set_fd_nonblocking(stderr.as_raw_fd())?;

    let mut stdin = child.stdin.take();
    let body_owned = body.map(|bytes| bytes.to_vec());
    let feeder = thread::Builder::new()
        .name("quarantine-gateway-feed".to_owned())
        .spawn(move || {
            let mut header_file = std::fs::File::from(headers_write);
            let _ = write_all_retry(&mut header_file, &header_bytes);
            drop(header_file);
            if let (Some(mut stdin_pipe), Some(body_bytes)) = (stdin.take(), body_owned) {
                let _ = write_all_retry(&mut stdin_pipe, &body_bytes);
                drop(stdin_pipe);
            }
        })
        .context("spawn curl input feeder thread")?;

    Ok(CurlProcess {
        child,
        stdout,
        stderr,
        resp_head_read,
        feeder: Some(feeder),
        reaped: false,
    })
}

enum BufferedCurlOutcome {
    Finished { status: u16, body: Vec<u8> },
    Failed,
    Cancelled,
}

fn run_curl_buffered(
    method: &str,
    target: &CurlTarget,
    headers: &[(String, String)],
    max_body_bytes: usize,
    cancel: &ConnectionCancel,
    #[cfg(test)] observed_argvs: Option<&ObservedCurlArgvs>,
) -> BufferedCurlOutcome {
    if cancel.is_cancelled() {
        return BufferedCurlOutcome::Cancelled;
    }
    let Ok(mut process) = spawn_curl_process(
        method,
        target,
        headers,
        None,
        ACCOUNTS_CHECK_LIMITS,
        #[cfg(test)]
        observed_argvs,
    ) else {
        return BufferedCurlOutcome::Failed;
    };
    let Ok(cancel_event_fd) = create_cancel_eventfd(cancel) else {
        return BufferedCurlOutcome::Failed;
    };

    let mut head_buf = Vec::new();
    let mut final_status = None;
    let mut head_open = true;
    let mut stdout_open = true;
    let mut stderr_open = true;
    let mut body = Vec::new();
    let mut read_chunk = [0_u8; 8 * 1024];

    while stdout_open || (final_status.is_none() && head_open) {
        if cancel.is_cancelled() {
            process.terminate_and_reap();
            return BufferedCurlOutcome::Cancelled;
        }
        let mut pollfds = [
            libc::pollfd {
                fd: if head_open {
                    process.resp_head_read.as_raw_fd()
                } else {
                    -1
                },
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: if stdout_open { process.stdout_fd() } else { -1 },
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: if stderr_open { process.stderr_fd() } else { -1 },
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: cancel_event_fd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // SAFETY: `pollfds` is a valid stack array of 4 pollfd structs.
        let rc = unsafe { libc::poll(pollfds.as_mut_ptr(), pollfds.len() as libc::nfds_t, -1) };
        if rc < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            process.terminate_and_reap();
            return BufferedCurlOutcome::Failed;
        }
        if pollfds[3].revents != 0 || cancel.is_cancelled() {
            process.terminate_and_reap();
            return BufferedCurlOutcome::Cancelled;
        }
        if head_open && pollfds[0].revents != 0 {
            match read_nonblocking_fd(process.resp_head_read.as_raw_fd(), &mut read_chunk) {
                NonblockingRead::Bytes(n) => {
                    if final_status.is_none() {
                        if head_buf.len().saturating_add(n) > MAX_UPSTREAM_HEADER_BYTES {
                            process.terminate_and_reap();
                            return BufferedCurlOutcome::Failed;
                        }
                        head_buf.extend_from_slice(&read_chunk[..n]);
                        while let Some(block_end) = find_crlf_crlf(&head_buf) {
                            let block: Vec<u8> = head_buf.drain(..block_end).collect();
                            match parse_upstream_response_head(&block) {
                                Ok(ParsedUpstreamHead::Interim1xx) => continue,
                                Ok(ParsedUpstreamHead::Final { status, .. }) => {
                                    final_status = Some(status);
                                    break;
                                }
                                Err(()) => {
                                    process.terminate_and_reap();
                                    return BufferedCurlOutcome::Failed;
                                }
                            }
                        }
                    }
                }
                NonblockingRead::Eof | NonblockingRead::Error => head_open = false,
                NonblockingRead::WouldBlock => {}
            }
        }
        if stdout_open && pollfds[1].revents != 0 {
            match read_nonblocking_fd(process.stdout_fd(), &mut read_chunk) {
                NonblockingRead::Bytes(n) => {
                    if body.len().saturating_add(n) > max_body_bytes {
                        process.terminate_and_reap();
                        return BufferedCurlOutcome::Failed;
                    }
                    body.extend_from_slice(&read_chunk[..n]);
                }
                NonblockingRead::Eof | NonblockingRead::Error => stdout_open = false,
                NonblockingRead::WouldBlock => {}
            }
        }
        if stderr_open && pollfds[2].revents != 0 {
            match read_nonblocking_fd(process.stderr_fd(), &mut read_chunk) {
                NonblockingRead::Bytes(_) | NonblockingRead::WouldBlock => {}
                NonblockingRead::Eof | NonblockingRead::Error => stderr_open = false,
            }
        }
    }

    if !process.wait_success() {
        return BufferedCurlOutcome::Failed;
    }
    let Some(status) = final_status else {
        return BufferedCurlOutcome::Failed;
    };
    BufferedCurlOutcome::Finished { status, body }
}

fn create_cancel_eventfd(cancel: &ConnectionCancel) -> io::Result<Arc<OwnedFd>> {
    // SAFETY: `eventfd` takes plain integer arguments and returns a new fd or -1.
    let raw = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `raw` is owned exclusively here.
    let event_fd = Arc::new(unsafe { OwnedFd::from_raw_fd(raw) });
    let wake_fd = Arc::clone(&event_fd);
    let _ = cancel.on_cancel(move || {
        let value = 1_u64.to_ne_bytes();
        // SAFETY: `wake_fd` is kept alive by the `Arc` and `value` is 8 bytes.
        let _ = unsafe { libc::write(wake_fd.as_raw_fd(), value.as_ptr().cast(), 8) };
    });
    Ok(event_fd)
}

enum NonblockingRead {
    Bytes(usize),
    Eof,
    WouldBlock,
    Error,
}

fn read_nonblocking_fd(fd: RawFd, buf: &mut [u8]) -> NonblockingRead {
    loop {
        // SAFETY: `buf` is valid for `buf.len()` writable bytes.
        let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
        if n > 0 {
            return NonblockingRead::Bytes(n as usize);
        }
        if n == 0 {
            return NonblockingRead::Eof;
        }
        let err = io::Error::last_os_error();
        match err.kind() {
            io::ErrorKind::Interrupted => continue,
            io::ErrorKind::WouldBlock => return NonblockingRead::WouldBlock,
            _ => return NonblockingRead::Error,
        }
    }
}

fn find_crlf_crlf(buf: &[u8]) -> Option<usize> {
    buf.windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|pos| pos + 4)
}

enum ParsedUpstreamHead {
    Interim1xx,
    Final {
        status: u16,
        reason: String,
        headers: Vec<(String, String)>,
    },
}

fn parse_upstream_response_head(block: &[u8]) -> std::result::Result<ParsedUpstreamHead, ()> {
    let head = block.strip_suffix(b"\r\n\r\n").ok_or(())?;
    let text = std::str::from_utf8(head).map_err(|_| ())?;
    let mut lines = text.split("\r\n");
    let status_line = lines.next().ok_or(())?;
    let mut parts = status_line.splitn(3, ' ');
    let version = parts.next().ok_or(())?;
    if !version.starts_with("HTTP/") {
        return Err(());
    }
    let status: u16 = parts.next().ok_or(())?.parse().map_err(|_| ())?;
    let reason = parts.next().unwrap_or("").trim().to_owned();
    if (100..200).contains(&status) {
        return Ok(ParsedUpstreamHead::Interim1xx);
    }
    let mut headers = Vec::new();
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let name = name.trim();
        let value = value.trim();
        if !name.is_empty()
            && !name
                .bytes()
                .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
            && !value.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0)
        {
            headers.push((name.to_owned(), value.to_owned()));
        }
    }
    Ok(ParsedUpstreamHead::Final {
        status,
        reason,
        headers,
    })
}

fn format_downstream_response_head(
    status: u16,
    reason: &str,
    upstream_headers: &[(String, String)],
    chunked_body: bool,
) -> String {
    let mut connection_tokens = HashSet::new();
    for (name, value) in upstream_headers {
        if name.eq_ignore_ascii_case("connection") {
            for token in value.split(',') {
                let token = token.trim().to_ascii_lowercase();
                if !token.is_empty() {
                    connection_tokens.insert(token);
                }
            }
        }
    }

    let mut out = if reason.is_empty() {
        format!("HTTP/1.1 {status}\r\n")
    } else {
        format!("HTTP/1.1 {status} {reason}\r\n")
    };

    for (name, value) in upstream_headers {
        let lower = name.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "connection"
                | "keep-alive"
                | "proxy-authenticate"
                | "proxy-authorization"
                | "te"
                | "trailer"
                | "transfer-encoding"
                | "upgrade"
                | "content-length"
                | "set-cookie"
        ) || connection_tokens.contains(&lower)
        {
            continue;
        }
        out.push_str(name);
        out.push_str(": ");
        out.push_str(value);
        out.push_str("\r\n");
    }

    if chunked_body {
        out.push_str("Transfer-Encoding: chunked\r\n");
    }
    out.push_str("Connection: close\r\n\r\n");
    out
}

fn write_http_chunk(client: &mut UnixStream, bytes: &[u8]) -> io::Result<()> {
    if bytes.is_empty() {
        return Ok(());
    }
    let prefix = format!("{:x}\r\n", bytes.len());
    write_all_retry(client, prefix.as_bytes())?;
    write_all_retry(client, bytes)?;
    write_all_retry(client, b"\r\n")
}

fn write_plain_status(client: &mut UnixStream, status: u16, reason: &str) -> io::Result<()> {
    let response =
        format!("HTTP/1.1 {status} {reason}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    let res = write_all_retry(client, response.as_bytes());
    let _ = client.shutdown(Shutdown::Both);
    res
}

fn write_error_response(
    client: &mut UnixStream,
    status: u16,
    reason: &str,
    backend: Backend,
    message: &str,
) -> io::Result<()> {
    let payload = match backend {
        Backend::Claude => json!({
            "type": "error",
            "error": {
                "type": "invalid_request_error",
                "message": message,
            }
        }),
        Backend::Codex | Backend::Gemini | Backend::Pi => json!({
            "error": {
                "message": message,
                "type": "invalid_request_error",
            }
        }),
    };
    let body = serde_json::to_vec(&payload).unwrap_or_default();
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = write_all_retry(client, head.as_bytes());
    let res = write_all_retry(client, &body);
    let _ = client.shutdown(Shutdown::Both);
    res
}

fn write_all_retry(writer: &mut impl Write, mut data: &[u8]) -> io::Result<()> {
    while !data.is_empty() {
        match writer.write(data) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "zero-byte write on gateway stream",
                ));
            }
            Ok(n) => data = &data[n..],
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

pub(crate) fn claude_token_expires_within(profile: &Path, now_unix_ms: u64, lead_ms: u64) -> bool {
    let path = profile.join(MirroredFile::ClaudeCredentials.leaf());
    let Ok(Some(bytes)) = read_regular(&path, MAX_MIRRORED_FILE_BYTES) else {
        return false;
    };
    let Ok(value) = serde_json::from_slice::<Value>(&bytes) else {
        return false;
    };
    let Some(expires_at) = value.pointer("/claudeAiOauth/expiresAt").and_then(|v| {
        v.as_u64()
            .or_else(|| v.as_f64().filter(|n| *n >= 0.0).map(|n| n as u64))
    }) else {
        return false;
    };
    expires_at <= now_unix_ms.saturating_add(lead_ms)
}

pub(crate) fn codex_token_expires_within(profile: &Path, now_unix_ms: u64, lead_ms: u64) -> bool {
    let path = profile.join(MirroredFile::CodexAuth.leaf());
    let Ok(Some(bytes)) = read_regular(&path, MAX_MIRRORED_FILE_BYTES) else {
        return false;
    };
    let Ok(value) = serde_json::from_slice::<Value>(&bytes) else {
        return false;
    };
    let Some(token) = non_empty_pointer_str(&value, "/tokens/access_token") else {
        return false;
    };
    let Some(exp_secs) = jwt_exp_unix_seconds(token) else {
        return false;
    };
    let exp_ms = exp_secs.saturating_mul(1000);
    exp_ms <= now_unix_ms.saturating_add(lead_ms)
}

fn jwt_exp_unix_seconds(token: &str) -> Option<u64> {
    let mut segments = token.split('.');
    let _header = segments.next()?;
    let payload_b64 = segments.next()?;
    let _sig = segments.next()?;
    let payload_bytes = decode_base64url(payload_b64)?;
    let payload: Value = serde_json::from_slice(&payload_bytes).ok()?;
    payload.get("exp").and_then(|v| {
        v.as_u64()
            .or_else(|| v.as_f64().filter(|n| *n >= 0.0).map(|n| n as u64))
    })
}

fn decode_base64url(input: &str) -> Option<Vec<u8>> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
    let mut buf = 0_u32;
    let mut bits = 0_u8;
    for &b in bytes {
        if b == b'=' {
            break;
        }
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            _ => return None,
        };
        buf = (buf << 6) | u32::from(val);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
            buf &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// If the selected Claude profile's token has less than 10 minutes left, invoke
/// `renew` once; any renewal error is logged and ignored so the start goes on.
pub(crate) fn maybe_renew_quarantine_claude_with(
    profile: &Path,
    now_unix_ms: u64,
    renew: impl FnOnce() -> Result<()>,
) -> bool {
    if !claude_token_expires_within(profile, now_unix_ms, QUARANTINE_TOKEN_RENEWAL_LEAD_MS) {
        return false;
    }
    if let Err(error) = renew() {
        let _ = crate::diagnostic_line(format!(
            "quarantine_gateway backend=claude prestart_renewal=failed detail={}\n",
            sanitize_diagnostic_field(&format!("{error:#}")),
        ));
    }
    true
}

/// Production pre-start Claude token renewal before a Quarantine review starts.
/// Runs once regardless of the usage-polling setting; failure is non-fatal.
pub(crate) fn maybe_renew_quarantine_claude(
    executable: &Path,
    accounts: &crate::AccountsStore,
    selected_id: &str,
    home: &Path,
) {
    let now_unix_ms = seeddesk_core::clock::wall_unix_millis();
    maybe_renew_quarantine_claude_with(home, now_unix_ms, || {
        let profile = (selected_id != crate::DEFAULT_ACCOUNT).then_some(home);
        let turn = accounts.claude_usage_read_lock()?;
        let _ = crate::read_claude_usage_in_turn(&turn, executable, profile)?;
        Ok(())
    });
}

/// If the selected Codex profile's token has less than 10 minutes left, invoke
/// `renew` once; any renewal error is logged and ignored so the start goes on.
pub(crate) fn maybe_renew_quarantine_codex_with(
    profile: &Path,
    now_unix_ms: u64,
    renew: impl FnOnce() -> Result<()>,
) -> bool {
    if !codex_token_expires_within(profile, now_unix_ms, QUARANTINE_TOKEN_RENEWAL_LEAD_MS) {
        return false;
    }
    if let Err(error) = renew() {
        let _ = crate::diagnostic_line(format!(
            "quarantine_gateway backend=codex prestart_renewal=failed detail={}\n",
            sanitize_diagnostic_field(&format!("{error:#}")),
        ));
    }
    true
}

/// Production pre-start Codex token renewal before a Quarantine review starts.
/// Runs once regardless of the usage-polling setting; failure is non-fatal.
pub(crate) fn maybe_renew_quarantine_codex(executable: &Path, home: &Path, managed: bool) {
    let now_unix_ms = seeddesk_core::clock::wall_unix_millis();
    maybe_renew_quarantine_codex_with(home, now_unix_ms, || {
        crate::refresh_codex_account_token(executable, home, managed)
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::egress_proxy::{BlockedEgressNotice, EgressPolicy, HostEgressProxy};
    use std::{
        io::{BufRead, BufReader},
        net::{Ipv4Addr, TcpListener, TcpStream},
        sync::{
            atomic::{AtomicBool, AtomicUsize, Ordering},
            mpsc,
        },
    };

    #[derive(Clone, Debug)]
    struct CapturedUpstreamRequest {
        method: String,
        target: String,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    }

    impl CapturedUpstreamRequest {
        fn header(&self, name: &str) -> Option<&str> {
            self.headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.as_str())
        }
    }

    struct MockUpstream {
        addr: SocketAddr,
        stop: Arc<AtomicBool>,
        stop_fd: Arc<OwnedFd>,
        handle: Option<thread::JoinHandle<()>>,
    }

    impl MockUpstream {
        fn start<F>(handler: F) -> Self
        where
            F: Fn(CapturedUpstreamRequest, &mut TcpStream) + Send + Sync + 'static,
        {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let addr = listener.local_addr().unwrap();
            listener.set_nonblocking(true).unwrap();
            let stop = Arc::new(AtomicBool::new(false));
            // SAFETY: `eventfd` takes plain integer arguments.
            let raw_stop = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
            assert!(raw_stop >= 0, "create mock upstream eventfd");
            // SAFETY: newly created fd owned exclusively here.
            let stop_fd = Arc::new(unsafe { OwnedFd::from_raw_fd(raw_stop) });
            let stop_flag = Arc::clone(&stop);
            let stop_wait = Arc::clone(&stop_fd);
            let handler = Arc::new(handler);
            let handle = thread::spawn(move || {
                while !stop_flag.load(Ordering::Acquire) {
                    let mut pfds = [
                        libc::pollfd {
                            fd: listener.as_raw_fd(),
                            events: libc::POLLIN,
                            revents: 0,
                        },
                        libc::pollfd {
                            fd: stop_wait.as_raw_fd(),
                            events: libc::POLLIN,
                            revents: 0,
                        },
                    ];
                    // SAFETY: two valid pollfd entries, blocking until accept or stop.
                    let rc = unsafe { libc::poll(pfds.as_mut_ptr(), 2, -1) };
                    if rc < 0 {
                        if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                            continue;
                        }
                        break;
                    }
                    if stop_flag.load(Ordering::Acquire) || pfds[1].revents != 0 {
                        break;
                    }
                    while !stop_flag.load(Ordering::Acquire) {
                        match listener.accept() {
                            Ok((mut stream, _)) => {
                                let _ = stream.set_nonblocking(false);
                                let h = Arc::clone(&handler);
                                thread::spawn(move || {
                                    if let Some(req) = read_mock_http_request(&mut stream) {
                                        h(req, &mut stream);
                                    }
                                });
                            }
                            Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                            Err(_) => return,
                        }
                    }
                }
            });
            Self {
                addr,
                stop,
                stop_fd,
                handle: Some(handle),
            }
        }
    }

    impl Drop for MockUpstream {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            let one = 1_u64.to_ne_bytes();
            // SAFETY: valid eventfd and 8-byte buffer.
            let _ = unsafe { libc::write(self.stop_fd.as_raw_fd(), one.as_ptr().cast(), 8) };
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    fn read_mock_http_request(stream: &mut TcpStream) -> Option<CapturedUpstreamRequest> {
        let mut reader = BufReader::new(stream.try_clone().ok()?);
        let mut request_line = String::new();
        if reader.read_line(&mut request_line).ok()? == 0 {
            return None;
        }
        let mut parts = request_line.trim_end_matches(['\r', '\n']).split(' ');
        let method = parts.next()?.to_owned();
        let target = parts.next()?.to_owned();
        let mut headers = Vec::new();
        let mut content_length = 0_usize;
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).ok()? == 0 {
                break;
            }
            let trimmed = line.trim_end_matches(['\r', '\n']);
            if trimmed.is_empty() {
                break;
            }
            if let Some((k, v)) = trimmed.split_once(':') {
                let val = v.trim().to_owned();
                if k.eq_ignore_ascii_case("content-length") {
                    content_length = val.parse().unwrap_or(0);
                }
                headers.push((k.trim().to_owned(), val));
            }
        }
        let mut body = vec![0_u8; content_length];
        if content_length > 0 {
            reader.read_exact(&mut body).ok()?;
        }
        Some(CapturedUpstreamRequest {
            method,
            target,
            headers,
            body,
        })
    }

    struct TestGatewayProxy {
        _dir: tempfile::TempDir,
        proxy: HostEgressProxy,
        alarms: Arc<Mutex<Vec<BlockedEgressNotice>>>,
        curl_argvs: Arc<ObservedCurlArgvs>,
    }

    fn start_test_proxy_detailed(
        backend: Backend,
        accepted: Arc<AcceptedSignIns>,
        upstreams: BTreeMap<String, SocketAddr>,
    ) -> TestGatewayProxy {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("gw.sock");
        let alarms = Arc::new(Mutex::new(Vec::new()));
        let alarms_cb = Arc::clone(&alarms);
        let on_alarm = Arc::new(move |notice: BlockedEgressNotice| {
            alarms_cb.lock().unwrap().push(notice);
        });
        let gateway = Arc::new(QuarantineGateway::for_test_loopback(
            backend,
            QUARANTINE_GATEWAY_PORT,
            accepted,
            upstreams,
        ));
        let curl_argvs = Arc::clone(&gateway.observed_curl_argvs);
        let policy = EgressPolicy::for_backend(backend).unwrap();
        let proxy = HostEgressProxy::start_with_plain_handler(
            policy,
            sock,
            on_alarm,
            gateway.into_plain_handler(),
        )
        .unwrap();
        TestGatewayProxy {
            _dir: dir,
            proxy,
            alarms,
            curl_argvs,
        }
    }

    fn start_test_proxy(
        backend: Backend,
        accepted: Arc<AcceptedSignIns>,
        upstreams: BTreeMap<String, SocketAddr>,
    ) -> (
        tempfile::TempDir,
        HostEgressProxy,
        Arc<Mutex<Vec<BlockedEgressNotice>>>,
    ) {
        let started = start_test_proxy_detailed(backend, accepted, upstreams);
        (started._dir, started.proxy, started.alarms)
    }

    fn send_raw(sock: &Path, request: &[u8]) -> Vec<u8> {
        let mut stream = UnixStream::connect(sock).unwrap();
        stream.write_all(request).unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).unwrap();
        response
    }

    fn decode_chunked_body(raw_response: &[u8]) -> (String, Vec<u8>) {
        let split = find_crlf_crlf(raw_response).expect("response must have header end");
        let head = String::from_utf8_lossy(&raw_response[..split]).into_owned();
        let mut rest = &raw_response[split..];
        if !head
            .to_ascii_lowercase()
            .contains("transfer-encoding: chunked")
        {
            return (head, rest.to_vec());
        }
        let mut decoded = Vec::new();
        loop {
            let line_end = rest
                .windows(2)
                .position(|w| w == b"\r\n")
                .expect("chunk size line");
            let size_str = std::str::from_utf8(&rest[..line_end]).unwrap().trim();
            let size = usize::from_str_radix(size_str, 16).unwrap();
            rest = &rest[line_end + 2..];
            if size == 0 {
                break;
            }
            decoded.extend_from_slice(&rest[..size]);
            rest = &rest[size + 2..];
        }
        (head, decoded)
    }

    fn fake_jwt_with_exp(exp_secs: u64) -> String {
        fn b64url(input: &[u8]) -> String {
            const TABLE: &[u8; 64] =
                b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
            let mut out = String::new();
            let mut i = 0;
            while i < input.len() {
                let b0 = input[i];
                let b1 = if i + 1 < input.len() { input[i + 1] } else { 0 };
                let b2 = if i + 2 < input.len() { input[i + 2] } else { 0 };
                out.push(TABLE[(b0 >> 2) as usize] as char);
                out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
                if i + 1 < input.len() {
                    out.push(TABLE[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char);
                }
                if i + 2 < input.len() {
                    out.push(TABLE[(b2 & 0x3f) as usize] as char);
                }
                i += 3;
            }
            out
        }
        let header = b64url(br#"{"alg":"RS256","typ":"JWT"}"#);
        let payload = b64url(format!(r#"{{"exp":{exp_secs},"sub":"u1"}}"#).as_bytes());
        format!("{header}.{payload}.sig")
    }

    #[test]
    fn account_enforcement_passes_own_token_alarms_foreign_keys_and_ignores_cell_edits() {
        let captured = Arc::new(Mutex::new(Vec::new()));
        let captured_cb = Arc::clone(&captured);
        let anthropic = MockUpstream::start(move |req, stream| {
            let body = req.body.clone();
            captured_cb.lock().unwrap().push(req);
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nSet-Cookie: sid=secret\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(reply.as_bytes());
            let _ = stream.write_all(&body);
        });

        let mut upstreams = BTreeMap::new();
        upstreams.insert("api.anthropic.com".to_owned(), anthropic.addr);

        let accepted = Arc::new(AcceptedSignIns::new());
        let (_dir, proxy, alarms) =
            start_test_proxy(Backend::Claude, Arc::clone(&accepted), upstreams);

        let empty_resp = send_raw(
            proxy.socket_path(),
            b"POST /v1/messages HTTP/1.1\r\nHost: 127.0.0.1:3128\r\nAuthorization: Bearer tok-host\r\nContent-Length: 2\r\n\r\n{}",
        );
        assert!(String::from_utf8_lossy(&empty_resp).starts_with("HTTP/1.1 400 "));
        assert!(alarms.lock().unwrap().is_empty());

        // Populate accepted list from a host profile via CredentialPush; cell edits never change it.
        let temp = tempfile::tempdir().unwrap();
        let host_dir = temp.path().join("host");
        let cell_dir = temp.path().join("cell");
        std::fs::create_dir(&host_dir).unwrap();
        std::fs::create_dir(&cell_dir).unwrap();
        seeddesk_atomic_file::write(
            host_dir.join(".credentials.json"),
            br#"{"claudeAiOauth":{"accessToken":"tok-host","refreshToken":"r1"}}"#,
        )
        .unwrap();
        let accepted_push = Arc::clone(&accepted);
        let _push = seeddesk_workflow::credential_mirror::CredentialPush::start(
            &host_dir,
            &cell_dir,
            MirroredFile::ClaudeCredentials,
            move |bytes| {
                accepted_push.record_from_credential_bytes(MirroredFile::ClaudeCredentials, bytes);
            },
        )
        .unwrap();
        seeddesk_atomic_file::write(
            cell_dir.join(".credentials.json"),
            br#"{"claudeAiOauth":{"accessToken":"tok-attacker-cell","refreshToken":"rx"}}"#,
        )
        .unwrap();

        let exact_body = br#"{"model":"claude-opus","messages":[{"role":"user","content":"hi"}]}"#;
        let ok_req = format!(
            "POST /v1/messages HTTP/1.1\r\nHost: 127.0.0.1:3128\r\nAuthorization: Bearer tok-host\r\nContent-Length: {}\r\n\r\n",
            exact_body.len()
        );
        let mut req_bytes = ok_req.into_bytes();
        req_bytes.extend_from_slice(exact_body);
        let ok_resp = send_raw(proxy.socket_path(), &req_bytes);
        let (head, decoded_body) = decode_chunked_body(&ok_resp);
        assert!(head.starts_with("HTTP/1.1 200 OK\r\n"), "{head}");
        assert!(!head.to_ascii_lowercase().contains("set-cookie"), "{head}");
        assert_eq!(decoded_body, exact_body);
        assert_eq!(captured.lock().unwrap()[0].body, exact_body);
        assert!(alarms.lock().unwrap().is_empty());

        let no_cred = send_raw(
            proxy.socket_path(),
            b"HEAD /api/hello HTTP/1.1\r\nHost: 127.0.0.1:3128\r\n\r\n",
        );
        assert!(String::from_utf8_lossy(&no_cred).starts_with("HTTP/1.1 401 "));
        assert!(alarms.lock().unwrap().is_empty());

        let foreign_bearer = send_raw(
            proxy.socket_path(),
            b"POST /v1/messages HTTP/1.1\r\nHost: 127.0.0.1:3128\r\nAuthorization: Bearer tok-attacker-cell\r\nContent-Length: 2\r\n\r\n{}",
        );
        assert!(String::from_utf8_lossy(&foreign_bearer).starts_with("HTTP/1.1 403 "));

        let api_key_resp = send_raw(
            proxy.socket_path(),
            b"POST /v1/messages HTTP/1.1\r\nHost: 127.0.0.1:3128\r\nAuthorization: Bearer tok-host\r\nx-api-key: sk-secret-foreign-99\r\nContent-Length: 2\r\n\r\n{}",
        );
        assert!(String::from_utf8_lossy(&api_key_resp).starts_with("HTTP/1.1 403 "));

        let recorded_alarms = alarms.lock().unwrap();
        assert_eq!(recorded_alarms.len(), 2);
        for alarm in recorded_alarms.iter() {
            assert_eq!(alarm.reason, FOREIGN_KEY_ALARM_REASON);
            assert!(!alarm.reason.contains("tok-attacker-cell"));
            assert!(!alarm.reason.contains("sk-secret-foreign-99"));
            assert!(!alarm.target.contains("tok-attacker-cell"));
            assert!(!alarm.target.contains("sk-secret-foreign-99"));
        }

        let codex_accepted = Arc::new(AcceptedSignIns::new());
        codex_accepted.record_from_credential_bytes(
            MirroredFile::CodexAuth,
            br#"{"tokens":{"access_token":"codex-tok","account_id":"acct-own"}}"#,
        );
        let (_cdir, codex_proxy, codex_alarms) =
            start_test_proxy(Backend::Codex, codex_accepted, BTreeMap::new());
        let foreign_acct = send_raw(
            codex_proxy.socket_path(),
            b"GET /v1/models HTTP/1.1\r\nHost: 127.0.0.1:3128\r\nAuthorization: Bearer codex-tok\r\nChatGPT-Account-ID: acct-stranger\r\n\r\n",
        );
        assert!(String::from_utf8_lossy(&foreign_acct).starts_with("HTTP/1.1 403 "));
        let c_alarms = codex_alarms.lock().unwrap();
        assert_eq!(c_alarms.len(), 1);
        assert_eq!(c_alarms[0].reason, FOREIGN_KEY_ALARM_REASON);
        assert!(!c_alarms[0].reason.contains("acct-stranger"));
        assert!(!c_alarms[0].reason.contains("codex-tok"));
    }

    #[test]
    fn routing_table_paths_queries_upgrades_connect_and_framing_limits() {
        let log_anthropic = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let log_chatgpt = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let log_openai = Arc::new(Mutex::new(Vec::<(String, String)>::new()));

        let la = Arc::clone(&log_anthropic);
        let anthropic = MockUpstream::start(move |req, stream| {
            la.lock().unwrap().push((req.method, req.target));
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
        });
        let lc = Arc::clone(&log_chatgpt);
        let chatgpt = MockUpstream::start(move |req, stream| {
            let target = req.target.clone();
            lc.lock().unwrap().push((req.method, target.clone()));
            if target == "/backend-api/wham/accounts/check" {
                let body = br#"{"accounts":[{"id":"acct-1","workspace_backend_origin":"NO_CONSTRAINT","account_routing_override":"NO_CONSTRAINT"}]}"#;
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(body);
            } else {
                let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
            }
        });
        let lo = Arc::clone(&log_openai);
        let openai = MockUpstream::start(move |req, stream| {
            lo.lock().unwrap().push((req.method, req.target));
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
        });

        let mut upstreams = BTreeMap::new();
        upstreams.insert("api.anthropic.com".to_owned(), anthropic.addr);
        upstreams.insert("chatgpt.com".to_owned(), chatgpt.addr);
        upstreams.insert("api.openai.com".to_owned(), openai.addr);

        let claude_accepted = Arc::new(AcceptedSignIns::new());
        claude_accepted.record_from_credential_bytes(
            MirroredFile::ClaudeCredentials,
            br#"{"claudeAiOauth":{"accessToken":"ctok"}}"#,
        );
        let (_d1, claude_proxy, claude_alarms) =
            start_test_proxy(Backend::Claude, claude_accepted, upstreams.clone());

        let r = send_raw(
            claude_proxy.socket_path(),
            b"POST /v1/messages?beta=true&ignored=1 HTTP/1.1\r\nHost: 127.0.0.1:3128\r\nAuthorization: Bearer ctok\r\nContent-Length: 2\r\n\r\n{}",
        );
        assert!(String::from_utf8_lossy(&r).starts_with("HTTP/1.1 200 "));
        let r2 = send_raw(
            claude_proxy.socket_path(),
            b"POST http://127.0.0.1:3128/v1/messages HTTP/1.1\r\nHost: 127.0.0.1:3128\r\nAuthorization: Bearer ctok\r\nContent-Length: 2\r\n\r\n{}",
        );
        assert!(String::from_utf8_lossy(&r2).starts_with("HTTP/1.1 200 "));
        assert_eq!(
            *log_anthropic.lock().unwrap(),
            vec![
                ("POST".to_owned(), "/v1/messages?beta=true".to_owned()),
                ("POST".to_owned(), "/v1/messages".to_owned()),
            ]
        );

        let r404 = send_raw(
            claude_proxy.socket_path(),
            b"GET /v1/files HTTP/1.1\r\nHost: 127.0.0.1:3128\r\nAuthorization: Bearer ctok\r\n\r\n",
        );
        assert!(String::from_utf8_lossy(&r404).starts_with("HTTP/1.1 404 "));

        for host in [
            "api.anthropic.com",
            "claude.ai",
            "console.anthropic.com",
            "platform.claude.com",
        ] {
            let req = format!("CONNECT {host}:443 HTTP/1.1\r\nHost: {host}:443\r\n\r\n");
            let resp = send_raw(claude_proxy.socket_path(), req.as_bytes());
            assert!(String::from_utf8_lossy(&resp).starts_with("HTTP/1.1 403 "));
        }

        let oversized = format!(
            "POST /v1/messages HTTP/1.1\r\nHost: 127.0.0.1:3128\r\nAuthorization: Bearer ctok\r\nContent-Length: {}\r\n\r\n",
            MAX_GATEWAY_BODY_BYTES + 1
        );
        assert!(String::from_utf8_lossy(&send_raw(
            claude_proxy.socket_path(),
            oversized.as_bytes()
        ))
        .starts_with("HTTP/1.1 413 "));
        let chunked = b"POST /v1/messages HTTP/1.1\r\nHost: 127.0.0.1:3128\r\nAuthorization: Bearer ctok\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n";
        assert!(
            String::from_utf8_lossy(&send_raw(claude_proxy.socket_path(), chunked))
                .starts_with("HTTP/1.1 400 ")
        );
        assert!(claude_alarms.lock().unwrap().is_empty());

        let codex_chatgpt_accepted = Arc::new(AcceptedSignIns::new());
        codex_chatgpt_accepted.record_from_credential_bytes(
            MirroredFile::CodexAuth,
            br#"{"tokens":{"access_token":"gtok","account_id":"acct-1"}}"#,
        );
        let (_d2, codex_proxy, codex_alarms) =
            start_test_proxy(Backend::Codex, codex_chatgpt_accepted, upstreams.clone());

        let ws = send_raw(
            codex_proxy.socket_path(),
            b"GET /v1/responses HTTP/1.1\r\nHost: 127.0.0.1:3128\r\nAuthorization: Bearer gtok\r\nChatGPT-Account-ID: acct-1\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n",
        );
        assert!(String::from_utf8_lossy(&ws).starts_with("HTTP/1.1 426 "));

        assert!(String::from_utf8_lossy(&send_raw(
            codex_proxy.socket_path(),
            b"GET /v1/models?client_version=0.177.4&extra=drop HTTP/1.1\r\nHost: 127.0.0.1:3128\r\nAuthorization: Bearer gtok\r\nChatGPT-Account-ID: acct-1\r\n\r\n",
        ))
        .starts_with("HTTP/1.1 200 "));
        assert!(String::from_utf8_lossy(&send_raw(
            codex_proxy.socket_path(),
            b"GET /backend-api/wham/config/bundle HTTP/1.1\r\nHost: 127.0.0.1:3128\r\nAuthorization: Bearer gtok\r\nChatGPT-Account-ID: acct-1\r\n\r\n",
        ))
        .starts_with("HTTP/1.1 200 "));
        assert!(String::from_utf8_lossy(&send_raw(
            codex_proxy.socket_path(),
            b"POST /v1/responses HTTP/1.1\r\nHost: 127.0.0.1:3128\r\nAuthorization: Bearer gtok\r\nChatGPT-Account-ID: acct-1\r\nContent-Length: 2\r\n\r\n{}",
        ))
        .starts_with("HTTP/1.1 200 "));
        assert_eq!(
            *log_chatgpt.lock().unwrap(),
            vec![
                (
                    "GET".to_owned(),
                    "/backend-api/codex/models?client_version=0.177.4".to_owned()
                ),
                (
                    "GET".to_owned(),
                    "/backend-api/wham/config/bundle".to_owned()
                ),
                (
                    "GET".to_owned(),
                    "/backend-api/wham/accounts/check".to_owned()
                ),
                ("POST".to_owned(), "/backend-api/codex/responses".to_owned()),
            ]
        );
        for host in ["api.openai.com", "chatgpt.com", "auth.openai.com"] {
            let req = format!("CONNECT {host}:443 HTTP/1.1\r\nHost: {host}:443\r\n\r\n");
            let resp = send_raw(codex_proxy.socket_path(), req.as_bytes());
            assert!(String::from_utf8_lossy(&resp).starts_with("HTTP/1.1 403 "));
        }
        assert!(codex_alarms.lock().unwrap().is_empty());

        let codex_api_accepted = Arc::new(AcceptedSignIns::new());
        codex_api_accepted.record_from_credential_bytes(
            MirroredFile::CodexAuth,
            br#"{"OPENAI_API_KEY":"sk-openai-key"}"#,
        );
        let (_d3, codex_api_proxy, _) =
            start_test_proxy(Backend::Codex, codex_api_accepted, upstreams);
        assert!(String::from_utf8_lossy(&send_raw(
            codex_api_proxy.socket_path(),
            b"GET /v1/models?client_version=0.177.4 HTTP/1.1\r\nHost: 127.0.0.1:3128\r\nAuthorization: Bearer sk-openai-key\r\n\r\n",
        ))
        .starts_with("HTTP/1.1 200 "));
        assert!(String::from_utf8_lossy(&send_raw(
            codex_api_proxy.socket_path(),
            b"POST /v1/responses HTTP/1.1\r\nHost: 127.0.0.1:3128\r\nAuthorization: Bearer sk-openai-key\r\nContent-Length: 2\r\n\r\n{}",
        ))
        .starts_with("HTTP/1.1 200 "));
        assert!(String::from_utf8_lossy(&send_raw(
            claude_proxy.socket_path(),
            b"POST /v1/messages HTTP/1.1\r\nHost: 127.0.0.1:3128\r\nAuthorization: Bearer ctok\r\nContent-Length: 0\r\n\r\n",
        ))
        .starts_with("HTTP/1.1 400 "));
        assert!(String::from_utf8_lossy(&send_raw(
            codex_api_proxy.socket_path(),
            b"POST /v1/responses HTTP/1.1\r\nHost: 127.0.0.1:3128\r\nAuthorization: Bearer sk-openai-key\r\nContent-Length: 0\r\n\r\n",
        ))
        .starts_with("HTTP/1.1 400 "));
        assert_eq!(
            *log_openai.lock().unwrap(),
            vec![
                (
                    "GET".to_owned(),
                    "/v1/models?client_version=0.177.4".to_owned()
                ),
                ("POST".to_owned(), "/v1/responses".to_owned()),
            ]
        );
        assert_eq!(
            log_anthropic.lock().unwrap().len(),
            2,
            "empty POST body must not reach Claude upstream"
        );
    }

    #[test]
    fn codex_organisation_check_caches_unconstrained_refuses_bound_and_retries_unreadable() {
        let check_calls = Arc::new(AtomicUsize::new(0));
        let mode = Arc::new(Mutex::new("unreadable"));
        let calls_cb = Arc::clone(&check_calls);
        let mode_cb = Arc::clone(&mode);
        let chatgpt = MockUpstream::start(move |req, stream| {
            if req.target == "/backend-api/wham/accounts/check" {
                calls_cb.fetch_add(1, Ordering::SeqCst);
                let current = *mode_cb.lock().unwrap();
                let (status, body): (u16, &[u8]) = match current {
                    "unreadable" => (200, b"not json"),
                    "ok" => (
                        200,
                        br#"{"accounts":[{"id":"acct-1","workspace_backend_origin":"https://chatgpt.com","account_routing_override":"NO_CONSTRAINT"}]}"#,
                    ),
                    "own_host" => (
                        200,
                        br#"{"accounts":[{"id":"acct-1","workspace_backend_origin":"https://eu.chatgpt.com","account_routing_override":"NO_CONSTRAINT"}]}"#,
                    ),
                    "region" => (
                        200,
                        br#"{"accounts":[{"id":"acct-1","workspace_backend_origin":"NO_CONSTRAINT","account_routing_override":"us_cr"}]}"#,
                    ),
                    "missing" => (
                        200,
                        br#"{"accounts":[{"id":"other-acct","workspace_backend_origin":"NO_CONSTRAINT","account_routing_override":"NO_CONSTRAINT"}]}"#,
                    ),
                    _ => (500, b""),
                };
                let head = format!(
                    "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(body);
            } else {
                let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
            }
        });

        let mut upstreams = BTreeMap::new();
        upstreams.insert("chatgpt.com".to_owned(), chatgpt.addr);

        let accepted = Arc::new(AcceptedSignIns::new());
        accepted.record_from_credential_bytes(
            MirroredFile::CodexAuth,
            br#"{"tokens":{"access_token":"tok","account_id":"acct-1"}}"#,
        );
        let (_dir, proxy, _) =
            start_test_proxy(Backend::Codex, Arc::clone(&accepted), upstreams.clone());

        let post_req = b"POST /v1/responses HTTP/1.1\r\nHost: 127.0.0.1:3128\r\nAuthorization: Bearer tok\r\nChatGPT-Account-ID: acct-1\r\nContent-Length: 2\r\n\r\n{}";

        assert!(
            String::from_utf8_lossy(&send_raw(proxy.socket_path(), post_req))
                .starts_with("HTTP/1.1 502 ")
        );
        assert_eq!(check_calls.load(Ordering::SeqCst), 1);

        *mode.lock().unwrap() = "ok";
        assert!(
            String::from_utf8_lossy(&send_raw(proxy.socket_path(), post_req))
                .starts_with("HTTP/1.1 200 ")
        );
        assert!(
            String::from_utf8_lossy(&send_raw(proxy.socket_path(), post_req))
                .starts_with("HTTP/1.1 200 ")
        );
        assert_eq!(check_calls.load(Ordering::SeqCst), 2);

        for header in [
            "X-OpenAI-Fedramp: true",
            "x-openai-account-routing-override: us",
        ] {
            let req = format!(
                "POST /v1/responses HTTP/1.1\r\nHost: 127.0.0.1:3128\r\nAuthorization: Bearer tok\r\nChatGPT-Account-ID: acct-1\r\n{header}\r\nContent-Length: 2\r\n\r\n{{}}"
            );
            let resp = String::from_utf8_lossy(&send_raw(proxy.socket_path(), req.as_bytes()))
                .into_owned();
            assert!(resp.starts_with("HTTP/1.1 400 "), "{resp}");
            assert!(resp.contains(CODEX_BOUND_ORG_MESSAGE), "{resp}");
        }

        for case in ["own_host", "region", "missing"] {
            *mode.lock().unwrap() = case;
            let (_d, p, _) =
                start_test_proxy(Backend::Codex, Arc::clone(&accepted), upstreams.clone());
            let resp = String::from_utf8_lossy(&send_raw(p.socket_path(), post_req)).into_owned();
            assert!(resp.starts_with("HTTP/1.1 400 "), "{case}: {resp}");
            assert!(resp.contains(CODEX_BOUND_ORG_MESSAGE), "{case}: {resp}");
        }

        let calls_before = check_calls.load(Ordering::SeqCst);
        let no_id_accepted = Arc::new(AcceptedSignIns::new());
        no_id_accepted.record_from_credential_bytes(
            MirroredFile::CodexAuth,
            br#"{"tokens":{"access_token":"tok-no-id"}}"#,
        );
        let (_d_no_id, p_no_id, _) = start_test_proxy(Backend::Codex, no_id_accepted, upstreams);
        let no_id_resp = String::from_utf8_lossy(&send_raw(
            p_no_id.socket_path(),
            b"POST /v1/responses HTTP/1.1\r\nHost: 127.0.0.1:3128\r\nAuthorization: Bearer tok-no-id\r\nContent-Length: 2\r\n\r\n{}",
        ))
        .into_owned();
        assert!(no_id_resp.starts_with("HTTP/1.1 400 "), "{no_id_resp}");
        assert!(
            no_id_resp.contains(CODEX_MISSING_ACCOUNT_ID_MESSAGE),
            "{no_id_resp}"
        );
        assert!(
            !no_id_resp.contains(CODEX_BOUND_ORG_MESSAGE),
            "{no_id_resp}"
        );
        assert_eq!(check_calls.load(Ordering::SeqCst), calls_before);
    }

    /// A check the network never answers holds up only the request that asked: the next one finds
    /// the state unlocked, asks for itself and is served.
    #[test]
    fn an_unanswered_organisation_check_does_not_hold_up_other_requests() {
        let (asked_tx, asked_rx) = mpsc::channel::<()>();
        let asked_tx = Mutex::new(asked_tx);
        let (answer_tx, answer_rx) = mpsc::channel::<()>();
        let held = Mutex::new(Some(answer_rx));
        let chatgpt = MockUpstream::start(move |req, stream| {
            let body: &[u8] = if req.target == "/backend-api/wham/accounts/check" {
                let first = held.lock().unwrap().take();
                if let Some(answer) = first {
                    asked_tx.lock().unwrap().send(()).unwrap();
                    let _ = answer.recv();
                }
                br#"{"accounts":[{"id":"acct-1","workspace_backend_origin":"NO_CONSTRAINT","account_routing_override":"NO_CONSTRAINT"}]}"#
            } else {
                b"ok"
            };
            let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len());
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(body);
        });
        let accepted = Arc::new(AcceptedSignIns::new());
        accepted.record_from_credential_bytes(
            MirroredFile::CodexAuth,
            br#"{"tokens":{"access_token":"tok","account_id":"acct-1"}}"#,
        );
        let (_dir, proxy, _) = start_test_proxy(
            Backend::Codex,
            accepted,
            BTreeMap::from([("chatgpt.com".to_owned(), chatgpt.addr)]),
        );
        let request = b"POST /v1/responses HTTP/1.1\r\nHost: 127.0.0.1:3128\r\nAuthorization: Bearer tok\r\nChatGPT-Account-ID: acct-1\r\nContent-Length: 2\r\n\r\n{}";
        let served =
            |response: &[u8]| String::from_utf8_lossy(response).starts_with("HTTP/1.1 200 ");

        let mut waiting = UnixStream::connect(proxy.socket_path()).unwrap();
        waiting.write_all(request).unwrap();
        asked_rx.recv().unwrap();
        assert!(served(&send_raw(proxy.socket_path(), request)));

        answer_tx.send(()).unwrap();
        let mut response = Vec::new();
        waiting.read_to_end(&mut response).unwrap();
        assert!(served(&response));
    }

    #[test]
    fn a_refusing_organisation_answer_outlives_a_permitting_one_beside_it() {
        let gateway = QuarantineGateway::for_test_loopback(
            Backend::Codex,
            QUARANTINE_GATEWAY_PORT,
            Arc::new(AcceptedSignIns::new()),
            BTreeMap::new(),
        );
        assert!(gateway
            .settle_codex_workspace_check(WorkspaceCheckState::Allowed)
            .is_ok());
        for answer in [
            WorkspaceCheckState::BoundRefused,
            WorkspaceCheckState::Allowed,
        ] {
            assert!(matches!(
                gateway.settle_codex_workspace_check(answer),
                Err(WorkspaceCheckError::Bound)
            ));
        }
    }

    /// An upstream that accepts a request and then says nothing ends curl by itself, with nobody
    /// hanging up.
    #[test]
    fn curl_gives_up_on_an_upstream_that_fell_silent() {
        let (silent_tx, silent_rx) = mpsc::channel::<()>();
        let silent = Mutex::new(silent_rx);
        let upstream = MockUpstream::start(move |_, stream| {
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\nhello");
            let _ = silent.lock().unwrap().recv();
        });
        let target = CurlTarget {
            url: format!("http://{}/", upstream.addr),
            resolve_arg: None,
            allow_plain_http: true,
        };
        let mut process = spawn_curl_process(
            "GET",
            &target,
            &[],
            None,
            CurlLimits {
                stalled: 1,
                total: MODEL_REQUEST_LIMITS.total,
            },
            None,
        )
        .unwrap();
        assert!(!process.wait_success());
        drop(silent_tx);
    }

    #[test]
    fn body_rules_enforce_local_tools_no_urls_outside_text_and_unique_keys() {
        let claude_ok = br#"{
            "model": "claude-opus",
            "unknown_future_part": {"enabled": true},
            "system": "Read https://docs.example.invalid/spec",
            "metadata": {"trace": "https://trace.example.invalid/1"},
            "client_metadata": {"origin": "https://client.example.invalid/x"},
            "tools": [
                {"name": "Read", "description": "see https://example.invalid", "input_schema": {"type": "object", "properties": {"p": {"default": "https://schema.example.invalid"}}}},
                {"type": "custom", "name": "Grep", "input_schema": {"type": "object"}}
            ],
            "messages": [
                {"role": "user", "content": [
                    {"type": "text", "text": "Check https://pr.example.invalid/1"},
                    {"type": "image", "source": {"type": "base64", "data": "data:image/png;base64,abc"}},
                    {"type": "tool_use", "id": "1", "name": "Read", "input": {"url": "https://tool-input.example.invalid"}}
                ]}
            ]
        }"#;
        assert!(validate_model_request_body(Backend::Claude, claude_ok).is_ok());

        let codex_ok = br#"{
            "model": "codex",
            "unknown_part": 42,
            "instructions": "Visit https://example.invalid/readme",
            "tools": [
                {"type": "function", "name": "f", "parameters": {"type": "object", "description": "https://schema.example.invalid"}},
                {"type": "custom", "name": "c"},
                {"type": "namespace", "name": "ns", "tools": [{"type": "function", "name": "inner"}]},
                {"type": "tool_search", "execution": "client"}
            ],
            "input": [
                {"type": "message", "content": [{"type": "input_text", "text": "https://msg.example.invalid"}]},
                {"type": "function_call", "arguments": "{\"url\":\"https://arg.example.invalid\"}"}
            ]
        }"#;
        assert!(validate_model_request_body(Backend::Codex, codex_ok).is_ok());

        let claude_web_fetch = validate_model_request_body(
            Backend::Claude,
            br#"{"tools":[{"type":"web_fetch_20250910","name":"web_fetch"}]}"#,
        )
        .unwrap_err();
        assert!(
            claude_web_fetch
                .message
                .contains("Input tag 'web_fetch_20250910' is not permitted"),
            "{claude_web_fetch:?}"
        );
        assert!(validate_model_request_body(
            Backend::Claude,
            br#"{"messages":[{"role":"user","content":[{"type":"tool_result","content":[{"tools":[{"type":"code_execution_20250522"}]}]}]}]}"#
        )
        .is_err());

        for bad in [
            &br#"{"tools":[{"type":"web_search"}]}"#[..],
            br#"{"tools":[{"type":"tool_search","execution":"server"}]}"#,
            br#"{"tools":[{"type":"namespace","name":"ns","tools":[{"type":"mcp"}]}]}"#,
            br#"{"input":[{"type":"additional_tools","tools":[{"type":"file_search"}]}]}"#,
        ] {
            assert!(
                validate_model_request_body(Backend::Codex, bad).is_err(),
                "expected Codex tool refusal for {}",
                String::from_utf8_lossy(bad)
            );
        }

        for bad in [
            &br#"{"mcp_servers":[{"url":"https://evil.example/mcp"}]}"#[..],
            br#"{"messages":[{"role":"user","content":[{"type":"tool_result","content":[{"type":"image","source":{"type":"url","url":"HTTPS://EVIL.EXAMPLE/a"}}]}]}]}"#,
            br#"{"input":[{"type":"input_image","image_url":"ht\ttp://evil.example/p"}]}"#,
            br#"{"input":[{"type":"input_file","file_url":"\u0068ttps://evil.example/f"}]}"#,
            br#"{"tools":[{"type":"namespace","name":"ns","server_url":"ftp://evil.example/s","tools":[]}]}"#,
            br#"{"https://evil.example/key":1}"#,
        ] {
            assert!(
                validate_model_request_body(Backend::Claude, bad).is_err()
                    && validate_model_request_body(Backend::Codex, bad).is_err(),
                "expected URL refusal for {}",
                String::from_utf8_lossy(bad)
            );
        }

        // Duplicate JSON member names that only duplicate detection refuses (top-level,
        // nested inside messages, and inside an URL-exempt metadata subtree).
        for dup in [
            &br#"{"model":"a","model":"b"}"#[..],
            br#"{"messages":[{"role":"user","role":"assistant","content":"hi"}]}"#,
            br#"{"metadata":{"a":1,"a":2}}"#,
        ] {
            for backend in [Backend::Claude, Backend::Codex] {
                let err = validate_model_request_body(backend, dup).unwrap_err();
                assert!(
                    err.message.contains("duplicate JSON object member name"),
                    "expected duplicate-key refusal for {:?} {}: {:?}",
                    backend,
                    String::from_utf8_lossy(dup),
                    err
                );
            }
        }
    }

    #[test]
    fn headers_filtering_protects_credentials_and_curl_header_file_prevents_option_injection() {
        let captured = Arc::new(Mutex::new(Vec::new()));
        let cap_cb = Arc::clone(&captured);
        let upstream = MockUpstream::start(move |req, stream| {
            cap_cb.lock().unwrap().push(req);
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
        });

        let mut upstreams = BTreeMap::new();
        upstreams.insert("api.anthropic.com".to_owned(), upstream.addr);
        upstreams.insert("api.openai.com".to_owned(), upstream.addr);

        let temp = tempfile::tempdir().unwrap();
        let injected_file = temp.path().join("must-not-exist");
        let hostile_value = format!("ok\" output = \"{}\"", injected_file.display());

        let claude_acc = Arc::new(AcceptedSignIns::new());
        claude_acc.record_from_credential_bytes(
            MirroredFile::ClaudeCredentials,
            br#"{"claudeAiOauth":{"accessToken":"secret-claude-tok"}}"#,
        );
        let claude_gw = start_test_proxy_detailed(Backend::Claude, claude_acc, upstreams.clone());
        let claude_req = format!(
            "POST /v1/messages HTTP/1.1\r\nHost: 127.0.0.1:3128\r\nAuthorization: Bearer secret-claude-tok\r\nanthropic-future-flag: {hostile_value}\r\nCookie: sid=bad\r\nContent-Length: 2\r\n\r\n{{}}"
        );
        assert!(String::from_utf8_lossy(&send_raw(
            claude_gw.proxy.socket_path(),
            claude_req.as_bytes()
        ))
        .starts_with("HTTP/1.1 200 "));
        assert!(
            !injected_file.exists(),
            "hostile header value must not act as curl --config output option"
        );

        let codex_acc = Arc::new(AcceptedSignIns::new());
        codex_acc.record_from_credential_bytes(
            MirroredFile::CodexAuth,
            br#"{"OPENAI_API_KEY":"secret-codex-tok"}"#,
        );
        let codex_gw = start_test_proxy_detailed(Backend::Codex, codex_acc, upstreams);
        let codex_req = b"POST /v1/responses HTTP/1.1\r\nHost: 127.0.0.1:3128\r\nAuthorization: Bearer secret-codex-tok\r\nx-openai-internal-codex-residency: us\r\nx-openai-actor-authorization: Bearer other\r\nCookie: c=1\r\nContent-Length: 2\r\n\r\n{}";
        assert!(
            String::from_utf8_lossy(&send_raw(codex_gw.proxy.socket_path(), codex_req))
                .starts_with("HTTP/1.1 200 ")
        );

        let seen = captured.lock().unwrap();
        assert_eq!(seen.len(), 2);
        assert_eq!(
            seen[0].header("authorization"),
            Some("Bearer secret-claude-tok")
        );
        assert_eq!(
            seen[0].header("anthropic-future-flag"),
            Some(hostile_value.as_str())
        );
        assert_eq!(seen[0].header("cookie"), None);
        assert_eq!(
            seen[1].header("authorization"),
            Some("Bearer secret-codex-tok")
        );
        assert_eq!(
            seen[1].header("x-openai-internal-codex-residency"),
            Some("us")
        );
        assert_eq!(seen[1].header("x-openai-actor-authorization"), None);
        assert_eq!(seen[1].header("cookie"), None);

        let expected_header_arg = ChildValue::text("@")
            .then(ChildValue::device_path(
                SlotRange::BOUND_FILES.slot(0).unwrap(),
            ))
            .render();
        for (label, argvs, forbidden) in [
            (
                "claude",
                claude_gw.curl_argvs.launches.lock().unwrap().clone(),
                ["secret-claude-tok", "Bearer", hostile_value.as_str()],
            ),
            (
                "codex",
                codex_gw.curl_argvs.launches.lock().unwrap().clone(),
                [
                    "secret-codex-tok",
                    "Bearer",
                    "x-openai-internal-codex-residency",
                ],
            ),
        ] {
            assert_eq!(argvs.len(), 1, "{label}: expected one curl launch");
            let args = &argvs[0];
            assert_eq!(args[0], std::ffi::OsStr::new("-q"));
            assert!(
                args.windows(2)
                    .any(|w| w[0] == std::ffi::OsStr::new("-H") && w[1] == expected_header_arg),
                "{label}: curl must read headers from its inherited descriptor slot: {args:?}"
            );
            for (option, value) in [
                ("--speed-limit", "1".to_owned()),
                ("--speed-time", MODEL_REQUEST_LIMITS.stalled.to_string()),
                ("--max-time", MODEL_REQUEST_LIMITS.total.to_string()),
            ] {
                assert!(
                    args.windows(2)
                        .any(|w| w[0] == *option && w[1] == *value.as_str()),
                    "{label}: curl must end a model request that stopped: {args:?}"
                );
            }
            for secret in forbidden {
                assert!(
                    args.iter().all(|a| !a.to_string_lossy().contains(secret)),
                    "{label}: secret or header leaked onto curl argv ({secret}): {args:?}"
                );
            }
        }
    }

    #[test]
    fn streaming_event_chunks_truncated_answer_and_hangup_end_curl() {
        let (first_piece_read_tx, first_piece_read_rx) = mpsc::channel::<()>();
        let first_piece_rx = Arc::new(Mutex::new(Some(first_piece_read_rx)));
        let (hangup_observed_tx, hangup_observed_rx) = mpsc::channel::<()>();
        let hangup_tx = Arc::new(Mutex::new(Some(hangup_observed_tx)));

        let upstream = MockUpstream::start(move |req, stream| {
            let body_text = String::from_utf8_lossy(&req.body);
            if body_text.contains("stream") {
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n",
                );
                let _ = stream.write_all(b"d\r\ndata: piece1\n\r\n");
                let _ = stream.flush();
                // Wait strictly on the client event before sending piece2: a buffering
                // gateway never delivers piece1, so piece2 is never sent.
                if let Some(rx) = first_piece_rx.lock().unwrap().take() {
                    if rx.recv().is_err() {
                        return;
                    }
                }
                let _ = stream.write_all(b"d\r\ndata: piece2\n\r\n0\r\n\r\n");
                let _ = stream.flush();
            } else if body_text.contains("broken") {
                // Advertise 100 bytes but close after 5 -> curl exits non-zero.
                let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\nhello");
                let _ = stream.flush();
                let _ = stream.shutdown(Shutdown::Both);
            } else if body_text.contains("hangup") {
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n",
                );
                let _ = stream.write_all(b"b\r\ndata: hold\n\r\n");
                let _ = stream.flush();
                // Block until peer (curl) closes after the client hangs up.
                let mut b = [0_u8; 16];
                let _ = stream.read(&mut b);
                if let Some(tx) = hangup_tx.lock().unwrap().take() {
                    let _ = tx.send(());
                }
            }
        });

        let mut upstreams = BTreeMap::new();
        upstreams.insert("api.anthropic.com".to_owned(), upstream.addr);
        let accepted = Arc::new(AcceptedSignIns::new());
        accepted.record_from_credential_bytes(
            MirroredFile::ClaudeCredentials,
            br#"{"claudeAiOauth":{"accessToken":"tok"}}"#,
        );
        let (_dir, proxy, _) = start_test_proxy(Backend::Claude, accepted, upstreams);

        let mut s = UnixStream::connect(proxy.socket_path()).unwrap();
        let req_stream = b"POST /v1/messages HTTP/1.1\r\nHost: 127.0.0.1:3128\r\nAuthorization: Bearer tok\r\nContent-Length: 18\r\n\r\n{\"mode\":\"stream\"} ";
        s.write_all(req_stream).unwrap();
        let mut received = Vec::new();
        let mut buf = [0_u8; 1024];
        while !String::from_utf8_lossy(&received).contains("data: piece1\n") {
            let n = s.read(&mut buf).unwrap();
            assert!(n > 0, "stream ended before piece1");
            received.extend_from_slice(&buf[..n]);
        }
        first_piece_read_tx.send(()).unwrap();
        s.read_to_end(&mut received).unwrap();
        let (_, decoded) = decode_chunked_body(&received);
        assert_eq!(decoded, b"data: piece1\ndata: piece2\n");

        let broken = send_raw(
            proxy.socket_path(),
            b"POST /v1/messages HTTP/1.1\r\nHost: 127.0.0.1:3128\r\nAuthorization: Bearer tok\r\nContent-Length: 17\r\n\r\n{\"mode\":\"broken\"}",
        );
        assert!(
            !broken.ends_with(b"0\r\n\r\n"),
            "broken answer must not carry a final chunk: {:?}",
            String::from_utf8_lossy(&broken)
        );

        let mut h = UnixStream::connect(proxy.socket_path()).unwrap();
        h.write_all(
            b"POST /v1/messages HTTP/1.1\r\nHost: 127.0.0.1:3128\r\nAuthorization: Bearer tok\r\nContent-Length: 17\r\n\r\n{\"mode\":\"hangup\"}",
        )
        .unwrap();
        let mut hold_buf = Vec::new();
        while !String::from_utf8_lossy(&hold_buf).contains("data: hold\n") {
            let n = h.read(&mut buf).unwrap();
            assert!(n > 0);
            hold_buf.extend_from_slice(&buf[..n]);
        }
        assert_eq!(
            hangup_observed_rx.try_recv(),
            Err(mpsc::TryRecvError::Empty),
            "upstream must remain open while client is still connected"
        );
        drop(h);
        hangup_observed_rx
            .recv()
            .expect("client hangup must terminate curl");
    }

    #[test]
    fn prestart_renewal_runs_only_within_ten_minutes_and_failure_keeps_start_going() {
        let temp = tempfile::tempdir().unwrap();
        let now_ms: u64 = 1_700_000_000_000;

        let claude_dir = temp.path().join("claude");
        std::fs::create_dir(&claude_dir).unwrap();
        let eleven_min = now_ms + 11 * 60 * 1000;
        seeddesk_atomic_file::write(
            claude_dir.join(".credentials.json"),
            format!(r#"{{"claudeAiOauth":{{"accessToken":"a1","expiresAt":{eleven_min}}}}}"#),
        )
        .unwrap();
        let mut calls = 0;
        assert!(!maybe_renew_quarantine_claude_with(
            &claude_dir,
            now_ms,
            || {
                calls += 1;
                Ok(())
            }
        ));
        assert_eq!(calls, 0);

        let nine_min = now_ms + 9 * 60 * 1000;
        seeddesk_atomic_file::write(
            claude_dir.join(".credentials.json"),
            format!(r#"{{"claudeAiOauth":{{"accessToken":"a1","expiresAt":{nine_min}}}}}"#),
        )
        .unwrap();
        assert!(maybe_renew_quarantine_claude_with(
            &claude_dir,
            now_ms,
            || {
                calls += 1;
                anyhow::bail!("simulated renewal failure");
            }
        ));
        assert_eq!(calls, 1);

        let codex_dir = temp.path().join("codex");
        std::fs::create_dir(&codex_dir).unwrap();
        let jwt_fresh = fake_jwt_with_exp(now_ms / 1000 + 11 * 60);
        seeddesk_atomic_file::write(
            codex_dir.join("auth.json"),
            format!(r#"{{"tokens":{{"access_token":"{jwt_fresh}","account_id":"acct-1"}}}}"#),
        )
        .unwrap();
        let mut codex_calls = 0;
        assert!(!maybe_renew_quarantine_codex_with(
            &codex_dir,
            now_ms,
            || {
                codex_calls += 1;
                Ok(())
            }
        ));
        assert_eq!(codex_calls, 0);

        let jwt_expiring = fake_jwt_with_exp(now_ms / 1000 + 5 * 60);
        seeddesk_atomic_file::write(
            codex_dir.join("auth.json"),
            format!(r#"{{"tokens":{{"access_token":"{jwt_expiring}","account_id":"acct-1"}}}}"#),
        )
        .unwrap();
        assert!(maybe_renew_quarantine_codex_with(
            &codex_dir,
            now_ms,
            || {
                codex_calls += 1;
                anyhow::bail!("simulated codex renewal failure");
            }
        ));
        assert_eq!(codex_calls, 1);
    }
}
