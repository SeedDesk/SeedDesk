use super::subagent_limit::{
    draw_detail, draw_detail_lines, grid_top, plain_section_height, render_subagent_section,
    subagent_section_chips, subagent_section_height, CARD_PADDING, CHIP_GAP, GRID_COLUMNS,
};
use super::*;
use crate::ui::view::panels_localization::text as panel_text;
use crate::{CoordinatorDecisionWire, PickerChoice};

/// The Settings card standing open under the header control: how many
/// subagents a chat runs at once, and whether it is a coordinator. It stands
/// for the open chat, or for every chat of a selection of several at once.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ChatSettingsMenu {
    /// The chats it was opened for, held by identity because the chat list
    /// is free to move while it stands, and sorted.
    pub(crate) chats: Vec<String>,
    pub(crate) scroll: i32,
    /// The open Pi model dropdown under the field, when it is standing.
    pub(crate) pi_model_list: Option<PiModelListState>,
    /// Where the card hangs from: the bottom left corner of the control.
    pub(crate) at: (i32, i32),
    /// Whether any of its chats' providers takes a subagent limit, so the
    /// Subagents section offers its choices rather than saying why it has
    /// none.
    pub(crate) subagent_choices: bool,
    /// Allowed-model grid when any chat is a coordinator; mirrors the New chat picker's exact rows,
    /// headings, order, and mixed option for enabled providers.
    pub(crate) models: Option<PickerGrid>,
    /// A press on the card that widens the setting and the hosts of the
    /// chats it was handed to have not all answered yet.
    pub(crate) pressed: Option<CoordinatorDecisionWire>,
    pub(crate) shown: ChatSettingsShown,
}

/// What the Settings card shows the chats it stands for as having: one
/// chat's own settings, or what several selected chats have in common.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ChatSettingsShown {
    pub(crate) chats: usize,
    /// The agent the card's wording names: the chat's own, or the one every
    /// selected chat shares, the mixed agent where their providers differ.
    pub(crate) agent: ChatAgent,
    /// The subagent limit every chat taking one has, or `None` while they
    /// differ.
    pub(crate) limit: Option<Option<usize>>,
    /// Whether a limit chosen for any of them is still being applied.
    pub(crate) applying: bool,
    /// Whether any of their agents is at work.
    pub(crate) working: bool,
    pub(crate) coordinators: usize,
    pub(crate) inherit_subagent_limits: usize,
    /// For each option a coordinator among them allows, how many of them
    /// allow it.
    pub(crate) allowed: std::collections::BTreeMap<String, usize>,
    pub(crate) keep_going: usize,
    /// The Keep Going goal every one of them has, kept while it is off too,
    /// or `None` while their goals differ or none has one.
    pub(crate) keep_going_goal: Option<String>,
    /// The extra files and folders of the one chat the card stands for, or
    /// `None` while it stands for several, whose lists are each their own.
    pub(crate) paths: Option<crate::ChatPathAccess>,
    /// The model of the one Pi chat this card stands for, and its choices,
    /// which the window fills in from what it has read. `None` for every other
    /// chat, and only for those, so the section stands from the start.
    pub(crate) pi_model: Option<PiModelShown>,
}

impl ChatSettingsShown {
    pub(crate) fn of(entries: &[&ChatEntry]) -> Self {
        let agent = match entries {
            [] => ChatAgent::Mixed,
            [first, rest @ ..] => {
                let recorded_backend = |agent: ChatAgent| match agent {
                    ChatAgent::Single { model } => Some(model.recorded_backend()),
                    ChatAgent::Mixed => None,
                };
                if rest
                    .iter()
                    .all(|entry| entry.chat.agent == first.chat.agent)
                {
                    first.chat.agent
                } else if rest.iter().all(|entry| {
                    recorded_backend(entry.chat.agent) == recorded_backend(first.chat.agent)
                }) {
                    // The wording names a provider, never a model, so chats
                    // on one provider's different models read as one.
                    first.chat.agent
                } else {
                    ChatAgent::Mixed
                }
            }
        };
        let mut limits = entries
            .iter()
            .filter(|entry| entries.len() == 1 || crate::subagent_limit_applies(entry.chat.agent))
            .map(|entry| entry.chat.subagent_limit.limit);
        let first_limit = limits.next();
        let limit = match first_limit {
            Some(first) if limits.all(|limit| limit == first) => Some(first),
            Some(_) => None,
            None => Some(None),
        };
        let mut coordinators = 0;
        let mut inherit_subagent_limits = 0;
        let mut allowed = std::collections::BTreeMap::new();
        for setting in entries
            .iter()
            .filter_map(|entry| entry.chat.coordinator.as_ref())
            .filter(|setting| setting.enabled)
        {
            coordinators += 1;
            inherit_subagent_limits += usize::from(setting.inherit_subagent_limits);
            for key in &setting.allowed {
                *allowed.entry(key.clone()).or_insert(0) += 1;
            }
        }
        let keep_going = entries
            .iter()
            .filter(|entry| entry.chat.keep_going.enabled)
            .count();
        let keep_going_goal = entries
            .first()
            .map(|first| first.chat.keep_going.goal_text())
            .filter(|goal| !goal.is_empty())
            .filter(|goal| {
                entries
                    .iter()
                    .all(|entry| entry.chat.keep_going.goal_text() == *goal)
            })
            .map(str::to_owned);
        Self {
            chats: entries.len(),
            agent,
            limit,
            applying: entries
                .iter()
                .any(|entry| entry.chat.subagent_limit_pending),
            working: entries.iter().any(|entry| entry.agent_is_running()),
            coordinators,
            inherit_subagent_limits,
            allowed,
            keep_going,
            keep_going_goal,
            paths: match entries {
                [entry] => Some(entry.chat.path_access.clone()),
                _ => None,
            },
            pi_model: None,
        }
    }

    pub(crate) fn path_grants(&self) -> &[crate::PathGrant] {
        self.paths
            .as_ref()
            .map_or(&[][..], |paths| paths.grants.as_slice())
    }

    pub(crate) fn several(&self) -> bool {
        self.chats > 1
    }

    pub(crate) fn switched_on(&self) -> bool {
        self.chats > 0 && self.coordinators == self.chats
    }

    pub(crate) fn switch_mixed(&self) -> bool {
        self.coordinators > 0 && self.coordinators < self.chats
    }

    pub(crate) fn models_offered(&self) -> bool {
        self.coordinators > 0
    }

    pub(crate) fn inherits_subagent_limits(&self) -> bool {
        self.coordinators > 0 && self.inherit_subagent_limits == self.coordinators
    }

    pub(crate) fn allows(&self, key: &str) -> bool {
        self.coordinators > 0 && self.allowed.get(key) == Some(&self.coordinators)
    }

