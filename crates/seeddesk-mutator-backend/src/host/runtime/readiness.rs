//! Readiness and actual deadlines of the serial chat owner.
use super::*;
use seeddesk_wait::Bound;
use std::time::Instant;

impl ChatHostRuntime {
    /// An idle, historical chat has no deadline. Deadlines belong to the
    /// operation whose state is tested here, and disappear with that state.
    pub fn next_deadline(&self) -> Option<Instant> {
        let now = seeddesk_core::clock::behaviour();
        let mut deadlines = Vec::new();
        deadlines.extend(self.suspension.retry_deadline());
        deadlines.extend(self.timed_park_deadline());
        deadlines.extend(self.release_check_fallback_deadline());
        if !self.host.session.workspace.app_worktrees.is_empty()
            && self.host.session.runner.is_some()
        {
            deadlines.extend(self.asset_repository_list.deadline());
        }
        if let Some(recorder) = &self.core.recorder {
            deadlines.extend(recorder.sync_deadline());
        }
        if self.transcript_durability_frozen {
            deadlines.extend(self.transcript_recovery_retry.next_attempt);
        }
        deadlines.extend(self.owner_release_retry.next_attempt);
        if let Some(runner) = &self.host.session.runner {
            if !runner.pending.is_empty() && runner.delivery_in_flight.is_none() {
                deadlines.extend(self.host.session.provider_admission_retry.next_attempt);
            }
            if runner.pending_event.is_some()
                || runner
                    .delivery_in_flight
                    .as_ref()
                    .is_some_and(|delivery| delivery.writer_written && delivery.provider_evidence)
                || (!runner.session_recorded && runner.session_problem_reported)
            {
                // A retained event or proved delivery survives a failed
                // durable commit. Its recovery must not need more output.
                deadlines.push(now + Duration::from_secs(1));
            }
        }
        if self.provider_queue_recovery_needed {
            if let Some(next) = self.provider_recovery_retry.next_attempt {
                deadlines.push(next);
            } else if !self.provider_parked()
                && self
                    .host
                    .session
                    .runner
                    .as_ref()
                    .is_none_or(|runner| runner.stream_ended)
            {
                // A handover saved after this tick's recovery pass must start
                // without depending on a window or a provider to wake us.
                deadlines.push(now);
            }
        }
        if self.refresh_before_dispatch && self.workspace_observation_pending.is_none() {
            // A running provider's completion, not a timer, clears its
            // workspace barrier. Failed starts retain their bounded retry.
            if !crate::agent_is_working(
                &self.core.status,
                self.core.background_tasks,
                self.core.live_subordinate_agents,
            ) {
                deadlines.push(self.next_workspace_refresh);
            }
        }
        if self.core.usage_limit.is_some() {
            deadlines.push(self.next_usage_limit_check);
        }
        if self
            .host
            .session
            .candidate
            .as_ref()
            .is_some_and(crate::candidate_claims_active_preview)
            && self.preview_probe_pending.is_none()
        {
            deadlines.push(self.next_preview_liveness_check);
        }
        if self.host.session.build_broker.build_in_progress() {
            // Elapsed-time and progress presentation while a gate is active.
            deadlines.push(self.flake_gate_polled + Duration::from_secs(1));
        }
        if let Some(retry) = self.flake_replan.retry_at() {
            // A Flake Gate plan SDScheduler could not make is asked again.
            deadlines.push(retry.max(self.flake_gate_polled + Duration::from_secs(1)));
        }
        if !self.subagent_limit_observation_blocked()
            && (self.host.session.subagent_handoff.is_some()
                || self.host.session.subagent_limit_retry)
        {
            deadlines.push(self.host.session.next_subagent_limit_poll);
        }
        if self.children_retry
            && self.shutdown_requested_at.is_none()
            && !self.transcript_durability_frozen
        {
            deadlines.push(self.next_children_poll);
        }
        deadlines.extend(
            self.host
                .session
                .build_broker
                .vm_gateway()
                .window_control
                .deadline(),
        );
        if let Some(quiescence) = &self.background_quiescence {
            let due = quiescence.grace_from + BACKGROUND_TASK_QUIESCENCE_GRACE;
            if !self.background_tasks_overdue() || self.last_tick_started < due {
                deadlines.push(due);
            }
        }
        if let Some(runner) = &self.host.session.runner {
            if runner.termination_started() {
                // Escaped output-pipe holders have no reliable lifecycle
                // subscription. This scan exists only during fenced teardown.
                deadlines.push(now + Duration::from_millis(500));
            } else if !self.core.questions.blocks_watchdog()
                && !self.provider_parked()
                && self.pending_diagnostic.is_none()
                && self.pending_prepared_chat.is_none()
                && matches!(
                    self.core.status,
                    crate::ChatStatus::Waiting
                        | crate::ChatStatus::Streaming
                        | crate::ChatStatus::TransportProblem(_)
                )
            {
                if let Some(activity) = runner.last_turn_activity_at {
                    deadlines.push(activity + crate::AGENT_RESPONSE_STALL_TIMEOUT);
                }
            }
        }
        if let Some(pending) = self.suspension.pending_landing() {
            let due = pending.asked_at + super::landing_wait::LANDING_REPORT_WAIT;
            if self.last_tick_started < due {
                deadlines.push(due);
            }
        }
        if let Some(started) = self.shutdown_requested_at {
            let grace = started + Duration::from_millis(250);
            if self.last_tick_started < grace {
                deadlines.push(grace);
            }
        }
        if self.automatic_sync_requested && self.automatic_sync_pending.is_none() {
            deadlines.push(self.next_automatic_sync_attempt);
        }
        deadlines.extend(self.keep_going_retry_at());
        deadlines.extend(self.question_rest.values().filter_map(|rest| {
            rest.since
                .map(|since| since + crate::question_routing::QUESTION_REST_SETTLES_AFTER)
        }));
        if self.prepared_chat_problem.is_some()
            || self.diagnostic_problem.is_some()
            || self.question_routing_problem.is_some()
            || self.suspension.recovery_problem().is_some()
        {
            deadlines.push(now + Duration::from_secs(1));
        }
        // A deadline already due when owner work started can remain owned
        // while its fallible transition waits for recovery. Pace that retry,
        // preserving deadlines that expired during work or wait admission.
        deadlines
            .into_iter()
            .map(|due| {
                if due <= self.last_tick_started {
                    now + Duration::from_secs(1)
                } else {
                    due
                }
            })
            .min()
    }
}

