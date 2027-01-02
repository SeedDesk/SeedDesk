//! Choosing the model a Pi chat uses: what the New Chat picker's field and the
//! Settings card's section say and offer, and the list either field opens.

use super::*;
use crate::ui::view::panels_localization::text as panel_text;
use crate::ChatHostPiModelWire;

/// How far reading the models Pi offers has come.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum PiModelReading {
    #[default]
    Reading,
    Listed,
    /// Pi answered, and has no model to offer.
    NoneOffered,
    Failed,
}

/// The models Pi itself lists, as far as this window has read them. One
/// listing serves the picker and the Settings card; a later reading replaces it
/// once it is there.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PiModelListing {
    pub(crate) models: Vec<ChatHostPiModelWire>,
    pub(crate) reading: PiModelReading,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PiModelStanding {
    /// Pi has not answered in the chat yet. The choice waits for its start, and
    /// Pi's own default is one of the choices.
    BeforeStart(PiModelReading),
    /// Pi runs in the chat and says what it offers and uses.
    Running,
    /// Pi answered in the chat before and is not there to be asked now.
    NotRunning,
}

/// What a Pi model field shows, and what its list offers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PiModelShown {
    pub(crate) standing: PiModelStanding,
    /// The chosen model, or the one Pi uses. Before Pi's start, `None` is its
    /// own default.
    pub(crate) model: Option<ChatHostPiModelWire>,
    pub(crate) models: Vec<ChatHostPiModelWire>,
}

impl PiModelShown {
    fn offers_default(&self) -> bool {
        matches!(self.standing, PiModelStanding::BeforeStart(_))
    }

    /// How many rows the list has: none while there is nothing to choose
    /// between, when the field opens no list.
    pub(crate) fn rows(&self) -> usize {
        match self.standing {
            PiModelStanding::BeforeStart(PiModelReading::Listed) => self.models.len() + 1,
            PiModelStanding::Running => self.models.len(),
            PiModelStanding::BeforeStart(_) | PiModelStanding::NotRunning => 0,
        }
    }

    /// Whether a press on the field has Pi asked for its models once more.
    pub(crate) fn can_read_again(&self) -> bool {
        matches!(
            self.standing,
            PiModelStanding::BeforeStart(PiModelReading::NoneOffered | PiModelReading::Failed)
        )
    }

    /// The model on `row`, or `None` for Pi's default and for no row at all.
    pub(crate) fn row_model(&self, row: usize) -> Option<&ChatHostPiModelWire> {
        let index = if self.offers_default() {
            row.checked_sub(1)?
        } else {
            row
        };
        self.models.get(index)
    }

    pub(crate) fn row_label(&self, row: usize) -> String {
        match self.row_model(row) {
            Some(model) => pi_model_label(model),
            None if row == 0 && self.offers_default() => {
                panel_text("settings.pi_model_default").to_owned()
            }
            None => String::new(),
        }
    }

    /// The row of the model in use, if the list has it.
    pub(crate) fn selected_row(&self) -> Option<usize> {
        let Some(model) = &self.model else {
            return self.offers_default().then_some(0);
        };
        self.models
            .iter()
            .position(|known| same_pi_model(known, model))
            .map(|index| index + usize::from(self.offers_default()))
    }

    /// What the field itself reads: the model, or why it names none.
    pub(crate) fn field_text(&self) -> String {
        if let Some(model) = &self.model {
            // The list has the newest display name of a model chosen earlier.
            let listed = self.models.iter().find(|known| same_pi_model(known, model));
            return pi_model_label(listed.unwrap_or(model));
        }
        panel_text(match self.standing {
            PiModelStanding::BeforeStart(PiModelReading::Reading) => "settings.pi_model_reading",
            PiModelStanding::BeforeStart(PiModelReading::Listed) => "settings.pi_model_default",
            PiModelStanding::BeforeStart(PiModelReading::NoneOffered) => "settings.pi_model_none",
            PiModelStanding::BeforeStart(PiModelReading::Failed) => "settings.pi_model_failed",
            PiModelStanding::Running => "settings.pi_model_choose",
            PiModelStanding::NotRunning => "settings.pi_model_not_running",
        })
        .to_owned()
    }