    pub(crate) fn keeps_going(&self) -> bool {
        self.chats > 0 && self.keep_going == self.chats
    }

    pub(crate) fn keep_going_mixed(&self) -> bool {
        self.keep_going > 0 && self.keep_going < self.chats
    }

    pub(crate) fn shown_keep_going_goal(&self) -> Option<&str> {
        self.keep_going_goal
            .as_deref()
            .filter(|_| self.keeps_going())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChatSettingsItem {
    /// One of the Subagents choices, as an index into
    /// [`SUBAGENT_LIMIT_CHOICES`].
    SubagentLimit(usize),
    CoordinatorSwitch,
    InheritSubagentLimits,
    CoordinatorModel(PickerChoice),
    KeepGoingSwitch,
    ChangeKeepGoingGoal,
    AddPath,
    PathAccess(usize),
    RemovePath(usize),
    /// The Pi model field at the head of the card, toggling its option list.
    PiModelToggle,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PiModelLayout {
    pub(crate) section: Area,
    pub(crate) field: Area,
}

pub(crate) struct ChatSettingsLayout {
    pub(crate) card: Area,
    pub(crate) viewport: Area,
    pub(crate) scrollbar: Scrollbar,
    /// Each section's frame: its content's left edge and width, and its own
    /// top and height.
    pub(crate) subagents: Area,
    pub(crate) keep_going: Area,
    pub(crate) coordinator: Area,
    pub(crate) subagent_chips: Vec<(usize, Area)>,
    pub(crate) switch: Area,
    pub(crate) inherit_subagent_limits: Option<Area>,
    /// Each row's heading and the baseline it is drawn on, while the chat is
    /// a coordinator.
    pub(crate) model_headings: Vec<(&'static str, i32)>,
    pub(crate) model_toggles: Vec<(PickerChoice, Area)>,
    pub(crate) keep_going_switch: Area,
    /// The baseline of the first line of the goal the section shows, while it
    /// shows one.
    pub(crate) keep_going_goal: Option<i32>,
    pub(crate) change_goal: Option<Area>,
    pub(crate) paths: Area,
    pub(crate) path_rows: Vec<PathRowLayout>,
    pub(crate) add_path: Area,
    pub(crate) pi_model: Option<PiModelLayout>,
    dividers: Vec<Area>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PathRowLayout {
    pub(crate) path: Area,
    pub(crate) access: Area,
    pub(crate) remove: Area,
}

const CARD_DROP: i32 = 6;
fn switch_size() -> (i32, i32) {
    (
        seeddesk_ui::appearance::metric(38),
        seeddesk_ui::appearance::metric(22),
    )
}
fn inheritance_height(theme: &MutatorTheme) -> i32 {
    switch_size().1
        + theme.metric(theme.spacing().overlays.chat_settings_detail_line) * 2
        + CHIP_GAP
}
/// The Keep Going section shows at most this many lines of its goal; a
/// longer goal is cut at the end of the last.
pub(crate) const KEEP_GOING_GOAL_LINES: usize = 3;
/// Options of one picker row stand this many to a line; a longer row wraps.
const TOGGLE_COLUMNS: usize = 3;

fn pi_model_section_height(theme: &MutatorTheme, shown: &ChatSettingsShown) -> i32 {
    if shown.pi_model.is_none() {
        return 0;
    }
    let row_height = theme.metric(theme.spacing().overlays.coordinator_toggle_height);
    grid_top(theme) + row_height + CARD_PADDING
}

fn coordinator_section_height(theme: &MutatorTheme, models: Option<&PickerGrid>) -> i32 {
    let Some(models) = models else {
        return plain_section_height(theme);
    };
    let spacing = &theme.spacing().overlays;
    let heading_height = theme.metric(spacing.coordinator_heading_height);
    let toggle_height = theme.metric(spacing.coordinator_toggle_height);
    let rows = models
        .rows()
        .iter()
        .map(|row| {
            let lines = i32::try_from(row.choices.len().div_ceil(TOGGLE_COLUMNS).max(1))
                .unwrap_or(i32::MAX);
            heading_height + lines * (toggle_height + CHIP_GAP)
        })
        .sum::<i32>();
    grid_top(theme) + inheritance_height(theme) + rows - CHIP_GAP + CARD_PADDING
}

fn keep_going_section_height(theme: &MutatorTheme, shown: &ChatSettingsShown) -> i32 {
    if !shown.keeps_going() {
        return plain_section_height(theme);
    }
    let spacing = &theme.spacing().overlays;
    let goal = if shown.shown_keep_going_goal().is_some() {
        theme.metric(spacing.chat_settings_detail_line) * KEEP_GOING_GOAL_LINES as i32 + CHIP_GAP
    } else {
        0
    };
    grid_top(theme) + goal + theme.metric(spacing.subagent_chip_height) + CARD_PADDING
}

fn paths_section_height(theme: &MutatorTheme, shown: &ChatSettingsShown) -> i32 {
    let chip_height = theme.metric(theme.spacing().overlays.subagent_chip_height);
    let rows = i32::try_from(shown.path_grants().len()).unwrap_or(i32::MAX);
    grid_top(theme)
        .saturating_add(rows.saturating_mul(chip_height + CHIP_GAP))
        .saturating_add(chip_height + CARD_PADDING)
}

/// Lays out the card below its anchor; uses two side-by-side columns on wide windows so a
/// coordinator's full model list fits typical window height, and stacks on narrow windows.
pub(crate) fn chat_settings_menu_layout(
    menu: &ChatSettingsMenu,
    width: u32,
    height: u32,
) -> ChatSettingsLayout {
    let theme = mutator_theme();
    let spacing = &theme.spacing().overlays;
    let section_width = theme.metric(spacing.subagent_section_width);
    let coordinator_width = theme.metric(spacing.coordinator_section_width);
    let column_gap = theme.metric(spacing.chat_settings_column_gap);
    let title_baseline = theme.metric(spacing.chat_settings_title_baseline);
    let detail_line = theme.metric(spacing.chat_settings_detail_line);
    let chip_height = theme.metric(spacing.subagent_chip_height);
    let model_heading_height = theme.metric(spacing.coordinator_heading_height);
    let toggle_height = theme.metric(spacing.coordinator_toggle_height);
    let top_of_grid = grid_top(&theme);
    let pi_model_height = pi_model_section_height(&theme, &menu.shown);
    let width = i32::try_from(width).unwrap_or(i32::MAX);
    let height = i32::try_from(height).unwrap_or(i32::MAX);
    let room = width - CHAT_MENU_MARGIN * 2;
    let side_by_side = CARD_PADDING * 2 + section_width + column_gap + coordinator_width <= room;
    let (inner, coordinator_inner) = if side_by_side {
        (section_width, coordinator_width)
    } else {
        let inner = (room - CARD_PADDING * 2)
            .min(coordinator_width)
            .max(GRID_COLUMNS * 2);
        (inner, inner)
    };
    let subagents_height = subagent_section_height(&theme, menu.subagent_choices);
    let keep_going_height = keep_going_section_height(&theme, &menu.shown);
    let paths_height = paths_section_height(&theme, &menu.shown);
    let coordinator_height = coordinator_section_height(&theme, menu.models.as_ref());
    let (card_width, natural_height) = if side_by_side {
        (
            CARD_PADDING * 2 + inner + column_gap + coordinator_inner,
            (pi_model_height + subagents_height + keep_going_height + paths_height)
                .max(coordinator_height),
        )
    } else {
        (
            CARD_PADDING * 2 + inner,
            pi_model_height
                + subagents_height
                + keep_going_height
                + paths_height
                + coordinator_height,
        )
    };
    let card_height = natural_height.min((height - CHAT_MENU_MARGIN * 2).max(1));
    let offset = menu.scroll.clamp(0, (natural_height - card_height).max(0));
    let card = Area {
        x: menu
            .at
            .0
            .min(width - CHAT_MENU_MARGIN - card_width)
            .max(CHAT_MENU_MARGIN),
        y: (menu.at.1 + CARD_DROP)
            .min(height - CHAT_MENU_MARGIN - card_height)
            .max(CHAT_MENU_MARGIN),
        width: card_width,
        height: card_height,
    };
    let viewport = card;
    let scrollbar = Scrollbar {
        x: card.x + card.width - scrollbar_width() - 3,
        track_top: card.y + 3,
        track_height: (card.height - 6).max(1),
        total: i64::from(natural_height),
        visible: i64::from(card_height),
        offset: i64::from(offset),
    };
    let left = card.x + CARD_PADDING;
    let pi_model = menu.shown.pi_model.as_ref().map(|_| {
        let section = Area {
            x: left,
            y: card.y - offset,
            width: inner,
            height: pi_model_height,
        };
        let field_height = theme.metric(spacing.coordinator_toggle_height);
        let field = Area {
            x: section.x,
            y: section.y + top_of_grid,
            width: section.width,
            height: field_height,
        };
        PiModelLayout { section, field }
    });
    let subagents = Area {
        x: left,
        y: card.y - offset + pi_model_height,
        width: inner,
        height: subagents_height,
    };
    // Placed under Subagents in the same column to balance the shorter left column in side-by-side
    // mode (and sit above Coordinator when stacked).
    let keep_going = Area {
        x: left,
        y: subagents.y + subagents_height,
        width: inner,
        height: keep_going_height,
    };
    let paths = Area {
        x: left,
        y: keep_going.y + keep_going_height,
        width: inner,
        height: paths_height,
    };
    let (coordinator, mut dividers) = if side_by_side {
        (
            Area {
                x: left + inner + column_gap,
                y: card.y - offset,
                width: coordinator_inner,
                height: coordinator_height,
            },
            vec![Area {
                x: left + inner + column_gap / 2,
                y: card.y + CARD_PADDING - offset,
                width: 1,
                height: card.height - CARD_PADDING * 2,
            }],
        )
    } else {
        let coordinator = Area {
            x: left,
            y: paths.y + paths_height,
            width: inner,
            height: coordinator_height,
        };
        (
            coordinator,
            vec![Area {
                height: 1,
                ..coordinator
            }],
        )
    };
    if pi_model.is_some() {
        dividers.push(Area {
            height: 1,
            ..subagents
        });
    }
    dividers.push(Area {
        height: 1,
        ..keep_going
    });
    dividers.push(Area { height: 1, ..paths });
    let mut path_rows = Vec::with_capacity(menu.shown.path_grants().len());
    let mut row_top = paths.y + top_of_grid;
    // Wide enough for the longer of its two labels in every language; the
    // path gives up the room, from its start.
    let access_width = (paths.width * 9 / 20).max(seeddesk_ui::appearance::metric(124));
    for _ in menu.shown.path_grants() {
        let remove = Area {
            x: paths.x + paths.width - chip_height,
            y: row_top,
            width: chip_height,
            height: chip_height,
        };
        let access = Area {
            x: remove.x - CHIP_GAP - access_width,
            width: access_width,
            ..remove
        };
        path_rows.push(PathRowLayout {
            path: Area {
                x: paths.x,
                width: (access.x - CHIP_GAP - paths.x).max(1),
                ..remove
            },
            access,
            remove,
        });
        row_top += chip_height + CHIP_GAP;
    }
    let add_path = Area {
        x: paths.x,
        y: row_top,
        width: paths.width,
        height: chip_height,
    };
    let subagent_chips = if menu.subagent_choices {
        subagent_section_chips(&theme, subagents)
    } else {
        Vec::new()
    };
    let (switch_width, switch_height) = switch_size();
    let switch = Area {
        x: coordinator.x + coordinator.width - switch_width,
        y: coordinator.y + title_baseline - switch_height + seeddesk_ui::appearance::metric(5),
        width: switch_width,
        height: switch_height,
    };
    let keep_going_switch = Area {
        x: keep_going.x + keep_going.width - switch_width,
        y: keep_going.y + title_baseline - switch_height + seeddesk_ui::appearance::metric(5),
        width: switch_width,
        height: switch_height,
    };
    let keep_going_goal = menu
        .shown
        .shown_keep_going_goal()
        .map(|_| keep_going.y + top_of_grid + detail_line - seeddesk_ui::appearance::metric(4));
    let change_goal = menu.shown.keeps_going().then(|| {
        let goal = if keep_going_goal.is_some() {
            detail_line * KEEP_GOING_GOAL_LINES as i32 + CHIP_GAP
        } else {
            0
        };
        Area {
            x: keep_going.x,
            y: keep_going.y + top_of_grid + goal,
            width: keep_going.width,
            height: chip_height,
        }
    });
    let mut model_headings = Vec::new();
    let mut model_toggles = Vec::new();
    let inherit_subagent_limits = menu.models.as_ref().map(|_| Area {
        x: coordinator.x,
        y: coordinator.y + top_of_grid,
        width: coordinator.width,
        height: switch_height,
    });
    if let Some(models) = &menu.models {
        let columns = i32::try_from(TOGGLE_COLUMNS).unwrap_or(1);
        let toggle_width = (coordinator.width - CHIP_GAP * (columns - 1)) / columns;
        let mut top = coordinator.y + top_of_grid + inheritance_height(&theme);
        for row in models.rows() {
            model_headings.push((row.heading, top + seeddesk_ui::appearance::metric(12)));
            top += model_heading_height;
            for (slot, choice) in row.choices.iter().enumerate() {
                let line = i32::try_from(slot / TOGGLE_COLUMNS).unwrap_or(0);
                let column = i32::try_from(slot % TOGGLE_COLUMNS).unwrap_or(0);
                model_toggles.push((
                    *choice,
                    Area {
                        x: coordinator.x + column * (toggle_width + CHIP_GAP),
                        y: top + line * (toggle_height + CHIP_GAP),
                        width: toggle_width,
                        height: toggle_height,
                    },
                ));
            }
            let lines =
                i32::try_from(row.choices.len().div_ceil(TOGGLE_COLUMNS).max(1)).unwrap_or(1);
            top += lines * (toggle_height + CHIP_GAP);
        }
    }
    ChatSettingsLayout {
        card,
        viewport,
        scrollbar,
        subagents,
        keep_going,
        coordinator,
        subagent_chips,
        switch,
        inherit_subagent_limits,
        model_headings,
        model_toggles,
        keep_going_switch,
        keep_going_goal,
        change_goal,
        paths,
        path_rows,
        add_path,
        pi_model,
        dividers,
    }
}

pub(crate) fn chat_settings_menu_target(
    menu: &ChatSettingsMenu,
    position: (f64, f64),
    width: u32,
    height: u32,
) -> Option<ChatSettingsItem> {
    let layout = chat_settings_menu_layout(menu, width, height);
    if !layout.viewport.contains(position.0, position.1) {
        return None;
    }
    let items: Vec<_> = layout
        .pi_model
        .iter()
        .flat_map(|section| std::iter::once((ChatSettingsItem::PiModelToggle, section.field)))
        .chain(
            layout
                .subagent_chips
                .iter()
                .map(|&(index, area)| (ChatSettingsItem::SubagentLimit(index), area)),
        )
        .chain([
            (ChatSettingsItem::KeepGoingSwitch, layout.keep_going_switch),
            (ChatSettingsItem::CoordinatorSwitch, layout.switch),
        ])
        .chain(
            layout
                .change_goal
                .map(|area| (ChatSettingsItem::ChangeKeepGoingGoal, area)),
        )
        .chain(
            layout
                .path_rows
                .iter()
                .enumerate()
                .flat_map(|(index, row)| {
                    [
                        (ChatSettingsItem::PathAccess(index), row.access),
                        (ChatSettingsItem::RemovePath(index), row.remove),
                    ]
                }),
        )
        .chain([(ChatSettingsItem::AddPath, layout.add_path)])
        .chain(
            layout
                .inherit_subagent_limits
                .map(|area| (ChatSettingsItem::InheritSubagentLimits, area)),
        )
        .chain(
            layout
                .model_toggles
                .iter()
                .map(|&(choice, area)| (ChatSettingsItem::CoordinatorModel(choice), area)),
        )
        .collect();
    popup_menu_item_at(
        items
            .into_iter()
            .filter(|(_, area)| {
                area.y >= layout.viewport.y
                    && area.y + area.height <= layout.viewport.y + layout.viewport.height
            })
            .collect(),
        position,
    )
}

/// Whether `position` lies on the card at all, control or not: a press there
/// keeps the card standing.
pub(crate) fn chat_settings_menu_contains(
    menu: &ChatSettingsMenu,
    position: (f64, f64),
    width: u32,
    height: u32,
) -> bool {
    chat_settings_menu_layout(menu, width, height)
        .card
        .contains(position.0, position.1)
}

/// The line under the Coordinator section's title: what the switch does, or
/// that a press widening it is still on its way to the chat.
pub(crate) fn coordinator_card_explanation(enabled: bool, pressed: bool) -> &'static str {
    if pressed {
        panel_text("p0804")
    } else if enabled {
        panel_text("p0805")
    } else {
        panel_text("p0806")
    }
}

/// The line under the Coordinator section's title while the card stands for
/// several chats: what the switch does for them, or that a press widening it
/// is still on its way to them.
pub(crate) fn selection_coordinator_explanation(
    shown: &ChatSettingsShown,
    pressed: bool,
) -> &'static str {
    if pressed {
        panel_text("p0807")
    } else if shown.switched_on() {
        panel_text("p0808")
    } else if shown.switch_mixed() {
        panel_text("p0809")
    } else {
        panel_text("p0810")
    }
}

pub(crate) fn keep_going_card_explanation(shown: &ChatSettingsShown) -> &'static str {
    panel_text(match (shown.several(), shown.keeps_going()) {
        (false, false) => "settings.keep_going_off_detail",
        (false, true) => "settings.keep_going_on_detail",
        (true, true) if shown.shown_keep_going_goal().is_some() => {
            "settings.keep_going_selection_on"
        }
        (true, true) => "settings.keep_going_selection_own_goals",
        (true, false) if shown.keep_going_mixed() => "settings.keep_going_selection_mixed",
        (true, false) => "settings.keep_going_selection_off",
    })
}

pub(crate) fn keep_going_goal_summary(goal: &str) -> String {
    goal.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The two lines a model's toggle names it by: its provider, and the model,
/// by its short name where `room` is too narrow for its whole one.
pub(crate) fn coordinator_toggle_lines(
    font: &Font,
    choice: PickerChoice,
    room: i32,
) -> (&'static str, &'static str) {
    match choice {
        PickerChoice::Single(model) => {
            let theme = mutator_theme();
            let model_size = theme.text(theme.typography().overlays.coordinator_toggle_model);
            let label = model.label();
            let fits = text_width(font, label, model_size) <= room as f32;
            (
                model.backend_label(),
                if fits { label } else { model.short_label() },
            )
        }
        PickerChoice::Mixed => (choice.headline(), panel_text("p0811")),
    }
}

pub(in crate::ui::view) fn render_chat_settings_menu(
    canvas: &mut Canvas<'_>,
    width: u32,
    height: u32,
    font: &Font,
    menu: &ChatSettingsMenu,
    hovered: Option<ChatSettingsItem>,
    pi_list_hovered: Option<usize>,
) {
    let theme = mutator_theme();
    let divider_color = theme.color(theme.palette().overlays.chat_settings_divider);
    let layout = chat_settings_menu_layout(menu, width, height);
    skins::on(canvas).popup(layout.card, &looks::menu());
    canvas.clipped(layout.viewport, |canvas| {
        render_pi_model_section(canvas, font, &theme, &layout, menu, hovered);
        render_subagent_section(
            canvas,
            font,
            &theme,
            layout.subagents,
            &menu.shown,
            &layout.subagent_chips,
            match hovered {
                Some(ChatSettingsItem::SubagentLimit(index)) => Some(index),
                _ => None,
            },
        );
        for divider in &layout.dividers {
            fill_rect(
                canvas,
                divider.x,
                divider.y,
                divider.width,
                divider.height,
                divider_color,
            );
        }
        render_keep_going_section(canvas, font, &theme, &layout, &menu.shown, hovered);
        render_paths_section(canvas, font, &theme, &layout, &menu.shown, hovered);
        render_coordinator_section(canvas, font, &theme, &layout, menu, hovered);
    });
    draw_scrollbar(canvas, layout.scrollbar);
    if let (Some(state), Some(shown), Some(section)) = (
        menu.pi_model_list,
        menu.shown.pi_model.as_ref(),
        layout.pi_model.as_ref(),
    ) {
        render_pi_model_list(
            canvas,
            font,
            section.field,
            shown,
            state,
            pi_list_hovered,
            width,
            height,
        );
    }
}

fn render_pi_model_section(
    canvas: &mut Canvas<'_>,
    font: &Font,
    theme: &MutatorTheme,
    layout: &ChatSettingsLayout,
    menu: &ChatSettingsMenu,
    hovered: Option<ChatSettingsItem>,
) {
    let (Some(section), Some(shown)) = (&layout.pi_model, &menu.shown.pi_model) else {
        return;
    };
    let palette = &theme.palette().overlays;
    let typography = &theme.typography().overlays;
    let spacing = &theme.spacing().overlays;
    let title_baseline = theme.metric(spacing.chat_settings_title_baseline);
    let detail_line = theme.metric(spacing.chat_settings_detail_line);
    let title_color = theme.color(palette.chat_settings_title);
    let detail_color = theme.color(palette.chat_settings_detail);
    let label_size = theme.text(typography.coordinator_toggle_model);
    draw_fitted_text(
        canvas,
        font,
        section.section.x,
        section.section.y + title_baseline,
        panel_text("settings.pi_model"),
        section.section.width,
        theme.text(typography.chat_settings_title),
        title_color,
    );
    draw_detail(
        canvas,
        font,
        theme,
        shown.explanation(),
        section.section.x,
        section.section.y + title_baseline + detail_line + seeddesk_ui::appearance::metric(4),
        section.section.width,
        detail_color,
    );
    let field = section.field;
    let field_hovered = hovered == Some(ChatSettingsItem::PiModelToggle);
    skins::on(canvas).field(
        field,
        &looks::settings::field(),
        State::REST
            .hovered(field_hovered)
            .focused(menu.pi_model_list.is_some()),
    );
    let baseline = field.y + field.height / 2 + (label_size * 0.36).round() as i32;
    let chevron = seeddesk_ui::appearance::metric(8);
    let chevron_left = field.x + field.width - 12 - chevron;
    draw_fitted_text(
        canvas,
        font,
        field.x + 12,
        baseline,
        &shown.field_text(),
        (chevron_left - field.x - 12 - CHIP_GAP).max(1),
        label_size,
        theme.color(palette.chat_settings_title),
    );
    draw_chevron(
        canvas,
        chevron_left,
        field.y + field.height / 2,
        true,
        detail_color,
        field.y,
        field.y + field.height,
    );
}

fn render_keep_going_section(
    canvas: &mut Canvas<'_>,
    font: &Font,
    theme: &MutatorTheme,
    layout: &ChatSettingsLayout,
    shown: &ChatSettingsShown,
    hovered: Option<ChatSettingsItem>,
) {
    let palette = &theme.palette().overlays;
    let typography = &theme.typography().overlays;
    let spacing = &theme.spacing().overlays;
    let title_baseline = theme.metric(spacing.chat_settings_title_baseline);
    let detail_line = theme.metric(spacing.chat_settings_detail_line);
    let title_color = theme.color(palette.chat_settings_title);
    let section = layout.keep_going;
    let switch = layout.keep_going_switch;
    let enabled = shown.keeps_going();
    draw_fitted_text(
        canvas,
        font,
        section.x,
        section.y + title_baseline,
        panel_text("settings.keep_going"),
        switch.x - section.x - CHIP_GAP,
        theme.text(typography.chat_settings_title),
        title_color,
    );
    // Drawn as the Coordinator switch is: the knob at the end the setting is
    // at, and in the middle while some selected chats keep going and some
    // do not.
    let switch_hovered = hovered == Some(ChatSettingsItem::KeepGoingSwitch);
    skins::on(canvas).switch(
        switch,
        &looks::overlays::coordinator_switch(enabled, switch_hovered, false, switch.height / 2),
        State::REST
            .selected(enabled)
            .mixed(shown.keep_going_mixed())
            .hovered(switch_hovered),
    );
    draw_detail(
        canvas,
        font,
        theme,
        keep_going_card_explanation(shown),
        section.x,
        section.y + title_baseline + detail_line + seeddesk_ui::appearance::metric(4),
        section.width,
        theme.color(palette.chat_settings_detail),
    );
    if let (Some(goal), Some(baseline)) = (shown.shown_keep_going_goal(), layout.keep_going_goal) {
        draw_detail_lines(
            canvas,
            font,
            theme,
            &keep_going_goal_summary(goal),
            section.x,
            baseline,
            section.width,
            title_color,
            KEEP_GOING_GOAL_LINES,
        );
    }
    if let Some(area) = layout.change_goal {
        let lit = hovered == Some(ChatSettingsItem::ChangeKeepGoingGoal);
        let chip_size = theme.text(typography.subagent_chip);
        let label = fit_text_prefix(
            font,
            panel_text("settings.keep_going_change_goal"),
            (area.width - CHIP_GAP * 2).max(1),
            chip_size,
        );
        draw_skinned_button(
            canvas,
            font,
            area,
            &looks::overlays::subagent_chip(false, lit),
            State::REST.hovered(lit),
            area.y + area.height / 2 + (chip_size * 0.36).round() as i32,
            &label,
            chip_size,
            theme.color(palette.chat_settings_chip_label),
        );
    }
}

pub(crate) fn paths_card_explanation(shown: &ChatSettingsShown) -> &'static str {
    panel_text(if shown.several() {
        "settings.paths_selection_detail"
    } else {
        "settings.paths_detail"
    })
}

pub(crate) fn path_access_label(access: crate::PathAccess) -> &'static str {
    panel_text(match access {
        crate::PathAccess::Read => "settings.paths_read",
        crate::PathAccess::ReadWrite => "settings.paths_read_write",
    })
}

fn render_paths_section(
    canvas: &mut Canvas<'_>,
    font: &Font,
    theme: &MutatorTheme,
    layout: &ChatSettingsLayout,
    shown: &ChatSettingsShown,
    hovered: Option<ChatSettingsItem>,
) {
    let palette = &theme.palette().overlays;
    let typography = &theme.typography().overlays;
    let spacing = &theme.spacing().overlays;
    let title_baseline = theme.metric(spacing.chat_settings_title_baseline);
    let detail_line = theme.metric(spacing.chat_settings_detail_line);
    let title_color = theme.color(palette.chat_settings_title);
    let chip_size = theme.text(typography.subagent_chip);
    let chip_label = theme.color(palette.chat_settings_chip_label);
    let section = layout.paths;
    draw_fitted_text(
        canvas,
        font,
        section.x,
        section.y + title_baseline,
        panel_text("settings.paths"),
        section.width,
        theme.text(typography.chat_settings_title),
        title_color,
    );
    draw_detail(
        canvas,
        font,
        theme,
        paths_card_explanation(shown),
        section.x,
        section.y + title_baseline + detail_line + seeddesk_ui::appearance::metric(4),
        section.width,
        theme.color(palette.chat_settings_detail),
    );
    let chip = |canvas: &mut Canvas<'_>, area: Area, label: &str, selected: bool, lit: bool| {
        let label = fit_text_prefix(font, label, (area.width - CHIP_GAP * 2).max(1), chip_size);
        draw_skinned_button(
            canvas,
            font,
            area,
            &looks::overlays::subagent_chip(selected, lit),
            State::REST.selected(selected).hovered(lit),
            area.y + area.height / 2 + (chip_size * 0.36).round() as i32,
            &label,
            chip_size,
            chip_label,
        );
    };
    for (index, (row, grant)) in layout.path_rows.iter().zip(shown.path_grants()).enumerate() {
        // A path is worth more from its end, which names the file or
        // folder itself.
        let path = grant.path.to_string_lossy();
        let fitted = crate::fit_text_suffix(font, &path, row.path.width, chip_size);
        draw_text(
            canvas,
            font,
            row.path.x,
            row.path.y + row.path.height / 2 + (chip_size * 0.36).round() as i32,
            &fitted,
            chip_size,
            title_color,
        );
        let writable = grant.access == crate::PathAccess::ReadWrite;
        chip(
            canvas,
            row.access,
            path_access_label(grant.access),
            writable,
            hovered == Some(ChatSettingsItem::PathAccess(index)),
        );
        chip(
            canvas,
            row.remove,
            "×",
            false,
            hovered == Some(ChatSettingsItem::RemovePath(index)),
        );
    }
    chip(
        canvas,
        layout.add_path,
        panel_text("settings.paths_add"),
        false,
        hovered == Some(ChatSettingsItem::AddPath),
    );
}

