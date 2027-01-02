use super::*;
use crate::themed_focus_or;
use crate::ui::view::panels_localization::text as panel_text;

pub(crate) const PICKER_MARGIN: i32 = 24;
pub(crate) const PICKER_PADDING: i32 = 24;
const PICKER_OPTION_GAP: i32 = 16;
const PICKER_ROW_HEADING_RISE: i32 = 10;

pub(crate) struct PickerLayout {
    pub(crate) card: Area,
    /// Every option's tile, in the order its [`PickerGrid`] offers them. Tier
    /// choices wrap over bounded rows, and the mixed tile spans its row.
    pub(crate) options: Vec<(PickerChoice, Area)>,
    /// The model dropdown inside the Pi provider's tile, when Pi is offered.
    pub(crate) pi_model_field: Option<Area>,
    /// Each row's heading, the baseline it is drawn on above that row, and
    /// whether it is the row of security models, whose heading also says what
    /// its chats promise.
    pub(crate) row_headings: Vec<(&'static str, i32, bool)>,
    pub(crate) form: Option<NewAppFormLayout>,
}

/// Where a tile's lines stand below its top, and how large they are, at the
/// person's text size. A tile loses its description, then its dots and size,
/// then its second line as the window leaves it less height, so that no line
/// is drawn over another or past the tile's edge.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PickerTileText {
    pub(crate) inset: i32,
    /// The top of the backend dots, in a tile tall enough to carry them.
    pub(crate) dots_top: Option<i32>,
    /// Each line's text size and baseline.
    pub(crate) headline: (f32, i32),
    pub(crate) subhead: Option<(f32, i32)>,
    pub(crate) description: Option<(f32, i32)>,
}

/// The Pi provider's model dropdown sits in the lower part of its tile,
/// clear of the tile's center so a press on the tile itself still starts a Pi
/// chat on the chosen or default model.
pub(crate) fn picker_pi_model_field_area(tile: Area) -> Area {
    let inset = 12_i32.min(tile.width / 8).max(0);
    let height = (tile.height / 3)
        .clamp(12, 26)
        .min(tile.height.saturating_sub(4));
    Area {
        x: tile.x + inset,
        y: tile.y + tile.height - 4 - height,
        width: (tile.width - inset * 2).max(1),
        height: height.max(1),
    }
}

pub(crate) fn picker_tile_text(height: i32) -> PickerTileText {
    let theme = mutator_theme();
    let line = |size: f32, baseline: i32| (theme.text(size), theme.metric(baseline));
    if height >= theme.metric(84) {
        PickerTileText {
            inset: 18,
            dots_top: Some(theme.metric(14)),
            headline: line(17.0, 42),
            subhead: Some(line(13.0, 62)),
            description: Some(line(theme.typography().dialogs.picker_description, 80)),
        }
    } else if height >= theme.metric(48) {
        PickerTileText {
            inset: 12,
            dots_top: None,
            headline: line(17.0, 22),
            subhead: Some(line(13.0, 39)),
            description: None,
        }
    } else if height >= theme.metric(34) {
        PickerTileText {
            inset: 12,
            dots_top: None,
            headline: line(11.0, 15),
            subhead: Some(line(9.0, 31)),
            description: None,
        }
    } else {
        let size = theme.text(11.0).min(height as f32 * 0.75);
        PickerTileText {
            inset: 12,
            dots_top: None,
            headline: (size, (height + (size * 0.7) as i32) / 2),
            subhead: None,
            description: None,
        }
    }
}

