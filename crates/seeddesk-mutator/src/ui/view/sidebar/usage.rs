use super::*;
use crate::{themed, themed_metric};

/// Height of one usage row (3 bands: backend/facts/share, meter bar, and limit label).
pub(crate) fn usage_row_height() -> i32 {
    themed_metric(|spacing| spacing.sidebar.usage_row_height)
}
pub(crate) const USAGE_ROW_GAP: i32 = 6;
const USAGE_ROWS: i32 = Backend::ACCOUNT_BACKED.len() as i32;
/// Baseline height reserved above Merge Manager; extra rows borrow from the chat list above and
/// unused rows return space to it.
pub(crate) fn base_usage_panel_height() -> i32 {
    usage_row_height() * USAGE_ROWS + USAGE_ROW_GAP * (USAGE_ROWS - 1)
}
pub(crate) const USAGE_PANEL_BOTTOM_GAP: i32 = 12;
const USAGE_PANEL_DIVIDER_RISE: i32 = 12;
/// Light countdown marker riding right-to-left along the meter; must contrast with both the dark
/// track and filled share.
#[cfg(test)]
pub(crate) fn usage_reset_marker_color() -> Color {
    themed(|palette| palette.sidebar.usage_reset_marker)
}
pub(crate) fn usage_ample_color() -> Color {
    themed(|palette| palette.sidebar.usage_ample)
}
pub(crate) fn usage_low_color() -> Color {
    themed(|palette| palette.sidebar.usage_low)
}
/// The running-low standing written as text, such as a share's headline and a
/// stale reading's warning.
pub(crate) fn usage_low_text_color() -> Color {
    themed(|palette| palette.sidebar.usage_low_text)
}
pub(crate) fn usage_spent_color() -> Color {
    themed(|palette| palette.sidebar.usage_spent)
}
const USAGE_PACE_LOW_PERCENT: u32 = 10;
/// Fallback color thresholds (50 low, 20 spent) used only when window pace cannot be computed
/// (undated reset or unknown window length).
const USAGE_LOW_PERCENT: u32 = 50;
const USAGE_SPENT_PERCENT: u32 = 20;
/// Hover card showing exact remaining window times. Anchored beside the sidebar rather than under
/// the pointer so it never occludes the row or shifts as the pointer moves along it.
const USAGE_HOVER_HEADING: &str = "Time left";
pub(crate) const USAGE_HOVER_PADDING: i32 = 8;
const USAGE_HOVER_GAP: i32 = 8;
pub(crate) const USAGE_HOVER_MARGIN: i32 = 6;
#[cfg(test)]
pub(crate) fn usage_hover_heading_height() -> i32 {
    themed_metric(|spacing| spacing.sidebar.usage_hover_heading_height)
}
#[cfg(test)]
pub(crate) fn usage_hover_line_height() -> i32 {
    themed_metric(|spacing| spacing.sidebar.usage_hover_line_height)
}
const USAGE_HOVER_COLUMN_GAP: i32 = 16;
#[cfg(test)]
pub(crate) fn usage_hover_heading_baseline() -> i32 {
    themed_metric(|spacing| spacing.sidebar.usage_hover_heading_baseline)
}
#[cfg(test)]
pub(crate) fn usage_hover_text_baseline() -> i32 {
    themed_metric(|spacing| spacing.sidebar.usage_hover_text_baseline)
}
const USAGE_HOVER_MAX_WIDTH: i32 = 260;
/// Usage panel bounds pinned directly above Merge Manager (which shares Flake hunt's row in short
/// windows where Release Gate sits beside Archive).
#[cfg(test)]
pub(crate) fn usage_panel_area(sidebar: i32, height: u32) -> Area {
    usage_panel_area_for_rows(sidebar, height, Backend::ACCOUNT_BACKED.len(), true)
}

pub(crate) fn usage_panel_area_for_rows(
    sidebar: i32,
    height: u32,
    rows: usize,
    maintainer: bool,
) -> Area {
    let panel_height = usage_panel_height(height, rows, maintainer);
    Area {
        x: SIDEBAR_PADDING,
        y: crate::pinned_rows_top(sidebar, height, maintainer)
            .saturating_sub(USAGE_PANEL_BOTTOM_GAP + panel_height),
        width: sidebar - SIDEBAR_PADDING * 2,
        height: panel_height,
    }
}

/// Single source of truth for row geometry shared by painting and the source inspector so
/// highlights match drawn rows.
#[cfg(test)]
pub(crate) fn usage_row_area(panel: Area, row: usize) -> Area {
    usage_row_area_for_rows(panel, row, Backend::ACCOUNT_BACKED.len())
}

