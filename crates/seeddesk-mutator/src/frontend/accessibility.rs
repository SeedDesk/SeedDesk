//! Builds one hit-test inventory for AT-SPI (`seeddesk_ui::accessibility`) and the keyboard ring,
//! which Tab walks control by control and F6 landmark by landmark (cards take Tab, never focus
//! automatically; non-Escape keys exit and propagate). Granting buttons require holding Enter for
//! 1s after landing on them so reflex or pre-held keys never grant.

use super::*;
use crate::fill_rect;
use crate::themed;
use seeddesk_core::widget_inspection::{
    WidgetInteractionState, WidgetInventoryNode, WidgetNode, WidgetValue,
};
use seeddesk_ui::accessibility as engine;
use seeddesk_ui::appearance::Ink;

const MAX_PROBES: usize = 2048;
const GRANT_HOLD: Duration = Duration::from_secs(1);
const READER_REFRESH: Duration = Duration::from_millis(250);
/// The width of the ring's outline, and the height of a hold's bar.
const RING_PIXELS: i32 = 2;
fn ring_color() -> Color {
    themed(|palette| palette.window.focus_ring)
}
const READER_APPLICATION: &str = "Mutator";
/// Must stay under the engine's 256 KiB limit or the whole description is rejected.
const READER_BYTES: usize = 240 * 1024;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ReachableControl {
    pub(crate) target: ClickTarget,
    pub(crate) area: Area,
    pub(crate) label: String,
    pub(crate) on_card: bool,
}