    /// The sentence beside the field: what choosing changes, or why nothing can
    /// be chosen and what to do about it.
    pub(crate) fn explanation(&self) -> &'static str {
        panel_text(match self.standing {
            PiModelStanding::BeforeStart(PiModelReading::Reading) => {
                "settings.pi_model_reading_detail"
            }
            PiModelStanding::BeforeStart(PiModelReading::Listed)
                if self.selected_row().is_none() =>
            {
                "settings.pi_model_gone_detail"
            }
            PiModelStanding::BeforeStart(PiModelReading::Listed) => "settings.pi_model_detail",
            PiModelStanding::BeforeStart(PiModelReading::NoneOffered) => {
                "settings.pi_model_none_detail"
            }
            PiModelStanding::BeforeStart(PiModelReading::Failed) => {
                "settings.pi_model_failed_detail"
            }
            PiModelStanding::Running => "settings.pi_model_running_detail",
            PiModelStanding::NotRunning => "settings.pi_model_not_running_detail",
        })
    }
}

/// The picker's Pi model field and the list it has open.
pub(crate) struct PickerPiModelView {
    pub(crate) shown: PiModelShown,
    pub(crate) list: Option<PiModelListState>,
    /// Whether the keyboard is on the field or the pointer over it.
    pub(crate) lit: bool,
}

/// A list's keyboard-highlighted row and, where the window clips a long list,
/// its first visible one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PiModelListState {
    pub(crate) highlighted: usize,
    pub(crate) first: usize,
}