/// Where the hover card for the usage row drawn at `row` stands.
///
/// It is placed by the row rather than by the pointer: clear of the whole
/// sidebar, so it covers neither the meters it reads out nor the rows around
/// them, and level with the row that raised it, so it stays still while the
/// pointer travels along that row. A card that would hang off the window is
/// carried back inside exactly as the chat-row menu is, because a reading no
/// one can see answers nothing.
#[allow(clippy::too_many_arguments)]
pub(crate) fn usage_hover_card(
    font: &Font,
    sidebar: i32,
    width: u32,
    height: u32,
    row: Area,
    lines: &[UsageTimeLine],
    warning: Option<&str>,
    account_facts: Option<&str>,
) -> Area {
    let theme = mutator_theme();
    let typography = &theme.typography().sidebar;
    let spacing = &theme.spacing().sidebar;
    let heading_size = theme.text(typography.usage_hover_heading);
    let hover_text_size = theme.text(typography.usage_hover_text);
    let line_height = theme.metric(spacing.usage_hover_line_height);
    let width = i32::try_from(width).unwrap_or(i32::MAX);
    let height = i32::try_from(height).unwrap_or(i32::MAX);
    let mut content = text_width(font, text(USAGE_HOVER_HEADING), heading_size).ceil() as i32;
    for line in lines {
        let label = text_width(font, &line.label, hover_text_size).ceil() as i32;
        let share = text_width(font, &usage_time_text(line), hover_text_size).ceil() as i32;
        content = content.max(label + USAGE_HOVER_COLUMN_GAP + share);
    }
    if let Some(facts) = account_facts {
        content = content.max(text_width(font, facts, hover_text_size).ceil() as i32);
    }
    if warning.is_some() {
        content = content.max(USAGE_HOVER_MAX_WIDTH);
    }
    let card_width = (content + USAGE_HOVER_PADDING * 2)
        .min(USAGE_HOVER_MAX_WIDTH)
        .min(width - USAGE_HOVER_MARGIN * 2)
        .max(USAGE_HOVER_PADDING * 2 + 2);
    let card_height = USAGE_HOVER_PADDING * 2
        + theme.metric(spacing.usage_hover_heading_height)
        + i32::try_from(lines.len()).unwrap_or(1).max(1) * line_height
        + usage_warning_lines(font, account_facts, card_width, hover_text_size).len() as i32
            * line_height
        + usage_warning_lines(font, warning, card_width, hover_text_size).len() as i32
            * line_height;
    usage_hover_card_beside(sidebar, width, height, row, card_width, card_height)
}

fn usage_hover_card_beside(
    sidebar: i32,
    width: i32,
    height: i32,
    row: Area,
    card_width: i32,
    card_height: i32,
) -> Area {
    Area {
        x: (sidebar + USAGE_HOVER_GAP)
            .min(width - USAGE_HOVER_MARGIN - card_width)
            .max(USAGE_HOVER_MARGIN),
        y: (row.y + row.height / 2 - card_height / 2)
            .min(height - USAGE_HOVER_MARGIN - card_height)
            .max(USAGE_HOVER_MARGIN),
        width: card_width,
        height: card_height,
    }
}

/// Paints the usage panel (side-by-side submeters for multi-limit providers). Cached readings stay
/// visible on refresh failure with a heading warning and hover-card detail.
pub(in crate::ui::view) fn render_usage_panel(
    canvas: &mut Canvas<'_>,
    height: i32,
    font: &Font,
    view: &MutatorView,
) {
    // With no provider enabled there is nothing to read, so the panel takes
    // no room and draws no line between itself and the chat list either.
    if view.usage.is_empty() {
        return;
    }
    let area = usage_panel_area_for_rows(
        view.sidebar_width,
        u32::try_from(height).unwrap_or(u32::MAX),
        view.usage.len(),
        view.maintainer_mode,
    );
    fill_rect(
        canvas,
        area.x,
        area.y.saturating_sub(USAGE_PANEL_DIVIDER_RISE),
        area.width,
        1,
        themed(|palette| palette.sidebar.usage_divider),
    );
    for (index, row) in view.usage.iter().enumerate() {
        let row_area = usage_row_area_for_rows(area, index, view.usage.len());
        if row_area.height < usage_row_height() {
            render_compact_usage_row(canvas, font, row_area, row);
        } else {
            render_usage_row(canvas, font, row_area.y, row_area.width, row);
        }
    }
}

/// Compiler-derived paint site kept beside the draw code so source inspection attributes hits to
/// this function.
pub(in crate::ui::view) fn usage_panel_draw_source() -> WidgetSource {
    widget_source!(Draw)
}