pub(super) struct Deadline {
    bounds: Vec<seeddesk_core::clock::Until>,
    expiries: Vec<(Option<seeddesk_core::clock::Watchdog>, u64)>,
    clock_signal: seeddesk_core::clock::Until,
}
impl Deadline {
    pub(super) fn for_runtime(runtime: &ChatHostRuntime) -> Self {
        let mut bounds = runtime
            .next_deadline()
            .map(seeddesk_core::clock::behaviour_until)
            .into_iter()
            .collect::<Vec<_>>();
        for due in runtime
            .suspension
            .landing()
            .and_then(|wait| wait.finish_by)
            .into_iter()
            .chain(runtime.suspension.restart().and_then(|wait| wait.finish_by))
            .chain(
                runtime
                    .suspension
                    .release_check()
                    .and_then(|wait| wait.finish_by),
            )
            .chain(runtime.suspension.gate().and_then(|wait| wait.finish_by))
        {
            // An expired deadline is precisely what must wake a still-live
            // turn. Only observed rest/termination retires its timer: testing
            // expiry here lost a clock move between tick and wait admission.
            if !runtime.parked_turn_is_over(None) {
                bounds.push(super::parked_turn::PARKED_TURN.until(due));
            }
        }
        let mut expiries = Vec::new();
        bounds.extend(runtime.fleet_deadline());
        for expires in runtime
            .handover_preparation
            .as_ref()
            .map(|p| p.deadline_unix_ms)
            .into_iter()
            .chain(
                runtime
                    .retarget_preparation
                    .as_ref()
                    .map(|p| p.deadline_unix_ms),
            )
        {
            // An expired preparation is fenced by process exit; it no longer
            // owns a repeated zero-time deadline while teardown is pending.
            if expires > runtime.last_tick_wall_unix_ms {
                expiries.push((Some(crate::host::wire::REQUEST_LIFETIME), expires));
            }
        }
        if let Some(pending) = &runtime.pending_diagnostic {
            if runtime.diagnostic_call_is_still_waiting() {
                if let Some(durable) = &pending.durable {
                    expiries.push((None, durable.wait_deadline_unix_ms));
                }
            }
            if let Some(sent) = pending.live_outcome_sent_at {
                bounds.push(DIAGNOSTIC_LIVE_OUTCOME.until(sent + DIAGNOSTIC_LIVE_OUTCOME_GRACE));
            }
        }
        if let Some(pending) = &runtime.pending_prepared_chat {
            if runtime.prepared_chat_call_is_still_waiting() {
                expiries.push((None, pending.durable.wait_deadline_unix_ms));
            }
            if let Some(sent) = pending.live_outcome_sent_at {
                bounds
                    .push(PREPARE_CHAT_LIVE_OUTCOME.until(sent + PREPARE_CHAT_LIVE_OUTCOME_GRACE));
            }
        }
        Self {
            bounds,
            expiries,
            clock_signal: seeddesk_core::clock::behaviour_until(seeddesk_core::clock::behaviour()),
        }
    }
}
impl Bound for Deadline {
    fn remaining(&self) -> Option<Duration> {
        let mut remaining = Duration::MAX;
        for bound in &self.bounds {
            remaining = remaining.min(bound.remaining()?);
        }
        for (clock, expiry) in &self.expiries {
            let now = clock.map_or_else(crate::now_unix_ms, |clock| clock.wall_unix_millis());
            if now >= *expiry {
                return None;
            }
            remaining = remaining.min(Duration::from_millis(expiry - now));
        }
        Some(remaining)
    }
    fn moved(&self) -> Option<&seeddesk_wait::Wake> {
        self.clock_signal.moved()
    }
}

