//! Pi's models in this window: the list Pi itself gives, and choosing from it
//! for a new chat in the picker and for a chat in its Settings card.

use super::*;
use crate::{
    same_pi_model, ChatHostPiModelWire, PiModelListState, PiModelReading, PiModelShown,
    PiModelStanding,
};

/// Where a Pi model field stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PiModelPlace {
    /// Pi's tile in the New Chat and New App picker.
    Picker,
    /// The Settings card of one Pi chat.
    ChatSettings,
}

/// What one run of `pi --list-models` came to.
pub(super) struct PiModelsRead {
    response: Result<Vec<ChatHostPiModelWire>>,
}

/// The disk transaction saving a chat's Pi model, which its first message waits
/// for.
pub(super) fn pi_model_save_key(identity: &str) -> String {
    format!("pi-model:{identity}")
}

fn pi_model_read_key(identity: &str) -> String {
    format!("pi-model-read:{identity}")
}

fn runs_pi(agent: ChatAgent) -> bool {
    matches!(agent, ChatAgent::Single { model } if model.backend() == Some(Backend::Pi))
}

fn list_pi_models(
    executables: &AgentExecutables,
    settings: &MutatorSettingsStore,
) -> Result<Vec<ChatHostPiModelWire>> {
    let selected = executables.selected(settings)?;
    Ok(crate::agents::pi_chat_models(selected.path(Backend::Pi))?
        .into_iter()
        .map(|model| ChatHostPiModelWire {
            provider: model.provider,
            id: model.id,
            name: model.name,
        })
        .collect())
}

impl Mutator {
    /// Has Pi list its models, on a thread of its own: the command may take
    /// many seconds, and neither saving a chat nor closing the window waits for
    /// it. An earlier list stays in use until the new one is there.
    pub(super) fn read_pi_models(&mut self) {
        if self.pi_models.models.is_empty() {
            self.pi_models.reading = PiModelReading::Reading;
            self.frames.invalidate();
        }
        if self.workers.pi_models_pending {
            return;
        }
        let executables = self.executables.clone();
        let settings = self.settings_store.clone();
        let sender = self.workers.pi_models_sender.clone();
        let spawned = thread::Builder::new()
            .name("mutator-pi-models".to_owned())
            .spawn(move || {
                let _ = sender.send(PiModelsRead {
                    response: list_pi_models(&executables, &settings),
                });
            });
        match spawned {
            Ok(_) => self.workers.pi_models_pending = true,
            Err(error) => self.adopt_pi_models(Err(error.into())),
        }
    }

    pub(super) fn poll_pi_models(&mut self) {
        while let Ok(read) = self.workers.pi_models_receiver.try_recv() {
            self.workers.pi_models_pending = false;
            self.adopt_pi_models(read.response);
        }
    }