pub(crate) fn render_usage_row(
    canvas: &mut Canvas<'_>,
    font: &Font,
    top: i32,
    row_width: i32,
    row: &UsageRow,
) {
    let theme = mutator_theme();
    if !row.submeters.is_empty() {
        render_usage_submeter_row(canvas, font, &theme, top, row_width, row);
        return;
    }
    let palette = &theme.palette().sidebar;
    let typography = &theme.typography().sidebar;
    let share = row.remaining_percent;
    let share_text_color = share.map_or(theme.color(palette.usage_unmeasured), |percent| {
        usage_share_text_color(percent, row.reset_remaining_percent)
    });
    let facts = usage_account_facts_text(row);
    // A balance makes the account facts long enough to need the lower line.
    // Keep the account's name readable so its balance can be identified.
    let footer_facts = row.credits_balance.is_some();
    let headline = share.map_or_else(
        || "—".to_owned(),
        |percent| format_message("usage.left", &[("percent", &percent.to_string())]),
    );
    let headline_size = theme.text(typography.usage_headline);
    let fact_size = theme.text(typography.usage_account_fact);
    let fact_color = theme.color(palette.usage_account_fact);
    let detail_size = theme.text(typography.usage_detail);
    let headline_left =
        SIDEBAR_PADDING + row_width - text_width(font, &headline, headline_size).round() as i32;
    // Reserve width for account facts before fitting the account name so long names truncate
    // instead of crowding out counts.
    let heading_facts = facts.as_deref().filter(|_| !footer_facts);
    let facts_width = heading_facts.map_or(0, |text| {
        text_width(font, text, fact_size).ceil() as i32 + 8
    });
    let heading_right = render_usage_heading(
        canvas,
        font,
        (SIDEBAR_PADDING, top + 12),
        (headline_left - SIDEBAR_PADDING - 8 - facts_width)
            .max(seeddesk_ui::appearance::metric(40)),
        theme.text(typography.usage_heading),
        row,
    );
    if let Some(facts) = heading_facts {
        let facts_left = heading_right + 8;
        let facts_width = (headline_left - facts_left - 8).max(1);
        draw_fitted_text(
            canvas,
            font,
            facts_left,
            top + 12,
            facts,
            facts_width,
            fact_size,
            fact_color,
        );
    }
    draw_text(
        canvas,
        font,
        headline_left,
        top + 12,
        &headline,
        headline_size,
        share_text_color,
    );
    let bar_height = theme.metric(theme.spacing().sidebar.usage_bar_height);
    let radius = bar_height / 2;
    // Never draw an empty track when share is None: an empty track means measured 0% remaining, not
    // unmeasured.
    if let Some(percent) = share {
        // Clamp non-zero shares to at least bar_height (round cap width) so nearly empty never
        // visually reads as 0%.
        let filled = if percent > 0 {
            (i64::from(row_width) * i64::from(percent) / 100)
                .try_into()
                .unwrap_or(row_width)
                .clamp(bar_height, row_width)
        } else {
            0
        };
        skins::on(canvas).progress(
            Area {
                x: SIDEBAR_PADDING,
                y: top + 19,
                width: row_width,
                height: bar_height,
            },
            filled,
            &looks::sidebar::usage_meter(
                usage_share_color(percent, row.reset_remaining_percent),
                radius,
            ),
        );
    }
    if share.is_some() {
        if let Some(reset_remaining) = row.reset_remaining_percent {
            render_usage_reset_marker(
                canvas,
                &theme,
                SIDEBAR_PADDING,
                top + 19,
                row_width,
                bar_height,
                reset_remaining,
            );
        }
    }
    if !row.failed {
        let detail_width = if let Some(facts) = facts.as_deref().filter(|_| footer_facts) {
            let fitted = fit_text_prefix(font, facts, row_width, fact_size);
            let width = text_width(font, &fitted, fact_size).ceil() as i32;
            draw_text(
                canvas,
                font,
                SIDEBAR_PADDING + row_width - width,
                top + 37,
                &fitted,
                fact_size,
                fact_color,
            );
            (row_width - width - 8).max(0)
        } else {
            row_width
        };
        draw_fitted_text(
            canvas,
            font,
            SIDEBAR_PADDING,
            top + 37,
            &row.detail,
            detail_width,
            detail_size,
            theme.color(palette.usage_detail),
        );
        return;
    }
    // Failed rows omit the meter and reuse its vertical space for 2 wrapped lines so remediation
    // details fit.
    let failure_color = theme.color(palette.usage_failure);
    for (line, text) in usage_failure_lines(font, &row.detail, row_width)
        .iter()
        .enumerate()
    {
        draw_text(
            canvas,
            font,
            SIDEBAR_PADDING,
            top + 26 + i32::try_from(line).unwrap_or(0) * 12,
            text,
            detail_size,
            failure_color,
        );
    }
}

/// Compact Codex reset-count label; intentionally omits "usage limit" so the count stays visible in
/// narrow sidebars.
pub(crate) fn usage_limit_resets_text(available: u64) -> String {
    plural_message(
        "usage.resets",
        available,
        &[("count", &available.to_string())],
    )
}

/// Round the provider's validated decimal balance without losing whole-number precision.
fn usage_credit_balance_text(balance: &str) -> String {
    let negative = balance.starts_with('-');
    let magnitude = balance.strip_prefix('-').unwrap_or(balance);
    let (whole, fraction) = magnitude.split_once('.').unwrap_or((magnitude, ""));
    let mut digits = whole.as_bytes().to_vec();
    if digits.is_empty() {
        digits.push(b'0');
    }
    digits.extend(fraction.bytes().take(2));
    digits.resize(whole.len().max(1) + 2, b'0');
    if fraction
        .as_bytes()
        .get(2)
        .is_some_and(|digit| *digit >= b'5')
    {
        let mut carry = true;
        for digit in digits.iter_mut().rev() {
            if *digit < b'9' {
                *digit += 1;
                carry = false;
                break;
            }
            *digit = b'0';
        }
        if carry {
            digits.insert(0, b'1');
        }
    }
    let nonzero = digits.iter().any(|digit| *digit != b'0');
    digits.insert(digits.len() - 2, b'.');
    let mut text: String = digits.into_iter().map(char::from).collect();
    if negative && nonzero {
        text.insert(0, '-');
    }
    text
}

/// Compact account facts share one label so every layout keeps the same
/// wording. Missing facts stay absent; a measured zero remains visible.
pub(crate) fn usage_account_facts_text(row: &UsageRow) -> Option<String> {
    let resets = row.limit_resets_available.map(usage_limit_resets_text);
    let credits = row.credits_balance.as_deref().map(|balance| {
        let balance = usage_credit_balance_text(balance);
        plural_message(
            "usage.credits",
            if balance.parse::<f64>() == Ok(1.0) {
                1
            } else {
                2
            },
            &[("count", &balance)],
        )
    });
    match (resets, credits) {
        (Some(resets), Some(credits)) => Some(format!("{resets} | {credits}")),
        (Some(fact), None) | (None, Some(fact)) => Some(fact),
        (None, None) => None,
    }
}

/// Paint site for a usage row (kept beside draw code for source inspection), including
/// multi-submeter rows.
pub(in crate::ui::view) fn usage_row_draw_source() -> WidgetSource {
    widget_source!(Draw)
}