pub(super) fn workspace_paths(runtime: &ChatHostRuntime) -> Vec<std::path::PathBuf> {
    let workspace = &runtime.host.session.workspace;
    let mut paths = vec![
        workspace.common_git_directory.join("packed-refs"),
        workspace
            .common_git_directory
            .join("refs/heads")
            .join(&workspace.branch),
        workspace
            .common_git_directory
            .join("refs/heads")
            .join(&workspace.base_branch),
        workspace.private_git_directory.join("HEAD"),
        workspace.private_git_directory.join("index"),
        workspace.build_proof_path.clone(),
    ];
    if runtime.suspension.restart().is_some() {
        if let Ok(directory) = runtime.restart_performance_directory() {
            paths.push(directory.join(crate::gate::PERFORMANCE_SNAPSHOT_NAME));
        }
    }
    for app in &workspace.app_worktrees {
        paths.extend([
            app.clone.join(".git/packed-refs"),
            app.clone.join(".git/refs/heads").join(&workspace.branch),
            app.clone.join(".git/refs/heads").join(&app.base_branch),
            app.private_git_directory.join("HEAD"),
            app.private_git_directory.join("index"),
        ]);
    }
    paths
}

/// Inherited coordinator authority changes when any ancestor changes its
/// setting. Retain this bounded dependency set instead of scanning the store
/// or waiting for an unrelated provider event to discover revocation.
pub(super) fn role_inputs(
    store: &ChatStore,
    identity: &str,
) -> Result<std::collections::BTreeSet<String>> {
    let mut inputs = std::collections::BTreeSet::from([identity.to_owned()]);
    let mut current = identity.to_owned();
    for _ in 0..crate::coordination::MAX_COORDINATOR_DEPTH {
        let Some(child) = store.read_child_setting(&current)? else {
            break;
        };
        if !inputs.insert(child.parent.clone()) {
            break;
        }
        current = child.parent;
    }
    Ok(inputs)
}

/// Cache a bounded set of relationship inputs. Larger families
/// classify uncached metadata by its durable parent; relationship removals
/// invalidate them conservatively. No child is ignored to bound this cache.
pub(super) fn child_inputs(
    store: &ChatStore,
    identity: &str,
) -> Result<(std::collections::BTreeSet<String>, bool)> {
    let children = store.coordinator_children(identity)?;
    const MAX_CACHED_COORDINATOR_CHILDREN: usize = 4_096;
    let oversized = children.len() > MAX_CACHED_COORDINATOR_CHILDREN;
    Ok((
        children
            .into_iter()
            .take(MAX_CACHED_COORDINATOR_CHILDREN)
            .collect(),
        oversized,
    ))
}