pub(crate) fn picker_layout(
    sidebar: i32,
    width: u32,
    height: u32,
    form: bool,
    grid: &PickerGrid,
) -> PickerLayout {
    let theme = mutator_theme();
    let spacing = &theme.spacing().dialogs;
    let picker_card_width = theme.metric(spacing.picker_card_width);
    let picker_card_height = theme.metric(spacing.picker_card_height);
    let picker_options_top = theme.metric(spacing.picker_options_top);
    let picker_option_height = theme.metric(spacing.picker_option_height);
    let picker_footer_height = theme.metric(spacing.picker_footer_height);
    let picker_row_gap = theme.metric(spacing.picker_row_gap);
    let width = i32::try_from(width).unwrap_or(i32::MAX);
    let height = i32::try_from(height).unwrap_or(i32::MAX);
    let content_left = sidebar;
    let content_width = width.saturating_sub(content_left).max(1);
    let card_width = picker_card_width
        .min(content_width.saturating_sub(PICKER_MARGIN * 2))
        .max(1);
    let rows = i32::try_from(grid.rows().len()).unwrap_or(1).max(1);
    let continuation_rows = i32::try_from(grid.continuation_rows()).unwrap_or(0);
    let heading_gaps = (rows - 1 - continuation_rows).max(0);
    // The security models' row and any wrapped continuation subrow (such as a 2x2
    // Flagship group) expand the card rather than squeezing every other tile;
    // the window's height still bounds it.
    let security_rows = i32::try_from(grid.security_rows()).unwrap_or(0);
    let tallest = picker_card_height
        .saturating_add(security_rows * (picker_option_height + picker_row_gap))
        .saturating_add(continuation_rows * (picker_option_height + PICKER_OPTION_GAP));
    // A grid offering fewer rows than the catalog declares, because a
    // backend is not set up, ends its card below its last row rather than
    // leaving the rest of the card standing empty.
    let wanted_gaps_height = heading_gaps * picker_row_gap + continuation_rows * PICKER_OPTION_GAP;
    let tiles_height = tallest.min(
        picker_options_top
            + rows * picker_option_height
            + wanted_gaps_height
            + picker_footer_height,
    );
    let full_height = if form {
        tiles_height + new_app_form_height() + NEW_APP_FOOTER_EXTRA
    } else {
        tiles_height
    };
    let card_height = full_height
        .min(height.saturating_sub(PICKER_MARGIN * 2))
        .max(1);
    let card = Area {
        x: content_left + (content_width - card_width) / 2,
        y: ((height - card_height) / 2).max(0),
        width: card_width,
        height: card_height,
    };
    let grid_width = (card_width - PICKER_PADDING * 2).max(1);
    let footer_height = if form {
        picker_footer_height + NEW_APP_FOOTER_EXTRA
    } else {
        picker_footer_height
    };
    // The rows and the gaps between them share whatever height the card has
    // below its heading, so a window too short for the whole card draws a
    // shorter grid rather than one running out of its card.
    let wanted_options_top = if form {
        picker_options_top + new_app_form_height()
    } else {
        picker_options_top
    };
    let options_top = wanted_options_top.min(card_height - rows).max(0);
    // The form takes exactly the band the tiles were moved down by, whatever
    // is left of it in a card the window forced shorter: the fields shrink
    // toward the grid rather than being drawn over it.
    let form = form.then(|| {
        let band_bottom = (options_top - NEW_APP_FORM_BOTTOM_GAP).max(0);
        let band_top = theme.metric(spacing.new_app_form_top).min(band_bottom);
        let band = (band_bottom - band_top).max(3);
        // The interactive row is one line and stays one line: it is taken off
        // the band before the fields divide what is left, and a card the
        // window forced shorter never gives it more than a third of the band.
        let interactive_row = (NEW_APP_INTERACTIVE_GAP
            + theme.metric(spacing.new_app_interactive_height))
        .min(band / 3)
        .max(1);
        let interactive_gap = NEW_APP_INTERACTIVE_GAP.min(interactive_row / 2);
        let interactive_height = (interactive_row - interactive_gap).max(1);
        let fields = (band - interactive_row).max(2);
        let title_height = theme
            .metric(spacing.new_app_title_height)
            .min(fields / 2)
            .max(1);
        let gap = theme
            .metric(spacing.new_app_field_gap)
            .min((fields - title_height).max(0) / 2);
        let description_height =
            (fields - title_height - gap).clamp(1, new_app_description_height().max(1));
        // The title's row opens with the location box, which says where the
        // directory the title names goes; the title takes the rest of the
        // row, and never less than two thirds of it.
        let location = Area {
            x: card.x + PICKER_PADDING,
            y: card.y + band_top,
            width: theme
                .metric(spacing.new_app_location_width)
                .min(grid_width / 3)
                .max(1),
            height: title_height,
        };
        let title_left = location.x + location.width + NEW_APP_LOCATION_GAP;
        let title = Area {
            x: title_left,
            width: (card.x + PICKER_PADDING + grid_width - title_left).max(1),
            ..location
        };
        let description = Area {
            x: card.x + PICKER_PADDING,
            y: title.y + title_height + gap,
            width: grid_width,
            height: description_height,
        };
        let create_height = theme
            .metric(spacing.new_app_create_height)
            .min(NEW_APP_FOOTER_EXTRA);
        let create_width = theme.metric(spacing.new_app_create_width).min(grid_width);
        NewAppFormLayout {
            location,
            title,
            description,
            interactive: Area {
                y: description.y + description.height + interactive_gap,
                height: interactive_height,
                ..description
            },
            create: Area {
                x: card.x + card_width - PICKER_PADDING - create_width,
                y: (card.y + card_height - footer_height
                    + (NEW_APP_FOOTER_EXTRA - create_height) / 2)
                    .max(card.y),
                width: create_width,
                height: create_height,
            },
        }
    });
    let grid_height = (card_height - options_top - footer_height).max(rows);
    let option_height = picker_option_height
        .min((grid_height - wanted_gaps_height) / rows)
        .max(1);
    let available_gaps = (grid_height - option_height * rows).max(0);
    let (row_gap, continuation_gap) = if wanted_gaps_height == 0 {
        (0, 0)
    } else if available_gaps >= wanted_gaps_height {
        (picker_row_gap, PICKER_OPTION_GAP)
    } else {
        let scaled_heading =
            (picker_row_gap * available_gaps / wanted_gaps_height).clamp(0, picker_row_gap);
        let scaled_continuation =
            (PICKER_OPTION_GAP * available_gaps / wanted_gaps_height).clamp(0, PICKER_OPTION_GAP);
        (scaled_heading, scaled_continuation)
    };
    let mut row_tops = Vec::with_capacity(grid.rows().len());
    let mut current_y = card.y + options_top;
    for (index, row) in grid.rows().iter().enumerate() {
        if index > 0 {
            current_y += option_height
                + if row.is_continuation() {
                    continuation_gap
                } else {
                    row_gap
                };
        }
        row_tops.push(current_y);
    }
    let options: Vec<(PickerChoice, Area)> = grid
        .rows()
        .iter()
        .enumerate()
        .flat_map(|(row, options)| {
            let columns = i32::try_from(options.choices.len()).unwrap_or(1).max(1);
            let option_width = ((grid_width - PICKER_OPTION_GAP * (columns - 1)) / columns).max(1);
            let y = row_tops[row];
            options
                .choices
                .iter()
                .enumerate()
                .map(move |(column, choice)| {
                    let column = i32::try_from(column).unwrap_or(0);
                    (
                        *choice,
                        Area {
                            x: card.x
                                + PICKER_PADDING
                                + column * (option_width + PICKER_OPTION_GAP),
                            y,
                            width: option_width,
                            height: option_height,
                        },
                    )
                })
        })
        .collect();
    let row_headings = grid
        .rows()
        .iter()
        .enumerate()
        .map(|(row, options)| {
            let security = options.is_security();
            (
                options.heading,
                row_tops[row] - theme.metric(PICKER_ROW_HEADING_RISE),
                security,
            )
        })
        .collect();
    let pi_model_field = options.iter().find_map(|(choice, area)| match choice {
        PickerChoice::Single(model) if model.backend() == Some(Backend::Pi) => {
            Some(picker_pi_model_field_area(*area))
        }
        _ => None,
    });
    PickerLayout {
        card,
        options,
        pi_model_field,
        row_headings,
        form,
    }
}