/// Paints multi-limit rows (Codex/Claude weekly + short window): shared-window rows show one reset
/// label on the right; independent resets place labels under raised meters.
fn render_usage_submeter_row(
    canvas: &mut Canvas<'_>,
    font: &Font,
    theme: &crate::MutatorTheme,
    top: i32,
    row_width: i32,
    row: &UsageRow,
) {
    let palette = &theme.palette().sidebar;
    let typography = &theme.typography().sidebar;
    let facts = usage_account_facts_text(row);
    let text_size = theme.text(typography.usage_submeter_detail);
    let heading_size = theme.text(typography.usage_submeter_heading);
    let share_size = theme.text(typography.usage_submeter_share);
    let label_size = theme.text(typography.usage_submeter_label);
    let label_color = theme.color(palette.usage_submeter_label);
    let detail_color = theme.color(palette.usage_detail);
    let heading_room =
        (text_width(font, &row.heading(), heading_size).ceil() as i32).min(row_width / 2);
    let detail = fit_text_prefix(
        font,
        facts.as_deref().unwrap_or(&row.detail),
        (row_width - heading_room - 8).max(1),
        text_size,
    );
    let detail_width = text_width(font, &detail, text_size).round() as i32;
    render_usage_heading(
        canvas,
        font,
        (SIDEBAR_PADDING, top + 10),
        row_width - detail_width - 8,
        heading_size,
        row,
    );
    draw_text(
        canvas,
        font,
        SIDEBAR_PADDING + row_width - detail_width,
        top + 10,
        &detail,
        text_size,
        if facts.is_some() {
            theme.color(palette.usage_account_fact)
        } else {
            detail_color
        },
    );
    let own_windows = row.submeters.iter().any(|meter| !meter.detail.is_empty());
    let (label_baseline, bar_top) = if own_windows {
        (top + 21, top + 25)
    } else {
        (top + 24, top + 30)
    };
    let gap = 7;
    let columns = i32::try_from(row.submeters.len()).unwrap_or(1).max(1);
    let column_width = ((row_width - gap * (columns - 1)) / columns).max(1);
    for (index, meter) in row.submeters.iter().enumerate() {
        let left = SIDEBAR_PADDING + i32::try_from(index).unwrap_or(0) * (column_width + gap);
        let percent = format!("{}%", meter.remaining_percent);
        let percent_width = text_width(font, &percent, share_size).round() as i32;
        let label_width = (column_width - percent_width - 3).max(1);
        let reset_remaining = meter
            .reset_remaining_percent
            .or(row.reset_remaining_percent);
        let share_color = usage_share_color(meter.remaining_percent, reset_remaining);
        let share_text_color = usage_share_text_color(meter.remaining_percent, reset_remaining);
        draw_fitted_text(
            canvas,
            font,
            left,
            label_baseline,
            &meter.label,
            label_width,
            label_size,
            label_color,
        );
        draw_text(
            canvas,
            font,
            left + column_width - percent_width,
            label_baseline,
            &percent,
            share_size,
            share_text_color,
        );
        let bar_height = 4;
        let filled = if meter.remaining_percent > 0 {
            (i64::from(column_width) * i64::from(meter.remaining_percent) / 100)
                .try_into()
                .unwrap_or(column_width)
                .clamp(bar_height, column_width)
        } else {
            0
        };
        skins::on(canvas).progress(
            Area {
                x: left,
                y: bar_top,
                width: column_width,
                height: bar_height,
            },
            filled,
            &looks::sidebar::usage_meter(share_color, bar_height / 2),
        );
        if let Some(reset_remaining) = reset_remaining {
            render_usage_reset_marker(
                canvas,
                theme,
                left,
                bar_top,
                column_width,
                bar_height,
                reset_remaining,
            );
        }
        if !meter.detail.is_empty() {
            draw_fitted_text(
                canvas,
                font,
                left,
                top + 38,
                &meter.detail,
                column_width,
                text_size,
                detail_color,
            );
        }
    }
}

/// Paints the countdown marker riding right-to-left: its left edge sits at remaining_percent of
/// travel (full=right, due=left).
fn render_usage_reset_marker(
    canvas: &mut Canvas<'_>,
    theme: &crate::MutatorTheme,
    bar_x: i32,
    bar_y: i32,
    bar_width: i32,
    bar_height: i32,
    remaining_percent: u32,
) {
    let marker_width = theme
        .metric(theme.spacing().sidebar.usage_reset_marker_width)
        .min(bar_width)
        .max(1);
    let travel = (bar_width - marker_width).max(0);
    let offset = i32::try_from(i64::from(travel) * i64::from(remaining_percent) / 100)
        .unwrap_or(travel)
        .clamp(0, travel);
    let radius = (bar_height / 2).min(marker_width / 2);
    rounded_rect(
        canvas,
        bar_x + offset,
        bar_y,
        marker_width,
        bar_height,
        radius,
        theme.color(theme.palette().sidebar.usage_reset_marker),
    );
}