impl PiModelListState {
    pub(crate) fn highlight(&mut self, highlighted: usize, visible: usize) {
        let visible = visible.max(1);
        self.highlighted = highlighted;
        if highlighted < self.first {
            self.first = highlighted;
        } else if highlighted >= self.first + visible {
            self.first = highlighted + 1 - visible;
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PiModelListLayout {
    pub(crate) card: Area,
    /// Every visible row, top to bottom, by its place in the list.
    pub(crate) rows: Vec<(usize, Area)>,
}

impl PiModelListLayout {
    pub(crate) fn row_at(&self, position: (f64, f64)) -> Option<usize> {
        popup_menu_item_at(self.rows.clone(), position)
    }
}

/// Names are display text; a model is its provider and its ID.
pub(crate) fn same_pi_model(left: &ChatHostPiModelWire, right: &ChatHostPiModelWire) -> bool {
    left.provider == right.provider && left.id == right.id
}

/// How a Pi model is named in its field and list: its display name, or its ID
/// where Pi supplies none, followed by the provider that serves it.
pub(crate) fn pi_model_label(model: &ChatHostPiModelWire) -> String {
    let name = model.name.trim();
    let label = if name.is_empty() {
        model.id.as_str()
    } else {
        name
    };
    format!("{label} · {}", model.provider)
}

/// How many Pi model rows fit in one list at this window height.
pub(crate) fn pi_model_list_rows(count: usize, height: u32) -> usize {
    let height = i32::try_from(height).unwrap_or(i32::MAX);
    let room = (height - CHAT_MENU_MARGIN * 2 - CHAT_MENU_PADDING * 2) / chat_menu_item_height();
    count.min(usize::try_from(room.max(1)).unwrap_or(1)).max(1)
}

/// Lays out a Pi model list hanging below `anchor`, showing `state.first` and
/// as many rows as fit. It floats over the window instead of changing the card
/// that raised it.
pub(crate) fn pi_model_list_layout(
    anchor: Area,
    count: usize,
    state: PiModelListState,
    width: u32,
    height: u32,
) -> PiModelListLayout {
    let theme = mutator_theme();
    let list_width = theme.metric(theme.spacing().dialogs.new_app_location_list_width);
    let visible = pi_model_list_rows(count, height);
    let first = state.first.min(count.saturating_sub(visible));
    let shown = (first..first + visible.min(count)).collect::<Vec<_>>();
    let (card, rows) = popup_menu_layout(
        (anchor.x, anchor.y + anchor.height + 2),
        &shown,
        anchor.width.max(list_width),
        width,
        height,
    );
    PiModelListLayout { card, rows }
}

/// Draws the list `state` has open under `anchor` over whatever raised it.
#[allow(clippy::too_many_arguments)]
pub(in crate::ui::view) fn render_pi_model_list(
    canvas: &mut Canvas<'_>,
    font: &Font,
    anchor: Area,
    shown: &PiModelShown,
    state: PiModelListState,
    hovered: Option<usize>,
    width: u32,
    height: u32,
) {
    let layout = pi_model_list_layout(anchor, shown.rows(), state, width, height);
    let menu_baseline = crate::ui::view::chat_menu_text_baseline();
    let menu_size = crate::ui::view::chat_menu_text_size();
    let menu_color = crate::ui::view::chat_menu_text_color();
    skins::on(canvas).menu_panel(layout.card, &looks::menu());
    let item_look = looks::menu_item();
    let lit = hovered.unwrap_or(state.highlighted);
    let selected = shown.selected_row();
    let tick = seeddesk_ui::appearance::metric(18);
    for &(row, area) in &layout.rows {
        skins::on(canvas).menu_item(
            area,
            &item_look,
            State::REST
                .hovered(hovered == Some(row))
                .selected(lit == row),
        );
        let baseline = area.y + menu_baseline;
        if selected == Some(row) {
            draw_text(
                canvas,
                font,
                area.x + CHAT_MENU_TEXT_LEFT,
                baseline,
                "✓",
                menu_size,
                menu_color,
            );
        }
        let text_left = area.x + CHAT_MENU_TEXT_LEFT + tick;
        draw_fitted_text(
            canvas,
            font,
            text_left,
            baseline,
            &shown.row_label(row),
            (area.x + area.width - CHAT_MENU_TEXT_LEFT - text_left).max(1),
            menu_size,
            menu_color,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(id: &str) -> ChatHostPiModelWire {
        ChatHostPiModelWire {
            provider: "local".to_owned(),
            id: id.to_owned(),
            name: id.to_owned(),
        }
    }

    fn shown(standing: PiModelStanding, chosen: Option<&str>) -> PiModelShown {
        PiModelShown {
            standing,
            model: chosen.map(model),
            models: vec![model("one"), model("two")],
        }
    }

    #[test]
    fn before_pi_starts_its_default_is_the_first_choice() {
        let listed = PiModelStanding::BeforeStart(PiModelReading::Listed);
        let untouched = shown(listed, None);
        assert_eq!(untouched.rows(), 3);
        assert_eq!(untouched.selected_row(), Some(0));
        assert_eq!(untouched.row_model(0), None);
        assert_eq!(untouched.row_label(0), untouched.field_text());
        let chosen = shown(listed, Some("two"));
        assert_eq!(chosen.selected_row(), Some(2));
        assert_eq!(chosen.field_text(), "two · local");
        let running = shown(PiModelStanding::Running, Some("two"));
        assert_eq!(running.rows(), 2);
        assert_eq!(running.selected_row(), Some(1));
        assert_eq!(running.row_model(0), Some(&model("one")));
    }

    #[test]
    fn a_field_without_choices_says_why_and_opens_no_list() {
        let mut texts = BTreeSet::new();
        for standing in [
            PiModelStanding::BeforeStart(PiModelReading::Reading),
            PiModelStanding::BeforeStart(PiModelReading::NoneOffered),
            PiModelStanding::BeforeStart(PiModelReading::Failed),
            PiModelStanding::NotRunning,
        ] {
            let empty = PiModelShown {
                models: Vec::new(),
                ..shown(standing, None)
            };
            assert_eq!(empty.rows(), 0);
            assert!(texts.insert(empty.field_text()), "{standing:?}");
            assert!(texts.insert(empty.explanation().to_owned()), "{standing:?}");
        }
        // A choice stays named while its list cannot be read.
        let kept = shown(
            PiModelStanding::BeforeStart(PiModelReading::Failed),
            Some("two"),
        );
        assert_eq!(kept.field_text(), "two · local");
        assert!(kept.can_read_again());
    }

    #[test]
    fn a_long_list_scrolls_with_its_highlight() {
        let mut list = PiModelListState::default();
        list.highlight(9, 4);
        assert_eq!((list.highlighted, list.first), (9, 6));
        list.highlight(7, 4);
        assert_eq!(list.first, 6);
        list.highlight(0, 4);
        assert_eq!(list.first, 0);
    }
}