/// The models a flake hunt may repair with: New Chat's single models, of the
/// providers a repair can run on.
pub(crate) fn repair_picker_grid(
    enabled: &std::collections::BTreeSet<Backend>,
    security: crate::SecurityOffer,
) -> PickerGrid {
    let repairing = enabled
        .iter()
        .copied()
        .filter(|backend| crate::flake_hunt::repairs_run_on(*backend))
        .collect();
    PickerGrid::offering_with_security(&repairing, security).without_mixed()
}

#[allow(clippy::too_many_arguments)]
pub(in crate::ui::view) fn render_picker(
    canvas: &mut Canvas<'_>,
    sidebar: i32,
    width: u32,
    height: u32,
    font: &Font,
    highlighted: PickerChoice,
    enabled_providers: &std::collections::BTreeSet<Backend>,
    security: crate::SecurityOffer,
    duplicating: bool,
    fleet: bool,
    flake_hunt: bool,
    new_app: Option<&NewAppForm>,
    location_hover: Option<usize>,
    caret_visible: bool,
    pi_model: Option<&crate::PickerPiModelView>,
    pi_list_hovered: Option<usize>,
) {
    let theme = mutator_theme();
    let palette = theme.palette();
    let typography = &theme.typography().dialogs;
    let dot_radius = theme.shape().dialogs.picker_backend_dot;
    let grid = if flake_hunt {
        repair_picker_grid(enabled_providers, security)
    } else {
        PickerGrid::offering_with_security(enabled_providers, security)
    };
    let layout = picker_layout(sidebar, width, height, new_app.is_some(), &grid);
    let pixel_width = i32::try_from(width).unwrap_or(i32::MAX);
    let pixel_height = i32::try_from(height).unwrap_or(i32::MAX);
    veil_rect(
        canvas,
        sidebar,
        0,
        pixel_width.saturating_sub(sidebar),
        pixel_height,
        theme.veil(palette.card.veil),
    );
    let card = layout.card;
    skins::on(canvas).dialog(card, &looks::card());
    let card_room = (card.width - PICKER_PADDING * 2).max(1);
    draw_fitted_text(
        canvas,
        font,
        card.x + PICKER_PADDING,
        card.y + theme.metric(46),
        if duplicating {
            panel_text("p0644")
        } else if fleet {
            panel_text("p0645")
        } else if flake_hunt {
            panel_text("flake_hunt.picker_title")
        } else if new_app.is_some() {
            panel_text("p0646")
        } else {
            panel_text("p0647")
        },
        card_room,
        theme.text(typography.title),
        theme.color(palette.dialogs.title),
    );
    draw_fitted_text(
        canvas,
        font,
        card.x + PICKER_PADDING,
        card.y + theme.metric(72),
        if duplicating {
            panel_text("p0648")
        } else if fleet {
            panel_text("p0649")
        } else if new_app.is_some() {
            panel_text("p0650")
        } else {
            panel_text("p0651")
        },
        card_room,
        theme.text(typography.subtitle),
        theme.color(palette.dialogs.subtitle),
    );
    if let (Some(form), Some(form_layout)) = (new_app, layout.form) {
        render_new_app_form(canvas, font, card, form, form_layout, caret_visible);
    }
    let row_heading_size = theme.text(typography.picker_row_heading);
    let row_heading_color = theme.color(palette.dialogs.picker_row_heading);
    let hint_color = theme.color(palette.dialogs.picker_hint);
    for (heading, baseline, security) in &layout.row_headings {
        if heading.is_empty() {
            continue;
        }
        draw_text(
            canvas,
            font,
            card.x + PICKER_PADDING,
            *baseline,
            heading,
            row_heading_size,
            row_heading_color,
        );
        // A security model's promise is said where the row is named as well as on
        // its tile, so even a tile too short for its description keeps it.
        if *security {
            let note_left = card.x
                + PICKER_PADDING
                + text_width(font, heading, row_heading_size).ceil() as i32
                + 10;
            draw_fitted_text(
                canvas,
                font,
                note_left,
                *baseline,
                crate::SECURITY_MODELS_PROMISE,
                (card.x + card.width - PICKER_PADDING - note_left).max(1),
                row_heading_size,
                hint_color,
            );
        }
    }
    let headline_color = theme.color(palette.dialogs.picker_headline);
    let subhead_color = theme.color(palette.dialogs.picker_subhead);
    let description_color = theme.color(palette.dialogs.picker_description);
    for &(choice, area) in &layout.options {
        let accent = choice.accent();
        let chosen = choice == highlighted;
        skins::on(canvas).button(
            area,
            &looks::dialogs::picker_tile(chosen.then(|| themed_focus_or(accent))),
            State::REST.selected(chosen).focused(chosen),
        );
        // A model's tile carries its backend's dot. The mixed tile carries
        // every enabled backend's, because those are the ones it hands turns
        // to.
        let dots = Backend::ALL
            .into_iter()
            .filter(|backend| match choice {
                PickerChoice::Single(model) => model.backend() == Some(*backend),
                PickerChoice::Mixed => enabled_providers.contains(backend),
            })
            .map(Backend::accent);
        let tile = picker_tile_text(area.height);
        let inset = tile.inset;
        if let Some(top) = tile.dots_top {
            for (index, dot) in dots.enumerate() {
                let offset = i32::try_from(index).unwrap_or(0) * 16;
                rounded_rect(
                    canvas,
                    area.x + inset + offset,
                    area.y + top,
                    10,
                    10,
                    dot_radius,
                    dot,
                );
            }
        }
        let text_width_limit = area.width - inset * 2;
        let (headline_size, headline_drop) = tile.headline;
        let headline_baseline = area.y + headline_drop;
        // A security model's tile is offered only because an account is
        // confirmed to serve it, so it carries the badge that account does.
        let badge = match choice {
            PickerChoice::Single(model) => model.security_offering().map(SecurityBadge::confirmed),
            PickerChoice::Mixed => None,
        };
        let badge_size = (headline_size * 0.7).max(8.0);
        let badge_width = badge.map_or(0, |badge| {
            SECURITY_BADGE_GAP + security_badge_width(font, badge, badge_size)
        });
        let headline = fit_text_prefix(
            font,
            choice.headline(),
            (text_width_limit - badge_width).max(1),
            headline_size,
        );
        draw_text(
            canvas,
            font,
            area.x + inset,
            headline_baseline,
            &headline,
            headline_size,
            headline_color,
        );
        if let Some(badge) = badge {
            render_security_badge(
                canvas,
                font,
                area.x
                    + inset
                    + text_width(font, &headline, headline_size).ceil() as i32
                    + SECURITY_BADGE_GAP,
                headline_baseline,
                badge_size,
                badge,
            );
        }
        let is_pi = matches!(
            choice,
            PickerChoice::Single(model) if model.backend() == Some(Backend::Pi)
        );
        if let Some(pi_model) = pi_model.filter(|_| is_pi) {
            let field = picker_pi_model_field_area(area);
            if field.y - area.y >= theme.metric(50) {
                let description_size = theme
                    .text(9.5)
                    .min(theme.text(typography.picker_description) * 0.75);
                draw_fitted_text(
                    canvas,
                    font,
                    area.x + inset,
                    field.y - 5,
                    if pi_model.shown.rows() == 0 {
                        pi_model.shown.explanation()
                    } else {
                        choice.description()
                    },
                    text_width_limit,
                    description_size,
                    description_color,
                );
            }
            let field_focused = pi_model.lit || pi_model.list.is_some();
            skins::on(canvas).field(
                field,
                &looks::dialogs::new_app_field(field_focused),
                State::REST.focused(field_focused),
            );
            let label_size = theme
                .text(typography.new_app_field)
                .min(field.height as f32 * 0.55);
            let baseline = field.y + field.height / 2 + (label_size * 0.36).round() as i32;
            let chevron = seeddesk_ui::appearance::metric(7);
            let chevron_left = field.x + field.width - 8 - chevron;
            draw_fitted_text(
                canvas,
                font,
                field.x + 8,
                baseline,
                &pi_model.shown.field_text(),
                (chevron_left - field.x - 8 - 4).max(1),
                label_size,
                theme.color(palette.field.text),
            );
            draw_chevron(
                canvas,
                chevron_left,
                field.y + field.height / 2,
                true,
                theme.color(palette.dialogs.new_app_chevron),
                field.y,
                field.y + field.height,
            );
            continue;
        }
        for (line, text, color) in [
            (tile.subhead, choice.subhead(), subhead_color),
            (tile.description, choice.description(), description_color),
        ] {
            let Some((size, baseline)) = line else {
                continue;
            };
            draw_fitted_text(
                canvas,
                font,
                area.x + inset,
                area.y + baseline,
                text,
                text_width_limit,
                size,
                color,
            );
        }
    }
    draw_centered_text(
        canvas,
        font,
        card.x + card.width / 2,
        card.y + card.height - theme.metric(18),
        if new_app.is_some() {
            panel_text("p0652")
        } else if fleet {
            panel_text("p0653")
        } else if pi_model.is_some() {
            panel_text("settings.pi_model_picker_keys")
        } else {
            panel_text("p0654")
        },
        theme.text(typography.picker_hint),
        hint_color,
    );
    // The location list drops down over everything the card draws, the
    // tiles included, because it is the card's own popup.
    if let (Some(form), Some(form_layout)) = (new_app, layout.form) {
        if let Some(list) = form.location_list {
            let list_layout = new_app_location_list_layout(
                form_layout.location,
                form.locations.len(),
                list.first,
                width,
                height,
            );
            render_new_app_location_list(canvas, font, form, &list_layout, location_hover);
        }
    }
    if let (Some(pi_model), Some(field)) = (pi_model, layout.pi_model_field) {
        if let Some(list) = pi_model.list {
            crate::ui::view::render_pi_model_list(
                canvas,
                font,
                field,
                &pi_model.shown,
                list,
                pi_list_hovered,
                width,
                height,
            );
        }
    }
}