/// Draw the card the hovered usage row answers with: one line per limit window
/// that row meters, each saying how much of that window is still to run.
///
/// The card reads out in numbers what the meters' reset markers show in place,
/// and it names the window each number belongs to, so the Claude row's week
/// and the session inside it are never read as one figure. Its heading says
/// what the numbers are: everything else in the panel is a share of a limit,
/// and this is a share of a window's time.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_usage_hover_card(
    canvas: &mut Canvas<'_>,
    sidebar: i32,
    width: u32,
    height: u32,
    font: &Font,
    row: Area,
    lines: &[UsageTimeLine],
    warning: Option<&str>,
    account_facts: Option<&str>,
) {
    let theme = mutator_theme();
    let palette = &theme.palette().sidebar;
    let typography = &theme.typography().sidebar;
    let spacing = &theme.spacing().sidebar;
    let heading_height = theme.metric(spacing.usage_hover_heading_height);
    let line_height = theme.metric(spacing.usage_hover_line_height);
    let text_baseline = theme.metric(spacing.usage_hover_text_baseline);
    let text_size = theme.text(typography.usage_hover_text);
    let label_color = theme.color(palette.usage_hover_label);
    // Shares reuse the reset marker's own light so the readout and the marker
    // on the meter read as the same measurement.
    let value_color = theme.color(palette.usage_reset_marker);
    let card = usage_hover_card(
        font,
        sidebar,
        width,
        height,
        row,
        lines,
        warning,
        account_facts,
    );
    skins::on(canvas).tooltip(card, &looks::menu());
    let left = card.x + USAGE_HOVER_PADDING;
    let right = card.x + card.width - USAGE_HOVER_PADDING;
    draw_text(
        canvas,
        font,
        left,
        card.y + USAGE_HOVER_PADDING + theme.metric(spacing.usage_hover_heading_baseline),
        text(USAGE_HOVER_HEADING),
        theme.text(typography.usage_hover_heading),
        theme.color(palette.usage_hover_heading),
    );
    for (index, line) in lines.iter().enumerate() {
        let baseline = card.y
            + USAGE_HOVER_PADDING
            + heading_height
            + i32::try_from(index).unwrap_or(0) * line_height
            + text_baseline;
        let share = usage_time_text(line);
        let share_width = text_width(font, &share, text_size).ceil() as i32;
        // The share is what the card was raised for, so the window's name is
        // what gives way when a card at its widest cannot hold both.
        draw_fitted_text(
            canvas,
            font,
            left,
            baseline,
            &line.label,
            (right - left - share_width - USAGE_HOVER_COLUMN_GAP).max(1),
            text_size,
            label_color,
        );
        draw_text_right_aligned(
            canvas,
            font,
            right,
            baseline,
            &share,
            text_size,
            value_color,
        );
    }
    let facts = usage_warning_lines(font, account_facts, card.width, text_size);
    let fact_color = theme.color(palette.usage_account_fact);
    for (index, text) in facts.iter().enumerate() {
        draw_text(
            canvas,
            font,
            left,
            card.y
                + USAGE_HOVER_PADDING
                + heading_height
                + (lines.len().max(1) + index) as i32 * line_height
                + text_baseline,
            text,
            text_size,
            fact_color,
        );
    }
    let low_color = theme.color(palette.usage_low_text);
    for (index, text) in usage_warning_lines(font, warning, card.width, text_size)
        .iter()
        .enumerate()
    {
        draw_text(
            canvas,
            font,
            left,
            card.y
                + USAGE_HOVER_PADDING
                + heading_height
                + (lines.len().max(1) + facts.len() + index) as i32 * line_height
                + text_baseline,
            text,
            text_size,
            low_color,
        );
    }
}

fn usage_warning_lines(font: &Font, warning: Option<&str>, width: i32, size: f32) -> Vec<String> {
    warning.map_or_else(Vec::new, |text| {
        wrap_text(font, text, (width - USAGE_HOVER_PADDING * 2).max(1), size)
    })
}

/// Reserves space for the stale warning and security badge after the account name so long names
/// never truncate them away.
fn render_usage_heading(
    canvas: &mut Canvas<'_>,
    font: &Font,
    position: (i32, i32),
    width: i32,
    size: f32,
    row: &UsageRow,
) -> i32 {
    let (mut left, baseline) = position;
    let warning_width = if row.stale.is_some() {
        draw_text(
            canvas,
            font,
            left,
            baseline,
            "!",
            size,
            usage_low_text_color(),
        );
        text_width(font, "!", size).ceil() as i32 + 5
    } else {
        0
    };
    left += warning_width;
    let badge = SecurityBadge::of(row.security.as_ref());
    let badge_size = usage_security_badge_size(size);
    let badge_width = badge.map_or(0, |badge| {
        SECURITY_BADGE_GAP + security_badge_width(font, badge, badge_size)
    });
    let label = fit_text_prefix(
        font,
        &row.heading(),
        (width - warning_width - badge_width).max(1),
        size,
    );
    draw_text(
        canvas,
        font,
        left,
        baseline,
        &label,
        size,
        row.backend.accent(),
    );
    let right = left + text_width(font, &label, size).ceil() as i32;
    match badge {
        Some(badge) => render_security_badge(
            canvas,
            font,
            right + SECURITY_BADGE_GAP,
            baseline,
            badge_size,
            badge,
        ),
        None => right,
    }
}

/// Scales badge text to 0.78x heading (min 8.0) so the badge border fits within the heading line
/// height.
fn usage_security_badge_size(heading: f32) -> f32 {
    (heading * 0.78).max(8.0)
}

pub(crate) fn usage_card_account_facts(row: &UsageRow, now: u64) -> Option<String> {
    let facts = usage_account_facts_text(row);
    let security = row
        .security
        .as_ref()
        .and_then(|status| security_usage_line(status, now));
    match (facts, security) {
        (Some(facts), Some(security)) => Some(format!("{facts} · {security}")),
        (Some(fact), None) | (None, Some(fact)) => Some(fact),
        (None, None) => None,
    }
}