/// Exact retained inputs, excluding transcript text and elapsed presentation.
#[derive(PartialEq)]
struct ActiveGateProjection {
    attempt_id: String,
    authoritative: bool,
    queued: bool,
    flake_gate: bool,
    diagnostic: Option<crate::RunningDiagnosticWire>,
}

#[derive(PartialEq)]
pub struct Projection {
    head: String,
    dirty: bool,
    apps: Vec<(String, String)>,
    build: u64,
    broker: Option<u64>,
    build_in_progress: bool,
    active_gate: Option<ActiveGateProjection>,
    candidate: Option<(String, bool, bool)>,
    workspace_refresh_pending: bool,
    vm: Option<crate::VmStatusWire>,
    window_control: Option<seeddesk_core::window_access::WindowSessionStatus>,
    questions: Vec<(String, crate::questions::QuestionState, bool)>,
    landing_wait: Option<crate::landing_wait::LandingWaitWire>,
    restart_wait: Option<(Option<String>, bool, Option<u64>)>,
    release_check_wait: Option<crate::release_check_wait::ReleaseCheckWaitWire>,
    background: (usize, usize),
    background_overdue: bool,
    spend: crate::ChatSpend,
    flake_gate: Option<crate::FlakeGateWire>,
    pi_models: Option<crate::ChatHostPiModelsWire>,
}
impl Projection {
    pub(super) fn active_gate_changed(&self, other: &Self) -> bool {
        self.build_in_progress != other.build_in_progress || self.active_gate != other.active_gate
    }

    pub(super) fn of(runtime: &ChatHostRuntime) -> Self {
        let session = &runtime.host.session;
        let broker = session
            .build_broker
            .build_state
            .lock()
            .ok()
            .map(|state| state.revision);
        let build_in_progress = session.build_broker.build_in_progress();
        let active_gate = session
            .build_broker
            .active_gate()
            .map(|gate| ActiveGateProjection {
                attempt_id: gate.attempt_id,
                authoritative: gate.preview.is_some(),
                queued: gate.queued,
                flake_gate: gate.flake_gate,
                diagnostic: gate
                    .diagnostic
                    .as_ref()
                    .and_then(crate::RunningDiagnosticWire::of),
            });
        Self {
            head: session.workspace_assessment.head_oid.clone(),
            dirty: session.workspace_assessment.uncommitted(),
            apps: session.workspace_assessment.app_heads(),
            build: session.build_state_revision,
            broker,
            build_in_progress,
            active_gate,
            candidate: session.candidate.as_ref().map(|candidate| {
                (
                    candidate.revision_oid.clone(),
                    candidate.approved,
                    crate::candidate_claims_active_preview(candidate),
                )
            }),
            // A parked provider does not fence incoming messages, but the
            // final workspace refresh still withholds its merge offers.
            workspace_refresh_pending: runtime.refresh_before_dispatch,
            vm: runtime.vm_status_wire(),
            landing_wait: runtime.landing_wait_wire(),
            restart_wait: runtime.suspension.restart().map(|wait| {
                (
                    wait.durable.commit.clone(),
                    wait.parked(),
                    wait.durable
                        .timer
                        .as_ref()
                        .map(|timer| timer.deadline_unix_ms),
                )
            }),
            release_check_wait: runtime.release_check_wait_wire(),
            window_control: session.build_broker.vm_gateway().window_control.state(),
            questions: runtime
                .core
                .questions
                .cards
                .iter()
                .map(|card| {
                    (
                        card.key.clone(),
                        card.state.clone(),
                        card.waits_for_person(),
                    )
                })
                .collect(),
            background: (
                runtime.core.background_tasks,
                runtime.core.live_subordinate_agents,
            ),
            background_overdue: runtime.background_tasks_overdue(),
            spend: runtime.core.spend.clone(),
            // Readings that move with the clock alone are no news to publish.
            flake_gate: runtime
                .flake_gate
                .as_ref()
                .map(super::flake_gate::reported_progress),
            pi_models: runtime.pi_models_wire(),
        }
    }
}