fn render_coordinator_section(
    canvas: &mut Canvas<'_>,
    font: &Font,
    theme: &MutatorTheme,
    layout: &ChatSettingsLayout,
    menu: &ChatSettingsMenu,
    hovered: Option<ChatSettingsItem>,
) {
    let palette = &theme.palette().overlays;
    let typography = &theme.typography().overlays;
    let spacing = &theme.spacing().overlays;
    let title_baseline = theme.metric(spacing.chat_settings_title_baseline);
    let detail_line = theme.metric(spacing.chat_settings_detail_line);
    let title_color = theme.color(palette.chat_settings_title);
    let detail_color = theme.color(palette.chat_settings_detail);
    let toggle_name_size = theme.text(typography.coordinator_toggle_name);
    let toggle_model_size = theme.text(typography.coordinator_toggle_model);
    let section = layout.coordinator;
    let shown = &menu.shown;
    let enabled = shown.switched_on();
    let switch = layout.switch;
    draw_fitted_text(
        canvas,
        font,
        section.x,
        section.y + title_baseline,
        panel_text("p0812"),
        switch.x - section.x - CHIP_GAP,
        theme.text(typography.chat_settings_title),
        title_color,
    );
    // Pending widening presses outline the switch in amber without moving the knob until hosts
    // confirm; mixed coordinator selections center the knob.
    let switching_on = menu.pressed == Some(CoordinatorDecisionWire::SwitchOn);
    let switch_hovered = hovered == Some(ChatSettingsItem::CoordinatorSwitch);
    skins::on(canvas).switch(
        switch,
        &looks::overlays::coordinator_switch(
            enabled,
            switch_hovered,
            switching_on,
            switch.height / 2,
        ),
        State::REST
            .selected(enabled)
            .mixed(shown.switch_mixed())
            .hovered(switch_hovered),
    );
    let pressed = menu.pressed.is_some();
    draw_detail(
        canvas,
        font,
        theme,
        if shown.several() {
            selection_coordinator_explanation(shown, pressed)
        } else {
            coordinator_card_explanation(enabled, pressed)
        },
        section.x,
        section.y + title_baseline + detail_line + seeddesk_ui::appearance::metric(4),
        section.width,
        if pressed {
            theme.color(palette.chat_settings_pending)
        } else {
            detail_color
        },
    );
    if let Some(area) = layout.inherit_subagent_limits {
        let selected = shown.inherits_subagent_limits();
        let lit = hovered == Some(ChatSettingsItem::InheritSubagentLimits);
        let switch = Area {
            x: area.x + area.width - switch_size().0,
            width: switch_size().0,
            ..area
        };
        draw_fitted_text(
            canvas,
            font,
            area.x,
            area.y + area.height / 2 + (toggle_model_size * 0.36).round() as i32,
            panel_text("settings.inherit_subagent_limits"),
            switch.x - area.x - CHIP_GAP,
            toggle_model_size,
            title_color,
        );
        skins::on(canvas).switch(
            switch,
            &looks::overlays::coordinator_switch(selected, lit, false, switch.height / 2),
            State::REST
                .selected(selected)
                .mixed(shown.inherit_subagent_limits > 0 && !selected)
                .hovered(lit),
        );
        draw_detail(
            canvas,
            font,
            theme,
            panel_text("settings.inherit_subagent_limits_detail"),
            area.x,
            area.y + area.height + detail_line,
            area.width,
            detail_color,
        );
    }
    let heading_size = theme.text(typography.coordinator_heading);
    let heading_color = theme.color(palette.coordinator_heading);
    for &(heading, baseline) in &layout.model_headings {
        draw_fitted_text(
            canvas,
            font,
            section.x,
            baseline,
            heading,
            section.width,
            heading_size,
            heading_color,
        );
    }
    let dot = theme.metric(spacing.coordinator_toggle_dot);
    let chip_label_color = theme.color(palette.chat_settings_chip_label);
    let chip_chosen_color = theme.color(palette.chat_settings_chip_chosen_label);
    let chosen_detail_color = theme.color(palette.chat_settings_chosen_detail);
    for &(choice, area) in &layout.model_toggles {
        let allowed = shown.allows(choice.key());
        let lit = hovered == Some(ChatSettingsItem::CoordinatorModel(choice));
        let awaiting = menu.pressed.as_ref().is_some_and(|pressed| {
            matches!(pressed, CoordinatorDecisionWire::Allow { key } if key == choice.key())
        });
        skins::on(canvas).button(
            area,
            &looks::overlays::coordinator_model(allowed, lit, awaiting),
            State::REST.selected(allowed).hovered(lit),
        );
        let text_left = area.x + CHIP_GAP + dot + CHIP_GAP;
        let room = area.x + area.width - CHIP_GAP - text_left;
        let (name, model) = coordinator_toggle_lines(font, choice, room);
        let name_baseline = area.y + area.height / 2 - seeddesk_ui::appearance::metric(2);
        rounded_rect(
            canvas,
            area.x + CHIP_GAP,
            name_baseline - dot - seeddesk_ui::appearance::metric(1),
            dot,
            dot,
            dot / 2,
            choice.accent(),
        );
        draw_fitted_text(
            canvas,
            font,
            text_left,
            name_baseline,
            name,
            room,
            toggle_name_size,
            if allowed {
                chip_chosen_color
            } else {
                chip_label_color
            },
        );
        draw_fitted_text(
            canvas,
            font,
            text_left,
            name_baseline + seeddesk_ui::appearance::metric(13),
            model,
            room,
            toggle_model_size,
            if allowed {
                chosen_detail_color
            } else {
                detail_color
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn menu(at: (i32, i32), models: Option<PickerGrid>) -> ChatSettingsMenu {
        ChatSettingsMenu {
            chats: vec!["0".repeat(32)],
            scroll: 0,
            pi_model_list: None,
            at,
            subagent_choices: true,
            shown: ChatSettingsShown {
                chats: 1,
                agent: ChatAgent::chosen(AgentModel::ALL[0]),
                limit: Some(None),
                applying: false,
                working: false,
                coordinators: usize::from(models.is_some()),
                inherit_subagent_limits: 0,
                allowed: std::collections::BTreeMap::new(),
                keep_going: 0,
                keep_going_goal: None,
                paths: Some(crate::ChatPathAccess::default()),
                pi_model: None,
            },
            models,
            pressed: None,
        }
    }

    fn inside(area: Area, card: Area) -> bool {
        area.x >= card.x
            && area.y >= card.y
            && area.x + area.width <= card.x + card.width
            && area.y + area.height <= card.y + card.height
    }

    #[test]
    fn every_control_has_its_own_place_on_the_card() {
        for (width, at, side_by_side) in [(1400, (1000, 112), true), (340, (200, 112), false)] {
            for models in [None, Some(PickerGrid::every_backend())] {
                let coordinator = models.is_some();
                let layout = chat_settings_menu_layout(&menu(at, models), width, 1200);
                let card = layout.card;
                assert!(card.x >= CHAT_MENU_MARGIN);
                assert!(card.x + card.width <= width as i32 - CHAT_MENU_MARGIN);
                assert_eq!(layout.subagents.y == layout.coordinator.y, side_by_side);
                let controls = layout
                    .subagent_chips
                    .iter()
                    .map(|&(_, area)| area)
                    .chain([layout.switch])
                    .chain(layout.inherit_subagent_limits)
                    .chain(layout.model_toggles.iter().map(|&(_, area)| area))
                    .collect::<Vec<_>>();
                assert_eq!(layout.model_toggles.is_empty(), !coordinator);
                assert_eq!(layout.inherit_subagent_limits.is_some(), coordinator);
                for (index, area) in controls.iter().enumerate() {
                    assert!(inside(*area, card), "control {index} lies inside the card");
                    for (other, next) in controls.iter().enumerate() {
                        let apart = area.x + area.width <= next.x
                            || next.x + next.width <= area.x
                            || area.y + area.height <= next.y
                            || next.y + next.height <= area.y;
                        assert!(index == other || apart, "{index} and {other} overlap");
                    }
                }
                assert!(inside(layout.switch, layout.coordinator));
            }
        }
        let tall = chat_settings_menu_layout(
            &menu((1000, 112), Some(PickerGrid::every_backend())),
            1400,
            640,
        );
        assert!(
            tall.card.y + tall.card.height <= 640 - CHAT_MENU_MARGIN,
            "a coordinator's card fits a 640-pixel window: {:?}",
            tall.card
        );
    }

    #[test]
    fn the_toggles_are_the_grids_choices_under_its_headings() {
        let grid = PickerGrid::every_backend();
        let layout = chat_settings_menu_layout(&menu((1000, 112), Some(grid.clone())), 1400, 900);
        assert_eq!(
            layout
                .model_toggles
                .iter()
                .map(|&(choice, _)| choice)
                .collect::<Vec<_>>(),
            grid.choices().collect::<Vec<_>>()
        );
        assert_eq!(
            layout
                .model_headings
                .iter()
                .map(|&(heading, _)| heading)
                .collect::<Vec<_>>(),
            grid.rows()
                .iter()
                .map(|row| row.heading)
                .collect::<Vec<_>>()
        );
        assert_eq!(layout.model_headings.last().unwrap().0, "Every model");
    }

    #[test]
    fn the_card_holds_presses_on_its_text_and_only_controls_act() {
        let menu = menu((1000, 112), Some(PickerGrid::every_backend()));
        let layout = chat_settings_menu_layout(&menu, 1400, 640);
        let card = layout.card;
        let title = (f64::from(card.x + 20), f64::from(card.y + 10));
        assert!(chat_settings_menu_contains(&menu, title, 1400, 640));
        assert_eq!(chat_settings_menu_target(&menu, title, 1400, 640), None);
        let beside = (f64::from(card.x - 3), f64::from(card.y + 10));
        assert!(!chat_settings_menu_contains(&menu, beside, 1400, 640));
        let middle = |area: Area| {
            (
                f64::from(area.x + area.width / 2),
                f64::from(area.y + area.height / 2),
            )
        };
        let (index, chip) = layout.subagent_chips[4];
        assert_eq!(
            chat_settings_menu_target(&menu, middle(chip), 1400, 640),
            Some(ChatSettingsItem::SubagentLimit(index))
        );
        assert_eq!(
            chat_settings_menu_target(&menu, middle(layout.switch), 1400, 640),
            Some(ChatSettingsItem::CoordinatorSwitch)
        );
        let (choice, toggle) = *layout.model_toggles.last().unwrap();
        assert_eq!(choice, PickerChoice::Mixed);
        assert_eq!(
            chat_settings_menu_target(&menu, middle(toggle), 1400, 640),
            Some(ChatSettingsItem::CoordinatorModel(PickerChoice::Mixed))
        );
    }

    #[test]
    fn a_chat_without_a_limit_has_no_choices_but_a_coordinator_switch() {
        let mut menu = menu((1000, 112), None);
        menu.subagent_choices = false;
        let layout = chat_settings_menu_layout(&menu, 1400, 640);
        assert!(layout.subagent_chips.is_empty());
        assert!(inside(layout.switch, layout.card));
        assert!(
            subagent_limit_unavailable_explanation(ChatAgent::chosen(AgentModel::GeminiNeon))
                .starts_with("Gemini's CLI takes no subagent limit")
        );
        assert!(
            subagent_limit_unavailable_explanation(ChatAgent::chosen(AgentModel::CursorGrok))
                .starts_with("Cursor's CLI takes no subagent limit")
        );
    }

    #[test]
    fn every_coordinator_wording_fits_the_card() {
        let font = crate::tests_prelude::test_font();
        let theme = mutator_theme();
        let typography = &theme.typography().overlays;
        let detail_size = theme.text(typography.chat_settings_detail);
        let toggle_name_size = theme.text(typography.coordinator_toggle_name);
        let toggle_model_size = theme.text(typography.coordinator_toggle_model);
        let toggle_dot = theme.metric(theme.spacing().overlays.coordinator_toggle_dot);
        let layout = chat_settings_menu_layout(
            &menu((1000, 112), Some(PickerGrid::every_backend())),
            1400,
            640,
        );
        for (enabled, pressed) in [(true, true), (true, false), (false, true), (false, false)] {
            let explanation = coordinator_card_explanation(enabled, pressed);
            let lines = wrap_text(&font, explanation, layout.coordinator.width, detail_size);
            assert!(lines.len() <= 2, "{explanation:?} wraps to {lines:?}");
        }
        for coordinators in 0..=3 {
            let mut shown = menu((1000, 112), None).shown;
            shown.chats = 3;
            shown.coordinators = coordinators;
            for pressed in [true, false] {
                let explanation = selection_coordinator_explanation(&shown, pressed);
                let lines = wrap_text(&font, explanation, layout.coordinator.width, detail_size);
                assert!(lines.len() <= 2, "{explanation:?} wraps to {lines:?}");
            }
        }
        for &(choice, area) in &layout.model_toggles {
            let room = area.width - CHIP_GAP * 3 - toggle_dot;
            let (name, model) = coordinator_toggle_lines(&font, choice, room);
            assert!(
                text_width(&font, name, toggle_name_size) <= room as f32,
                "{name:?} is wider than its toggle"
            );
            assert!(
                text_width(&font, model, toggle_model_size) <= room as f32,
                "{model:?} is wider than its toggle"
            );
        }
    }

    #[test]
    fn every_pi_model_wording_fits_the_card_and_moves_nothing_under_it() {
        use seeddesk_locale::{presentation, Language, Preferences};
        let font = crate::tests_prelude::test_font();
        let theme = mutator_theme();
        let detail_size = theme.text(theme.typography().overlays.chat_settings_detail);
        let listed = crate::ChatHostPiModelWire {
            provider: "local".to_owned(),
            id: "one".to_owned(),
            name: "One".to_owned(),
        };
        let gone = crate::ChatHostPiModelWire {
            id: "gone".to_owned(),
            ..listed.clone()
        };
        let standings = [
            (PiModelStanding::BeforeStart(PiModelReading::Reading), None),
            (PiModelStanding::BeforeStart(PiModelReading::Listed), None),
            (
                PiModelStanding::BeforeStart(PiModelReading::Listed),
                Some(gone),
            ),
            (
                PiModelStanding::BeforeStart(PiModelReading::NoneOffered),
                None,
            ),
            (PiModelStanding::BeforeStart(PiModelReading::Failed), None),
            (PiModelStanding::Running, None),
            (PiModelStanding::NotRunning, None),
        ];
        for language in [Language::English, Language::German] {
            presentation::with_preferences(
                &Preferences {
                    language,
                    ..Preferences::default()
                },
                || {
                    let mut switches = BTreeSet::new();
                    for (standing, model) in &standings {
                        let mut menu = menu((1000, 112), None);
                        let shown = PiModelShown {
                            standing: *standing,
                            model: model.clone(),
                            models: vec![listed.clone()],
                        };
                        let explanation = shown.explanation();
                        menu.shown.pi_model = Some(shown);
                        let layout = chat_settings_menu_layout(&menu, 1400, 900);
                        let section = layout.pi_model.unwrap().section;
                        let lines = wrap_text(&font, explanation, section.width, detail_size);
                        assert!(lines.len() <= 2, "{explanation:?} wraps to {lines:?}");
                        switches.insert((layout.keep_going_switch.x, layout.keep_going_switch.y));
                    }
                    assert_eq!(switches.len(), 1, "a switch moved with the model's state");
                },
            );
        }
    }

    #[test]
    fn every_files_and_folders_wording_fits_the_card() {
        use seeddesk_locale::{presentation, Language, Preferences};
        let font = crate::tests_prelude::test_font();
        let theme = mutator_theme();
        let typography = &theme.typography().overlays;
        let detail_size = theme.text(typography.chat_settings_detail);
        let chip_size = theme.text(typography.subagent_chip);
        let mut one = menu((1000, 112), None);
        one.shown.paths = Some(crate::ChatPathAccess {
            grants: vec![crate::PathGrant {
                path: std::path::PathBuf::from("/data/project"),
                kind: crate::PathKind::Directory,
                access: crate::PathAccess::ReadWrite,
                granted_by: crate::PathGrantSetter::Person,
            }],
        });
        let mut several = menu((1000, 112), None);
        several.shown.chats = 3;
        several.shown.paths = None;
        for language in [Language::English, Language::German] {
            presentation::with_preferences(
                &Preferences {
                    language,
                    ..Preferences::default()
                },
                || {
                    for (menu, rows) in [(&one, 1), (&several, 0)] {
                        let layout = chat_settings_menu_layout(menu, 1400, 900);
                        assert_eq!(layout.path_rows.len(), rows);
                        let explanation = paths_card_explanation(&menu.shown);
                        let lines = wrap_text(&font, explanation, layout.paths.width, detail_size);
                        assert!(lines.len() <= 2, "{explanation:?} wraps to {lines:?}");
                        let add = panel_text("settings.paths_add");
                        assert!(
                            text_width(&font, add, chip_size)
                                <= (layout.add_path.width - CHIP_GAP * 2) as f32,
                            "{add:?} fits its control"
                        );
                        for row in &layout.path_rows {
                            assert!(inside(row.access, layout.paths));
                            assert!(inside(row.remove, layout.paths));
                            for access in [crate::PathAccess::Read, crate::PathAccess::ReadWrite] {
                                let label = path_access_label(access);
                                assert!(
                                    text_width(&font, label, chip_size)
                                        <= (row.access.width - CHIP_GAP * 2) as f32,
                                    "{label:?} fits its control"
                                );
                            }
                        }
                    }
                },
            );
        }
    }
}