/// Paints a transient overlay hover card visually distinct from underlying conversation messages.
pub(crate) fn render_hover_card(
    canvas: &mut Canvas<'_>,
    font: &Font,
    card: Area,
    heading: &str,
    lines: &[String],
) {
    render_hover_card_frame(canvas, font, card, heading);
    draw_hover_card_lines(canvas, font, card, lines.iter().map(String::as_str));
}

/// Paints only the card frame and heading so callers can draw highlights or sweeps behind text
/// before calling draw_hover_card_lines.
pub(crate) fn render_hover_card_frame(
    canvas: &mut Canvas<'_>,
    font: &Font,
    card: Area,
    heading: &str,
) {
    let theme = mutator_theme();
    skins::on(canvas).tooltip(card, &looks::menu());
    let left = card.x + HOVER_CARD_PADDING;
    draw_text(
        canvas,
        font,
        left,
        card.y
            + HOVER_CARD_PADDING
            + theme.metric(theme.spacing().menu.hover_card_heading_baseline),
        heading,
        theme.text(theme.typography().menu.hover_card),
        theme.color(theme.palette().menu.hover_card_heading),
    );
}

pub(crate) fn draw_hover_card_lines<'a>(
    canvas: &mut Canvas<'_>,
    font: &Font,
    card: Area,
    lines: impl IntoIterator<Item = &'a str>,
) {
    let theme = mutator_theme();
    let spacing = &theme.spacing().menu;
    let heading_height = theme.metric(spacing.hover_card_heading_height);
    let line_height = theme.metric(spacing.hover_card_line_height);
    let text_baseline = theme.metric(spacing.hover_card_text_baseline);
    let text_size = theme.text(theme.typography().menu.hover_card);
    let text_color = theme.color(theme.palette().menu.hover_card_text);
    let left = card.x + HOVER_CARD_PADDING;
    for (index, line) in lines.into_iter().enumerate() {
        draw_text(
            canvas,
            font,
            left,
            card.y
                + HOVER_CARD_PADDING
                + heading_height
                + i32::try_from(index).unwrap_or(0) * line_height
                + text_baseline,
            line,
            text_size,
            text_color,
        );
    }
}

pub(crate) fn usage_failure_lines(font: &Font, detail: &str, row_width: i32) -> Vec<String> {
    let theme = mutator_theme();
    let size = theme.text(theme.typography().sidebar.usage_detail);
    let lines = wrap_text(font, detail, row_width, size);
    if lines.len() <= 2 {
        return lines;
    }
    vec![
        lines[0].clone(),
        fit_text_prefix(font, &lines[1..].join(" "), row_width, size),
    ]
}

/// Pace-based meter color: ample if remaining_percent >= reset_remaining_percent (even at low
/// absolute %), low within USAGE_PACE_LOW_PERCENT behind, spent beyond; falls back to fixed
/// thresholds when reset_remaining_percent is None.
pub(crate) fn usage_share_color(
    remaining_percent: u32,
    reset_remaining_percent: Option<u32>,
) -> Color {
    match usage_share_standing(remaining_percent, reset_remaining_percent) {
        ShareStanding::Ample => usage_ample_color(),
        ShareStanding::Low => usage_low_color(),
        ShareStanding::Spent => usage_spent_color(),
    }
}