/// Everything the window shows as a screen reader reads it, and the
/// controls among it in the order the ring walks them.
#[derive(Clone, Debug, Default)]
pub(crate) struct WindowInventory {
    pub(crate) nodes: Vec<WidgetInventoryNode>,
    pub(crate) complete: bool,
    pub(crate) controls: Vec<ReachableControl>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct KeyRing {
    pub(crate) index: usize,
    pub(crate) control: Option<ReachableControl>,
    pub(crate) hold: Option<Instant>,
    hold_identity: Option<GrantHoldIdentity>,
    /// How much of the hold has passed, as the window's loop last saw it,
    /// so that planning a frame and painting it draw the same bar.
    pub(crate) filled: f64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct GrantHoldIdentity {
    chat: Option<String>,
    consent: Option<GrantConsentIdentity>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum GrantConsentIdentity {
    Header(Box<super::consent::HeaderDecisions>),
    Repository(Box<crate::quarantine::ApproveExternalAssetRepoCommitRequest>),
    PreparedChat(PreparedChatConsentIdentity),
    Diagnostic(DiagnosticConsentIdentity),
    Soak(SoakConsentIdentity),
    ManagerAction(Option<super::manager_operations::ManagerAction>),
}

pub(crate) struct ScreenReader {
    session: engine::Session,
    described: Option<Instant>,
    changed: bool,
    fingerprint: Option<u64>,
    /// The activation that description was made in. A reader that goes and
    /// comes back starts another, which has been told nothing yet.
    activation_epoch: Option<u64>,
}

impl ScreenReader {
    /// Join the accessibility bus through the login session's bus, the way
    /// the desktop's shell does; a session without one has no reader.
    pub(crate) fn start() -> Option<Self> {
        // SAFETY: getuid always succeeds.
        let uid = unsafe { libc::getuid() };
        let login_bus = PathBuf::from(format!("/run/user/{uid}/bus"));
        if !login_bus.exists() {
            return None;
        }
        Some(Self {
            session: engine::Session::start(
                READER_APPLICATION,
                engine::Discovery::SessionBus(login_bus),
                seeddesk_accessibility_bus::Transport::new(uid),
                Arc::new(crate::events::notify),
            ),
            described: None,
            changed: true,
            fingerprint: None,
            activation_epoch: None,
        })
    }

    /// A presence with no bus behind it, whose wish for access a test sets
    /// through [`Self::session`].
    #[cfg(test)]
    pub(super) fn detached() -> Self {
        Self {
            session: engine::Session::detached(),
            described: None,
            changed: true,
            fingerprint: None,
            activation_epoch: None,
        }
    }

    #[cfg(test)]
    pub(super) fn session(&self) -> &engine::Session {
        &self.session
    }
}

pub(crate) fn grants(target: ClickTarget) -> bool {
    matches!(
        target,
        ClickTarget::RestartSeedDesk
            | ClickTarget::QuarantineApprove
            | ClickTarget::ShareDiagnostic
            | ClickTarget::StartSoak
            | ClickTarget::ConfirmFlakeSignOff
            | ClickTarget::CreatePreparedChat
            | ClickTarget::TakeoverControl(TakeoverAction::Allow | TakeoverAction::Resume)
            | ClickTarget::ConfirmArchive
            | ClickTarget::AllowPathWriting
            | ClickTarget::AcceptUnexpectedRepair
            | ClickTarget::ApproveDependencyRelease(_)
            | ClickTarget::DeclineDependencyLanding
            | ClickTarget::Candidate(
                CandidateAction::Try
                    | CandidateAction::Approve
                    | CandidateAction::MergeDocumentation
                    | CandidateAction::MergeUnreviewed
                    | CandidateAction::MergeSubmitted
                    | CandidateAction::UseAsMergeRepair
            )
    )
}

/// Which actions require a presented decision card. The chat header's
/// controls and the local archive confirmation have separate paths.
pub(crate) fn answers_a_marked_card(target: ClickTarget) -> bool {
    match target {
        ClickTarget::RestartSeedDesk | ClickTarget::ConfirmArchive | ClickTarget::Candidate(_) => {
            false
        }
        other => grants(other),
    }
}

pub(crate) fn is_card_control(target: ClickTarget) -> bool {
    matches!(
        target,
        ClickTarget::ConfirmArchive
            | ClickTarget::AllowPathWriting
            | ClickTarget::DeclineWindowQuestion
            | ClickTarget::ReviewDiagnostic
            | ClickTarget::ShareDiagnostic
            | ClickTarget::DenyDiagnostic
            | ClickTarget::StartSoak
            | ClickTarget::DenySoak
            | ClickTarget::ConfirmFlakeSignOff
            | ClickTarget::CancelFlakeSignOff
            | ClickTarget::CreatePreparedChat
            | ClickTarget::CancelPreparedChat
            | ClickTarget::TakeoverControl(_)
    )
}

/// The parts of the window F6 goes between, where Tab and the arrows go from
/// one control to the next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Landmark {
    Sidebar,
    Header,
    Main,
    Composer,
}

impl Landmark {
    pub(crate) const ORDER: [Self; 4] = [Self::Sidebar, Self::Header, Self::Main, Self::Composer];
}

/// The landmark a control belongs to wherever it stands: a short window
/// scrolls its header with the page, and a narrow one puts the header's
/// controls in a panel. `None` leaves it to the side of the window it is on.
fn landmark_of_target(target: ClickTarget) -> Option<Landmark> {
    match target {
        ClickTarget::WindowControl(_)
        | ClickTarget::AttentionBadge
        | ClickTarget::RestartSeedDesk
        | ClickTarget::BlockedRestart
        | ClickTarget::OpenFlakeGate
        | ClickTarget::OpenWorktree
        | ClickTarget::HeaderActions
        | ClickTarget::PointAtWidget
        | ClickTarget::StopAgent
        | ClickTarget::TakeOver
        | ClickTarget::OpenChangedFiles
        | ClickTarget::VmControl
        | ClickTarget::WatchVm
        | ClickTarget::ChatSettings
        | ClickTarget::Candidate(_)
        | ClickTarget::BlockedTry
        | ClickTarget::CandidateAdvisory => Some(Landmark::Header),
        ClickTarget::MessageField | ClickTarget::MessageFieldEdge | ClickTarget::HandTurn(_) => {
            Some(Landmark::Composer)
        }
        _ => None,
    }
}

/// The roles a press does something on, which the ring stops at: not the
/// shade around a card, a pane's text or a card's own body.
fn is_control_role(role: &str) -> bool {
    matches!(
        role,
        "button"
            | "menu_item"
            | "list_item"
            | "checkbox"
            | "link"
            | "text_field"
            | "field"
            | "slider"
            | "window_control"
    )
}

/// The box a described region covers, in logical pixels.
fn region_area(region: &seeddesk_core::widget_inspection::WidgetRegion) -> Option<Area> {
    let unit = i64::from(seeddesk_core::desktop_protocol::SCENE_UNITS_PER_PIXEL);
    let spans = region.spans.iter().filter(|span| span.coverage > 0);
    let (mut left, mut top, mut right, mut bottom) = (i64::MAX, i64::MAX, i64::MIN, i64::MIN);
    for span in spans {
        let rectangle = span.rectangle;
        left = left.min(i64::from(rectangle.x));
        top = top.min(i64::from(rectangle.y));
        right = right.max(i64::from(rectangle.x) + i64::from(rectangle.width));
        bottom = bottom.max(i64::from(rectangle.y) + i64::from(rectangle.height));
    }
    (left < right && top < bottom).then(|| Area {
        x: i32::try_from(left / unit).unwrap_or(0),
        y: i32::try_from(top / unit).unwrap_or(0),
        width: i32::try_from((right - left) / unit).unwrap_or(0).max(1),
        height: i32::try_from((bottom - top) / unit).unwrap_or(0).max(1),
    })
}

fn centre(area: Area) -> (f64, f64) {
    (
        f64::from(area.x) + f64::from(area.width) / 2.0,
        f64::from(area.y) + f64::from(area.height) / 2.0,
    )
}

impl Mutator {
    pub(crate) fn window_inventory(&self) -> WindowInventory {
        let _appearance = self.card_appearance();
        self.frame_plan()
            .map_or_else(WindowInventory::default, |plan| self.inventory_of(&plan))
    }

    /// Encodes the UI inventory for `seeddeskctl ui-inventory`, window control, and footage
    /// sidecars; returns `None` if even empty fails. Truncation keeps actionable controls first
    /// (`shortened_inventory`), marks incomplete, and logs a diagnostic line so omissions are never
    /// silent.
    pub(crate) fn widget_inventory_payload(&self, max_nodes: usize) -> Option<String> {
        use seeddesk_core::widget_inspection::{
            validate_widget_inventory_payload, WidgetInventoryPayload, MAX_WIDGET_INVENTORY_NODES,
        };
        let inventory = self.window_inventory();
        let total = inventory.nodes.len();
        let mut kept = total.min(max_nodes).min(MAX_WIDGET_INVENTORY_NODES);
        let mut refused = None;
        loop {
            let payload = WidgetInventoryPayload {
                authentication: None,
                build_id: crate::build_id().to_owned(),
                nodes_total: inventory.complete.then_some(total),
                nodes_complete: inventory.complete && kept == total,
                nodes: shortened_inventory(&inventory.nodes, kept),
            };
            match validate_widget_inventory_payload(&payload) {
                Ok(()) => {
                    if kept < total {
                        let reason = refused.as_ref().map_or_else(
                            || format!("asked_for={max_nodes} limit={MAX_WIDGET_INVENTORY_NODES}"),
                            |error| format!("error={}", crate::diagnostic_detail(error)),
                        );
                        let _ = crate::diagnostic_line(format!(
                            "mutator_widget_inventory_shortened kept={} total={total} {reason}\n",
                            payload.nodes.len()
                        ));
                    }
                    return serde_json::to_string(&payload).ok();
                }
                Err(error) if kept > 0 => {
                    refused.get_or_insert(error);
                    kept /= 2;
                }
                Err(error) => {
                    let _ = crate::diagnostic_line(format!(
                        "mutator_widget_inventory_rejected error={}\n",
                        crate::diagnostic_detail(&error)
                    ));
                    return None;
                }
            }
        }
    }

    /// Plans every drawn region without rasterizing, using `Mutator::reader_planning` to freeze the
    /// thinking indicator and caret.
    pub(super) fn frame_plan(&self) -> Option<FramePlan> {
        let layout = mutator_frame_layout(self.width, self.height, self.scale).ok()?;
        let mut plan = FramePlan::default();
        {
            let mut canvas = Canvas::planning(layout.width, layout.height, self.scale, &mut plan);
            let planning = self.reader_planning.replace(true);
            self.paint_frame_calls(&mut canvas, now_unix_ms());
            self.reader_planning.set(planning);
        }
        Some(plan)
    }

    fn inventory_of(&self, plan: &FramePlan) -> WindowInventory {
        // Every place asked below measures the conversation from where the
        // open chat's plan card ends: the card is built once for all of them,
        // not once for each of the hundreds of places a frame draws.
        let _card = self.hold_plan_card();
        let scale = f64::from(self.scale);
        let (width, height) = (f64::from(self.width), f64::from(self.height));
        let mut centres = plan
            .bounds()
            .filter(|bounds| bounds.right > bounds.left && bounds.bottom > bounds.top)
            .map(|bounds| {
                (
                    f64::from(bounds.left + bounds.right) / 2.0 / scale,
                    f64::from(bounds.top + bounds.bottom) / 2.0 / scale,
                )
            })
            .filter(|(x, y)| (0.0..width).contains(x) && (0.0..height).contains(y))
            .collect::<Vec<_>>();
        // Every painted error piece is a reading of its own. A line's
        // single paint-bound centre would otherwise miss its other pieces.
        let page_top = self.settings_page_top();
        centres.extend(
            self.backup_opening_error_pieces()
                .into_iter()
                .filter_map(|(area, _)| {
                    let top = area.y.max(page_top);
                    let bottom = (area.y + area.height).min(self.height as i32);
                    (bottom > top).then(|| {
                        (
                            f64::from(area.x) + f64::from(area.width) / 2.0,
                            f64::from(top + bottom) / 2.0,
                        )
                    })
                }),
        );
        // Deduplicates probes within a 4px+ grid, coarsening the grid instead of truncating so all
        // window regions remain covered under `MAX_PROBES`.
        let mut cell = 4.0;
        let points = loop {
            let mut asked = BTreeSet::new();
            let points = centres
                .iter()
                .copied()
                .filter(|(x, y)| asked.insert(((x / cell) as i64, (y / cell) as i64)))
                .collect::<Vec<_>>();
            if points.len() <= MAX_PROBES {
                break points;
            }
            cell *= 2.0;
        };
        let mut complete = cell <= 4.0;
        let mut nodes = Vec::new();
        let mut identities = BTreeMap::<(Option<usize>, String), usize>::new();
        let mut controls: Vec<ReachableControl> = Vec::new();
        for point in points {
            let (inspection, target) = self.widget_inspection(point);
            let path = inspection.nodes;
            if !insert_path(&path, &mut nodes, &mut identities) {
                complete = false;
            }
            let Some(target) = target else {
                continue;
            };
            let Some(control) = path
                .iter()
                .rev()
                .find(|node| node.interactive && is_control_role(&node.role))
            else {
                continue;
            };
            let Some(area) = region_area(&control.region) else {
                continue;
            };
            if controls.iter().any(|known| known.target == target) {
                continue;
            }
            controls.push(ReachableControl {
                target,
                area,
                label: control.label.clone(),
                on_card: is_card_control(target),
            });
        }
        // A narrow header's compact control says whether its panel is open.
        if let Some(toggle) = controls
            .iter()
            .find(|control| control.target == ClickTarget::HeaderActions)
        {
            let open = self.header_panel_shown();
            for node in &mut nodes {
                if node.interaction.interactive && region_area(&node.region) == Some(toggle.area) {
                    node.interaction.expanded = Some(open);
                }
            }
        }
        // Reading order: the chat list before what it opens, and within
        // each, top to bottom, left to right.
        let sidebar = self.sidebar_width;
        controls.sort_by_key(|control| (control.area.x >= sidebar, control.area.y, control.area.x));
        WindowInventory {
            nodes,
            complete,
            controls,
        }
    }

    pub(super) fn content_surface_controls(&self) -> Vec<ReachableControl> {
        let mut targets = vec![ClickTarget::PointAtWidget];
        if let Some(state) = self.restart_control_state() {
            targets.push(if state.is_actionable() {
                ClickTarget::RestartSeedDesk
            } else {
                ClickTarget::BlockedRestart
            });
        }
        if self.manager_open {
            if self.manager_detail.is_some() {
                targets.push(ClickTarget::CloseManagerEvent);
            } else {
                if !self.manager_card_stands() {
                    // What was asked here is no longer asked.
                } else if self
                    .merge_manager_model
                    .unexpected_repair_decision()
                    .is_some()
                {
                    targets.extend([
                        ClickTarget::ShowUnexpectedRepairDiff,
                        ClickTarget::AcceptUnexpectedRepair,
                        ClickTarget::OpenMergeRepairChat,
                    ]);
                } else if let Some(layout) = self.dependency_card() {
                    if layout.decline.is_some() {
                        targets.push(ClickTarget::DeclineDependencyLanding);
                    }
                    targets.extend(self.dependency_approval_targets());
                } else if self.merge_manager_model.stoppable_validation().is_some() {
                    targets.push(ClickTarget::StopManagerValidation);
                }
                let layout = manager_list_layout(
                    self.sidebar_width,
                    self.width as i32,
                    self.content_page_height() as i32,
                    self.content_top(),
                    self.shown_manager_banner(),
                );
                let shown = self
                    .manager_row_count()
                    .saturating_sub(self.manager_scroll)
                    .min(layout.capacity);
                targets.extend((0..shown).map(ClickTarget::ManagerEvent));
            }
        }
        if self.set_up_provider_area().is_some() {
            targets.push(ClickTarget::SetUpProvider);
        }
        if self.settings_open {
            targets.extend([
                ClickTarget::SettingsGeneralPage,
                ClickTarget::SettingsStoragePage,
                ClickTarget::SettingsProvidersPage,
                ClickTarget::SettingsBackupPage,
                ClickTarget::SettingsServer(crate::ServerControl::Page),
            ]);
            match self.settings.page {
                SettingsPage::General => {
                    targets.extend([
                        ClickTarget::SettingsPathField,
                        ClickTarget::SettingsAddMount,
                        ClickTarget::SettingsCpuTarget,
                        ClickTarget::SettingsCpuTargetDefault,
                    ]);
                    targets.extend(crate::general_targets());
                    targets.extend(
                        (0..self.settings.mounts.len()).map(ClickTarget::SettingsRemoveMount),
                    );
                }
                SettingsPage::Storage => {
                    targets.extend([
                        ClickTarget::SettingsStoragePathField,
                        ClickTarget::SettingsAddStorage,
                    ]);
                    targets.extend(
                        (0..self.settings.worktree_storage.len())
                            .map(ClickTarget::SettingsRemoveStorage),
                    );
                }
                SettingsPage::Backup => {
                    targets.push(ClickTarget::SettingsStartBackup);
                    if matches!(self.settings.backup, BackupStatus::Saved { .. }) {
                        targets.push(ClickTarget::SettingsShowBackup);
                    }
                }
                SettingsPage::Providers => {
                    if let Some((provider, panel)) = self.settings.open_accounts() {
                        if panel.awaits_code() {
                            targets.push(ClickTarget::SettingsAccountCode(provider));
                        }
                        targets.extend(
                            crate::account_actions(&self.settings, provider)
                                .into_iter()
                                .map(|action| ClickTarget::SettingsAccount(provider, action)),
                        );
                        targets.extend(
                            (0..self.settings.accounts.get(provider).accounts.accounts.len())
                                .map(|index| ClickTarget::SettingsAccountName(provider, index)),
                        );
                    } else {
                        if self.settings.git_identity.shown() {
                            targets.extend([
                                ClickTarget::SettingsGitIdentityField(
                                    crate::GitIdentityField::Name,
                                ),
                                ClickTarget::SettingsGitIdentityField(
                                    crate::GitIdentityField::Email,
                                ),
                                ClickTarget::SettingsSaveGitIdentity,
                            ]);
                        }
                        if self.settings.provider_check.is_none() {
                            for backend in Backend::ALL {
                                targets.push(ClickTarget::SettingsProviderPath(backend));
                                targets.push(ClickTarget::SettingsUsagePolling(backend));
                                targets.push(
                                    if self.settings.provider_path_edit == Some(backend) {
                                        ClickTarget::SettingsSaveProviderPath(backend)
                                    } else {
                                        ClickTarget::SettingsProvider(backend)
                                    },
                                );
                            }
                        }
                    }
                }
                SettingsPage::Servers => {
                    use crate::ServerControl as Server;
                    targets.extend([
                        ClickTarget::SettingsServer(Server::AliasField),
                        ClickTarget::SettingsServer(Server::Add),
                    ]);
                    for index in 0..self.settings.servers.rows().len() {
                        targets.extend(
                            [
                                Server::Lower(index),
                                Server::Raise(index),
                                Server::Toggle(index),
                                Server::Folder(index),
                                Server::Remove(index),
                            ]
                            .map(ClickTarget::SettingsServer),
                        );
                        if self.settings.servers.root_command(index).is_some() {
                            targets.push(ClickTarget::SettingsServer(Server::Command(index)));
                            targets.push(ClickTarget::SettingsServer(Server::Copy(index)));
                        }
                    }
                }
            }
        }
        self.fold_header_targets(&mut targets);
        let mut controls = targets
            .into_iter()
            .map(|target| {
                let (label, _, area) = self.widget_target_geometry(
                    target,
                    (0.0, 0.0),
                    self.width as i32,
                    self.height as i32,
                );
                let area = if let ClickTarget::SettingsRemoveMount(index) = target {
                    self.settings_layout_now().absolute_remove_area(index)
                } else {
                    area
                };
                ReachableControl {
                    target,
                    area,
                    label,
                    on_card: false,
                }
            })
            .collect::<Vec<_>>();
        if let Some(layout) = self.chat_search_layout() {
            controls.push(ReachableControl {
                target: ClickTarget::ChatSearch(crate::ChatSearchAction::Field),
                area: layout.field,
                label: crate::localization::text("Search all chats").to_owned(),
                on_card: false,
            });
            controls.extend(layout.controls.into_iter().map(|(action, area, label)| {
                ReachableControl {
                    target: ClickTarget::ChatSearch(action),
                    area,
                    label,
                    on_card: false,
                }
            }));
        }
        if let Some(layout) = self.test_jobs_layout() {
            controls.extend(
                layout
                    .buttons
                    .iter()
                    .map(|(action, area, label)| ReachableControl {
                        target: ClickTarget::TestJobsAction(*action),
                        area: *area,
                        label: label.clone(),
                        on_card: false,
                    }),
            );
        }
        if let Some(layout) = self.wishlist_layout() {
            controls.extend(layout.buttons.into_iter().map(|(action, area, label)| {
                ReachableControl {
                    target: ClickTarget::Wishlist(action),
                    area,
                    label,
                    on_card: false,
                }
            }));
        }
        if let Some(layout) = self.flake_hunt_layout() {
            controls.extend(layout.buttons.into_iter().map(|(action, area, label)| {
                ReachableControl {
                    target: ClickTarget::FlakeHunt(action),
                    area,
                    label,
                    on_card: false,
                }
            }));
        }
        if let Some(layout) = self.release_gate_layout() {
            controls.extend(layout.buttons.into_iter().map(|(action, area, label)| {
                ReachableControl {
                    target: ClickTarget::ReleaseGate(action),
                    area,
                    label,
                    on_card: false,
                }
            }));
        }
        controls
    }

    /// Every release the card offers for approval, the ones scrolled out of
    /// it included.
    fn dependency_approval_targets(&self) -> Vec<ClickTarget> {
        self.merge_manager_model
            .dependency_approval()
            .into_iter()
            .flat_map(|question| question.releases.iter().enumerate())
            .filter(|(_, release)| release.listed)
            .map(|(index, _)| ClickTarget::ApproveDependencyRelease(index))
            .collect()
    }

    /// The window describes the releases it draws; the ring walks the ones
    /// scrolled out of the approval card too, in their own order.
    fn add_scrolled_dependency_approvals(&self, controls: &mut Vec<ReachableControl>) {
        let covered = self.picker.is_some()
            || self.template_dialog.is_some()
            || self.changed_files_open()
            || self.picture_viewer_open();
        if covered
            || self
                .dependency_card()
                .is_none_or(|card| card.furthest() == 0)
        {
            return;
        }
        let is_approval = |control: &ReachableControl| {
            matches!(control.target, ClickTarget::ApproveDependencyRelease(_))
        };
        let at = controls.iter().position(is_approval).unwrap_or_else(|| {
            controls
                .iter()
                .position(|control| control.target == ClickTarget::DeclineDependencyLanding)
                .map_or(controls.len(), |decline| decline + 1)
        });
        controls.retain(|control| !is_approval(control));
        let approvals = self
            .dependency_approval_targets()
            .into_iter()
            .map(|target| {
                let (label, _, area) = self.widget_target_geometry(
                    target,
                    (0.0, 0.0),
                    self.width as i32,
                    self.height as i32,
                );
                ReachableControl {
                    target,
                    area,
                    label,
                    on_card: false,
                }
            })
            .collect::<Vec<_>>();
        controls.splice(at..at, approvals);
    }

    pub(crate) fn reveal_content_surface_control(&mut self, target: ClickTarget) {
        let Some(viewport) = self.content_viewport() else {
            return;
        };
        match target {
            ClickTarget::SettingsProvider(backend)
            | ClickTarget::SettingsProviderPath(backend)
            | ClickTarget::SettingsSaveProviderPath(backend)
            | ClickTarget::SettingsUsagePolling(backend) => {
                self.settings.provider_scroll = Backend::ALL
                    .iter()
                    .position(|item| *item == backend)
                    .unwrap_or(0);
            }
            ClickTarget::SettingsRemoveStorage(index) => {
                let layout = worktree_storage_layout(
                    self.sidebar_width,
                    self.width as i32,
                    self.content_page_height() as i32,
                    self.settings_page_top(),
                );
                self.settings.storage_scroll = index.min(
                    self.settings
                        .worktree_storage
                        .len()
                        .saturating_sub(layout.capacity.max(1)),
                );
            }
            _ => {}
        }
        if matches!(target, ClickTarget::SettingsServer(control) if control != crate::ServerControl::Page)
        {
            let layout = self.servers_layout_now();
            let (_, _, area) = self.widget_target_geometry(
                target,
                (0.0, 0.0),
                self.width as i32,
                self.height as i32,
            );
            let delta = if area.y < layout.viewport.y {
                area.y - layout.viewport.y
            } else {
                (area.y + area.height - layout.viewport.y - layout.viewport.height).max(0)
            };
            self.scroll_servers_by(i64::from(delta));
        }
        if let Some(control) = self
            .ring_controls()
            .into_iter()
            .find(|control| control.target == target)
        {
            let delta = if control.area.y < viewport.viewport.y {
                control.area.y - viewport.viewport.y
            } else {
                (control.area.y + control.area.height
                    - viewport.viewport.y
                    - viewport.viewport.height)
                    .max(0)
            };
            self.scroll_content_surface(delta);
        }
    }

    pub(crate) fn ring_controls(&self) -> Vec<ReachableControl> {
        let _appearance = self.card_appearance();
        let mut controls = self.ring_controls_inside_page();
        if self.content_viewport().is_some() && !self.card_stands() && self.picker.is_none() {
            let surface = self.content_surface_controls();
            controls.retain(|control| !surface.iter().any(|item| item.target == control.target));
            // The page model supplies a stable order. Revealing a later row
            // changes its displayed y, never which control follows it.
            controls.extend(surface);
        }
        self.order_header_panel_ring(&mut controls);
        controls
    }

    fn ring_controls_inside_page(&self) -> Vec<ReachableControl> {
        if let Some(menu) = self.active_chat_settings_menu() {
            let layout = crate::chat_settings_menu_layout(&menu, self.width, self.height);
            return layout
                .pi_model
                .iter()
                // Its open list takes the keys itself, rows scrolled out of
                // the window included (`handle_pi_model_list_key`).
                .map(|section| (ClickTarget::PiModelToggle, section.field))
                .chain(
                    layout
                        .subagent_chips
                        .iter()
                        .map(|&(choice, area)| (ClickTarget::SubagentLimitChoice(choice), area)),
                )
                // The Keep Going section stands under the Subagents choices,
                // so the ring reaches it before the Coordinator section.
                .chain(std::iter::once((
                    ClickTarget::KeepGoingSwitch,
                    layout.keep_going_switch,
                )))
                .chain(
                    layout
                        .change_goal
                        .map(|area| (ClickTarget::ChangeKeepGoingGoal, area)),
                )
                // Files and folders stand under Keep Going in its column.
                .chain(
                    layout
                        .path_rows
                        .iter()
                        .enumerate()
                        .flat_map(|(index, row)| {
                            [
                                (ClickTarget::ChatPathAccess(index), row.access),
                                (ClickTarget::RemoveChatPath(index), row.remove),
                            ]
                        }),
                )
                .chain(std::iter::once((ClickTarget::AddChatPath, layout.add_path)))
                .chain(std::iter::once((
                    ClickTarget::CoordinatorSwitch,
                    layout.switch,
                )))
                .chain(
                    layout
                        .inherit_subagent_limits
                        .map(|area| (ClickTarget::InheritSubagentLimits, area)),
                )
                .chain(
                    layout
                        .model_toggles
                        .iter()
                        .map(|&(choice, area)| (ClickTarget::CoordinatorModel(choice), area)),
                )
                .map(|(target, area)| ReachableControl {
                    target,
                    area,
                    label: self
                        .widget_target_geometry(
                            target,
                            (0.0, 0.0),
                            self.width as i32,
                            self.height as i32,
                        )
                        .0,
                    on_card: true,
                })
                .collect();
        }
        if self.settings_open
            && self.settings.page == SettingsPage::General
            && self.picker.is_none()
            && self.template_dialog.is_none()
            && !self.picture_viewer_open()
        {
            let layout = self.settings_layout_now();
            let mut controls = self.window_inventory().controls;
            controls.retain(|control| {
                !matches!(
                    control.target,
                    ClickTarget::SettingsCpuTarget
                        | ClickTarget::SettingsCpuTargetDefault
                        | ClickTarget::SettingsSwitch(_)
                        | ClickTarget::SettingsStep(..)
                        | ClickTarget::SettingsRemoveMount(_)
                )
            });
            let mut body = crate::settings_tabs_layout(
                self.sidebar_width,
                self.width as i32,
                self.settings_tabs_top(),
            )
            .tabs()
            .into_iter()
            .map(|(page, _, area)| {
                let target = match page {
                    SettingsPage::General => ClickTarget::SettingsGeneralPage,
                    SettingsPage::Storage => ClickTarget::SettingsStoragePage,
                    SettingsPage::Providers => ClickTarget::SettingsProvidersPage,
                    SettingsPage::Backup => ClickTarget::SettingsBackupPage,
                    SettingsPage::Servers => {
                        ClickTarget::SettingsServer(crate::ServerControl::Page)
                    }
                };
                (target, area)
            })
            .collect::<Vec<_>>();
            controls.retain(|control| !body.iter().any(|(target, _)| *target == control.target));
            body.extend([
                (ClickTarget::SettingsCpuTarget, layout.cpu_target),
                (
                    ClickTarget::SettingsCpuTargetDefault,
                    layout.cpu_target_default,
                ),
            ]);
            body.extend(layout.general_controls());
            body.extend((0..self.settings.mounts.len()).map(|index| {
                (
                    ClickTarget::SettingsRemoveMount(index),
                    layout.absolute_remove_area(index),
                )
            }));
            controls.extend(body.into_iter().map(|(target, area)| {
                ReachableControl {
                    target,
                    area,
                    label: self
                        .widget_target_geometry(
                            target,
                            (0.0, 0.0),
                            self.width as i32,
                            self.height as i32,
                        )
                        .0,
                    on_card: false,
                }
            }));
            return controls;
        }
        if self.settings_open
            && self.picker.is_none()
            && self.template_dialog.is_none()
            && !self.picture_viewer_open()
            && !self.card_stands()
        {
            let mut controls = self.window_inventory().controls;
            for (page, label, area) in crate::settings_tabs_layout(
                self.sidebar_width,
                self.width as i32,
                self.settings_tabs_top(),
            )
            .tabs()
            {
                let target = match page {
                    SettingsPage::General => ClickTarget::SettingsGeneralPage,
                    SettingsPage::Storage => ClickTarget::SettingsStoragePage,
                    SettingsPage::Providers => ClickTarget::SettingsProvidersPage,
                    SettingsPage::Backup => ClickTarget::SettingsBackupPage,
                    SettingsPage::Servers => {
                        ClickTarget::SettingsServer(crate::ServerControl::Page)
                    }
                };
                controls.retain(|control| control.target != target);
                controls.push(ReachableControl {
                    target,
                    area,
                    label: label.to_owned(),
                    on_card: false,
                });
            }
            return controls;
        }
        let mut controls = self.window_inventory().controls;
        if self
            .question_viewport()
            .is_some_and(|layout| layout.extra > 0)
        {
            let upper = self.question_upper_controls();
            controls
                .retain(|control| !upper.iter().any(|(target, _, _)| *target == control.target));
            controls.extend(
                upper
                    .into_iter()
                    .map(|(target, area, label)| ReachableControl {
                        target,
                        area,
                        label,
                        on_card: false,
                    }),
            );
            return controls;
        }
        self.add_scrolled_dependency_approvals(&mut controls);
        if self.card_stands() {
            controls
                .into_iter()
                .filter(|control| control.on_card)
                .collect()
        } else {
            controls
        }
    }

    pub(super) fn stand_ring_on(&mut self, controls: &[ReachableControl], index: usize) {
        if controls.is_empty() {
            self.key_ring = None;
        } else {
            let index = index % controls.len();
            let mut control = controls[index].clone();
            if self
                .question_viewport()
                .is_some_and(|layout| layout.extra > 0)
            {
                self.reveal_question_upper_target(control.target);
                if let Some((_, area, _)) = self
                    .question_upper_controls()
                    .into_iter()
                    .find(|(known, _, _)| *known == control.target)
                {
                    control.area = area;
                }
                if let ClickTarget::Question(target) = control.target {
                    control.area = self.question_geometry(target).2;
                }
            }
            if let Some(menu) = self.active_chat_settings_menu() {
                let viewport =
                    crate::chat_settings_menu_layout(&menu, self.width, self.height).viewport;
                let pixels = if control.area.y < viewport.y {
                    control.area.y - viewport.y
                } else {
                    (control.area.y + control.area.height - viewport.y - viewport.height).max(0)
                };
                if pixels != 0 {
                    self.scroll_chat_settings(pixels);
                    if let Some(revealed) = self
                        .ring_controls()
                        .into_iter()
                        .find(|item| item.target == control.target)
                    {
                        control = revealed;
                    }
                }
            }
            if self.settings_open && self.settings.page == SettingsPage::General {
                self.settings.general_path_focused =
                    control.target == ClickTarget::SettingsPathField;
                if matches!(
                    control.target,
                    ClickTarget::SettingsGeneralPage
                        | ClickTarget::SettingsStoragePage
                        | ClickTarget::SettingsProvidersPage
                        | ClickTarget::SettingsBackupPage
                        | ClickTarget::SettingsServer(crate::ServerControl::Page)
                        | ClickTarget::SettingsCpuTarget
                        | ClickTarget::SettingsCpuTargetDefault
                        | ClickTarget::SettingsSwitch(_)
                        | ClickTarget::SettingsStep(..)
                        | ClickTarget::SettingsRemoveMount(_)
                ) {
                    let viewport = self.settings_layout_now().viewport;
                    let pixels = if control.area.y < viewport.y {
                        control.area.y - viewport.y
                    } else {
                        (control.area.y + control.area.height - viewport.y - viewport.height).max(0)
                    };
                    self.scroll_general_settings(pixels);
                    if let Some(revealed) = self
                        .ring_controls()
                        .into_iter()
                        .find(|item| item.target == control.target)
                    {
                        control = revealed;
                    }
                }
            }
            if self.settings_open
                && self.settings.page != SettingsPage::General
                && matches!(
                    control.target,
                    ClickTarget::SettingsGeneralPage
                        | ClickTarget::SettingsStoragePage
                        | ClickTarget::SettingsProvidersPage
                        | ClickTarget::SettingsBackupPage
                        | ClickTarget::SettingsServer(crate::ServerControl::Page)
                )
            {
                let viewport = self.settings_page_layout_now().viewport;
                let pixels = if control.area.y < viewport.y {
                    control.area.y - viewport.y
                } else {
                    (control.area.y + control.area.height - viewport.y - viewport.height).max(0)
                };
                self.scroll_settings_page(pixels);
                if let Some(revealed) = self
                    .ring_controls()
                    .into_iter()
                    .find(|item| item.target == control.target)
                {
                    control = revealed;
                }
            }
            if let ClickTarget::ApproveDependencyRelease(index) = control.target {
                self.reveal_dependency_release(index);
                if let Some(revealed) = self
                    .ring_controls()
                    .into_iter()
                    .find(|item| item.target == control.target)
                {
                    control = revealed;
                }
            }
            if self.content_viewport().is_some() && !control.on_card {
                self.reveal_content_surface_control(control.target);
                if let Some(revealed) = self
                    .ring_controls()
                    .into_iter()
                    .find(|item| item.target == control.target)
                {
                    control = revealed;
                }
            }
            self.key_ring = Some(KeyRing {
                index,
                control: Some(control),
                hold: None,
                hold_identity: None,
                filled: 0.0,
            });
            self.header_panel_follow_ring();
        }
        self.frames.invalidate();
    }

    /// Refresh the cached presentation of the existing stable target after a
    /// locale or appearance relayout. This performs no focus, scroll, key or
    /// granting action and leaves an existing Enter hold and its identity intact.
    pub(super) fn refresh_key_ring_presentation(&mut self) {
        let Some(target) = self
            .key_ring
            .as_ref()
            .and_then(|ring| ring.control.as_ref())
            .map(|control| control.target)
        else {
            return;
        };
        if let Some((index, control)) = self
            .ring_controls()
            .into_iter()
            .enumerate()
            .find(|(_, control)| control.target == target)
        {
            if let Some(ring) = self.key_ring.as_mut() {
                ring.index = index;
                ring.control = Some(control);
            }
        }
    }

    fn end_key_ring(&mut self) {
        if self.key_ring.take().is_some() {
            self.frames.invalidate();
        }
    }

    pub(crate) fn card_stands(&self) -> bool {
        self.active_chat_settings_menu().is_some()
            || self.active_pending_diagnostic().is_some()
            || self.active_pending_soak().is_some()
            || self.pending_flake_sign_off.is_some()
            || self.active_pending_prepared_chat().is_some()
            || self.window_question.is_some()
            || self.window_control_panel_is_open()
    }

    fn landmark_of(&self, control: &ReachableControl) -> Landmark {
        if control.on_card {
            return Landmark::Main;
        }
        landmark_of_target(control.target).unwrap_or({
            if control.area.x < self.sidebar_width {
                Landmark::Sidebar
            } else {
                Landmark::Main
            }
        })
    }

    /// The first control of the landmark after `from`, or before it, going
    /// round past the ones that hold no control. With no landmark to start
    /// from it is the window's first, or its last.
    fn landmark_step(
        &self,
        controls: &[ReachableControl],
        from: Option<Landmark>,
        backwards: bool,
    ) -> usize {
        let count = Landmark::ORDER.len();
        let start = match from.and_then(|from| Landmark::ORDER.iter().position(|at| *at == from)) {
            Some(at) => at,
            None if backwards => 0,
            None => count - 1,
        };
        (1..=count)
            .map(|step| {
                Landmark::ORDER[if backwards {
                    (start + count - step) % count
                } else {
                    (start + step) % count
                }]
            })
            .find_map(|landmark| {
                controls
                    .iter()
                    .position(|control| self.landmark_of(control) == landmark)
            })
            .unwrap_or(0)
    }

    pub(crate) fn handle_key_ring(&mut self, event: &KeyEvent) -> bool {
        let backwards = self.modifiers.shift || event.keysym == Keysym::ISO_Left_Tab;
        let Some(ring) = self.key_ring.clone() else {
            let tab = matches!(event.keysym, Keysym::Tab | Keysym::ISO_Left_Tab);
            if event.keysym == Keysym::F6 || (tab && self.card_stands()) {
                self.held_key = None;
                let controls = self.ring_controls();
                let first = match (event.keysym == Keysym::F6, backwards) {
                    (_, false) => 0,
                    (true, true) => self.landmark_step(&controls, None, true),
                    (false, true) => controls.len().saturating_sub(1),
                };
                self.stand_ring_on(&controls, first);
                return self.key_ring.is_some() || event.keysym == Keysym::F6;
            }
            return false;
        };
        let controls = self.ring_controls();
        let count = controls.len().max(1);
        let stood = ring.control.as_ref().and_then(|stood| {
            controls
                .iter()
                .position(|control| control.target == stood.target)
        });
        let index = stood.unwrap_or(ring.index.min(count - 1));
        if self.modifiers.ctrl || self.modifiers.alt || self.modifiers.logo {
            self.end_key_ring();
            return false;
        }
        self.held_key = None;
        if let Some(stood) = stood.and_then(|stood| controls.get(stood)) {
            if self.header_panel_ring_key(event.keysym, stood.target) {
                return true;
            }
        }
        match event.keysym {
            // A chat's menu is given up before the ring, which goes back to
            // the row the menu belongs to.
            Keysym::Escape if self.chat_menu.is_some() => {
                let chat = self.chat_menu.as_ref().map(|menu| menu.chat.clone());
                self.close_chat_menu();
                if !chat.is_some_and(|chat| self.stand_ring_on_chat(&chat)) {
                    self.end_key_ring();
                }
            }
            Keysym::Escape => self.end_key_ring(),
            Keysym::Tab | Keysym::ISO_Left_Tab if backwards => {
                self.stand_ring_on(&controls, index + count - 1);
            }
            Keysym::F6 => {
                let from = ring
                    .control
                    .as_ref()
                    .map(|control| self.landmark_of(control));
                let landed = self.landmark_step(&controls, from, backwards);
                self.stand_ring_on(&controls, landed);
            }
            Keysym::Tab | Keysym::Right | Keysym::Down => {
                self.stand_ring_on(&controls, index + 1);
            }
            Keysym::Left | Keysym::Up => self.stand_ring_on(&controls, index + count - 1),
            Keysym::Home => self.stand_ring_on(&controls, 0),
            Keysym::End => self.stand_ring_on(&controls, count - 1),
            Keysym::Return | Keysym::KP_Enter | Keysym::space => {
                // The control the ring stood on is gone: show where it
                // stands now, and press nothing.
                let Some(control) = stood.and_then(|stood| controls.get(stood)).cloned() else {
                    self.stand_ring_on(&controls, index);
                    return true;
                };
                if !self.header_allows(control.target) {
                    return true;
                }
                if self.grants_by_key(control.target) {
                    if answers_a_marked_card(control.target) && !self.card_presented() {
                        return true;
                    }
                    // Only Enter, held a whole second, grants.
                    if event.keysym != Keysym::space && ring.hold.is_none() {
                        let hold_identity = Some(self.grant_hold_identity(control.target));
                        self.key_ring = Some(KeyRing {
                            index,
                            control: Some(control),
                            hold: Some(seeddesk_core::clock::behaviour()),
                            hold_identity,
                            filled: 0.0,
                        });
                        self.frames.invalidate();
                    }
                } else {
                    self.press_ring_control(&control);
                }
            }
            _ => {
                self.end_key_ring();
                return false;
            }
        }
        true
    }

    /// Clear header hold on buffer replacement so an offer disappearing and returning cannot
    /// complete an old hold.
    pub(super) fn cancel_header_hold(&mut self) {
        if let Some(ring) = self.key_ring.as_mut() {
            if matches!(
                ring.hold_identity
                    .as_ref()
                    .and_then(|hold| hold.consent.as_ref()),
                Some(GrantConsentIdentity::Header(_))
            ) {
                ring.hold = None;
                ring.hold_identity = None;
                ring.filled = 0.0;
                self.frames.invalidate();
            }
        }
    }

    pub(crate) fn release_key_ring(&mut self, event: &KeyEvent) {
        if matches!(event.keysym, Keysym::Return | Keysym::KP_Enter) {
            if let Some(ring) = self.key_ring.as_mut().filter(|ring| ring.hold.is_some()) {
                ring.hold = None;
                ring.hold_identity = None;
                self.frames.invalidate();
            }
        }
    }

    /// Press the granting button a held Enter has filled, once. Called on
    /// every turn of the window's loop.
    pub(crate) fn settle_key_ring_hold(&mut self) {
        let Some(ring) = self.key_ring.clone() else {
            return;
        };
        let Some(since) = ring.hold else {
            return;
        };
        let same_identity = ring.control.as_ref().is_some_and(|control| {
            ring.hold_identity.as_ref() == Some(&self.grant_hold_identity(control.target))
        });
        if !same_identity {
            self.key_ring = Some(KeyRing {
                hold: None,
                hold_identity: None,
                filled: 0.0,
                ..ring
            });
            self.frames.invalidate();
            return;
        }
        // The bar fills on every frame while it is held.
        self.frames.invalidate();
        let held = seeddesk_core::clock::behaviour_since(since);
        if held < GRANT_HOLD {
            if let Some(ring) = self.key_ring.as_mut() {
                ring.filled = held.as_secs_f64() / GRANT_HOLD.as_secs_f64();
            }
            return;
        }
        let still = self.ring_controls().into_iter().find(|control| {
            Some(&control.target) == ring.control.as_ref().map(|stood| &stood.target)
        });
        self.key_ring = Some(KeyRing {
            hold: None,
            hold_identity: None,
            ..ring
        });
        if let Some(control) = still.filter(|control| self.grants_by_key(control.target)) {
            self.press_ring_control(&control);
        }
    }

    fn grant_hold_identity(&self, target: ClickTarget) -> GrantHoldIdentity {
        let consent = match target {
            ClickTarget::Candidate(_) | ClickTarget::VmControl => {
                self.header_decisions().map(GrantConsentIdentity::Header)
            }
            ClickTarget::QuarantineApprove => self
                .current_review()
                .map(Box::new)
                .map(GrantConsentIdentity::Repository),
            ClickTarget::CreatePreparedChat => self
                .presented_prepared_chat_consent
                .clone()
                .map(GrantConsentIdentity::PreparedChat),
            ClickTarget::ShareDiagnostic => self
                .presented_diagnostic_consent
                .clone()
                .map(GrantConsentIdentity::Diagnostic),
            ClickTarget::StartSoak => self
                .presented_soak_consent
                .clone()
                .map(GrantConsentIdentity::Soak),
            ClickTarget::ApproveDependencyRelease(_) | ClickTarget::DeclineDependencyLanding => {
                Some(GrantConsentIdentity::ManagerAction(
                    self.manager_action(target),
                ))
            }
            _ => None,
        };
        GrantHoldIdentity {
            chat: self.active_entry().map(|entry| entry.identity().to_owned()),
            consent,
        }
    }

    /// Stand the ring on the listed row of the chat `identity` names.
    fn stand_ring_on_chat(&mut self, identity: &str) -> bool {
        let Some(chat) = self.chats.index_of(identity) else {
            return false;
        };
        let controls = self.ring_controls();
        let row = controls
            .iter()
            .position(|control| control.target == ClickTarget::Chat(chat));
        if let Some(row) = row {
            self.stand_ring_on(&controls, row);
        }
        row.is_some()
    }

    fn press_ring_control(&mut self, control: &ReachableControl) {
        let card_stood = self.card_stands();
        let menu_chat = self.chat_menu.as_ref().map(|menu| menu.chat.clone());
        self.handle_pointer_target(centre(control.area), Some(control.target), false);
        // What these open is typed into, so the keyboard goes there.
        if self.rename.is_some() || matches!(control.target, ClickTarget::EditPrepared(_)) {
            self.end_key_ring();
            return;
        }
        // A menu item that closed its menu hands the ring back to the row.
        if self.chat_menu.is_none()
            && self.card_stands() == card_stood
            && menu_chat.is_some_and(|chat| self.stand_ring_on_chat(&chat))
        {
            return;
        }
        let Some(index) = self.key_ring.as_ref().map(|ring| ring.index) else {
            return;
        };
        // The ring stays on the control it pressed while that is still
        // there. A card the press raised is entered on a button that grants
        // nothing: the ring never stands on an approval by itself.
        let controls = self.ring_controls();
        let raised = !card_stood && self.card_stands();
        let index = controls
            .iter()
            .position(|known| known.target == control.target)
            .or_else(|| {
                raised
                    .then(|| {
                        controls
                            .iter()
                            .position(|known| !self.grants_by_key(known.target))
                    })
                    .flatten()
            })
            // A control of a narrow header's panel that put the panel away
            // hands the ring back to the control that opened it.
            .or_else(|| {
                self.is_folding_header_control(control.target)
                    .then(|| {
                        controls
                            .iter()
                            .position(|known| known.target == ClickTarget::HeaderActions)
                    })
                    .flatten()
            })
            .unwrap_or(index);
        self.stand_ring_on(&controls, index);
    }

    pub(crate) fn paint_key_ring(&self, canvas: &mut Canvas<'_>) {
        let Some(ring) = self.key_ring.as_ref() else {
            return;
        };
        let Some(control) = ring.control.as_ref() else {
            return;
        };
        let _trusted = matches!(
            control.target,
            ClickTarget::Candidate(_)
                | ClickTarget::BlockedTry
                | ClickTarget::CandidateAdvisory
                | ClickTarget::VmControl
                | ClickTarget::HeaderActions
        )
        .then(seeddesk_ui::appearance::TrustedSurface::enter);
        // The control may have moved since the last key, as a transcript
        // grows or the list reorders; the outline follows it there.
        let (width, height) = (
            i32::try_from(self.width).unwrap_or(i32::MAX),
            i32::try_from(self.height).unwrap_or(i32::MAX),
        );
        let live = self
            .widget_target_geometry(control.target, centre(control.area), width, height)
            .2;
        let area = if let Some(painted) = self.painted_control_area(control.target) {
            painted
        } else if live.width > 1 && live.height > 1 {
            live
        } else {
            control.area
        };
        canvas.inked(Ink::Edge, |canvas| {
            let edge = RING_PIXELS;
            fill_rect(
                canvas,
                area.x - edge,
                area.y - edge,
                area.width + 2 * edge,
                edge,
                ring_color(),
            );
            fill_rect(
                canvas,
                area.x - edge,
                area.y + area.height,
                area.width + 2 * edge,
                edge,
                ring_color(),
            );
            fill_rect(
                canvas,
                area.x - edge,
                area.y,
                edge,
                area.height,
                ring_color(),
            );
            fill_rect(
                canvas,
                area.x + area.width,
                area.y,
                edge,
                area.height,
                ring_color(),
            );
            if ring.hold.is_some() {
                let filled = (f64::from(area.width) * ring.filled.clamp(0.0, 1.0)).round() as i32;
                if filled > 0 {
                    fill_rect(
                        canvas,
                        area.x,
                        area.y + area.height + edge,
                        filled,
                        RING_PIXELS,
                        ring_color(),
                    );
                }
            }
        });
    }

    fn is_read_only_field(&self, target: ClickTarget) -> bool {
        match target {
            ClickTarget::SettingsServer(crate::ServerControl::Command(_)) => true,
            ClickTarget::TemplateMessageField => self
                .previewed_template()
                .and_then(|index| self.templates.get(index))
                .is_some_and(|template| template.read_only),
            _ => false,
        }
    }

    pub(crate) fn reader_window(&self, inventory: WindowInventory) -> engine::WindowSnapshot {
        let width = i32::try_from(self.width).unwrap_or(i32::MAX);
        let height = i32::try_from(self.height).unwrap_or(i32::MAX);
        let read_only = inventory
            .controls
            .iter()
            .filter(|control| self.is_read_only_field(control.target))
            .map(|control| centre(control.area))
            .collect::<Vec<_>>();
        let mut snapshot = engine::WindowSnapshot::new(
            1,
            READER_APPLICATION,
            self.keyboard_focus,
            (width, height),
            Some(&self.reader_description_of(inventory)),
        );
        for at in read_only {
            snapshot.mark_read_only(at);
        }
        snapshot
    }

    /// The inventory a screen reader is given: the ring's control named as
    /// focused, every granting button telling how it is pressed, and every
    /// message the transcript shows carrying its whole text.
    #[cfg(test)]
    pub(crate) fn reader_description(&self) -> serde_json::Value {
        self.reader_description_of(self.window_inventory())
    }

    fn reader_description_of(&self, inventory: WindowInventory) -> serde_json::Value {
        let mut complete = inventory.complete;
        let ring = self
            .key_ring
            .as_ref()
            .and_then(|ring| ring.control.as_ref());
        let release_gate = self.release_gate_layout();
        let mut nodes = inventory
            .nodes
            .into_iter()
            .map(|mut node| {
                if let Some(stood) = ring {
                    if region_area(&node.region) == Some(stood.area) && node.interaction.interactive
                    {
                        node.interaction.focused = Some(true);
                    }
                }
                if node.role == "button" {
                    if let Some(control) = inventory
                        .controls
                        .iter()
                        .find(|control| Some(control.area) == region_area(&node.region))
                    {
                        if let ClickTarget::ReleaseGate(action) = control.target {
                            node.interaction.checked = release_gate
                                .as_ref()
                                .and_then(|layout| layout.switched_on(action));
                        }
                        if self.grants_by_key(control.target) {
                            node.label = format!("{}, hold Enter for one second", node.label);
                        }
                    }
                }
                node
            })
            .collect::<Vec<_>>();
        let mut used = 64_usize;
        if let Some(cut) = nodes.iter().position(|node| {
            used = used
                .saturating_add(serde_json::to_vec(node).map_or(usize::MAX, |bytes| bytes.len()))
                .saturating_add(1);
            used > READER_BYTES
        }) {
            nodes.truncate(cut);
            complete = false;
        }
        let messages = self.visible_message_texts();
        let mut left = READER_BYTES.saturating_sub(used);
        // The Release Gate page's words are read whole, as they are drawn
        // before a narrow column cuts them short.
        if let Some(layout) = release_gate {
            for node in &mut nodes {
                if node.role != "text" {
                    continue;
                }
                let Some(text) = layout.texts.iter().find(|text| {
                    text.text == node.label && Some(text.area) == region_area(&node.region)
                }) else {
                    continue;
                };
                let value = WidgetValue::Text {
                    text: text.text.clone(),
                    complete: true,
                    selection: None,
                };
                let cost = serde_json::to_vec(&value).map_or(usize::MAX, |bytes| bytes.len());
                if cost <= left {
                    left -= cost;
                    node.value = Some(value);
                }
            }
        }
        for node in &mut nodes {
            if node.role != "article" {
                continue;
            }
            let Some(area) = region_area(&node.region) else {
                continue;
            };
            let Some((_, text)) = messages.iter().find(|(shown, _)| *shown == area) else {
                continue;
            };
            let value = WidgetValue::Text {
                text: text.clone(),
                complete: true,
                selection: None,
            };
            let cost = serde_json::to_vec(&value).map_or(usize::MAX, |bytes| bytes.len());
            if cost <= left {
                left -= cost;
                node.value = Some(value);
            }
        }
        serde_json::json!({
            "nodes_complete": complete,
            "nodes": nodes,
        })
    }

    fn visible_message_texts(&self) -> Vec<(Area, String)> {
        let Some(index) = self.active_chat else {
            return Vec::new();
        };
        crate::transcript_visible_messages(
            &self.font,
            &self.chats[index].chat,
            self.sidebar_width,
            self.transcript_width(),
            self.question_transcript_height(),
            self.transcript_top(),
            self.thinking_step.is_some(),
            chat_background_tasks_block(&self.chats[index]),
            self.field_rows(),
            self.scale,
        )
    }

    pub(super) fn mark_reader_changed(&mut self) {
        if let Some(reader) = &mut self.screen_reader {
            reader.changed = true;
        }
    }
    pub(super) fn screen_reader_deadline(&self) -> Option<Instant> {
        self.screen_reader
            .as_ref()
            .filter(|r| r.changed && r.session.wanted())
            .map(|r| {
                r.described
                    .map_or_else(seeddesk_core::clock::behaviour, |at| at + READER_REFRESH)
            })
    }
    pub(crate) fn serve_screen_reader(&mut self) {
        let Some(reader) = self.screen_reader.as_mut() else {
            return;
        };
        if !reader.session.wanted() {
            return;
        }
        // Epoch detects disconnect+reconnect between loop turns so cached fingerprint is cleared.
        let epoch = reader.session.activation_epoch();
        if reader.activation_epoch != Some(epoch) {
            reader.activation_epoch = Some(epoch);
            reader.fingerprint = None;
            reader.changed = true;
        }
        let due = reader.changed
            && reader
                .described
                .is_none_or(|at| seeddesk_core::clock::behaviour_since(at) >= READER_REFRESH);
        if due {
            let _operation = self.operation_span(Operation::ScreenReader);
            let plan = self.frame_plan();
            let fingerprint = plan
                .as_ref()
                .map(|plan| plan.fingerprint() ^ (u64::from(self.keyboard_focus) << 63));
            let size = (
                i32::try_from(self.width).unwrap_or(i32::MAX),
                i32::try_from(self.height).unwrap_or(i32::MAX),
            );
            let needed = self.screen_reader.as_ref().is_some_and(|reader| {
                reader.session.needs_update_in_activation(
                    epoch,
                    &[(1, READER_APPLICATION, self.keyboard_focus, size)],
                    reader.fingerprint != fingerprint,
                )
            });
            let window = plan
                .filter(|_| needed)
                .map(|plan| self.reader_window(self.inventory_of(&plan)));
            if let Some(reader) = self.screen_reader.as_mut() {
                if let Some(window) = window {
                    reader.session.update(vec![window]);
                    reader.fingerprint = fingerprint;
                }
                reader.described = Some(seeddesk_core::clock::behaviour());
                reader.changed = false;
            }
        }
        let requests = self.screen_reader.as_ref().map_or_else(Vec::new, |reader| {
            std::iter::from_fn(|| reader.session.take())
                .take(16)
                .collect::<Vec<_>>()
        });
        for request in requests {
            let accepted =
                self.reader_press_if(&request.target, &request.action, || request.valid());
            if let Some(reader) = self.screen_reader.as_ref() {
                reader.session.answer(request, accepted);
            }
        }
    }

    /// Carry out a screen reader's press on one control, after confirming
    /// it is still the control the reader found. A reader never grants
    /// anything: those buttons take the person's own held Enter.
    #[cfg(test)]
    pub(crate) fn reader_press(
        &mut self,
        target: &engine::Target,
        action: &engine::Action,
    ) -> bool {
        self.reader_press_if(target, action, || true)
    }
    pub(super) fn reader_press_if(
        &mut self,
        target: &engine::Target,
        action: &engine::Action,
        valid: impl FnOnce() -> bool,
    ) -> bool {
        if *action != engine::Action::Press {
            return false;
        }
        let Some(at) = target.point() else {
            return false;
        };
        if !target.confirms(&self.widget_inspection_payload(at)) {
            return false;
        }
        match self.resolve_click_target(at) {
            Some(click) if !self.grants_by_key(click) && self.header_allows(click) => {
                if !valid() {
                    return false;
                }
                self.handle_pointer_target(at, Some(click), false);
                true
            }
            _ => false,
        }
    }
}

/// Prioritize interactive controls because window/title-bar controls appear last in inventory
/// order.
pub(crate) fn shortened_inventory(
    nodes: &[WidgetInventoryNode],
    kept: usize,
) -> Vec<WidgetInventoryNode> {
    if kept >= nodes.len() {
        return nodes.to_vec();
    }
    let mut chosen = vec![false; nodes.len()];
    let mut count = 0;
    let order = [true, false].into_iter().flat_map(|interactive| {
        nodes
            .iter()
            .enumerate()
            .filter(move |(_, node)| node.interaction.interactive == interactive)
            .map(|(index, _)| index)
    });
    for index in order {
        // The node and the levels above it not chosen yet, which must all
        // fit for any of them to be kept.
        let mut chain = Vec::new();
        let mut at = Some(index);
        while let Some(level) = at.filter(|level| !chosen[*level]) {
            chain.push(level);
            at = nodes[level].parent;
        }
        if count + chain.len() > kept {
            continue;
        }
        count += chain.len();
        for level in chain {
            chosen[level] = true;
        }
        if count == kept {
            break;
        }
    }
    let mut renumbered = vec![None; nodes.len()];
    let mut shortened = Vec::with_capacity(count);
    for (index, node) in nodes.iter().enumerate() {
        if !chosen[index] {
            continue;
        }
        renumbered[index] = Some(shortened.len());
        shortened.push(WidgetInventoryNode {
            parent: node.parent.and_then(|parent| renumbered[parent]),
            ..node.clone()
        });
    }
    shortened
}

/// Add one point's containment chain to the forest, sharing every level an
/// earlier point already named. `false` when the forest is full.
fn insert_path(
    path: &[WidgetNode],
    nodes: &mut Vec<WidgetInventoryNode>,
    identities: &mut BTreeMap<(Option<usize>, String), usize>,
) -> bool {
    let mut parent = None;
    for node in path {
        let Ok(identity) = serde_json::to_string(node) else {
            return false;
        };
        let key = (parent, identity);
        let index = if let Some(index) = identities.get(&key).copied() {
            index
        } else {
            if nodes.len() >= engine::MAX_NODES {
                return false;
            }
            let index = nodes.len();
            nodes.push(WidgetInventoryNode {
                control_id: None,
                value: None,
                parent,
                label: node.label.clone(),
                role: node.role.clone(),
                interaction: WidgetInteractionState {
                    interactive: node.interactive,
                    enabled: node.interactive,
                    supports_press: node.interactive,
                    focused: None,
                    checked: None,
                    selected: None,
                    expanded: None,
                },
                sources: node.sources.clone(),
                region: node.region.clone(),
            });
            identities.insert(key, index);
            index
        };
        parent = Some(index);
    }
    true
}