    pub(super) fn adopt_pi_models(&mut self, response: Result<Vec<ChatHostPiModelWire>>) {
        match response {
            Ok(models) => {
                // A model Pi no longer offers would fail the new chat's start.
                if self
                    .picker_pi_model
                    .as_ref()
                    .is_some_and(|chosen| !models.iter().any(|known| same_pi_model(known, chosen)))
                {
                    self.picker_pi_model = None;
                }
                self.pi_models.reading = if models.is_empty() {
                    PiModelReading::NoneOffered
                } else {
                    PiModelReading::Listed
                };
                self.pi_models.models = models;
            }
            Err(error) => {
                let _ = diagnostic_line(format!(
                    "mutator_pi_models_unreadable reason={}\n",
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
                if self.pi_models.models.is_empty() {
                    self.pi_models.reading = PiModelReading::Failed;
                }
            }
        }
        if let Some(place) = self.open_pi_model_list() {
            self.move_pi_model_highlight(place, 0);
        }
        self.frames.invalidate();
    }

    /// Whether the picker standing now makes chats a Pi model can be chosen
    /// for. A duplicate is made by its chat's own host, a fleet holds only the
    /// catalog's models, and no repair runs on Pi.
    pub(crate) fn picker_offers_pi_model(&self) -> bool {
        self.picker.is_some()
            && self.duplicate_source.is_none()
            && self.fleet_target.is_none()
            && !self.flake_hunt_picker
    }

    /// A choice belongs to the picker it was made in.
    pub(super) fn forget_picked_pi_model(&mut self) {
        self.picker_pi_model = None;
        self.picker_pi_model_list = None;
        self.picker_pi_field_focus = false;
    }

    fn picker_pi_choice(&self) -> Option<PickerChoice> {
        self.picker_grid()
            .choices()
            .find(|choice| runs_pi(choice.agent()))
    }

    pub(crate) fn picker_pi_model_shown(&self) -> Option<PiModelShown> {
        if !self.picker_offers_pi_model() {
            return None;
        }
        self.picker_pi_choice()?;
        Some(PiModelShown {
            standing: PiModelStanding::BeforeStart(self.pi_models.reading),
            model: self.picker_pi_model.clone(),
            models: self.pi_models.models.clone(),
        })
    }

    /// The model chosen in the open picker for a chat on `choice`.
    pub(super) fn picked_pi_model(&self, choice: PickerChoice) -> Option<ChatHostPiModelWire> {
        self.picker_pi_model
            .clone()
            .filter(|_| runs_pi(choice.agent()) && self.picker_offers_pi_model())
    }

    /// What the Settings card says about one chat's Pi model: nothing for a chat
    /// that does not run Pi.
    pub(super) fn chat_pi_model_shown(&self, entry: &ChatEntry) -> Option<PiModelShown> {
        if !runs_pi(entry.chat.agent) {
            return None;
        }
        let shared = &entry.shared;
        if let Some(live) = shared
            .pi_models
            .as_ref()
            .filter(|_| chat_has_live_host(entry))
        {
            return Some(PiModelShown {
                standing: PiModelStanding::Running,
                model: live.current.clone(),
                models: live.models.clone(),
            });
        }
        if !crate::pi_model_choice_stands(&entry.chat) {
            return Some(PiModelShown {
                standing: PiModelStanding::NotRunning,
                model: shared
                    .pi_models
                    .as_ref()
                    .and_then(|known| known.current.clone()),
                models: Vec::new(),
            });
        }
        let choice_unread = shared.pi_model_choice.is_none()
            && self
                .workers
                .filesystem
                .pending(&pi_model_read_key(entry.identity()));
        Some(PiModelShown {
            standing: PiModelStanding::BeforeStart(if choice_unread {
                PiModelReading::Reading
            } else {
                self.pi_models.reading
            }),
            model: shared.pi_model_choice.clone(),
            models: self.pi_models.models.clone(),
        })
    }

    pub(super) fn pi_model_shown(&self, place: PiModelPlace) -> Option<PiModelShown> {
        match place {
            PiModelPlace::Picker => self.picker_pi_model_shown(),
            PiModelPlace::ChatSettings => self.active_chat_settings_menu()?.shown.pi_model,
        }
    }

    /// The one chat the standing Settings card is for.
    fn settings_card_chat(&self) -> Option<usize> {
        match self.chat_settings_menu.as_deref()? {
            [identity] => self.chats.index_of(identity),
            _ => None,
        }
    }

    /// Reads what the card just opened shows of a chat Pi has not started in:
    /// the list to choose from, and the choice made so far, which another
    /// window or the chat's host may have changed. Nothing is started in the
    /// chat itself.
    pub(super) fn read_opened_card_pi_model(&mut self) {
        let Some(index) = self.settings_card_chat() else {
            return;
        };
        if !self
            .chat_pi_model_shown(&self.chats[index])
            .is_some_and(|shown| matches!(shown.standing, PiModelStanding::BeforeStart(_)))
        {
            return;
        }
        self.read_pi_models();
        // A chat still being made has its choice only in this window.
        if self.chats[index].shared.liveness.is_provisional() {
            return;
        }
        let identity = self.chats[index].identity().to_owned();
        let store = self.chat_store.clone();
        let target = identity.clone();
        let queued = self.panel_reading_once(
            pi_model_read_key(&identity),
            move || store.read_pi_model_setting(&target),
            move |window, result| {
                let Some(index) = window.chats.index_of(&identity) else {
                    return;
                };
                match result {
                    Ok(setting) => {
                        window.chats[index].shared.pi_model_choice =
                            setting.map(|setting| ChatHostPiModelWire {
                                provider: setting.provider,
                                id: setting.id,
                                name: setting.name,
                            });
                    }
                    Err(error) => {
                        window.notice = Some(Notice::navigation_detail(
                            "notice.pi_model_unreadable",
                            format!("{error:#}"),
                        ));
                    }
                }
                window.frames.invalidate();
            },
        );
        self.disk_error(queued);
    }

    fn pi_model_list(&mut self, place: PiModelPlace) -> &mut Option<PiModelListState> {
        match place {
            PiModelPlace::Picker => &mut self.picker_pi_model_list,
            PiModelPlace::ChatSettings => &mut self.chat_settings_pi_model_list,
        }
    }

    /// Where a model list stands open now. It is the topmost thing in the
    /// window, so it takes the keys before anything under it.
    pub(super) fn open_pi_model_list(&self) -> Option<PiModelPlace> {
        if self
            .active_chat_settings_menu()
            .is_some_and(|menu| menu.pi_model_list.is_some())
        {
            return Some(PiModelPlace::ChatSettings);
        }
        (self.picker_pi_model_list.is_some() && self.picker_pi_model_shown().is_some())
            .then_some(PiModelPlace::Picker)
    }

    /// A press on the field: opens its list or puts it away, and with no list to
    /// open has Pi asked for its models again.
    pub(super) fn toggle_pi_model_list(&mut self, place: PiModelPlace) {
        let Some(shown) = self.pi_model_shown(place) else {
            return;
        };
        if place == PiModelPlace::Picker {
            self.focus_picker_pi_field();
            self.close_new_app_location_list();
        }
        self.frames.invalidate();
        if self.pi_model_list(place).take().is_some() {
            return;
        }
        if shown.can_read_again() {
            self.read_pi_models();
        } else if shown.rows() > 0 {
            let visible = crate::pi_model_list_rows(shown.rows(), self.height);
            let mut list = PiModelListState::default();
            list.highlight(shown.selected_row().unwrap_or(0), visible);
            *self.pi_model_list(place) = Some(list);
        }
    }

    pub(super) fn close_pi_model_list(&mut self, place: PiModelPlace) {
        if self.pi_model_list(place).take().is_some() {
            self.frames.invalidate();
        }
    }

    pub(super) fn scroll_pi_model_list(&mut self, place: PiModelPlace, rows: isize) {
        let count = self.pi_model_shown(place).map_or(0, |shown| shown.rows());
        let last_first = count.saturating_sub(crate::pi_model_list_rows(count, self.height));
        if let Some(list) = self.pi_model_list(place).as_mut() {
            let first = list.first.saturating_add_signed(rows).min(last_first);
            if first != list.first {
                list.first = first;
                self.frames.invalidate();
            }
        }
    }

    /// Moves an open list's highlight, scrolling the list with it; a list with
    /// nothing left to choose closes.
    fn move_pi_model_highlight(&mut self, place: PiModelPlace, steps: isize) {
        let count = self.pi_model_shown(place).map_or(0, |shown| shown.rows());
        if count == 0 {
            self.close_pi_model_list(place);
            return;
        }
        let visible = crate::pi_model_list_rows(count, self.height);
        if let Some(list) = self.pi_model_list(place).as_mut() {
            let highlighted = list.highlighted.saturating_add_signed(steps).min(count - 1);
            list.highlight(highlighted, visible);
            self.frames.invalidate();
        }
    }

    /// Takes row `row` of the field's list. In the picker the choice is of Pi
    /// too, so its tile is chosen with it.
    pub(super) fn choose_pi_model(&mut self, place: PiModelPlace, row: usize) {
        self.close_pi_model_list(place);
        let Some(shown) = self
            .pi_model_shown(place)
            .filter(|shown| row < shown.rows())
        else {
            return;
        };
        let model = shown.row_model(row).cloned();
        match place {
            PiModelPlace::Picker => {
                self.picker_pi_model = model;
                if let Some(choice) = self.picker_pi_choice() {
                    self.highlight_agent(choice);
                }
                self.focus_picker_pi_field();
            }
            PiModelPlace::ChatSettings => {
                if shown.selected_row() != Some(row) {
                    self.give_chat_pi_model(model);
                }
            }
        }
        self.frames.invalidate();
    }

    /// Changes the model of the chat the Settings card stands for. A chat with a
    /// host has it asked, which switches a running Pi; any other keeps the
    /// choice for its start.
    fn give_chat_pi_model(&mut self, model: Option<ChatHostPiModelWire>) {
        let Some(index) = self.settings_card_chat() else {
            return;
        };
        self.notice = None;
        if self.chats[index].shared.host_start_pending {
            // The host may read the recorded choice at any moment now.
            self.notice = Some(Notice::navigation_text("notice.pi_model_chat_starting"));
            return;
        }
        match model {
            Some(model) if chat_has_live_host(&self.chats[index]) => {
                if let Err(error) = self.request_private_chat_host(
                    index,
                    ChatHostWireCommand::SetPiModel {
                        provider: model.provider,
                        model_id: model.id,
                    },
                ) {
                    self.notice = Some(Notice::navigation_detail(
                        "notice.pi_model_unsaved",
                        format!("{error:#}"),
                    ));
                }
            }
            model => self.save_chat_pi_model(index, model),
        }
    }

    fn save_chat_pi_model(&mut self, index: usize, model: Option<ChatHostPiModelWire>) {
        if matches!(
            self.chats[index].shared.liveness,
            SharedLiveness::NewChatFailed { .. }
        ) {
            // Trying to create it again saves the choice with the chat.
            self.chats[index].shared.pi_model_choice = model;
            return;
        }
        let identity = self.chats[index].identity().to_owned();
        let store = self.chat_store.clone();
        let target = identity.clone();
        let setting = model.as_ref().map(pi_model_setting);
        let queued = self.filesystem(
            pi_model_save_key(&identity),
            crate::frontend::filesystem::ProgressLabel::navigation("progress.Saving Pi model…"),
            move || match &setting {
                Some(setting) => store.write_pi_model_setting(&target, setting),
                None => store.clear_pi_model_setting(&target),
            },
            move |window, result| {
                // A message sent meanwhile waited for this.
                window.readiness.submissions = true;
                let Some(index) = window.chats.index_of(&identity) else {
                    return;
                };
                match result {
                    Ok(()) => window.chats[index].shared.pi_model_choice = model,
                    Err(error) => {
                        window.notice = Some(Notice::navigation_detail(
                            "notice.pi_model_unsaved",
                            format!("{error:#}"),
                        ));
                    }
                }
                window.frames.invalidate();
            },
        );
        self.disk_error(queued);
    }

    /// The chat's host took the chosen model and recorded it for every start
    /// until Pi has answered, so the window knows the record again.
    pub(super) fn adopt_accepted_pi_model(&mut self, index: usize, provider: &str, id: &str) {
        let shared = &self.chats[index].shared;
        let accepted = shared
            .pi_models
            .iter()
            .flat_map(|live| &live.models)
            .chain(&self.pi_models.models)
            .find(|model| model.provider == provider && model.id == id)
            .cloned();
        if accepted.is_some() {
            self.chats[index].shared.pi_model_choice = accepted;
        }
    }

    /// Whether the keyboard is on the picker's model field. In New App the field
    /// belongs to the tiles' place in the form.
    pub(crate) fn picker_pi_field_focused(&self) -> bool {
        self.picker_pi_field_focus
            && self
                .new_app
                .as_ref()
                .is_none_or(|form| form.focus == NewAppField::Models)
            && self.picker_pi_model_shown().is_some()
    }

    fn focus_picker_pi_field(&mut self) {
        self.picker_pi_field_focus = true;
        if let Some(form) = self.new_app.as_mut() {
            form.focus = NewAppField::Models;
        }
        self.restart_caret();
        self.frames.invalidate();
    }

    /// An open model list takes the keys before the card or the tiles behind it,
    /// wherever the keyboard ring stands. A key that leads elsewhere puts the
    /// list away and goes on to what it leads to.
    pub(super) fn handle_pi_model_list_key(&mut self, event: &KeyEvent) -> bool {
        let Some(place) = self.open_pi_model_list() else {
            return false;
        };
        if self.modifiers.ctrl || self.modifiers.alt || self.modifiers.logo {
            return false;
        }
        let count = self.pi_model_shown(place).map_or(0, |shown| shown.rows());
        let page =
            isize::try_from(crate::pi_model_list_rows(count, self.height)).unwrap_or(isize::MAX);
        self.held_key = None;
        match event.keysym {
            Keysym::Up => self.move_pi_model_highlight(place, -1),
            Keysym::Down => self.move_pi_model_highlight(place, 1),
            Keysym::Page_Up => self.move_pi_model_highlight(place, -page),
            Keysym::Page_Down => self.move_pi_model_highlight(place, page),
            Keysym::Home => self.move_pi_model_highlight(place, isize::MIN),
            Keysym::End => self.move_pi_model_highlight(place, isize::MAX),
            Keysym::Return | Keysym::KP_Enter | Keysym::space => {
                if let Some(list) = *self.pi_model_list(place) {
                    self.choose_pi_model(place, list.highlighted);
                }
            }
            Keysym::Escape => self.close_pi_model_list(place),
            Keysym::Tab | Keysym::ISO_Left_Tab | Keysym::F6 => {
                self.close_pi_model_list(place);
                return false;
            }
            _ => {}
        }
        true
    }

    /// The keys of the picker's model field, which Tab reaches after the tiles
    /// and Shift+Tab before them. Like the New App form's location, Space opens
    /// its list and Up and Down step through it while it is closed.
    pub(super) fn handle_picker_pi_field_key(&mut self, event: &KeyEvent) -> bool {
        if self
            .new_app
            .as_ref()
            .is_some_and(|form| form.location_list.is_some())
        {
            return false;
        }
        let tab = matches!(event.keysym, Keysym::Tab | Keysym::ISO_Left_Tab);
        let backwards = self.modifiers.shift || event.keysym == Keysym::ISO_Left_Tab;
        if !self.picker_pi_field_focused() {
            self.picker_pi_field_focus = false;
            let enters = tab
                && self.picker_pi_model_shown().is_some()
                && match self.new_app.as_ref().map(|form| form.focus) {
                    None => true,
                    Some(NewAppField::Models) => !backwards,
                    Some(focus) => backwards && focus.moved(-1) == NewAppField::Models,
                };
            if enters {
                // Enter starts a New Chat on the chosen tile, so the field is
                // never edited beside another one. New App has Create for that,
                // and passing through its form must change nothing.
                if self.new_app.is_none() {
                    if let Some(choice) = self.picker_pi_choice() {
                        self.highlight_agent(choice);
                    }
                }
                self.focus_picker_pi_field();
            }
            return enters;
        }
        match event.keysym {
            _ if tab => {
                self.picker_pi_field_focus = false;
                if let Some(form) = self.new_app.as_mut().filter(|_| !backwards) {
                    form.focus = form.focus.moved(1);
                }
                self.restart_caret();
                self.frames.invalidate();
            }
            Keysym::space => self.toggle_pi_model_list(PiModelPlace::Picker),
            Keysym::Up => self.step_picker_pi_model(-1),
            Keysym::Down => self.step_picker_pi_model(1),
            Keysym::Left | Keysym::Right => {
                self.picker_pi_field_focus = false;
                self.frames.invalidate();
                return false;
            }
            _ => return false,
        }
        true
    }

    fn step_picker_pi_model(&mut self, steps: isize) {
        let Some(shown) = self.picker_pi_model_shown() else {
            return;
        };
        let Some(last) = shown.rows().checked_sub(1) else {
            return;
        };
        let row = shown
            .selected_row()
            .unwrap_or(0)
            .saturating_add_signed(steps)
            .min(last);
        self.choose_pi_model(PiModelPlace::Picker, row);
    }
}

/// Whether the chat has a host that can be asked to change its model now.
fn chat_has_live_host(entry: &ChatEntry) -> bool {
    let shared = &entry.shared;
    chat_operation_route(shared.host.is_some(), shared.owner_active, &shared.liveness)
        == ChatOperationRoute::DispatchPrivate
}

pub(super) fn pi_model_setting(model: &ChatHostPiModelWire) -> crate::PiModelSetting {
    crate::PiModelSetting::new(model.provider.clone(), model.id.clone(), model.name.clone())
}