/// Uses pace-matched text colors distinct from meter fill colors, which must maintain contrast
/// under the reset marker.
pub(crate) fn usage_share_text_color(
    remaining_percent: u32,
    reset_remaining_percent: Option<u32>,
) -> Color {
    let theme = mutator_theme();
    let sidebar = &theme.palette().sidebar;
    theme.color(
        match usage_share_standing(remaining_percent, reset_remaining_percent) {
            ShareStanding::Ample => sidebar.usage_ample_text,
            ShareStanding::Low => sidebar.usage_low_text,
            ShareStanding::Spent => sidebar.usage_spent,
        },
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShareStanding {
    Ample,
    Low,
    Spent,
}

fn usage_share_standing(
    remaining_percent: u32,
    reset_remaining_percent: Option<u32>,
) -> ShareStanding {
    let Some(time_remaining_percent) = reset_remaining_percent else {
        return if remaining_percent >= USAGE_LOW_PERCENT {
            ShareStanding::Ample
        } else if remaining_percent >= USAGE_SPENT_PERCENT {
            ShareStanding::Low
        } else {
            ShareStanding::Spent
        };
    };
    let behind = time_remaining_percent.saturating_sub(remaining_percent);
    if behind == 0 {
        ShareStanding::Ample
    } else if behind <= USAGE_PACE_LOW_PERCENT {
        ShareStanding::Low
    } else {
        ShareStanding::Spent
    }
}

pub(crate) const MAX_USAGE_ROWS: usize =
    crate::AccountProvider::ALL.len() * crate::MAX_PROVIDER_ACCOUNTS;

fn usage_panel_height(height: u32, rows: usize, maintainer: bool) -> i32 {
    if rows == 0 {
        return 0;
    }
    let desired =
        (rows.min(MAX_USAGE_ROWS) as i32) * (usage_row_height() + USAGE_ROW_GAP) - USAGE_ROW_GAP;
    let bottom =
        crate::pinned_rows_top(MIN_SIDEBAR_WIDTH, height, maintainer) - USAGE_PANEL_BOTTOM_GAP;
    let with_chat =
        bottom - chat_list_top(maintainer) - chat_row_height() - USAGE_PANEL_DIVIDER_RISE;
    let below_buttons =
        (bottom - wishlist_top(maintainer) - wishlist_height() - USAGE_PANEL_DIVIDER_RISE - 8)
            .max(0);
    let compact = (rows as i32 * seeddesk_ui::appearance::metric(22)).min(below_buttons);
    let base = base_usage_panel_height().min(below_buttons);
    desired.min(with_chat.max(compact).max(base).min(below_buttons))
}

/// Returns max readable usage rows for height: all MAX_USAGE_ROWS if full-height rows fit,
/// otherwise as many single-line compact rows as fit below sidebar buttons.
pub(crate) fn usage_row_capacity(height: u32, maintainer: bool) -> usize {
    let panel = usage_panel_height(height, MAX_USAGE_ROWS, maintainer);
    let full = MAX_USAGE_ROWS as i32 * (usage_row_height() + USAGE_ROW_GAP) - USAGE_ROW_GAP;
    if panel >= full {
        return MAX_USAGE_ROWS;
    }
    usize::try_from(panel / seeddesk_ui::appearance::metric(16))
        .unwrap_or(0)
        .clamp(Backend::ACCOUNT_BACKED.len(), MAX_USAGE_ROWS)
}

/// Effective height for the chat list: adjusts for usage-panel height delta relative to
/// base_usage_panel_height, plus the freed status-button row when Maintainer Mode is off.
pub(crate) fn usage_adjusted_height(height: u32, rows: usize, maintainer: bool) -> u32 {
    let beyond_reserved = i64::from(usage_panel_height(height, rows, maintainer))
        - i64::from(base_usage_panel_height());
    let freed = if maintainer {
        0
    } else {
        i64::from(manager_row_height() + crate::RELEASE_GATE_ROW_GAP)
    };
    let adjusted = i64::from(height) - beyond_reserved + freed;
    u32::try_from(adjusted.max(0)).unwrap_or(u32::MAX)
}

pub(crate) fn usage_row_area_for_rows(panel: Area, row: usize, rows: usize) -> Area {
    let full_height = rows as i32 * (usage_row_height() + USAGE_ROW_GAP) - USAGE_ROW_GAP;
    let (stride, row_height) = if panel.height >= full_height {
        (usage_row_height() + USAGE_ROW_GAP, usage_row_height())
    } else {
        let stride = panel.height / rows.max(1) as i32;
        (stride, stride.min(usage_row_height()))
    };
    Area {
        y: panel.y + row as i32 * stride,
        height: row_height,
        ..panel
    }
}

pub(crate) fn usage_row_index_at(
    panel: Area,
    position: (f64, f64),
    rows: usize,
) -> Option<(usize, Area)> {
    (0..rows)
        .map(|index| (index, usage_row_area_for_rows(panel, index, rows)))
        .find(|(_, area)| area.contains(position.0, position.1))
}

fn render_compact_usage_row(canvas: &mut Canvas<'_>, font: &Font, area: Area, row: &UsageRow) {
    let mut detail = if !row.submeters.is_empty() {
        row.submeters
            .iter()
            .map(|meter| format!("{} {}%", meter.label, meter.remaining_percent))
            .collect::<Vec<_>>()
            .join(" · ")
    } else {
        row.remaining_percent.map_or_else(
            || row.detail.clone(),
            |remaining| {
                format!(
                    "{} {}",
                    row.window,
                    format_message("usage.left", &[("percent", &remaining.to_string())])
                )
            },
        )
    };
    if let Some(facts) = usage_account_facts_text(row) {
        detail = format!("{detail} · {facts}");
    }
    // At minimum window height (below metric(24) row height), switch to single-line side-by-side
    // layout so a second line never paints over the next account row.
    let single_line = area.height < seeddesk_ui::appearance::metric(24);
    let title_width = if single_line {
        area.width / 2 - 4
    } else {
        area.width
    };
    let detail_x = if single_line {
        area.x + area.width / 2 + 4
    } else {
        area.x
    };
    let theme = mutator_theme();
    render_usage_heading(
        canvas,
        font,
        (area.x, area.y + seeddesk_ui::appearance::metric(10)),
        title_width,
        theme.text(theme.typography().sidebar.usage_compact_heading),
        row,
    );
    draw_fitted_text(
        canvas,
        font,
        detail_x,
        area.y + seeddesk_ui::appearance::metric(if single_line { 10 } else { 21 }),
        &detail,
        area.x + area.width - detail_x,
        theme.text(theme.typography().sidebar.usage_compact_line),
        theme.color(theme.palette().sidebar.usage_compact_line),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::*;

    #[test]
    fn stale_usage_draws_its_warning_in_every_layout_and_explains_it_on_hover() {
        let font = test_font();
        let now = 1_786_200_000_000;
        let mut snapshot = seeddesk_workflow::provider_usage::UsageSnapshot::default();
        for backend in Backend::ACCOUNT_BACKED {
            let labels: &[&str] = match backend {
                Backend::Codex => &["weekly"],
                Backend::Claude | Backend::Gemini => &["weekly", "session"],
                Backend::Pi => &["weekly"],
            };
            let provider = snapshot.provider_mut(backend.usage_provider());
            provider.record_reading(
                labels
                    .iter()
                    .map(|label| seeddesk_workflow::provider_usage::UsageWindow {
                        label: (*label).to_owned(),
                        scope: None,
                        used_percent: 0,
                        resets_at_unix_ms: None,
                    })
                    .collect(),
                now,
            );
            provider.record_failure("offline", now + 1);
        }
        for mut row in crate::usage_rows(
            &crate::UsageReading::Published(Box::new(snapshot), None, None),
            now + 60_000,
        ) {
            row.account_label = Some("A long account name that needs truncation".into());
            for compact in [false, true] {
                let mut pixels = vec![0; 300 * 100 * 4];
                let mut canvas = Canvas::over(&mut pixels, 300, 100, 1.0);
                if compact {
                    render_compact_usage_row(
                        &mut canvas,
                        &font,
                        Area {
                            x: SIDEBAR_PADDING,
                            y: 20,
                            width: 232,
                            height: 18,
                        },
                        &row,
                    );
                } else {
                    render_usage_row(&mut canvas, &font, 20, 232, &row);
                }
                assert!(
                    pixels
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .enumerate()
                        .any(|(index, pixel)| {
                            let x = index % 300;
                            // Small text is antialiased: the compact exclamation
                            // mark need not contain a fully opaque pixel.
                            x >= SIDEBAR_PADDING as usize
                                && x < SIDEBAR_PADDING as usize + 4
                                && pixel[2] > 40
                                && pixel[2] > pixel[1]
                                && pixel[1] > pixel[0]
                        }),
                    "the warning stays visible beside a long {:?} name (compact={compact})",
                    row.backend
                );
            }
            let lines = usage_time_lines(&row);
            let warning = row.stale.as_deref();
            assert!(warning.unwrap().contains("Last updated 1m ago"));
            assert!(warning.unwrap().contains("assume no further usage"));
            let area = Area {
                x: 14,
                y: 400,
                width: 232,
                height: 40,
            };
            let card = usage_hover_card(&font, 260, 800, 480, area, &lines, warning, None);
            let plain = usage_hover_card(&font, 260, 800, 480, area, &lines, None, None);
            assert!(card.height > plain.height);
            assert!(
                card.y >= USAGE_HOVER_MARGIN && card.y + card.height <= 480 - USAGE_HOVER_MARGIN
            );
            let mut pixels = vec![0; 800 * 480 * 4];
            render_usage_hover_card(
                &mut Canvas::over(&mut pixels, 800, 480, 1.0),
                260,
                800,
                480,
                &font,
                area,
                &lines,
                warning,
                None,
            );
            let mut warning_painted = false;
            for (index, pixel) in pixels.as_chunks::<4>().0.iter().enumerate() {
                if pixel.iter().all(|channel| *channel == 0) {
                    continue;
                }
                let (x, y) = ((index % 800) as i32, (index / 800) as i32);
                assert!(card.contains(f64::from(x), f64::from(y)));
                warning_painted |= pixel[..3]
                    == [
                        usage_low_text_color().2,
                        usage_low_text_color().1,
                        usage_low_text_color().0,
                    ];
            }
            assert!(warning_painted);
        }
    }

    #[test]
    fn compact_account_readings_stay_inside_each_row() {
        use seeddesk_ui::appearance::{self, Snapshot, TextSize};
        struct Restore;
        impl Drop for Restore {
            fn drop(&mut self) {
                appearance::adopt(Snapshot::default());
            }
        }
        let _restore = Restore;
        for size in TextSize::CHECKED {
            let mut snapshot = Snapshot::default();
            snapshot.preferences.text_size = size;
            appearance::adopt(snapshot);
            let font = test_font();
            let mut row = crate::usage_rows(&crate::UsageReading::Pending, 0).remove(0);
            row.account_label = Some("gypq account".to_owned());
            row.detail = "weekly usage pending".to_owned();
            let (width, height) = (260, 80);
            for row_height in 16..40 {
                let area = Area {
                    x: 14,
                    y: 20,
                    width: 232,
                    height: row_height,
                };
                let mut pixels = vec![0_u8; width as usize * height as usize * 4];
                let mut canvas = Canvas::over(&mut pixels, width, height, 1.0);
                render_compact_usage_row(&mut canvas, &font, area, &row);
                let mut title_painted = false;
                let mut detail_painted = false;
                for (index, pixel) in pixels.as_chunks::<4>().0.iter().enumerate() {
                    if pixel.iter().all(|channel| *channel == 0) {
                        continue;
                    }
                    let x = index as i32 % width;
                    let y = index as i32 / width;
                    assert!(
                        area.contains(f64::from(x), f64::from(y)),
                        "a {row_height}-pixel account row paints outside its bounds at {x},{y}"
                    );
                    if row_height < appearance::metric(24) {
                        title_painted |= x < area.x + area.width / 2;
                        detail_painted |= x >= area.x + area.width / 2;
                    } else {
                        title_painted |= y < area.y + appearance::metric(13);
                        detail_painted |= y >= area.y + appearance::metric(13);
                    }
                }
                assert!(title_painted && detail_painted);
            }
        }
    }

    #[test]
    fn every_backend_is_named_in_the_interface_it_answers_in() {
        for backend in Backend::ALL {
            assert!(!backend.label().is_empty());
            assert!(!backend.description().is_empty());
            assert_eq!(
                status_text(&ChatStatus::Connecting, backend.label(), 0, 0),
                format!("Connecting to {}…", backend.label())
            );
            assert_eq!(
                status_text(&ChatStatus::Waiting, backend.label(), 0, 0),
                format!("Request sent; waiting for {}…", backend.label())
            );
            assert_eq!(
                status_text(&ChatStatus::Streaming, backend.label(), 0, 0),
                format!("{} is responding…", backend.label())
            );
        }
    }
}
