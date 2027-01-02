use super::*;
use crate::best_worktree_storage_location;
use crate::ui::view::panels_localization::{format as panel_format, text as panel_text};
use crate::{themed, themed_fraction, themed_metric, themed_text, SCROLLBAR_GRIP};
use seeddesk_core::storage_base::BasePermissionProblem;

mod servers;
pub(crate) use servers::*;

pub(crate) fn settings_slider_knob_radius() -> f32 {
    themed_fraction(|shape| shape.settings.slider_knob)
}

const SETTINGS_CAPACITY_LABEL_GAP: i32 = 6;
const SETTINGS_CAPACITY_CONTROL_GAP: i32 = 12;
/// The narrowest groove a window this panel is drawn in can leave, so a
/// window squeezed to nothing still hands a press a scale to land on rather
/// than a negative one.
const SETTINGS_MINIMUM_TRACK: i32 = 40;
pub(crate) fn settings_mount_row_height() -> i32 {
    themed_metric(|spacing| spacing.settings.mount_row_height)
}
pub(crate) const SETTINGS_MOUNT_ROW_GAP: i32 = 8;
pub(crate) fn settings_path_text_size() -> f32 {
    themed_text(|typography| typography.settings.path)
}
const SETTINGS_PATH_INSET: i32 = 14;
const SETTINGS_TAB_GAP: i32 = 8;
const SETTINGS_TAB_BOTTOM_GAP: i32 = 14;

/// Where the first General row (`GENERAL_ROWS`) stands below the page's
/// top, under the CPU target, in unscaled pixels.
const SETTINGS_GENERAL_ROWS_TOP: i32 = 86;

/// One General row's areas: its label line, which is a switch's whole press
/// area and a stepped number's name, and for a stepped number the lower
/// control, the value between and the raise control at the row's right end.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct GeneralRowLayout {
    pub(crate) row: Area,
    pub(crate) lower: Area,
    pub(crate) value: Area,
    pub(crate) raise: Area,
}

/// A CPU target is chosen in whole steps of this many percent: finer than
/// that, a person cannot tell two targets apart in what the host does.
const CPU_TARGET_STEP_PERCENT: u8 = 5;

pub(crate) struct SettingsLayout {
    pub(crate) viewport: Area,
    pub(crate) scrollbar: Scrollbar,
    pub(crate) heading_top: i32,
    first_mount: usize,
    /// The Test Worker Pool's CPU-target scale, in whole steps of five
    /// percent from the lowest target to all of the worker CPUs.
    pub(crate) cpu_target: Area,
    pub(crate) cpu_target_default: Area,
    /// The switches and stepped numbers under the CPU target, in
    /// `GENERAL_ROWS` order.
    pub(crate) general: [GeneralRowLayout; crate::GENERAL_ROW_COUNT],
    /// The band the total-cost readout stands in: what every chat has cost
    /// together, and the caption under it. Nothing in it takes a press.
    pub(crate) spend: Area,
    pub(crate) body: Area,
    pub(crate) path_field: Area,
    pub(crate) add_button: Area,
    pub(crate) capacity: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SettingsTabsLayout {
    pub(crate) general: Area,
    pub(crate) storage: Area,
    pub(crate) providers: Area,
    pub(crate) backup: Area,
    pub(crate) servers: Area,
}

/// The pages Settings shows, in the order their tabs stand, with each tab's
/// name and the width that name takes at the unscaled text size.
pub(crate) const SETTINGS_TABS: [(SettingsPage, &str, i32); 5] = [
    (SettingsPage::General, "p0000", 50),
    (SettingsPage::Storage, "p0001", 108),
    (SettingsPage::Providers, "p0002", 60),
    (SettingsPage::Backup, "p0003", 46),
    (SettingsPage::Servers, "p0004", 48),
];

/// Keep tab sizing and captions on the same cached language selection.
fn settings_tabs() -> [(SettingsPage, &'static str, i32); 5] {
    let widths = match seeddesk_locale::presentation::preferences().language {
        seeddesk_locale::Language::German => [74, 140, 70, 75, 60],
        // The Mutator translates only into German; other languages show its
        // English names.
        _ => [50, 108, 60, 46, 48],
    };
    std::array::from_fn(|index| {
        (
            SETTINGS_TABS[index].0,
            panel_text(SETTINGS_TABS[index].1),
            widths[index],
        )
    })
}

/// The room a tab leaves on either side of its name together.
const SETTINGS_TAB_PADDING: i32 = 24;

/// Lays out page tabs in one equal-width row, one proportional-width row, or wrapped rows of lower
/// tabs so no name is ever cut while keeping maximum room below.
pub(crate) fn settings_tabs_layout(
    sidebar: i32,
    width: i32,
    content_top: i32,
) -> SettingsTabsLayout {
    let theme = mutator_theme();
    let spacing = &theme.spacing().settings;
    let metric = seeddesk_ui::appearance::metric;
    let (content_left, content_width) = manager_content_column(sidebar, width);
    let tabs = settings_tabs();
    let count = tabs.len() as i32;
    let equal = theme
        .metric(spacing.tab_width)
        .min((content_width - (count - 1) * SETTINGS_TAB_GAP) / count);
    let widest = tabs
        .iter()
        .map(|(_, _, name)| *name)
        .max()
        .unwrap_or_default();
    let widths = if equal >= metric(widest + 16) {
        [equal; 5]
    } else {
        tabs.map(|(_, _, name)| {
            metric(name + SETTINGS_TAB_PADDING)
                .min(content_width)
                .max(1)
        })
    };
    let mut row = 0;
    let mut x = content_left;
    let places = widths.map(|tab| {
        if x > content_left && x + tab > content_left + content_width {
            row += 1;
            x = content_left;
        }
        let place = (row, x, tab);
        x += tab + SETTINGS_TAB_GAP;
        place
    });
    let (height, row_gap) = if row > 0 {
        (metric(28), metric(6))
    } else {
        (theme.metric(spacing.tab_height), 0)
    };
    let [general, storage, providers, backup, servers] = places.map(|(row, x, width)| Area {
        x,
        y: content_top + row * (height + row_gap),
        width,
        height,
    });
    SettingsTabsLayout {
        general,
        storage,
        providers,
        backup,
        servers,
    }
}

impl SettingsTabsLayout {
    pub(crate) fn tabs(&self) -> [(SettingsPage, &'static str, Area); 5] {
        let areas = [
            self.general,
            self.storage,
            self.providers,
            self.backup,
            self.servers,
        ];
        std::array::from_fn(|index| {
            (
                SETTINGS_TABS[index].0,
                panel_text(SETTINGS_TABS[index].1),
                areas[index],
            )
        })
    }

    pub(crate) fn bottom(&self) -> i32 {
        self.tabs()
            .iter()
            .map(|(_, _, area)| area.y + area.height)
            .max()
            .unwrap_or_default()
    }
}

pub(crate) struct BackupLayout {
    pub(crate) export: Area,
    pub(crate) show: Area,
    pub(crate) status_baseline: i32,
}

pub(crate) fn backup_layout(sidebar: i32, width: i32, content_top: i32) -> BackupLayout {
    let theme = mutator_theme();
    let spacing = &theme.spacing().settings;
    let (content_left, content_width) = manager_content_column(sidebar, width);
    let top = content_top + theme.metric(spacing.storage_list_top);
    let height = theme.metric(spacing.backup_button_height);
    let button_width = seeddesk_ui::appearance::metric(220)
        .min(content_width / 2 - 6)
        .max(1);
    BackupLayout {
        export: Area {
            x: content_left,
            y: top,
            width: button_width,
            height,
        },
        show: Area {
            x: content_left + button_width + 12,
            y: top,
            width: button_width,
            height,
        },
        status_baseline: top + height + seeddesk_ui::appearance::metric(28),
    }
}

/// The complete opening failure is below every recovery target. Its one
/// layout determines the painted lines, inspection regions and scroll extent.
pub(crate) struct BackupOpeningErrorLayout {
    pub(crate) area: Area,
    pub(crate) lines: Vec<String>,
}
impl BackupOpeningErrorLayout {
    pub(crate) fn line_area(&self, index: usize) -> Area {
        Area {
            y: self.area.y.saturating_add(
                (index.min(i32::MAX as usize) as i32)
                    .saturating_mul(seeddesk_ui::appearance::metric(18)),
            ),
            height: seeddesk_ui::appearance::metric(18),
            ..self.area
        }
    }
    pub(crate) fn bottom(&self) -> i32 {
        self.area.y.saturating_add(self.area.height)
    }
    pub(crate) fn pieces(&self, font: &Font) -> Vec<(Area, String)> {
        let size = seeddesk_ui::appearance::text_pixels(12.0);
        let most = seeddesk_core::widget_inspection::MAX_WIDGET_LABEL_CHARS;
        let mut pieces = Vec::new();
        for (index, line) in self.lines.iter().enumerate() {
            let area = self.line_area(index);
            let mut spans = Vec::new();
            let mut pending: Option<(usize, usize, usize)> = None;
            let mut offset = 0;
            for word in line.split(' ').filter(|word| !word.is_empty()) {
                let start = offset;
                let end = start + word.len();
                offset = end + 1;
                let count = word.chars().count();
                if let Some((_, last, length)) = pending.as_mut() {
                    if *length + 1 + count <= most {
                        *last = end;
                        *length += 1 + count;
                        continue;
                    }
                }
                if let Some((start, end, _)) = pending.take() {
                    spans.push((start, end));
                }
                if count <= most {
                    pending = Some((start, end, count));
                } else {
                    // Keep byte offsets in the original line (no synthetic spaces) so glyph regions
                    // align.
                    let mut fragment = start;
                    for (count, (byte, _)) in word.char_indices().enumerate() {
                        if count > 0 && count.is_multiple_of(most) {
                            spans.push((fragment, start + byte));
                            fragment = start + byte;
                        }
                    }
                    spans.push((fragment, end));
                }
            }
            if let Some((start, end, _)) = pending {
                spans.push((start, end));
            }
            for (start, end) in spans {
                let left = crate::text_width(font, &line[..start], size).round() as i32;
                let right = crate::text_width(font, &line[..end], size).ceil() as i32;
                pieces.push((
                    Area {
                        x: area.x + left,
                        width: (right - left).max(1),
                        ..area
                    },
                    line[start..end].to_owned(),
                ));
            }
        }
        pieces
    }
}

pub(crate) fn backup_opening_error_layout(
    font: &Font,
    sidebar: i32,
    width: i32,
    page_top: i32,
    recovery: &crate::RecoveryRecords,
    backup: &BackupStatus,
) -> Option<BackupOpeningErrorLayout> {
    let error = backup.opening_error()?;
    let (left, room) = manager_content_column(sidebar, width);
    let lines = crate::wrap_text(
        font,
        error,
        room,
        seeddesk_ui::appearance::text_pixels(12.0),
    );
    let top = crate::recovery_records_bottom(font, sidebar, width, page_top, &recovery.rows)
        .saturating_add(seeddesk_ui::appearance::metric(8));
    let height = (lines.len().min(i32::MAX as usize) as i32)
        .saturating_mul(seeddesk_ui::appearance::metric(18));
    Some(BackupOpeningErrorLayout {
        area: Area {
            x: left,
            y: top,
            width: room.max(1),
            height,
        },
        lines,
    })
}

pub(crate) fn backup_page_content_bottom(
    font: &Font,
    sidebar: i32,
    width: i32,
    page_top: i32,
    recovery: &crate::RecoveryRecords,
    backup: &BackupStatus,
) -> i32 {
    backup_opening_error_layout(font, sidebar, width, page_top, recovery, backup).map_or_else(
        || crate::recovery_records_bottom(font, sidebar, width, page_top, &recovery.rows),
        |error| error.bottom(),
    )
}

pub(crate) fn settings_page_content_top(sidebar: i32, width: i32, content_top: i32) -> i32 {
    settings_tabs_layout(sidebar, width, content_top).bottom() + SETTINGS_TAB_BOTTOM_GAP
}

/// Wrapped tabs join the General body only when pinned tabs plus three body rows cannot fit;
/// General controls scroll themselves, while other pages keep their own list scroll and add a page
/// offset.
pub(crate) struct SettingsPageLayout {
    pub(crate) tabs_top: i32,
    pub(crate) page_top: i32,
    pub(crate) viewport: Area,
    pub(crate) scrollbar: Option<Scrollbar>,
}

/// Space below the header for wrapped tabs, three list rows and their footer,
/// or every action on the open provider's accounts. The outer surface and the
/// page's own scrollbar use the same minimum.
pub(crate) fn settings_page_minimum_height(
    font: &Font,
    sidebar: i32,
    width: i32,
    top: i32,
    settings: &SettingsPanel,
) -> i32 {
    let theme = mutator_theme();
    let spacing = &theme.spacing().settings;
    let page_top = settings_page_content_top(sidebar, width, top);
    let mut minimum = page_top - top
        + theme.metric(spacing.storage_list_top)
        + 3 * (theme.metric(spacing.storage_row_height) + SETTINGS_MOUNT_ROW_GAP)
        + 84;
    if settings.page == SettingsPage::Providers {
        if let Some((provider, _)) = settings.open_accounts() {
            let list_top = account_list_top(font, sidebar, width, page_top, settings);
            let last = account_actions(settings, provider)
                .into_iter()
                .map(|action| {
                    account_action_area_at(
                        sidebar, width, page_top, list_top, settings, provider, action,
                    )
                    .y + seeddesk_ui::appearance::metric(48)
                        + 16
                        - top
                })
                .max()
                .unwrap_or(0);
            minimum = minimum.max(last);
        }
    }
    minimum
}

pub(crate) fn settings_page_layout(
    font: &Font,
    sidebar: i32,
    width: i32,
    height: i32,
    top: i32,
    settings: &SettingsPanel,
) -> SettingsPageLayout {
    let page_top = settings_page_content_top(sidebar, width, top);
    let viewport = Area {
        x: sidebar,
        y: top,
        width: (width - sidebar).max(1),
        height: (height - top).max(0),
    };
    if settings.page == SettingsPage::General {
        let body = settings_layout(
            sidebar,
            width,
            height,
            page_top,
            settings.mounts.len(),
            settings.scroll,
        );
        let tabs_top = if body.viewport.y < page_top {
            top - body.scrollbar.offset as i32
        } else {
            top
        };
        return SettingsPageLayout {
            tabs_top,
            page_top,
            viewport,
            scrollbar: None,
        };
    }
    let minimum = settings_page_minimum_height(font, sidebar, width, top, settings);
    let extra = (minimum - viewport.height).max(0);
    let offset = settings.page_scroll.clamp(0, extra);
    SettingsPageLayout {
        tabs_top: top - offset,
        page_top: page_top - offset,
        viewport,
        scrollbar: Some(Scrollbar {
            x: width - scrollbar_width() - SCROLLBAR_GRIP,
            track_top: top,
            track_height: viewport.height,
            total: i64::from(viewport.height + extra),
            visible: i64::from(viewport.height),
            offset: i64::from(offset),
        }),
    }
}

pub(crate) struct WorktreeStorageLayout {
    pub(crate) scrollbar_x: i32,
    pub(crate) body: Area,
    pub(crate) path_field: Area,
    pub(crate) add_button: Area,
    pub(crate) capacity: usize,
}

impl WorktreeStorageLayout {
    pub(crate) fn scrollbar(&self, count: usize, scroll: usize) -> Scrollbar {
        Scrollbar {
            x: self.scrollbar_x,
            track_top: self.body.y,
            track_height: self.body.height,
            total: count as i64,
            visible: self.capacity as i64,
            offset: self.first_visible(scroll, count) as i64,
        }
    }

    pub(crate) fn row_top(&self, drawn_row: usize) -> i32 {
        self.body.y
            + i32::try_from(drawn_row).unwrap_or(i32::MAX)
                * (themed_metric(|s| s.settings.storage_row_height) + SETTINGS_MOUNT_ROW_GAP)
    }

    pub(crate) fn remove_area(&self, drawn_row: usize) -> Area {
        let theme = mutator_theme();
        let spacing = &theme.spacing().settings;
        let remove_width = theme.metric(spacing.remove_width);
        Area {
            x: self.body.x + self.body.width - remove_width - 10,
            y: self.row_top(drawn_row) + 12,
            width: remove_width,
            height: theme.metric(spacing.storage_row_height) - 24,
        }
    }

    pub(crate) fn path_band(&self, drawn_row: usize) -> Area {
        let theme = mutator_theme();
        let spacing = &theme.spacing().settings;
        Area {
            x: self.body.x + SETTINGS_PATH_INSET,
            y: self.row_top(drawn_row) + 7,
            width: (self.body.width
                - theme.metric(spacing.remove_width)
                - 2 * SETTINGS_PATH_INSET
                - 8)
            .max(40),
            height: theme.metric(spacing.path_band_height),
        }
    }

    pub(crate) fn first_visible(&self, scroll: usize, locations: usize) -> usize {
        scroll.min(locations.saturating_sub(self.capacity.max(1)))
    }

    pub(crate) fn drawn_rows(&self, scroll: usize, locations: usize) -> usize {
        locations
            .saturating_sub(self.first_visible(scroll, locations))
            .min(self.capacity)
    }

    pub(crate) fn remove_at(
        &self,
        position: (f64, f64),
        scroll: usize,
        locations: usize,
    ) -> Option<usize> {
        let (x, y) = position;
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        let first = self.first_visible(scroll, locations);
        for drawn in 0..self.drawn_rows(scroll, locations) {
            if self.remove_area(drawn).contains(x, y) {
                return Some(first.saturating_add(drawn));
            }
        }
        None
    }
}

pub(crate) fn worktree_storage_layout(
    sidebar: i32,
    width: i32,
    height: i32,
    content_top: i32,
) -> WorktreeStorageLayout {
    let theme = mutator_theme();
    let spacing = &theme.spacing().settings;
    let add_width = theme.metric(spacing.add_width);
    let (content_left, content_width) = manager_content_column(sidebar, width);
    let list_top = content_top + theme.metric(spacing.storage_list_top);
    let field_height = 40;
    let field_y = height - 28 - field_height;
    let body_bottom = field_y - 16;
    let body_height = (body_bottom - list_top).max(0);
    let capacity = ((body_height + SETTINGS_MOUNT_ROW_GAP)
        / (theme.metric(spacing.storage_row_height) + SETTINGS_MOUNT_ROW_GAP))
        .max(0) as usize;
    let path_width = (content_width - add_width - 12).max(80);
    WorktreeStorageLayout {
        scrollbar_x: content_left + content_width - scrollbar_width() - SCROLLBAR_GRIP,
        body: Area {
            x: content_left,
            y: list_top,
            width: (content_width - scrollbar_width() - SCROLLBAR_GRIP * 2 - 8).max(1),
            height: body_height,
        },
        path_field: Area {
            x: content_left,
            y: field_y,
            width: path_width,
            height: field_height,
        },
        add_button: Area {
            x: content_left + path_width + 12,
            y: field_y,
            width: add_width,
            height: field_height,
        },
        capacity,
    }
}

impl SettingsLayout {
    #[cfg(test)]
    pub(crate) fn general_row(&self, id: crate::SettingId) -> GeneralRowLayout {
        crate::GENERAL_ROWS
            .iter()
            .position(|row| row.id == id)
            .map(|index| self.general[index])
            .unwrap_or_default()
    }

    /// Every General row's controls with the area each takes a press in, in
    /// keyboard order.
    pub(crate) fn general_controls(&self) -> Vec<(ClickTarget, Area)> {
        crate::GENERAL_ROWS
            .iter()
            .zip(self.general)
            .flat_map(|(row, areas)| {
                row.targets().into_iter().map(move |target| {
                    let area = match target {
                        ClickTarget::SettingsStep(_, crate::StepDirection::Lower) => areas.lower,
                        ClickTarget::SettingsStep(_, crate::StepDirection::Raise) => areas.raise,
                        _ => areas.row,
                    };
                    (target, area)
                })
            })
            .collect()
    }

    fn slider_travel(area: Area) -> (f64, f64) {
        let radius = f64::from(settings_slider_knob_radius());
        let left = f64::from(area.x) + radius;
        let width = (f64::from(area.width) - radius * 2.0).max(1.0);
        (left, width)
    }

    /// Where the CPU-target knob's center stands for `percent`.
    pub(crate) fn cpu_target_knob_x(&self, percent: u8) -> f32 {
        let (left, width) = Self::slider_travel(self.cpu_target);
        let minimum = f64::from(MIN_TEST_WORKER_CPU_TARGET_PERCENT);
        let maximum = f64::from(MAX_TEST_WORKER_CPU_TARGET_PERCENT);
        let percent = f64::from(percent).clamp(minimum, maximum);
        (left + (percent - minimum) / (maximum - minimum) * width) as f32
    }

    /// The CPU target a pointer `x` pixels across the window asks for: a
    /// whole step of five percent, clamped to the scale. The default remains
    /// a separate deliberate control.
    pub(crate) fn cpu_target_at(&self, x: f64) -> Option<u8> {
        if !x.is_finite() {
            return None;
        }
        let (left, width) = Self::slider_travel(self.cpu_target);
        let fraction = ((x - left) / width).clamp(0.0, 1.0);
        let minimum = f64::from(MIN_TEST_WORKER_CPU_TARGET_PERCENT);
        let maximum = f64::from(MAX_TEST_WORKER_CPU_TARGET_PERCENT);
        let step = f64::from(CPU_TARGET_STEP_PERCENT);
        let percent = ((minimum + fraction * (maximum - minimum)) / step).round() * step;
        Some(percent.clamp(minimum, maximum) as u8)
    }

    pub(crate) fn row_top(&self, drawn_row: usize) -> i32 {
        self.body.y
            + i32::try_from(drawn_row).unwrap_or(i32::MAX)
                * (settings_mount_row_height() + SETTINGS_MOUNT_ROW_GAP)
    }

    pub(crate) fn remove_area(&self, drawn_row: usize) -> Area {
        let theme = mutator_theme();
        let spacing = &theme.spacing().settings;
        let remove_width = theme.metric(spacing.remove_width);
        Area {
            x: self.body.x + self.body.width - remove_width - 10,
            y: self.row_top(drawn_row) + 6,
            width: remove_width,
            height: theme.metric(spacing.mount_row_height) - 12,
        }
    }

    /// Path band from the row's text inset to the gap before Remove; shared by drawing, character
    /// hit-testing, and selection highlighting so highlights match glyph positions.
    pub(crate) fn path_band(&self, drawn_row: usize) -> Area {
        let theme = mutator_theme();
        let spacing = &theme.spacing().settings;
        Area {
            x: self.body.x + SETTINGS_PATH_INSET,
            y: self.row_top(drawn_row) + theme.metric(spacing.path_band_top),
            width: (self.body.width
                - theme.metric(spacing.remove_width)
                - 2 * SETTINGS_PATH_INSET
                - 8)
            .max(40),
            height: theme.metric(spacing.path_band_height),
        }
    }

    pub(crate) fn first_visible(&self, _scroll: usize, _mounts: usize) -> usize {
        self.first_mount
    }
    pub(crate) fn drawn_rows(&self, _scroll: usize, mounts: usize) -> usize {
        mounts.saturating_sub(self.first_mount).min(self.capacity)
    }
    pub(crate) fn absolute_remove_area(&self, index: usize) -> Area {
        let mut area = self.remove_area(0);
        area.y += (index as i32 - self.first_mount as i32)
            .saturating_mul(settings_mount_row_height() + SETTINGS_MOUNT_ROW_GAP);
        area
    }
    pub(crate) fn contains_control(&self, area: Area) -> bool {
        area.y >= self.viewport.y && area.y + area.height <= self.viewport.y + self.viewport.height
    }

    pub(crate) fn remove_at(
        &self,
        position: (f64, f64),
        scroll: usize,
        mounts: usize,
    ) -> Option<usize> {
        let (x, y) = position;
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        let first = self.first_visible(scroll, mounts);
        for drawn in 0..self.drawn_rows(scroll, mounts) {
            if self.contains_control(self.remove_area(drawn))
                && self.remove_area(drawn).contains(x, y)
            {
                return Some(first.saturating_add(drawn));
            }
        }
        None
    }
}

/// Bounded one-line fitted path (`drawn`, leading `spelled` bytes, measurement `size`) using tail
/// ellipsis in rows or middle ellipsis in wrapped headers; both map selections to the full original
/// path including hidden bytes.
pub(crate) struct FittedPathLine {
    pub(crate) drawn: String,
    pub(crate) spelled: usize,
    suffix: Option<usize>,
    size: f32,
}

impl FittedPathLine {
    pub(crate) fn of(font: &Font, path: &str, width: i32, size: f32) -> Self {
        let drawn = fit_text_prefix(font, path, width, size);
        // The text is either handed back whole or cut on a character boundary
        // and closed with the one ellipsis that replaced the rest of it.
        let spelled = if drawn == path {
            path.len()
        } else {
            drawn.len().saturating_sub('…'.len_utf8())
        };
        Self {
            drawn,
            spelled,
            suffix: None,
            size,
        }
    }

    pub(crate) fn middle(font: &Font, path: &str, width: i32, size: f32) -> Self {
        let advance = character_advance(font, size);
        let total = path.chars().map(&advance).sum::<f32>();
        if total <= width as f32 {
            return Self::of(font, path, width, size);
        }
        let room = (width as f32 - advance('…')).max(0.0);
        let mut prefix = 0;
        let mut prefix_width = 0.0;
        for (byte, character) in path.char_indices() {
            let next = advance(character);
            if prefix_width + next > room / 2.0 {
                break;
            }
            prefix_width += next;
            prefix = byte + character.len_utf8();
        }
        let mut suffix = path.len();
        let mut suffix_width = 0.0;
        for (byte, character) in path.char_indices().rev() {
            let next = advance(character);
            if byte < prefix || prefix_width + suffix_width + next > room {
                break;
            }
            suffix_width += next;
            suffix = byte;
        }
        Self {
            drawn: format!("{}…{}", &path[..prefix], &path[suffix..]),
            spelled: prefix,
            suffix: Some(suffix),
            size,
        }
    }

    /// Maps pointer `x` in the text band to a byte of `path`; reaching the ellipsis addresses
    /// `path.len()` so truncated paths can still be selected and copied to the clipboard in full.
    pub(crate) fn byte_at(&self, font: &Font, path: &str, x: f32) -> usize {
        // x < 0.0 must still return 0 so dragging left across an ellipsis-only band can select the
        // hidden tail.
        if x < 0.0 {
            return 0;
        }
        if let Some(suffix) = self.suffix {
            let start = text_width(font, &path[..self.spelled], self.size);
            let end = start + text_width(font, "…", self.size);
            if x >= start && x < end {
                return suffix;
            }
            if x >= end {
                return suffix
                    + byte_offset_at_x(
                        &path[suffix..],
                        x - end,
                        character_advance(font, self.size),
                    );
            }
        }
        let byte = byte_offset_at_x(&path[..self.spelled], x, character_advance(font, self.size));
        if self.suffix.is_none() && byte == self.spelled && self.spelled < path.len() {
            path.len()
        } else {
            byte
        }
    }

    /// Returns band columns for `range` of `path` on the displayed text; ranges extending into the
    /// hidden tail cover the ellipsis so the highlight indicates hidden bytes are selected too.
    pub(crate) fn columns(&self, font: &Font, path: &str, range: Range<usize>) -> (i32, i32) {
        if let Some(suffix) = self.suffix {
            let start = text_width(font, &path[..self.spelled], self.size);
            let end = start + text_width(font, "…", self.size);
            let column = |byte: usize, finish| {
                if byte <= self.spelled {
                    text_width(font, &path[..byte], self.size)
                } else if byte >= suffix {
                    end + text_width(font, &path[suffix..byte], self.size)
                } else if finish {
                    end
                } else {
                    start
                }
            };
            return (
                column(range.start, false).round() as i32,
                column(range.end, true).round() as i32,
            );
        }
        let column = |byte: usize| {
            if byte > self.spelled {
                text_width(font, &self.drawn, self.size)
            } else {
                text_width(font, &path[..byte], self.size)
            }
        };
        (
            column(range.start).round() as i32,
            column(range.end).round() as i32,
        )
    }
}

pub(crate) fn settings_layout(
    sidebar: i32,
    width: i32,
    height: i32,
    content_top: i32,
    mount_count: usize,
    scroll: usize,
) -> SettingsLayout {
    let theme = mutator_theme();
    let spacing = &theme.spacing().settings;
    let mount_row_height = theme.metric(spacing.mount_row_height);
    let list_offset = theme.metric(spacing.list_top);
    let add_width = theme.metric(spacing.add_width);
    let label_width = theme.metric(spacing.capacity_label_width);
    let readout_width = theme.metric(spacing.capacity_readout_width);
    let automatic_width = theme.metric(spacing.capacity_automatic_width);
    let slider_top = theme.metric(spacing.cpu_target_slider_top);
    let slider_height = theme.metric(spacing.capacity_slider_height);
    let spend_top = theme.metric(spacing.spend_top);
    let (content_left, full_width) = manager_content_column(sidebar, width);
    let content_width = (full_width - scrollbar_width() - SCROLLBAR_GRIP * 2 - 8).max(1);
    let list_top = content_top + list_offset;
    let field_height = 40;
    let field_y = height - 28 - field_height;
    let body_bottom = field_y - 16;
    let tab_span = settings_page_content_top(sidebar, width, 0);
    let scroll_tabs = content_top + 3 * (mount_row_height + SETTINGS_MOUNT_ROW_GAP) > body_bottom;
    let prefix = if scroll_tabs { tab_span } else { 0 };
    let viewport_top = content_top - prefix;

    let body_height = (body_bottom - list_top).max(0);
    let capacity = ((body_height + SETTINGS_MOUNT_ROW_GAP)
        / (mount_row_height + SETTINGS_MOUNT_ROW_GAP))
        .max(0) as usize;
    let path_width = (content_width - add_width - 12).max(80);
    let capacity_track_left = content_left + label_width + SETTINGS_CAPACITY_LABEL_GAP;
    let capacity_track_width = (content_width
        - label_width
        - SETTINGS_CAPACITY_LABEL_GAP
        - readout_width
        - automatic_width
        - SETTINGS_CAPACITY_CONTROL_GAP * 2)
        .max(SETTINGS_MINIMUM_TRACK);
    let mut layout = SettingsLayout {
        viewport: Area {
            x: content_left,
            y: viewport_top,
            width: content_width,
            height: (body_bottom - viewport_top).max(0),
        },
        heading_top: content_top,
        scrollbar: Scrollbar {
            x: content_left + full_width - scrollbar_width() - SCROLLBAR_GRIP,
            track_top: viewport_top,
            track_height: (body_bottom - viewport_top).max(0),
            total: 0,
            visible: i64::from((body_bottom - viewport_top).max(0)),
            offset: 0,
        },
        first_mount: 0,
        cpu_target: Area {
            x: capacity_track_left,
            y: content_top + slider_top,
            width: capacity_track_width,
            height: slider_height,
        },
        cpu_target_default: Area {
            x: content_left + content_width - automatic_width,
            y: content_top + slider_top,
            width: automatic_width,
            height: slider_height,
        },
        general: [GeneralRowLayout::default(); crate::GENERAL_ROW_COUNT],
        spend: Area {
            x: content_left,
            y: content_top + spend_top,
            width: content_width,
            height: theme.metric(spacing.spend_height),
        },
        body: Area {
            x: content_left,
            y: list_top,
            width: content_width,
            height: body_height,
        },
        path_field: Area {
            x: content_left,
            y: field_y,
            width: path_width,
            height: field_height,
        },
        add_button: Area {
            x: content_left + path_width + 12,
            y: field_y,
            width: add_width,
            height: field_height,
        },
        capacity,
    };
    // Stack scales whose labels, readings and minimum track do not fit.
    let mut extra = 0;

    layout.cpu_target.y += extra;
    layout.cpu_target_default.y += extra;
    if capacity_track_width == SETTINGS_MINIMUM_TRACK {
        layout.cpu_target.width = (content_width
            - label_width
            - readout_width
            - SETTINGS_CAPACITY_LABEL_GAP
            - SETTINGS_CAPACITY_CONTROL_GAP)
            .max(1);
        layout.cpu_target_default.x = content_left;
        layout.cpu_target_default.y += slider_height + 8;
        extra += slider_height + 8;
    }
    // The theme's total-cost offset leaves room for the rows that end above
    // it, which stand at their own offsets. Every later row stacks under that
    // offset in its own band and moves the total cost and the list down by it.
    let metric = seeddesk_ui::appearance::metric;
    let mut unscaled = SETTINGS_GENERAL_ROWS_TOP;
    let mut below = 0;
    for (areas, row) in layout.general.iter_mut().zip(&crate::GENERAL_ROWS) {
        let top = if below == 0 && metric(unscaled + row.band()) <= spend_top {
            metric(unscaled)
        } else {
            let top = spend_top + below;
            below += metric(row.band());
            top
        };
        unscaled += row.band();
        areas.row = Area {
            x: content_left,
            y: content_top + top + extra,
            width: content_width,
            height: metric(28),
        };
    }
    extra += below;
    for area in [&mut layout.spend, &mut layout.body] {
        area.y += extra;
    }
    let step = mount_row_height + SETTINGS_MOUNT_ROW_GAP;
    let total = prefix + list_offset + extra + (mount_count.max(1) as i32).saturating_mul(step);
    let offset =
        (scroll.min(i32::MAX as usize) as i32).clamp(0, (total - layout.viewport.height).max(0));
    layout.scrollbar.total = i64::from(total);
    layout.scrollbar.offset = i64::from(offset);
    layout.heading_top = content_top + extra - offset;
    for area in [
        &mut layout.cpu_target,
        &mut layout.cpu_target_default,
        &mut layout.spend,
        &mut layout.body,
    ] {
        area.y -= offset;
    }
    let gap = metric(8);
    let control_height = theme.metric(spacing.server_control_height);
    let step_width = theme.metric(spacing.server_step_width);
    let value_width = theme.metric(spacing.server_value_width);
    for (areas, row) in layout.general.iter_mut().zip(&crate::GENERAL_ROWS) {
        areas.row.y -= offset;
        if !matches!(row.kind, crate::RowKind::Stepper(_)) {
            continue;
        }
        let line = areas.row;
        let control = |x: i32, width: i32| Area {
            x,
            y: line.y + (line.height - control_height) / 2,
            width,
            height: control_height,
        };
        areas.raise = control(line.x + line.width - step_width, step_width);
        areas.value = control(areas.raise.x - gap / 2 - value_width, value_width);
        areas.lower = control(areas.value.x - gap / 2 - step_width, step_width);
    }
    layout.first_mount = ((layout.viewport.y - layout.body.y - mount_row_height).div_euclid(step)
        + 1)
    .max(0) as usize;
    layout.first_mount = layout.first_mount.min(mount_count);
    layout.body.y += (layout.first_mount as i32).saturating_mul(step);
    layout.body.height = (layout.viewport.y + layout.viewport.height - layout.body.y).max(0);
    layout.capacity = ((layout.body.height + step - 1) / step).max(0) as usize;
    layout
}

pub(crate) fn cpu_target_label(percent: u8) -> String {
    format!("{percent}%")
}

/// Renders the Test Worker Pool CPU-target slider and default control; the groove is drawn dimmer
/// while the default applies so the current target shows without implying an explicit choice.
fn render_cpu_target_setting(
    canvas: &mut Canvas<'_>,
    font: &Font,
    layout: &SettingsLayout,
    configured: Option<u8>,
) {
    let theme = mutator_theme();
    let palette = &theme.palette().settings;
    let spacing = &theme.spacing().settings;
    let typography = &theme.typography().settings;
    let track = layout.cpu_target;
    let default = layout.cpu_target_default;
    let content_top = track.y - theme.metric(spacing.cpu_target_slider_top);
    let content_left = layout.body.x;
    let content_width = layout.body.width;
    let path_size = theme.text(typography.path);
    draw_text(
        canvas,
        font.heading(),
        content_left,
        content_top + theme.metric(spacing.capacity_heading_baseline),
        panel_text("p0012"),
        theme.text(typography.heading),
        theme.color(palette.heading),
    );
    draw_fitted_text(
        canvas,
        font,
        content_left,
        content_top + theme.metric(spacing.capacity_caption_baseline),
        panel_text("p0013"),
        content_width,
        theme.text(typography.caption),
        theme.color(palette.caption),
    );
    let effective = configured.unwrap_or(DEFAULT_TEST_WORKER_CPU_TARGET_PERCENT);
    draw_text(
        canvas,
        font,
        content_left,
        track.y + 20,
        "CPU",
        path_size,
        theme.color(palette.slider_label),
    );
    // The track band is taller than the groove because the band is what a
    // press has to hit and the groove is only what shows where it sits.
    let groove_height = theme.metric(spacing.slider_groove_height);
    let groove_y = track.y + (track.height - groove_height) / 2;
    let groove_radius = groove_height / 2;
    rounded_rect(
        canvas,
        track.x,
        groove_y,
        track.width,
        groove_height,
        groove_radius,
        theme.color(palette.slider_groove),
    );
    let knob_x = layout.cpu_target_knob_x(effective);
    let filled = (knob_x.round() as i32 - track.x).clamp(0, track.width);
    if filled > 0 {
        rounded_rect(
            canvas,
            track.x,
            groove_y,
            filled,
            groove_height,
            groove_radius,
            theme.color(if configured.is_some() {
                palette.slider_fill
            } else {
                palette.slider_fill_default
            }),
        );
    }
    let knob_y = track.y as f32 + track.height as f32 / 2.0;
    let knob_radius = theme.shape().settings.slider_knob.0;
    blend_shape(
        canvas,
        Area {
            x: (knob_x - knob_radius).floor() as i32,
            y: track.y,
            width: (knob_radius * 2.0).ceil() as i32 + 1,
            height: track.height,
        },
        i32::MIN,
        i32::MAX,
        theme.color(palette.slider_knob),
        &[knob_x, knob_y, knob_radius],
        |x, y| circle_distance(x, y, knob_x, knob_y, knob_radius),
    );
    draw_text_right_aligned(
        canvas,
        font,
        if default.y == track.y {
            default.x - SETTINGS_CAPACITY_CONTROL_GAP
        } else {
            content_left + content_width
        },
        track.y + 20,
        &cpu_target_label(effective),
        path_size,
        theme.color(palette.readout),
    );
    draw_skinned_button(
        canvas,
        font,
        default,
        &looks::settings::default_target(),
        State::REST.selected(configured.is_none()),
        default.y + 20,
        panel_text("p0015"),
        theme.text(typography.button),
        theme.color(palette.button_label),
    );
}

/// Pass each chat's own spend, not tree_spends, to avoid double-counting.
pub(crate) fn total_chat_spend_label<'a>(
    spends: impl IntoIterator<Item = (&'a ChatSpend, &'a crate::SpendAvailability)>,
) -> String {
    let mut total = ChatSpend::default();
    let mut unreadable = 0;
    for (spend, availability) in spends {
        total.add(spend);
        unreadable += usize::from(availability.unreadable());
    }
    crate::available_spend_total_label(&total, unreadable)
}

/// Renders the total-cost readout and caption; in a narrow column the heading gives way to the
/// figure because the number is what the reader came for.
fn render_total_spend_setting(
    canvas: &mut Canvas<'_>,
    font: &Font,
    layout: &SettingsLayout,
    total: &str,
) {
    let theme = mutator_theme();
    let palette = &theme.palette().settings;
    let spacing = &theme.spacing().settings;
    let typography = &theme.typography().settings;
    let band = layout.spend;
    let spend_top = theme.metric(spacing.spend_top);
    let heading_baseline = band.y + theme.metric(spacing.spend_heading_baseline) - spend_top;
    let caption_baseline = band.y + theme.metric(spacing.spend_caption_baseline) - spend_top;
    let heading_size = theme.text(typography.heading);
    let heading_color = theme.color(palette.heading);
    let amount_width = text_width(font, total, heading_size).ceil() as i32;
    draw_fitted_text(
        canvas,
        font.heading(),
        band.x,
        heading_baseline,
        panel_text("p0016"),
        (band.width - amount_width - SETTINGS_CAPACITY_CONTROL_GAP).max(0),
        heading_size,
        heading_color,
    );
    draw_text_right_aligned(
        canvas,
        font,
        band.x + band.width,
        heading_baseline,
        total,
        heading_size,
        heading_color,
    );
    draw_fitted_text(
        canvas,
        font,
        band.x,
        caption_baseline,
        panel_text("p0017"),
        band.width,
        theme.text(typography.caption),
        theme.color(palette.caption),
    );
}

pub(crate) fn render_settings(
    canvas: &mut Canvas<'_>,
    width: i32,
    height: i32,
    font: &Font,
    view: &MutatorView,
    content_top: i32,
) {
    let sheet = settings_page_layout(
        font,
        view.sidebar_width,
        width,
        height,
        content_top,
        view.settings,
    );
    canvas.clipped(sheet.viewport, |canvas| {
        render_settings_tabs(
            canvas,
            font,
            view.sidebar_width,
            width,
            sheet.tabs_top,
            view.settings.page,
        );
        let page_top = sheet.page_top;
        match view.settings.page {
            SettingsPage::Providers => {
                render_provider_settings(canvas, width, height, font, view, page_top)
            }
            SettingsPage::General => {
                render_general_settings(canvas, width, height, font, view, page_top)
            }
            SettingsPage::Storage => {
                render_worktree_storage_settings(canvas, width, height, font, view, page_top)
            }
            SettingsPage::Backup => {
                let clip = Area {
                    x: view.sidebar_width,
                    y: page_top.max(sheet.viewport.y),
                    width: (width - view.sidebar_width).max(0),
                    height: (height - page_top.max(sheet.viewport.y)).max(0),
                };
                canvas.clipped(clip, |canvas| {
                    let top = page_top - view.settings.recovery.scroll;
                    render_backup_settings(canvas, width, font, view, top);
                    crate::render_recovery_records(
                        canvas,
                        font,
                        view.sidebar_width,
                        width,
                        top,
                        height,
                        &view.settings.recovery,
                    );
                    if let Some(error) = backup_opening_error_layout(
                        font,
                        view.sidebar_width,
                        width,
                        top,
                        &view.settings.recovery,
                        &view.settings.backup,
                    ) {
                        for (index, line) in error.lines.iter().enumerate() {
                            let area = error.line_area(index);
                            if area.y + area.height >= clip.y && area.y < height {
                                draw_text(
                                    canvas,
                                    font,
                                    area.x,
                                    area.y + seeddesk_ui::appearance::metric(14),
                                    line,
                                    themed_text(|typography| typography.settings.error),
                                    themed(|palette| palette.settings.error),
                                );
                            }
                        }
                    }
                });
            }
            SettingsPage::Servers => render_servers_settings(
                canvas,
                width,
                height,
                font,
                view.sidebar_width,
                view.settings,
                view.focused && view.caret_visible && view.rename.is_none(),
                page_top.max(sheet.viewport.y),
            ),
        }
    });
    if let Some(bar) = sheet.scrollbar {
        draw_scrollbar(canvas, bar);
    }
}

pub(crate) fn render_settings_tabs(
    canvas: &mut Canvas<'_>,
    font: &Font,
    sidebar: i32,
    width: i32,
    content_top: i32,
    shown: SettingsPage,
) {
    let theme = mutator_theme();
    let tab_size = theme.text(theme.typography().settings.tab);
    let tab_label = theme.color(theme.palette().settings.tab_label);
    let baseline_drop = theme.metric(5);
    for (page, label, area) in settings_tabs_layout(sidebar, width, content_top).tabs() {
        skins::on(canvas).tab(
            area,
            &looks::settings::tab(),
            State::REST.selected(shown == page),
        );
        // The layout gives each name its room; a column narrower than one
        // name still keeps it inside its own tab.
        draw_centered_text(
            canvas,
            font,
            area.x + area.width / 2,
            area.y + area.height / 2 + baseline_drop,
            &fit_text_prefix(font, label, (area.width - 10).max(1), tab_size),
            tab_size,
            tab_label,
        );
    }
}

fn render_backup_settings(
    canvas: &mut Canvas<'_>,
    width: i32,
    font: &Font,
    view: &MutatorView,
    content_top: i32,
) {
    let theme = mutator_theme();
    let palette = &theme.palette().settings;
    let spacing = &theme.spacing().settings;
    let typography = &theme.typography().settings;
    let caption_size = theme.text(typography.caption);
    let caption_color = theme.color(palette.caption);
    let button_size = theme.text(typography.button);
    let (content_left, content_width) = manager_content_column(view.sidebar_width, width);
    let backup = &view.settings.backup;
    let layout = backup_layout(view.sidebar_width, width, content_top);
    draw_text(
        canvas,
        font.heading(),
        content_left,
        content_top + theme.metric(spacing.storage_heading_baseline),
        panel_text("p0018"),
        theme.text(typography.heading),
        theme.color(palette.heading),
    );
    for (baseline, caption) in [
        (
            theme.metric(spacing.storage_caption_baseline),
            panel_text("p0019"),
        ),
        (
            theme.metric(spacing.storage_second_caption_baseline),
            panel_text("p0020"),
        ),
    ] {
        draw_fitted_text(
            canvas,
            font,
            content_left,
            content_top + baseline,
            caption,
            content_width,
            caption_size,
            caption_color,
        );
    }
    let export = layout.export;
    draw_skinned_button(
        canvas,
        font,
        export,
        &looks::settings::export(),
        State::REST.disabled(backup.busy()),
        export.y + export.height / 2 + 5,
        panel_text(if backup.busy() { "p0021" } else { "p0022" }),
        button_size,
        theme.color(palette.button_label),
    );
    if matches!(backup, BackupStatus::Saved { .. }) {
        let show = layout.show;
        draw_skinned_button(
            canvas,
            font,
            show,
            &looks::settings::show_in_file_explorer(),
            State::REST,
            show.y + show.height / 2 + 5,
            panel_text(
                if matches!(backup, BackupStatus::Saved { opening: true, .. }) {
                    "p0023"
                } else {
                    "p0024"
                },
            ),
            button_size,
            theme.color(theme.palette().button.on_plain),
        );
    }
    if let Some((line, failed)) = backup.line() {
        draw_fitted_text(
            canvas,
            font,
            content_left,
            layout.status_baseline,
            &line,
            content_width,
            theme.text(typography.backup_status),
            theme.color(if failed {
                palette.error
            } else {
                palette.backup_status
            }),
        );
    }
}

fn render_setting_check_box(
    canvas: &mut Canvas<'_>,
    font: &Font,
    area: Area,
    enabled: bool,
    available: bool,
    label: &str,
    caption: &str,
) {
    let theme = mutator_theme();
    let palette = &theme.palette().settings;
    let typography = &theme.typography().settings;
    let side = theme.metric(18);
    let top = area.y + (area.height - side) / 2;
    // The tick is written as a character over the box, so the skin draws
    // only the box.
    skins::on(canvas).check_box(
        Area {
            x: area.x,
            y: top,
            width: side,
            height: side,
        },
        &looks::settings::check_box(),
        State::REST.selected(enabled).disabled(!available),
    );
    if enabled {
        draw_centered_text(
            canvas,
            font,
            area.x + side / 2,
            top + side - 4,
            "✓",
            theme.text(typography.checkmark),
            theme.color(palette.checkmark),
        );
    }
    draw_fitted_text(
        canvas,
        font,
        area.x + side + 10,
        area.y + area.height / 2 + 5,
        label,
        (area.width - side - 10).max(1),
        theme.text(typography.checkbox_label),
        theme.color(palette.checkbox_label),
    );
    render_setting_caption(canvas, font, area, 44, caption);
}

/// One caption line of a General row, `baseline` unscaled pixels below the
/// row's top.
fn render_setting_caption(
    canvas: &mut Canvas<'_>,
    font: &Font,
    area: Area,
    baseline: i32,
    caption: &str,
) {
    let theme = mutator_theme();
    draw_fitted_text(
        canvas,
        font,
        area.x,
        area.y + theme.metric(baseline),
        caption,
        area.width,
        theme.text(theme.typography().settings.caption),
        theme.color(theme.palette().settings.caption),
    );
}

/// A stepped number's row: its name, the stepper at the row's right end with
/// the value between its controls, and the caption under them. Each end of
/// the stepper goes dim where the value cannot move further that way.
#[allow(clippy::too_many_arguments)]
fn render_stepper_setting(
    canvas: &mut Canvas<'_>,
    font: &Font,
    areas: GeneralRowLayout,
    stepper: &crate::Stepper,
    value: usize,
    available: bool,
    label: &str,
    caption: &str,
) {
    let theme = mutator_theme();
    let palette = &theme.palette().settings;
    let typography = &theme.typography().settings;
    let area = areas.row;
    let label_width = (areas.lower.x - area.x - SETTINGS_CAPACITY_CONTROL_GAP).max(1);
    draw_fitted_text(
        canvas,
        font,
        area.x,
        area.y + area.height / 2 + 5,
        label,
        label_width,
        theme.text(typography.checkbox_label),
        theme.color(palette.checkbox_label),
    );
    servers::server_button(
        canvas,
        font,
        areas.lower,
        "−",
        false,
        available && crate::stepper_moves(stepper, value, crate::StepDirection::Lower),
    );
    draw_centered_text(
        canvas,
        font,
        areas.value.x + areas.value.width / 2,
        areas.value.y + areas.value.height / 2 + theme.metric(5),
        &value.to_string(),
        theme.text(typography.path),
        theme.color(palette.readout),
    );
    servers::server_button(
        canvas,
        font,
        areas.raise,
        "+",
        false,
        available && crate::stepper_moves(stepper, value, crate::StepDirection::Raise),
    );
    render_setting_caption(canvas, font, area, 44, caption);
}

fn render_general_row(
    canvas: &mut Canvas<'_>,
    font: &Font,
    row: &crate::GeneralRow,
    areas: GeneralRowLayout,
    settings: &SettingsPanel,
) {
    let unavailable = row.unavailable_reason(settings);
    let label = panel_text(row.label);
    let caption = panel_text(unavailable.unwrap_or(row.caption));
    match &row.kind {
        crate::RowKind::Switch(field) => render_setting_check_box(
            canvas,
            font,
            areas.row,
            (field.shown)(settings),
            unavailable.is_none(),
            label,
            caption,
        ),
        crate::RowKind::Stepper(stepper) => render_stepper_setting(
            canvas,
            font,
            areas,
            stepper,
            (stepper.field.shown)(settings),
            unavailable.is_none(),
            label,
            caption,
        ),
    }
    if let Some(note) = row.note_text(settings) {
        render_setting_caption(canvas, font, areas.row, 62, panel_text(note));
    }
}

/// Draw one bottom-bar Settings field with its placeholder, editor, and action button.
#[allow(clippy::too_many_arguments)]
fn render_settings_add_bar(
    canvas: &mut Canvas<'_>,
    font: &Font,
    theme: &MutatorTheme,
    path_field: Area,
    add_button: Area,
    editor: &Editor,
    placeholder: &str,
    button_label: &str,
    caret: bool,
) {
    let palette = theme.palette();
    let size = theme.text(theme.typography().settings.path);
    skins::on(canvas).field(path_field, &looks::settings::field(), State::REST);
    let text_left = path_field.x + 12;
    let text_baseline = path_field.y + 26;
    let inner_width = (path_field.width - 24).max(1);
    if editor.text().is_empty() {
        draw_fitted_text(
            canvas,
            font,
            text_left,
            text_baseline,
            placeholder,
            inner_width,
            size,
            theme.color(palette.field.placeholder),
        );
    }
    crate::ui::paint::text_layout::paint_editor(
        canvas,
        font,
        editor,
        Area {
            x: text_left,
            y: path_field.y + 10,
            width: inner_width,
            height: 20,
        },
        text_baseline,
        size,
        theme.color(palette.field.text),
        caret,
    );
    draw_skinned_button(
        canvas,
        font,
        add_button,
        &looks::settings::add(),
        State::REST,
        add_button.y + 26,
        button_label,
        theme.text(theme.typography().settings.add_button),
        theme.color(palette.button.on_action),
    );
}

fn render_general_settings(
    canvas: &mut Canvas<'_>,
    width: i32,
    height: i32,
    font: &Font,
    view: &MutatorView,
    content_top: i32,
) {
    let theme = mutator_theme();
    let palette = &theme.palette().settings;
    let spacing = &theme.spacing().settings;
    let typography = &theme.typography().settings;
    let (content_left, content_width) = manager_content_column(view.sidebar_width, width);
    let settings = view.settings;
    let layout = settings_layout(
        view.sidebar_width,
        width,
        height,
        content_top,
        settings.mounts.len(),
        settings.scroll,
    );
    let mount_row_height = theme.metric(spacing.mount_row_height);
    let path_size = theme.text(typography.path);
    let button_size = theme.text(typography.button);
    let on_plain = theme.color(theme.palette().button.on_plain);
    let row_radius = theme.shape().settings.row;
    let row_color = theme.color(palette.row);
    let path_color = theme.color(palette.path);
    canvas.clipped(layout.viewport, |canvas| {
        render_cpu_target_setting(canvas, font, &layout, settings.cpu_target_percent);
        for (row, areas) in crate::GENERAL_ROWS.iter().zip(layout.general) {
            render_general_row(canvas, font, row, areas, settings);
        }
        // Every chat this window lists, archived or not: the sum is over the
        // store, not over the sidebar view that happens to be open, and over each
        // chat's own figure, never a coordinator row's, which holds its tree.
        let total = total_chat_spend_label(
            view.chats
                .iter()
                .map(|entry| (&entry.chat.spend, &entry.chat.spend_availability)),
        );
        render_total_spend_setting(canvas, font, &layout, &total);
        draw_text(
            canvas,
            font.heading(),
            content_left,
            layout.heading_top + theme.metric(spacing.mounts_heading_baseline),
            panel_text("p0027"),
            theme.text(typography.heading),
            theme.color(palette.heading),
        );
        draw_fitted_text(
            canvas,
            font,
            content_left,
            layout.heading_top + theme.metric(spacing.mounts_caption_baseline),
            panel_text("p0028"),
            layout.viewport.width,
            theme.text(typography.caption),
            theme.color(palette.caption),
        );
        let scroll = layout.first_visible(settings.scroll, settings.mounts.len());
        if settings.mounts.is_empty() {
            draw_text(
                canvas,
                font,
                layout.body.x,
                layout.body.y + 28,
                panel_text("p0029"),
                theme.text(typography.mounts_empty),
                theme.color(palette.mounts_empty),
            );
        } else {
            for (drawn, path) in settings
                .mounts
                .iter()
                .skip(scroll)
                .take(layout.capacity)
                .enumerate()
            {
                let y = layout.row_top(drawn);
                rounded_rect(
                    canvas,
                    layout.body.x,
                    y,
                    layout.body.width,
                    mount_row_height,
                    row_radius,
                    row_color,
                );
                let remove = layout.remove_area(drawn);
                draw_skinned_button(
                    canvas,
                    font,
                    remove,
                    &looks::settings::remove(),
                    State::REST,
                    remove.y + 17,
                    panel_text("p0030"),
                    button_size,
                    on_plain,
                );
                let band = layout.path_band(drawn);
                let text = path.to_string_lossy();
                let line = FittedPathLine::of(font, &text, band.width, path_size);
                // The row is one line of the panel's selectable text, numbered by
                // the mount it lists rather than by where it happens to be drawn.
                if let Some(range) = settings
                    .selection
                    .and_then(|selection| selection.line_range(scroll + drawn, &text))
                    .filter(|range| !range.is_empty())
                {
                    let (start, end) = line.columns(font, &text, range);
                    fill_selection(
                        canvas,
                        band.x + start,
                        band.y,
                        (end - start).max(0),
                        band.height,
                    );
                }
                draw_text(
                    canvas,
                    font,
                    band.x,
                    band.y + 16,
                    &line.drawn,
                    path_size,
                    path_color,
                );
            }
        }
    });
    draw_scrollbar(canvas, layout.scrollbar);
    render_settings_add_bar(
        canvas,
        font,
        &theme,
        layout.path_field,
        layout.add_button,
        &settings.path_editor,
        "~/path/to/mount",
        panel_text("p0032"),
        view.focused && view.caret_visible && view.rename.is_none(),
    );
    if let Some(error) = &settings.error {
        draw_fitted_text(
            canvas,
            font,
            content_left,
            layout.path_field.y - 18,
            error,
            content_width,
            theme.text(typography.error),
            theme.color(palette.error),
        );
    }
}

fn unsafe_base_text(problem: BasePermissionProblem) -> &'static str {
    panel_text(match problem {
        BasePermissionProblem::OthersCanWrite => "p1614",
        BasePermissionProblem::EveryoneCanWrite => "p1615",
        BasePermissionProblem::RootOwnedOthersCanWrite => "p1616",
        BasePermissionProblem::OtherAccount => "p1617",
    })
}

fn render_worktree_storage_settings(
    canvas: &mut Canvas<'_>,
    width: i32,
    height: i32,
    font: &Font,
    view: &MutatorView,
    content_top: i32,
) {
    let theme = mutator_theme();
    let palette = &theme.palette().settings;
    let spacing = &theme.spacing().settings;
    let typography = &theme.typography().settings;
    let caption_size = theme.text(typography.caption);
    let caption_color = theme.color(palette.caption);
    let path_size = theme.text(typography.path);
    let button_size = theme.text(typography.button);
    let detail_size = theme.text(typography.row_detail);
    let on_plain = theme.color(theme.palette().button.on_plain);
    let row_height = theme.metric(spacing.storage_row_height);
    let row_radius = theme.shape().settings.row;
    let row_color = theme.color(palette.row);
    let path_color = theme.color(palette.path);
    let (content_left, content_width) = manager_content_column(view.sidebar_width, width);
    let settings = view.settings;
    let layout = worktree_storage_layout(view.sidebar_width, width, height, content_top);
    draw_text(
        canvas,
        font.heading(),
        content_left,
        content_top + theme.metric(spacing.storage_heading_baseline),
        panel_text("p0001"),
        theme.text(typography.heading),
        theme.color(palette.heading),
    );
    draw_fitted_text(
        canvas,
        font,
        content_left,
        content_top + theme.metric(spacing.storage_caption_baseline),
        panel_text("p0033"),
        content_width,
        caption_size,
        caption_color,
    );
    draw_fitted_text(
        canvas,
        font,
        content_left,
        content_top + theme.metric(spacing.storage_second_caption_baseline),
        panel_text("p0034"),
        content_width,
        caption_size,
        caption_color,
    );
    draw_scrollbar(
        canvas,
        layout.scrollbar(settings.worktree_storage.len(), settings.storage_scroll),
    );
    let first = layout.first_visible(settings.storage_scroll, settings.worktree_storage.len());
    let next_storage = best_worktree_storage_location(&settings.worktree_storage)
        .map(|location| location.storage.as_path());
    for (drawn, location) in settings
        .worktree_storage
        .iter()
        .skip(first)
        .take(layout.capacity)
        .enumerate()
    {
        let y = layout.row_top(drawn);
        rounded_rect(
            canvas,
            layout.body.x,
            y,
            layout.body.width,
            row_height,
            row_radius,
            row_color,
        );
        if !location.is_default && location.placement_candidate {
            let remove = layout.remove_area(drawn);
            draw_skinned_button(
                canvas,
                font,
                remove,
                &looks::settings::remove(),
                State::REST,
                remove.y + 18,
                panel_text("p0030"),
                button_size,
                on_plain,
            );
        }
        let band = layout.path_band(drawn);
        let text = location.base.to_string_lossy();
        draw_text(
            canvas,
            font,
            band.x,
            band.y + 16,
            &FittedPathLine::of(font, &text, band.width, path_size).drawn,
            path_size,
            path_color,
        );
        let prefix = if !location.placement_candidate {
            panel_text("p0035")
        } else {
            match (
                next_storage == Some(location.storage.as_path()),
                location.is_default,
            ) {
                (true, true) => panel_text("p0036"),
                (true, false) => panel_text("p0037"),
                (false, true) => panel_text("p0038"),
                (false, false) => "",
            }
        };
        let status = match (
            location.available_bytes,
            location.projected_available_bytes,
            location.growth_reservation_bytes,
        ) {
            (Some(available), _, 0) => panel_format(
                "p0039",
                &[
                    ("prefix", prefix),
                    ("value0", &storage_bytes_label(available)),
                ],
            ),
            (Some(available), Some(projected), _) if projected >= 0 => panel_format(
                "p0040",
                &[
                    ("prefix", prefix),
                    (
                        "value0",
                        &storage_bytes_label(u64::try_from(projected).unwrap_or(u64::MAX))
                            .to_string(),
                    ),
                    ("value1", &storage_bytes_label(available)),
                ],
            ),
            (Some(available), Some(projected), _) => panel_format(
                "p0041",
                &[
                    ("prefix", prefix),
                    (
                        "value0",
                        &storage_bytes_label(u64::try_from(-projected).unwrap_or(u64::MAX))
                            .to_string(),
                    ),
                    ("value1", &storage_bytes_label(available)),
                ],
            ),
            (Some(available), None, _) => panel_format(
                "p0039",
                &[
                    ("prefix", prefix),
                    ("value0", &storage_bytes_label(available)),
                ],
            ),
            (None, _, _) => match (location.unsafe_base, location.is_default) {
                (Some(problem), _) => format!("{prefix}{}", unsafe_base_text(problem)),
                (None, true) => panel_text("p0042").to_owned(),
                (None, false) => panel_text("p0043").to_owned(),
            },
        };
        draw_fitted_text(
            canvas,
            font,
            band.x,
            band.y + 36,
            &status,
            band.width,
            detail_size,
            theme.color(
                if location
                    .projected_available_bytes
                    .is_some_and(|bytes| bytes < 0)
                    || location.available_bytes.is_none()
                {
                    palette.storage_problem
                } else {
                    palette.storage_status
                },
            ),
        );
    }
    render_settings_add_bar(
        canvas,
        font,
        &theme,
        layout.path_field,
        layout.add_button,
        &settings.storage_path_editor,
        "/mnt/ssd",
        panel_text("p0032"),
        view.focused && view.caret_visible && view.rename.is_none(),
    );
    if let Some(error) = &settings.error {
        draw_fitted_text(
            canvas,
            font,
            content_left,
            layout.path_field.y - 18,
            error,
            content_width,
            theme.text(typography.error),
            theme.color(palette.error),
        );
    }
}

/// Layout for the Git identity form shown between the provider list heading and first provider
/// while Git cannot commit as the person.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct GitIdentityFormLayout {
    pub(crate) top: i32,
    pub(crate) name: Area,
    pub(crate) email: Area,
    pub(crate) save: Area,
}

impl GitIdentityFormLayout {
    pub(crate) fn field(&self, field: crate::GitIdentityField) -> Area {
        match field {
            crate::GitIdentityField::Name => self.name,
            crate::GitIdentityField::Email => self.email,
        }
    }
}

fn git_identity_form_height() -> i32 {
    seeddesk_ui::appearance::metric(104)
}

pub(crate) fn git_identity_form_layout(
    sidebar: i32,
    width: i32,
    top: i32,
) -> GitIdentityFormLayout {
    let metric = seeddesk_ui::appearance::metric;
    let (left, available) = manager_content_column(sidebar, width);
    let form_top = top + metric(72);
    let gap = metric(10);
    let save_width = metric(80);
    let field_width = ((available - save_width - 2 * gap) / 2).max(40);
    let field = |x| Area {
        x,
        y: form_top + metric(40),
        width: field_width,
        height: metric(32),
    };
    let name = field(left);
    let email = field(left + field_width + gap);
    GitIdentityFormLayout {
        top: form_top,
        name,
        email,
        save: Area {
            x: email.x + field_width + gap,
            width: save_width,
            ..name
        },
    }
}

pub(crate) fn provider_rows_top(top: i32, settings: &SettingsPanel) -> i32 {
    if settings.accounts_open.is_none() && settings.git_identity.shown() {
        top + git_identity_form_height()
    } else {
        top
    }
}

pub(crate) fn provider_button_area(
    sidebar: i32,
    width: i32,
    top: i32,
    backend: Backend,
    scroll: usize,
) -> Area {
    let (left, width) = manager_content_column(sidebar, width);
    let row = Backend::ALL
        .iter()
        .position(|entry| *entry == backend)
        .unwrap_or(0) as i32;
    Area {
        x: left + width - seeddesk_ui::appearance::metric(150),
        y: top
            + seeddesk_ui::appearance::metric(72)
            + (row - scroll.min(Backend::ALL.len().saturating_sub(1)) as i32)
                * seeddesk_ui::appearance::metric(322),
        width: seeddesk_ui::appearance::metric(150),
        height: seeddesk_ui::appearance::metric(32),
    }
}

pub(crate) fn provider_path_area(
    sidebar: i32,
    width: i32,
    top: i32,
    backend: Backend,
    scroll: usize,
) -> Area {
    let button = provider_button_area(sidebar, width, top, backend, scroll);
    let (left, width) = manager_content_column(sidebar, width);
    Area {
        x: left,
        y: button.y + seeddesk_ui::appearance::metric(42),
        width: width - seeddesk_ui::appearance::metric(90),
        height: seeddesk_ui::appearance::metric(32),
    }
}

pub(crate) fn provider_save_path_area(
    sidebar: i32,
    width: i32,
    top: i32,
    backend: Backend,
    scroll: usize,
) -> Area {
    let field = provider_path_area(sidebar, width, top, backend, scroll);
    Area {
        x: field.x + field.width + seeddesk_ui::appearance::metric(10),
        y: field.y,
        width: seeddesk_ui::appearance::metric(80),
        height: field.height,
    }
}

pub(crate) fn usage_polling_button_area(
    sidebar: i32,
    width: i32,
    top: i32,
    backend: Backend,
    scroll: usize,
) -> Area {
    let (left, _) = manager_content_column(sidebar, width);
    let provider = provider_button_area(sidebar, width, top, backend, scroll);
    Area {
        x: left,
        y: provider.y + seeddesk_ui::appearance::metric(224),
        width: seeddesk_ui::appearance::metric(180),
        height: provider.height,
    }
}

pub(crate) fn usage_polling_label(settings: &SettingsPanel, backend: Backend) -> &'static str {
    if settings.usage_polling_disabled.contains(&backend) {
        panel_text("p0045")
    } else {
        panel_text("p0046")
    }
}

fn usage_disclosure(backend: Backend) -> &'static str {
    match backend {
        Backend::Codex => panel_text("p0047"),
        Backend::Claude => panel_text("p0048"),
        Backend::Gemini => panel_text("p1613"),
        Backend::Pi => panel_text("p1618"),
    }
}

/// Hit-tests the open Settings panel; must return `None` on miss so sidebar controls (chats, New
/// chat, Archive, merge manager) stay live to leave Settings.
pub(crate) fn settings_panel_target(
    font: &Font,
    position: (f64, f64),
    sidebar: i32,
    width: i32,
    height: i32,
    content_top: i32,
    settings: &SettingsPanel,
) -> Option<ClickTarget> {
    let sheet = settings_page_layout(font, sidebar, width, height, content_top, settings);
    if !sheet.viewport.contains(position.0, position.1) {
        return None;
    }
    let tabs = settings_tabs_layout(sidebar, width, sheet.tabs_top);
    if tabs.general.contains(position.0, position.1) {
        return Some(ClickTarget::SettingsGeneralPage);
    }
    if tabs.storage.contains(position.0, position.1) {
        return Some(ClickTarget::SettingsStoragePage);
    }
    if tabs.providers.contains(position.0, position.1) {
        return Some(ClickTarget::SettingsProvidersPage);
    }
    if tabs.backup.contains(position.0, position.1) {
        return Some(ClickTarget::SettingsBackupPage);
    }
    if tabs.servers.contains(position.0, position.1) {
        return Some(ClickTarget::SettingsServer(ServerControl::Page));
    }
    let page_top = sheet.page_top;
    match settings.page {
        SettingsPage::Servers => servers_target(
            position,
            &servers_layout(
                sidebar,
                width,
                height,
                page_top.max(sheet.viewport.y),
                &settings.servers,
            ),
            &settings.servers,
        )
        .map(ClickTarget::SettingsServer),
        SettingsPage::Providers => {
            let list_top = account_list_top(font, sidebar, width, page_top, settings);
            for provider in crate::AccountProvider::ALL {
                for action in account_actions(settings, provider) {
                    let area = account_action_area_at(
                        sidebar, width, page_top, list_top, settings, provider, action,
                    );
                    if account_action_visible(area, height) && area.contains(position.0, position.1)
                    {
                        return Some(ClickTarget::SettingsAccount(provider, action));
                    }
                }
            }
            // A greyed-out Add control owns its drawn area, so a press on it
            // neither signs anything in nor reaches what lies under it.
            if let Some(provider) = blocked_account_adding(settings) {
                let area = account_action_area_at(
                    sidebar,
                    width,
                    page_top,
                    list_top,
                    settings,
                    provider,
                    crate::AccountAction::Add,
                );
                if account_action_visible(area, height) && area.contains(position.0, position.1) {
                    return Some(ClickTarget::BlockedAddAccount(provider));
                }
            }
            if let Some((provider, panel)) = settings.open_accounts() {
                if panel.awaits_code()
                    && account_code_area(sidebar, width, page_top).contains(position.0, position.1)
                {
                    return Some(ClickTarget::SettingsAccountCode(provider));
                }
                // A listed account's own name is where renaming it is
                // reached, and while its field is open it is where the caret
                // is placed.
                for index in account_rows_skipped(settings)..panel.accounts.accounts.len() {
                    let name = account_name_area_at(
                        sidebar,
                        width,
                        list_top,
                        account_rows_skipped(settings),
                        provider,
                        index,
                    );
                    if account_action_visible(name, height) && name.contains(position.0, position.1)
                    {
                        return Some(ClickTarget::SettingsAccountName(provider, index));
                    }
                }
                return None;
            }
            if settings.git_identity.shown() {
                let form = git_identity_form_layout(sidebar, width, page_top);
                for field in [
                    crate::GitIdentityField::Name,
                    crate::GitIdentityField::Email,
                ] {
                    if form.field(field).contains(position.0, position.1) {
                        return Some(ClickTarget::SettingsGitIdentityField(field));
                    }
                }
                if form.save.contains(position.0, position.1) {
                    return Some(ClickTarget::SettingsSaveGitIdentity);
                }
            }
            let page_top = provider_rows_top(page_top, settings);
            if settings.provider_check.is_none() {
                for backend in Backend::ALL.into_iter().skip(
                    settings
                        .provider_scroll
                        .min(Backend::ALL.len().saturating_sub(1)),
                ) {
                    let usage = usage_polling_button_area(
                        sidebar,
                        width,
                        page_top,
                        backend,
                        settings.provider_scroll,
                    );
                    if account_action_visible(usage, height)
                        && usage.contains(position.0, position.1)
                    {
                        return Some(ClickTarget::SettingsUsagePolling(backend));
                    }
                    let field = provider_path_area(
                        sidebar,
                        width,
                        page_top,
                        backend,
                        settings.provider_scroll,
                    );
                    if field.contains(position.0, position.1) {
                        return Some(ClickTarget::SettingsProviderPath(backend));
                    }
                    if settings.provider_path_edit == Some(backend)
                        && provider_save_path_area(
                            sidebar,
                            width,
                            page_top,
                            backend,
                            settings.provider_scroll,
                        )
                        .contains(position.0, position.1)
                    {
                        return Some(ClickTarget::SettingsSaveProviderPath(backend));
                    }
                    if settings.provider_path_edit != Some(backend)
                        && provider_button_area(
                            sidebar,
                            width,
                            page_top,
                            backend,
                            settings.provider_scroll,
                        )
                        .contains(position.0, position.1)
                    {
                        return Some(ClickTarget::SettingsProvider(backend));
                    }
                }
            }
            None
        }
        SettingsPage::Storage => {
            let layout = worktree_storage_layout(sidebar, width, height, page_top);
            if let Some(index) = layout.remove_at(
                position,
                settings.storage_scroll,
                settings.worktree_storage.len(),
            ) {
                return Some(ClickTarget::SettingsRemoveStorage(index));
            }
            if layout.add_button.contains(position.0, position.1) {
                return Some(ClickTarget::SettingsAddStorage);
            }
            if layout.path_field.contains(position.0, position.1) {
                return Some(ClickTarget::SettingsStoragePathField);
            }
            None
        }
        SettingsPage::Backup => {
            if position.1 < f64::from(page_top) {
                return None;
            }
            let page_top = page_top - settings.recovery.scroll;
            if !settings.recovery.busy {
                for index in 0..settings.recovery.rows.len() {
                    for discard in [false, true] {
                        if crate::recovery_action_area(
                            font,
                            sidebar,
                            width,
                            page_top,
                            &settings.recovery.rows,
                            index,
                            discard,
                        )
                        .contains(position.0, position.1)
                        {
                            return Some(if discard {
                                ClickTarget::DiscardRecoveryRecord(index)
                            } else {
                                ClickTarget::OpenRecoveryRecord(index)
                            });
                        }
                    }
                }
            }
            let layout = backup_layout(sidebar, width, page_top);
            // A press while a backup is being made still belongs to the
            // button it landed on, which then does nothing.
            if layout.export.contains(position.0, position.1) {
                return Some(ClickTarget::SettingsStartBackup);
            }
            if matches!(settings.backup, BackupStatus::Saved { .. })
                && layout.show.contains(position.0, position.1)
            {
                return Some(ClickTarget::SettingsShowBackup);
            }
            None
        }
        SettingsPage::General => {
            let layout = settings_layout(
                sidebar,
                width,
                height,
                page_top,
                settings.mounts.len(),
                settings.scroll,
            );
            for (target, area) in layout.general_controls() {
                if layout.contains_control(area) && area.contains(position.0, position.1) {
                    return Some(target);
                }
            }
            if layout.contains_control(layout.cpu_target)
                && layout.cpu_target.contains(position.0, position.1)
            {
                return Some(ClickTarget::SettingsCpuTarget);
            }
            if layout.contains_control(layout.cpu_target_default)
                && layout.cpu_target_default.contains(position.0, position.1)
            {
                return Some(ClickTarget::SettingsCpuTargetDefault);
            }
            if let Some(index) = layout.remove_at(position, settings.scroll, settings.mounts.len())
            {
                return Some(ClickTarget::SettingsRemoveMount(index));
            }
            if layout.add_button.contains(position.0, position.1) {
                return Some(ClickTarget::SettingsAddMount);
            }
            if layout.path_field.contains(position.0, position.1) {
                return Some(ClickTarget::SettingsPathField);
            }
            // Remaining hits in the list band sweep a selection over listed paths; Remove is
            // hit-tested first so row controls act instead of starting a path selection.
            if !settings.mounts.is_empty()
                && layout.viewport.contains(position.0, position.1)
                && layout.body.contains(position.0, position.1)
                && layout.drawn_rows(settings.scroll, settings.mounts.len()) > 0
            {
                return Some(ClickTarget::SettingsMountPaths);
            }
            None
        }
    }
}

fn render_provider_settings(
    canvas: &mut Canvas<'_>,
    width: i32,
    height: i32,
    font: &Font,
    view: &MutatorView,
    top: i32,
) {
    if let Some(provider) = view.settings.accounts_open {
        render_account_settings(canvas, width, height, font, view, top, provider);
        return;
    }
    let theme = mutator_theme();
    let palette = &theme.palette().settings;
    let typography = &theme.typography().settings;
    let button_size = theme.text(typography.button);
    let button_label = theme.color(palette.button_label);
    let provider_text_size = theme.text(typography.provider_text);
    let provider_text_color = theme.color(palette.provider_text);
    let error_size = theme.text(typography.error);
    let providers_error = theme.color(palette.providers_error);
    let caption_size = theme.text(typography.caption);
    let line_step = theme.metric(16);
    for provider in crate::AccountProvider::ALL {
        let action = crate::AccountAction::Manage;
        render_account_button(
            canvas,
            font,
            account_action_area_at(
                view.sidebar_width,
                width,
                top,
                top,
                view.settings,
                provider,
                action,
            ),
            &account_action_label(provider, action, view.settings),
            true,
        );
    }
    let (left, width_available) = manager_content_column(view.sidebar_width, width);
    draw_text(
        canvas,
        font,
        left,
        top + theme.metric(24),
        panel_text("p0050"),
        theme.text(typography.providers_heading),
        theme.color(palette.heading),
    );
    for (line, text) in [
        panel_text("p0051"),
        view.settings
            .error
            .as_deref()
            .unwrap_or(panel_text("p0052")),
    ]
    .into_iter()
    .enumerate()
    {
        draw_fitted_text(
            canvas,
            font,
            left,
            top + theme.metric(44) + line as i32 * line_step,
            text,
            width_available,
            caption_size,
            if line == 1 && view.settings.error.is_some() {
                providers_error
            } else {
                theme.color(palette.providers_caption)
            },
        );
    }
    render_git_identity_form(canvas, font, view, width, top);
    let top = provider_rows_top(top, view.settings);
    let provider_name_size = theme.text(typography.provider_name);
    let baseline_22 = theme.metric(22);
    for backend in Backend::ALL.into_iter().skip(
        view.settings
            .provider_scroll
            .min(Backend::ALL.len().saturating_sub(1)),
    ) {
        let button = provider_button_area(
            view.sidebar_width,
            width,
            top,
            backend,
            view.settings.provider_scroll,
        );
        let enabled = view.settings.enabled_providers.contains(&backend);
        let checking = view
            .settings
            .provider_check
            .as_ref()
            .is_some_and(|check| check.backend == backend);
        draw_text(
            canvas,
            font,
            left,
            button.y + baseline_22,
            &format!(
                "{} · {}",
                backend.label(),
                panel_text(if checking {
                    "p0053"
                } else if enabled {
                    "p0054"
                } else {
                    "p0055"
                })
            ),
            provider_name_size,
            backend.accent(),
        );
        draw_skinned_button(
            canvas,
            font,
            button,
            &looks::settings::provider(),
            State::REST.disabled(
                view.settings.provider_check.is_some()
                    || view.settings.provider_path_edit == Some(backend),
            ),
            button.y + baseline_22,
            panel_text(if checking {
                "p0056"
            } else if enabled {
                "p0057"
            } else {
                "p0058"
            }),
            button_size,
            button_label,
        );
        render_provider_path(canvas, font, view, width, top, backend);
        let instructions = crate::agents::provider_setup_instructions(backend);
        for (line, text) in wrap_text(font, instructions, width_available, provider_text_size)
            .iter()
            .take(4)
            .enumerate()
        {
            draw_text(
                canvas,
                font,
                left,
                button.y + theme.metric(92) + line as i32 * line_step,
                text,
                provider_text_size,
                provider_text_color,
            );
        }
        // Three lines still end above the next provider's row; a refusal
        // that names commands to run needs them all.
        if let Some(error) = view.settings.provider_errors.get(&backend) {
            for (line, text) in wrap_text(font, error, width_available, error_size)
                .iter()
                .take(3)
                .enumerate()
            {
                draw_text(
                    canvas,
                    font,
                    left,
                    button.y + theme.metric(274) + line as i32 * line_step,
                    text,
                    error_size,
                    providers_error,
                );
            }
        }
        for (line, text) in wrap_text(
            font,
            usage_disclosure(backend),
            width_available,
            provider_text_size,
        )
        .iter()
        .take(4)
        .enumerate()
        {
            draw_text(
                canvas,
                font,
                left,
                button.y + theme.metric(169) + line as i32 * line_step,
                text,
                provider_text_size,
                provider_text_color,
            );
        }
        let usage = usage_polling_button_area(
            view.sidebar_width,
            width,
            top,
            backend,
            view.settings.provider_scroll,
        );
        if account_action_visible(usage, height) {
            draw_skinned_button(
                canvas,
                font,
                usage,
                &looks::settings::provider(),
                State::REST.disabled(view.settings.provider_check.is_some()),
                usage.y + baseline_22,
                usage_polling_label(view.settings, backend),
                button_size,
                button_label,
            );
        }
    }
}

fn render_git_identity_form(
    canvas: &mut Canvas<'_>,
    font: &Font,
    view: &MutatorView,
    width: i32,
    top: i32,
) {
    let form = &view.settings.git_identity;
    let Some(problem) = form.problem.as_deref() else {
        return;
    };
    let theme = mutator_theme();
    let palette = theme.palette();
    let typography = &theme.typography().settings;
    let error_size = theme.text(typography.error);
    let error_color = theme.color(palette.settings.providers_error);
    let text_size = theme.text(typography.provider_text);
    let (left, available) = manager_content_column(view.sidebar_width, width);
    let layout = git_identity_form_layout(view.sidebar_width, width, top);
    draw_fitted_text(
        canvas,
        font,
        left,
        layout.top + theme.metric(14),
        problem,
        available,
        error_size,
        error_color,
    );
    // One line, so the providers below stay in view in a short window.
    draw_fitted_text(
        canvas,
        font,
        left,
        layout.top + theme.metric(30),
        crate::localization::text("git_identity.form.explanation"),
        available,
        text_size,
        theme.color(palette.settings.provider_text),
    );
    let size = theme.text(typography.path);
    let field_text = theme.color(palette.field.text);
    for (field, placeholder) in [
        (crate::GitIdentityField::Name, "git_identity.form.name"),
        (crate::GitIdentityField::Email, "git_identity.form.email"),
    ] {
        let area = layout.field(field);
        let focused = view.settings.git_identity_field() == Some(field);
        skins::on(canvas).field(
            area,
            &looks::settings::provider_path(),
            State::REST.focused(focused && view.focused),
        );
        let editor = form.editor(field);
        let baseline = area.y + 23;
        if editor.text().is_empty() {
            draw_fitted_text(
                canvas,
                font,
                area.x + 12,
                baseline,
                crate::localization::text(placeholder),
                (area.width - 24).max(1),
                size,
                theme.color(palette.settings.provider_path),
            );
        }
        crate::ui::paint::text_layout::paint_editor(
            canvas,
            font,
            editor,
            Area {
                x: area.x + 12,
                y: area.y + 6,
                width: (area.width - 24).max(1),
                height: 20,
            },
            baseline,
            size,
            field_text,
            focused && view.focused && view.caret_visible,
        );
    }
    draw_skinned_button(
        canvas,
        font,
        layout.save,
        &looks::settings::save(),
        State::REST,
        layout.save.y + 22,
        crate::localization::text("git_identity.form.save"),
        theme.text(typography.button),
        theme.color(palette.settings.button_label),
    );
    if let Some(error) = form.error.as_deref() {
        draw_fitted_text(
            canvas,
            font,
            left,
            layout.name.y + layout.name.height + theme.metric(18),
            error,
            available,
            error_size,
            error_color,
        );
    }
}

fn render_provider_path(
    canvas: &mut Canvas<'_>,
    font: &Font,
    view: &MutatorView,
    width: i32,
    top: i32,
    backend: Backend,
) {
    let theme = mutator_theme();
    let palette = theme.palette();
    let typography = &theme.typography().settings;
    let settings = view.settings;
    let field = provider_path_area(
        view.sidebar_width,
        width,
        top,
        backend,
        settings.provider_scroll,
    );
    let editing = settings.provider_path_edit == Some(backend);
    skins::on(canvas).field(
        field,
        &looks::settings::provider_path(),
        State::REST.focused(editing && view.focused),
    );
    let size = theme.text(typography.path);
    let left = field.x + 12;
    let baseline = field.y + 23;
    if editing {
        let editor = &settings.provider_path_editor;
        let field_text = theme.color(palette.field.text);
        if editor.text().is_empty() {
            draw_text(
                canvas,
                font,
                left,
                baseline,
                panel_text("p0059"),
                size,
                field_text,
            );
        }
        crate::ui::paint::text_layout::paint_editor(
            canvas,
            font,
            editor,
            Area {
                x: left,
                y: field.y + 6,
                width: (field.width - 24).max(1),
                height: 20,
            },
            baseline,
            size,
            field_text,
            view.focused && view.caret_visible,
        );
        let save = provider_save_path_area(
            view.sidebar_width,
            width,
            top,
            backend,
            settings.provider_scroll,
        );
        draw_skinned_button(
            canvas,
            font,
            save,
            &looks::settings::save(),
            State::REST,
            save.y + 22,
            panel_text("p0060"),
            theme.text(typography.button),
            theme.color(palette.settings.button_label),
        );
    } else {
        let path = settings
            .provider_paths
            .get(&backend)
            .or_else(|| settings.provider_defaults.get(&backend));
        let text = format!(
            "{}{}",
            if settings.provider_paths.contains_key(&backend) {
                ""
            } else {
                panel_text("p0061")
            },
            path.map(|path| path.display().to_string())
                .unwrap_or_default()
        );
        draw_fitted_text(
            canvas,
            font,
            left,
            baseline,
            &text,
            field.width.saturating_sub(24),
            size,
            theme.color(palette.settings.provider_path),
        );
    }
}

/// Where one account control stands. Manage opens a provider's accounts page
/// from the provider list, where Claude's stands beside Codex's, and leads
/// back from that page, where it stands alone at the right.
pub(crate) fn account_action_area(
    font: &Font,
    sidebar: i32,
    width: i32,
    top: i32,
    settings: &SettingsPanel,
    provider: crate::AccountProvider,
    action: crate::AccountAction,
) -> Area {
    let list_top = account_list_top(font, sidebar, width, top, settings);
    account_action_area_at(sidebar, width, top, list_top, settings, provider, action)
}

/// [`account_action_area`] on a page whose listed accounts are measured from
/// `list_top` rather than from the page's own `top`.
fn account_action_area_at(
    sidebar: i32,
    width: i32,
    top: i32,
    list_top: i32,
    settings: &SettingsPanel,
    provider: crate::AccountProvider,
    action: crate::AccountAction,
) -> Area {
    use crate::AccountAction as Action;
    let scroll = account_rows_skipped(settings);
    let (left, available) = manager_content_column(sidebar, width);
    // A Codex account being signed in again also offers Use CLI login, so
    // the sign-in's buttons share the row four ways rather than three.
    let columns = if offers_cli_login(settings, provider) {
        4
    } else {
        3
    };
    let third = ((available - 12 * (columns - 1)) / columns)
        .clamp(40, seeddesk_ui::appearance::metric(150));
    // On the provider list all multi-account providers' buttons share the
    // heading's row, so they narrow before they would reach the heading.
    let manage_count = crate::AccountProvider::ALL.len() as i32;
    let manage = match settings.accounts_open {
        Some(_) => seeddesk_ui::appearance::metric(150),
        None => ((available
            - themed_metric(|s| s.settings.provider_heading_reserve)
            - 8 * (manage_count - 1))
            / manage_count)
            .clamp(
                seeddesk_ui::appearance::metric(60),
                seeddesk_ui::appearance::metric(150),
            ),
    };
    let (x, y, width) = match action {
        Action::Manage => (
            left + available
                - manage
                - match settings.accounts_open {
                    None => {
                        let slot = crate::AccountProvider::ALL
                            .iter()
                            .position(|entry| *entry == provider)
                            .unwrap_or(0) as i32;
                        slot * (manage + 8)
                    }
                    Some(_) => 0,
                },
            top,
            manage,
        ),
        Action::Add | Action::Cancel => (left, top + seeddesk_ui::appearance::metric(78), third),
        Action::Open => (
            left + third + 12,
            top + seeddesk_ui::appearance::metric(78),
            third,
        ),
        Action::Copy => (
            left + (third + 12) * 2,
            top + seeddesk_ui::appearance::metric(78),
            third,
        ),
        Action::UseCliLogin => (
            left + (third + 12) * 3,
            top + seeddesk_ui::appearance::metric(78),
            third,
        ),
        Action::MoveUp(index)
        | Action::MoveDown(index)
        | Action::SignInAgain(index)
        | Action::UseLimitReset(index)
        | Action::Rename(index)
        | Action::Priority(index)
        | Action::Mythos(index)
        | Action::Toggle(index)
        | Action::Remove(index) => {
            let control = match action {
                Action::MoveUp(_) => AccountRowControl::MoveUp,
                Action::MoveDown(_) => AccountRowControl::MoveDown,
                Action::SignInAgain(_) => AccountRowControl::SignInAgain,
                Action::UseLimitReset(_) => AccountRowControl::UseLimitReset,
                Action::Rename(_) => AccountRowControl::Rename,
                Action::Priority(_) => AccountRowControl::Priority,
                Action::Mythos(_) => AccountRowControl::Mythos,
                Action::Toggle(_) => AccountRowControl::Toggle,
                _ => AccountRowControl::Remove,
            };
            let (x, width) = account_row_span(left, available, provider, control);
            (x, account_row_top(list_top, scroll, index), width)
        }
    };
    Area {
        x,
        y,
        width,
        height: seeddesk_ui::appearance::metric(32),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AccountRowControl {
    MoveUp,
    MoveDown,
    SignInAgain,
    UseLimitReset,
    Rename,
    Mythos,
    Priority,
    Toggle,
    Remove,
}

impl AccountRowControl {
    fn width(self) -> i32 {
        seeddesk_ui::appearance::metric(match self {
            Self::MoveUp | Self::MoveDown => 56,
            Self::SignInAgain => 110,
            Self::Mythos => 120,
            Self::UseLimitReset | Self::Priority | Self::Toggle => 100,
            Self::Rename | Self::Remove => 84,
        })
    }
}

/// Left-to-right column slots reserved on every account row (including absent SignInAgain, Move,
/// and LimitReset controls) so buttons align across rows; Codex's rare banked-reset slot is
/// leftmost to avoid gaps between visible controls.
fn account_row_controls(provider: crate::AccountProvider) -> &'static [AccountRowControl] {
    use AccountRowControl as Control;
    match provider {
        crate::AccountProvider::Claude => &[
            Control::MoveUp,
            Control::MoveDown,
            Control::SignInAgain,
            Control::Rename,
            Control::Mythos,
            Control::Priority,
            Control::Toggle,
            Control::Remove,
        ],
        crate::AccountProvider::Gemini => &[
            Control::MoveUp,
            Control::MoveDown,
            Control::SignInAgain,
            Control::Rename,
            Control::Priority,
            Control::Toggle,
            Control::Remove,
        ],
        crate::AccountProvider::Codex => &[
            Control::UseLimitReset,
            Control::MoveUp,
            Control::MoveDown,
            Control::SignInAgain,
            Control::Rename,
            Control::Priority,
            Control::Toggle,
            Control::Remove,
        ],
    }
}

/// Returns left edge and width for `control` right-aligned on an account row; preserves minimum
/// name width and narrows all controls alike in narrow windows to avoid overlap.
fn account_row_span(
    left: i32,
    available: i32,
    provider: crate::AccountProvider,
    control: AccountRowControl,
) -> (i32, i32) {
    let controls = account_row_controls(provider);
    let natural: i32 = controls.iter().map(|control| control.width()).sum();
    let least_name = themed_metric(|s| s.settings.account_name_least_width);
    let room = (available - least_name - 8 * controls.len() as i32).max(0);
    let mut right = left + available;
    for &candidate in controls.iter().rev() {
        let width = if natural <= room {
            candidate.width()
        } else {
            candidate.width() * room / natural
        };
        if candidate == control {
            return (right - width, width);
        }
        right -= width + 8;
    }
    (right, 0)
}

fn account_row_top(top: i32, scroll: usize, index: usize) -> i32 {
    top + seeddesk_ui::appearance::metric(186)
        + index.saturating_sub(scroll) as i32 * seeddesk_ui::appearance::metric(62)
}

/// Where one listed account's name stands, which is also the field that name
/// is typed into while the account is open for renaming. It reaches from the
/// column's left edge to the first of the controls on its right.
pub(crate) fn account_name_area(
    font: &Font,
    sidebar: i32,
    width: i32,
    top: i32,
    settings: &SettingsPanel,
    provider: crate::AccountProvider,
    index: usize,
) -> Area {
    account_name_area_at(
        sidebar,
        width,
        account_list_top(font, sidebar, width, top, settings),
        account_rows_skipped(settings),
        provider,
        index,
    )
}

/// [`account_name_area`] with the listed accounts measured from `list_top`.
fn account_name_area_at(
    sidebar: i32,
    width: i32,
    list_top: i32,
    scroll: usize,
    provider: crate::AccountProvider,
    index: usize,
) -> Area {
    let (left, available) = manager_content_column(sidebar, width);
    let (controls, _) =
        account_row_span(left, available, provider, account_row_controls(provider)[0]);
    Area {
        x: left,
        y: account_row_top(list_top, scroll, index),
        width: (controls - 8 - left).max(themed_metric(|s| s.settings.account_name_least_width)),
        height: seeddesk_ui::appearance::metric(28),
    }
}

/// Where the code a Claude sign-in page shows is pasted, between the sign-in
/// controls and the listed accounts.
pub(crate) fn account_code_area(sidebar: i32, width: i32, top: i32) -> Area {
    let (left, available) = manager_content_column(sidebar, width);
    Area {
        x: left,
        y: top + seeddesk_ui::appearance::metric(120),
        width: available,
        height: seeddesk_ui::appearance::metric(30),
    }
}

pub(crate) fn account_action_label(
    provider: crate::AccountProvider,
    action: crate::AccountAction,
    settings: &SettingsPanel,
) -> String {
    use crate::AccountAction as Action;
    let accounts = &settings.accounts.get(provider).accounts;
    match action {
        Action::Manage => {
            if settings.accounts_open == Some(provider) {
                panel_text("p0062").to_owned()
            } else {
                panel_format("p0063", &[("value0", provider.label())])
            }
        }
        Action::Add => panel_text("p0064").to_owned(),
        Action::Cancel => panel_text("p0065").to_owned(),
        Action::Open => panel_text("p0066").to_owned(),
        // Codex's sign-in shows a code to type at a fixed address; Claude's
        // sends the person to an address of its own, which is what is copied.
        Action::Copy => match provider {
            crate::AccountProvider::Codex => panel_text("p0067"),
            crate::AccountProvider::Claude | crate::AccountProvider::Gemini => panel_text("p0068"),
        }
        .to_owned(),
        Action::Toggle(index) => {
            if accounts
                .accounts
                .get(index)
                .is_some_and(|account| account.enabled)
            {
                panel_text("p0069").to_owned()
            } else {
                panel_text("p0070").to_owned()
            }
        }
        // The control says what its next press does: give the account
        // priority, or take it away again.
        Action::Priority(index) => {
            if accounts
                .accounts
                .get(index)
                .is_some_and(|account| account.priority)
            {
                panel_text("p0071").to_owned()
            } else {
                panel_text("p0072").to_owned()
            }
        }
        // Likewise, what its next press does: mark the account as having
        // Mythos, or take the mark away again.
        Action::Mythos(index) => {
            if accounts
                .accounts
                .get(index)
                .is_some_and(|account| account.mythos)
            {
                panel_text("accounts.mythos_unmark").to_owned()
            } else {
                panel_text("accounts.mythos_mark").to_owned()
            }
        }
        // The same control opens the name for typing and then keeps what was
        // typed, so it says which of the two the next press will do.
        Action::Rename(index) => {
            if account_being_renamed(settings, provider, index).is_some() {
                panel_text("p0073").to_owned()
            } else {
                panel_text("p0074").to_owned()
            }
        }
        Action::SignInAgain(_) => panel_text("p0075").to_owned(),
        // Like Remove, the first press asks and the second deletes the
        // account's own CLI profile.
        Action::UseCliLogin => {
            if cli_login_asked(settings.accounts.get(provider)).is_some() {
                panel_text("p0079").to_owned()
            } else {
                panel_text("p0976").to_owned()
            }
        }
        Action::MoveUp(_) => panel_text("p0076").to_owned(),
        Action::MoveDown(_) => panel_text("p0077").to_owned(),
        // Like Remove, the first press asks and the second spends the reset.
        // A reset whose answer never arrived is repeated rather than used
        // again, and the control says so.
        Action::UseLimitReset(index) => {
            let panel = settings.accounts.get(provider);
            let id = accounts.accounts.get(index).map(|account| &account.id);
            if panel
                .limit_reset
                .as_ref()
                .is_some_and(|reset| Some(&reset.account) == id)
            {
                panel_text("p0078").to_owned()
            } else if account_limit_reset_asked(settings, provider, index) {
                panel_text("p0079").to_owned()
            } else if panel
                .unanswered_reset
                .as_ref()
                .is_some_and(|(account, _)| Some(account) == id)
            {
                panel_text("p0080").to_owned()
            } else {
                panel_text("p0081").to_owned()
            }
        }
        // The first press asks, and the control then says the next press on
        // it is the one that removes.
        Action::Remove(index) => {
            if account_removal_asked(settings, provider, index) {
                panel_text("p0079").to_owned()
            } else {
                panel_text("p0030").to_owned()
            }
        }
    }
}

pub(crate) fn account_removal_asked(
    settings: &SettingsPanel,
    provider: crate::AccountProvider,
    index: usize,
) -> bool {
    let panel = settings.accounts.get(provider);
    panel.removing.as_ref().is_some_and(|id| {
        panel
            .accounts
            .accounts
            .get(index)
            .is_some_and(|account| &account.id == id)
    })
}

pub(crate) fn account_limit_reset_asked(
    settings: &SettingsPanel,
    provider: crate::AccountProvider,
    index: usize,
) -> bool {
    let panel = settings.accounts.get(provider);
    panel.resetting.as_ref().is_some_and(|id| {
        panel
            .accounts
            .accounts
            .get(index)
            .is_some_and(|account| &account.id == id)
    })
}

/// Whether the account's row offers Use reset: Codex says it has a banked
/// reset, or it is the account a reset is being used on or was left
/// unanswered on, which keeps the control that can finish that attempt.
fn offers_limit_reset(panel: &crate::AccountsPanel, account: &crate::ProviderAccount) -> bool {
    panel
        .limit_resets(account)
        .is_some_and(|available| available > 0)
        || panel
            .limit_reset
            .as_ref()
            .is_some_and(|reset| reset.account == account.id)
        || panel
            .unanswered_reset
            .as_ref()
            .is_some_and(|(id, _)| *id == account.id)
}

pub(crate) fn account_being_renamed(
    settings: &SettingsPanel,
    provider: crate::AccountProvider,
    index: usize,
) -> Option<&Editor> {
    let panel = settings.accounts.get(provider);
    let account = panel.accounts.accounts.get(index)?;
    panel.renames.get(&account.id).map(|rename| &rename.editor)
}

/// Whether `provider`'s page offers Use CLI login: while it waits for the
/// person to sign a listed Codex account in again, that account can instead
/// be pointed at the login the Codex CLI already holds.
fn offers_cli_login(settings: &SettingsPanel, provider: crate::AccountProvider) -> bool {
    let panel = settings.accounts.get(provider);
    provider == crate::AccountProvider::Codex
        && matches!(
            panel.login_progress,
            Some(crate::LoginProgress::Waiting { .. })
        )
        && panel
            .login
            .as_ref()
            .and_then(crate::AccountLogin::repairing)
            .is_some()
}

pub(crate) fn account_actions(
    settings: &SettingsPanel,
    provider: crate::AccountProvider,
) -> Vec<crate::AccountAction> {
    use crate::AccountAction as Action;
    match settings.accounts_open {
        None => return vec![Action::Manage],
        Some(open) if open != provider => return Vec::new(),
        Some(_) => {}
    }
    let panel = settings.accounts.get(provider);
    let mut actions = vec![Action::Manage];
    if panel.login.is_some() {
        actions.push(Action::Cancel);
    } else if panel.accounts.accounts.len() < crate::MAX_PROVIDER_ACCOUNTS
        && !account_adding_blocked(provider, panel)
    {
        actions.push(Action::Add);
    }
    if matches!(
        panel.login_progress,
        Some(crate::LoginProgress::Waiting { .. })
    ) && panel.login.is_some()
    {
        actions.extend([Action::Open, Action::Copy]);
        if offers_cli_login(settings, provider) {
            actions.push(Action::UseCliLogin);
        }
    }
    let listed = panel.accounts.accounts.len();
    for (index, account) in panel
        .accounts
        .accounts
        .iter()
        .enumerate()
        .skip(account_rows_skipped(settings))
    {
        // The list's order is the usage panel's and, among accounts alike
        // in priority, the order new chats take whole weeks in, so the
        // person sets it here.
        if index > 0 {
            actions.push(Action::MoveUp(index));
        }
        if index + 1 < listed {
            actions.push(Action::MoveDown(index));
        }
        actions.extend([
            Action::Toggle(index),
            Action::Priority(index),
            Action::Rename(index),
        ]);
        if provider == crate::AccountProvider::Claude {
            actions.push(Action::Mythos(index));
        }
        // Only one sign-in runs at once, and removals are blocked while one runs because it may be
        // re-authenticating that account. Every listed account can be removed, though the CLI login
        // is only unlisted while its terminal login stays untouched.
        if provider == crate::AccountProvider::Codex && offers_limit_reset(panel, account) {
            actions.push(Action::UseLimitReset(index));
        }
        if panel.login.is_none() {
            if account.id != crate::DEFAULT_ACCOUNT {
                actions.push(Action::SignInAgain(index));
            }
            actions.push(Action::Remove(index));
        }
    }
    actions
}

fn account_action_visible(area: Area, height: i32) -> bool {
    area.y + seeddesk_ui::appearance::metric(48) <= height - 16
}

/// Whether `provider`'s page stands its Add control greyed out: the provider
/// connects one account and one is listed already. A sign-in that is running
/// shows its Cancel control instead, as on every page.
pub(crate) fn account_adding_blocked(
    provider: crate::AccountProvider,
    panel: &crate::AccountsPanel,
) -> bool {
    provider.connects_one_account() && panel.login.is_none() && !panel.accounts.accounts.is_empty()
}

pub(crate) fn blocked_account_adding(settings: &SettingsPanel) -> Option<crate::AccountProvider> {
    if settings.page != SettingsPage::Providers {
        return None;
    }
    let (provider, panel) = settings.open_accounts()?;
    account_adding_blocked(provider, panel).then_some(provider)
}

/// First scroll step dismisses the blocked-Add explanation before skipping account rows.
pub(crate) fn account_rows_skipped(settings: &SettingsPanel) -> usize {
    if blocked_account_adding(settings).is_some() {
        settings.provider_scroll.saturating_sub(1)
    } else {
        settings.provider_scroll
    }
}

/// The furthest `provider`'s accounts page scrolls: until its last listed
/// account stands first, after the step that moves the explanation away
/// where the open page shows one.
pub(crate) fn account_scroll_limit(
    settings: &SettingsPanel,
    provider: crate::AccountProvider,
) -> usize {
    let listed = settings.accounts.get(provider).accounts.accounts.len();
    listed.saturating_sub(1) + usize::from(blocked_account_adding(settings) == Some(provider))
}

/// One drawn piece of a link in a note on the Providers page: the text it
/// reads, where it stands, and the address a press on it opens. A link broken
/// across two lines is two pieces opening the same address.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ProviderPageLink {
    pub(crate) text: String,
    pub(crate) area: Area,
    pub(crate) destination: std::sync::Arc<str>,
}

fn account_status_bottom() -> i32 {
    themed_metric(|s| s.settings.account_status_top) + 2 * seeddesk_ui::appearance::metric(16)
}

/// Caches measured rows for fixed Providers-page notes across sizing and pointer queries in a UI
/// turn; excludes coordinates from the cache key so scrolling or moving the page never re-measures.
#[derive(Clone, Debug, Default)]
pub(crate) struct NoteLayoutCache {
    key: Option<NoteLayoutKey>,
    lines: Vec<std::sync::Arc<markdown::Line>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct NoteLayoutKey {
    font: seeddesk_ui::text_layout::FaceId,
    face: seeddesk_ui::appearance::theme::FaceKey,
    source: &'static str,
    room: i32,
    size: u32,
    line_height: i32,
    baseline: i32,
}

type NoteLines = Vec<(std::sync::Arc<markdown::Line>, i32)>;

/// Lays out the account-limit note beside a greyed-out Add control (or beneath it, at the sign-in
/// line's spot, when too narrow for minimum width). Returns None when Add is enabled or scrolled
/// away.
fn account_reason_layout(
    font: &Font,
    sidebar: i32,
    width: i32,
    top: i32,
    settings: &SettingsPanel,
) -> Option<(i32, NoteLines)> {
    let provider = blocked_account_adding(settings)?;
    if settings.provider_scroll > 0 {
        return None;
    }
    let (left, available) = manager_content_column(sidebar, width);
    let add = account_action_area_at(
        sidebar,
        width,
        top,
        top,
        settings,
        provider,
        crate::AccountAction::Add,
    );
    let theme = mutator_theme();
    let spacing = &theme.spacing().settings;
    let line_height = theme.metric(16);
    let beside = add.x + add.width + 12;
    let (column, room, mut line_top) =
        if left + available - beside >= theme.metric(spacing.account_reason_least_width) {
            (
                beside,
                left + available - beside,
                add.y + (add.height - line_height) / 2,
            )
        } else {
            (
                left,
                available,
                top + theme.metric(spacing.account_status_top),
            )
        };
    let lines = laid_out_note(
        &settings.account_reason,
        font,
        panel_text("p0082"),
        room,
        theme.text(theme.typography().settings.account_reason),
        line_height,
    );
    let mut placed = Vec::with_capacity(lines.len());
    for line in lines {
        let next = line_top + line.height;
        placed.push((line, line_top));
        line_top = next;
    }
    Some((column, placed))
}

fn laid_out_note(
    cache: &std::cell::RefCell<NoteLayoutCache>,
    font: &Font,
    source: &'static str,
    room: i32,
    size: f32,
    line_height: i32,
) -> Vec<std::sync::Arc<markdown::Line>> {
    let baseline = seeddesk_ui::appearance::metric(12);
    let key = NoteLayoutKey {
        font: font.shape_identity(),
        face: font.chosen_face_key(),
        source,
        room: room.max(1),
        size: size.to_bits(),
        line_height,
        baseline,
    };
    let mut cache = cache.borrow_mut();
    if cache.key.as_ref() != Some(&key) {
        let advance = |character: char, size: f32| font.metrics(character, size).advance_width;
        let code_advance =
            |character: char, size: f32| font.code().metrics(character, size).advance_width;
        let line_box = |_: f32| (line_height, baseline);
        cache.lines = markdown::layout(
            key.source,
            markdown::Room {
                text: key.room,
                table: key.room,
            },
            &markdown::Metrics {
                size,
                advance: &advance,
                code_advance: &code_advance,
                line_box: &line_box,
                fences: Default::default(),
                captions: crate::markdown_captions(),
            },
        )
        .into_iter()
        .map(std::sync::Arc::new)
        .collect();
        cache.key = Some(key);
    }
    cache.lines.clone()
}

/// Where the open accounts page measures its listed accounts and its failure
/// line from: its own `top`, or lower by as much as the explanation beside a
/// greyed-out Add control reaches past the rows a sign-in's line keeps.
fn account_list_top(
    font: &Font,
    sidebar: i32,
    width: i32,
    top: i32,
    settings: &SettingsPanel,
) -> i32 {
    let bottom = account_reason_layout(font, sidebar, width, top, settings)
        .and_then(|(_, lines)| lines.last().map(|(line, line_top)| line_top + line.height))
        .unwrap_or(top);
    top + (bottom - (top + account_status_bottom())).max(0)
}

/// The lines of that explanation the window shows whole, with the column
/// they start at.
fn account_reason_lines(
    font: &Font,
    sidebar: i32,
    width: i32,
    height: i32,
    top: i32,
    settings: &SettingsPanel,
) -> (i32, NoteLines) {
    let Some((column, mut lines)) = account_reason_layout(font, sidebar, width, top, settings)
    else {
        return (0, Vec::new());
    };
    lines.retain(|(line, line_top)| line_top + line.height <= height - 16);
    (column, lines)
}

/// Every link piece the Providers page shows in its notes, in reading order.
pub(crate) fn provider_page_links(
    font: &Font,
    sidebar: i32,
    width: i32,
    height: i32,
    top: i32,
    settings: &SettingsPanel,
) -> Vec<ProviderPageLink> {
    let mut links = Vec::new();
    let (column, lines) = account_reason_lines(font, sidebar, width, height, top, settings);
    push_note_links(&mut links, font, column, lines);
    links
}

fn push_note_links(links: &mut Vec<ProviderPageLink>, font: &Font, column: i32, lines: NoteLines) {
    for (line, line_top) in lines {
        for run in &line.runs {
            let Some(link) = &run.link else {
                continue;
            };
            let text = &line.text[run.range.clone()];
            links.push(ProviderPageLink {
                text: text.to_owned(),
                area: Area {
                    x: column + run.x,
                    y: line_top,
                    width: text_width(font, text, line.size).round() as i32,
                    height: line.height,
                },
                destination: link.destination.clone(),
            });
        }
    }
}

/// Which link piece of that explanation `position` is on, by its place in
/// [`provider_page_links`].
pub(crate) fn provider_page_link_at(
    font: &Font,
    position: (f64, f64),
    sidebar: i32,
    width: i32,
    height: i32,
    top: i32,
    settings: &SettingsPanel,
) -> Option<usize> {
    provider_page_links(font, sidebar, width, height, top, settings)
        .iter()
        .position(|link| link.area.contains(position.0, position.1))
}

/// Draw that explanation in the failure colour the page refuses things in,
/// with its links drawn as a conversation draws its links, so they still read
/// as links.
fn render_account_reason(
    canvas: &mut Canvas<'_>,
    font: &Font,
    sidebar: i32,
    width: i32,
    height: i32,
    top: i32,
    settings: &SettingsPanel,
) {
    let (column, lines) = account_reason_lines(font, sidebar, width, height, top, settings);
    for (line, line_top) in lines {
        for run in &line.runs {
            if run.link.is_some() {
                crate::draw_message_run(
                    canvas,
                    font,
                    column + run.x,
                    line_top,
                    &line,
                    run,
                    window_background_color(),
                    0.0,
                    0,
                    height,
                    None,
                );
            } else {
                draw_text(
                    canvas,
                    font,
                    column + run.x,
                    line_top + line.baseline,
                    &line.text[run.range.clone()],
                    line.size,
                    themed(|palette| palette.settings.providers_error),
                );
            }
        }
    }
}

fn render_account_button(
    canvas: &mut Canvas<'_>,
    font: &Font,
    area: Area,
    label: &str,
    enabled: bool,
) {
    let theme = mutator_theme();
    skins::on(canvas).button(
        area,
        &looks::settings::account(),
        State::REST.disabled(!enabled),
    );
    draw_fitted_text(
        canvas,
        font,
        area.x + 10,
        area.y + theme.metric(21),
        label,
        area.width - 20,
        theme.text(theme.typography().settings.button),
        theme.color(if enabled {
            theme.palette().settings.account_button_label
        } else {
            theme.palette().button.on_disabled
        }),
    );
}

/// The size the name of one listed account is written at, whether it is
/// being read or typed.
pub(crate) fn account_name_text_size() -> f32 {
    themed_text(|typography| typography.settings.account_name)
}

/// Draw one single-line field of the accounts page: an account's name being
/// typed, or the code a sign-in waits for. An empty field shows `placeholder`
/// in its place — for a name, the address the account falls back to, so
/// clearing the name says what clearing it leaves behind.
#[allow(clippy::too_many_arguments)]
fn render_account_field(
    canvas: &mut Canvas<'_>,
    font: &Font,
    caret_visible: bool,
    area: Area,
    editor: &Editor,
    placeholder: &str,
    size: f32,
    sensitive: bool,
) {
    let theme = mutator_theme();
    let field = &theme.palette().field;
    skins::on(canvas).field(area, &looks::settings::field(), State::REST);
    let text_left = area.x + 10;
    let text_baseline = area.y + (area.height + size.round() as i32) / 2 - 2;
    if editor.text().is_empty() {
        draw_fitted_text(
            canvas,
            font,
            text_left,
            text_baseline,
            placeholder,
            area.width - 20,
            size,
            theme.color(field.placeholder),
        );
    }
    let paint = if sensitive {
        crate::ui::paint::text_layout::paint_editor_uncached
    } else {
        crate::ui::paint::text_layout::paint_editor
    };
    let line_height = theme.metric(18);
    paint(
        canvas,
        font,
        editor,
        Area {
            x: text_left,
            y: area.y + (area.height - line_height) / 2,
            width: (area.width - 20).max(1),
            height: line_height,
        },
        text_baseline,
        size,
        theme.color(field.text),
        caret_visible,
    );
}

/// The listed account whose Use CLI login was pressed once and now asks for
/// confirmation, while the sign-in it was asked from still signs that very
/// account in again.
pub(crate) fn cli_login_asked(panel: &crate::AccountsPanel) -> Option<&crate::ProviderAccount> {
    let asked = panel.cli_login_asked.as_deref()?;
    panel
        .login
        .as_ref()
        .and_then(crate::AccountLogin::repairing)
        .filter(|repairing| *repairing == asked)?;
    panel.accounts.account(asked)
}

/// What the sign-in line says while Use CLI login waits for its confirmation:
/// which account the next press switches, and that its own CLI profile is
/// deleted with everything in it.
pub(crate) fn cli_login_question(account: &crate::ProviderAccount) -> String {
    panel_format(
        "accounts.use_cli_login_question",
        &[("value0", account.display_name())],
    )
}

fn account_sign_in_text(provider: crate::AccountProvider, panel: &crate::AccountsPanel) -> String {
    if let Some(account) = cli_login_asked(panel) {
        return cli_login_question(account);
    }
    let repairing = panel
        .login
        .as_ref()
        .and_then(crate::AccountLogin::repairing)
        .is_some();
    match &panel.login_progress {
        Some(crate::LoginProgress::Starting) => panel_text("p0083").into(),
        Some(crate::LoginProgress::Waiting {
            code: Some(code), ..
        }) => panel_format("p0084", &[("code", &code.to_string())]),
        Some(crate::LoginProgress::Waiting { code: None, .. }) => panel_text("p0085").into(),
        Some(crate::LoginProgress::Finishing) if repairing => panel_text("p0086").into(),
        Some(crate::LoginProgress::Finishing) => panel_text("p0087").into(),
        Some(crate::LoginProgress::Failed(error)) => error.clone(),
        Some(crate::LoginProgress::Connected) if repairing => panel_text("p0088").into(),
        Some(crate::LoginProgress::Connected) => panel_text("p0089").into(),
        Some(crate::LoginProgress::Cancelled) => panel_text("p0090").into(),
        None => match provider {
            crate::AccountProvider::Codex => panel_text("p0091").into(),
            crate::AccountProvider::Claude | crate::AccountProvider::Gemini => {
                panel_format("p0092", &[("provider", provider.label())])
            }
        },
    }
}

/// Confirmation text shown in place of an account's state: CLI login is only unlisted, whereas
/// added accounts delete their CLI profile (Claude conversations are shared links and stay;
/// Codex/Gemini CLI-started conversations are deleted).
pub(crate) fn account_removal_question(
    provider: crate::AccountProvider,
    account: &crate::ProviderAccount,
) -> String {
    let name = [("value0", account.display_name())];
    if account.id == crate::DEFAULT_ACCOUNT {
        panel_format("p0093", &name)
    } else if provider == crate::AccountProvider::Claude {
        panel_format("accounts.remove_claude_question", &name)
    } else {
        panel_format("p0094", &name)
    }
}

/// What the row of an account whose Use reset was pressed once says in place
/// of its state: which account the next press spends a reset of, and what
/// spending it does.
pub(crate) fn account_limit_reset_question(account: &crate::ProviderAccount) -> String {
    panel_format("p0095", &[("value0", account.display_name())])
}

pub(crate) fn account_limit_resets_text(available: u64) -> String {
    crate::ui::view::panels_localization::count("account.resets", available)
}

fn account_security_badge_size(name: f32) -> f32 {
    (name * 0.78).max(8.0)
}

/// What one listed account's row says under its name: its state, led by
/// whether new chats prefer it.
fn account_state_text(
    provider: crate::AccountProvider,
    account: &crate::ProviderAccount,
    now_unix_ms: u64,
) -> String {
    let state = account_usage_state_text(provider, account, now_unix_ms);
    if account.priority {
        panel_format("p0099", &[("state", &state)])
    } else {
        state
    }
}

fn account_usage_state_text(
    provider: crate::AccountProvider,
    account: &crate::ProviderAccount,
    now_unix_ms: u64,
) -> String {
    if !account.enabled {
        panel_text("p0100").to_owned()
    } else if account.signed_out.is_some() {
        if account.id == crate::DEFAULT_ACCOUNT {
            panel_format("p0101", &[("command", provider.backend().login_command())])
        } else {
            panel_text("p0102").to_owned()
        }
    } else if let Some(failure) = &account.usage.failure {
        failure.detail.clone()
    } else if let Some(remaining) = account.usage.current_weekly_remaining(now_unix_ms) {
        panel_format("p0103", &[("remaining", &format!("{}", remaining))])
    } else {
        panel_text("p0104").to_owned()
    }
}

fn render_account_settings(
    canvas: &mut Canvas<'_>,
    width: i32,
    height: i32,
    font: &Font,
    view: &MutatorView,
    top: i32,
    provider: crate::AccountProvider,
) {
    let theme = mutator_theme();
    let palette = &theme.palette().settings;
    let typography = &theme.typography().settings;
    let providers_error = theme.color(palette.providers_error);
    let caption_size = theme.text(typography.caption);
    let name_size = theme.text(typography.account_name);
    let detail_size = theme.text(typography.row_detail);
    let line_step = theme.metric(16);
    let settings = view.settings;
    let panel = settings.accounts.get(provider);
    let (left, available) = manager_content_column(view.sidebar_width, width);
    // The explanation beside a greyed-out Add control stands where a
    // sign-in's line would, and what stands under that line moves down as
    // far as the explanation reaches past it.
    let blocked = blocked_account_adding(settings) == Some(provider);
    let list_top = account_list_top(font, view.sidebar_width, width, top, settings);
    draw_text(
        canvas,
        font,
        left,
        top + theme.metric(24),
        &panel_format("p0063", &[("value0", provider.label())]),
        theme.text(typography.providers_heading),
        theme.color(palette.heading),
    );
    let providers_caption = theme.color(palette.providers_caption);
    for (index, text) in [panel_text("p0105"), panel_text("p0106")]
        .iter()
        .enumerate()
    {
        draw_fitted_text(
            canvas,
            font,
            left,
            top + theme.metric(45) + index as i32 * line_step,
            text,
            available,
            caption_size,
            providers_caption,
        );
    }
    // A sign-in waiting for its code draws the field the code is pasted
    // into where its line would stand, and says the rest in that field.
    if panel.awaits_code() {
        render_account_field(
            canvas,
            font,
            view.focused && view.caret_visible && settings.account_rename().is_none(),
            account_code_area(view.sidebar_width, width, top),
            &panel.code,
            panel_text("p0107"),
            theme.text(typography.code_field),
            true,
        );
    } else if !blocked {
        let sign_in_size = theme.text(typography.sign_in_line);
        // Only failed sign-ins (`LoginProgress::Failed`) and pending Use-CLI-login confirmations
        // use the failure color; a refused sign-in is shown as an ordinary standing explanation.
        let sign_in_color = if matches!(panel.login_progress, Some(crate::LoginProgress::Failed(_)))
            || cli_login_asked(panel).is_some()
        {
            providers_error
        } else {
            theme.color(palette.sign_in_line)
        };
        for (index, line) in wrap_text(
            font,
            &account_sign_in_text(provider, panel),
            available,
            sign_in_size,
        )
        .iter()
        .take(2)
        .enumerate()
        {
            draw_text(
                canvas,
                font,
                left,
                top + theme.metric(133) + index as i32 * line_step,
                line,
                sign_in_size,
                sign_in_color,
            );
        }
    }
    if let Some(error) = &settings.error {
        draw_fitted_text(
            canvas,
            font,
            left,
            list_top + theme.metric(174),
            error,
            available,
            theme.text(typography.accounts_error),
            providers_error,
        );
    }
    // Every row says what its account has of the provider's security models
    // once any listed account has or had access, so the accounts with it can
    // be told from those without; until then the rows say nothing of it.
    let security = |account: &crate::ProviderAccount| {
        crate::security_account_status(provider, account, view.now_unix_ms)
    };
    let security_listed = panel
        .accounts
        .accounts
        .iter()
        .any(|account| SecurityBadge::of(security(account).as_ref()).is_some());
    let account_detail_color = theme.color(palette.account_detail);
    for (index, account) in panel
        .accounts
        .accounts
        .iter()
        .enumerate()
        .skip(account_rows_skipped(settings))
    {
        let security = security(account);
        let badge = SecurityBadge::of(security.as_ref());
        let area = account_action_area_at(
            view.sidebar_width,
            width,
            top,
            list_top,
            settings,
            provider,
            crate::AccountAction::Toggle(index),
        );
        if !account_action_visible(area, height) {
            break;
        }
        let name_area = account_name_area_at(
            view.sidebar_width,
            width,
            list_top,
            account_rows_skipped(settings),
            provider,
            index,
        );
        if let Some(editor) = account_being_renamed(settings, provider, index) {
            render_account_field(
                canvas,
                font,
                view.focused
                    && view.caret_visible
                    && panel.focused_rename.as_deref() == Some(account.id.as_str()),
                name_area,
                editor,
                &account.label,
                name_size,
                false,
            );
        } else {
            let badge_size = account_security_badge_size(name_size);
            let badge_width = badge.map_or(0, |badge| {
                SECURITY_BADGE_GAP + security_badge_width(font, badge, badge_size)
            });
            let name = fit_text_prefix(
                font,
                account.display_name(),
                (name_area.width - badge_width).max(1),
                name_size,
            );
            let baseline = area.y + theme.metric(20);
            draw_text(
                canvas,
                font,
                left,
                baseline,
                &name,
                name_size,
                provider.backend().accent(),
            );
            if let Some(badge) = badge {
                render_security_badge(
                    canvas,
                    font,
                    left + text_width(font, &name, name_size).ceil() as i32 + SECURITY_BADGE_GAP,
                    baseline,
                    badge_size,
                    badge,
                );
            }
        }
        let mut state = account_state_text(provider, account, view.now_unix_ms);
        if provider == crate::AccountProvider::Codex {
            if let Some(available) = panel
                .limit_resets(account)
                .filter(|available| *available > 0)
            {
                state = format!("{state} · {}", account_limit_resets_text(available));
            }
        }
        if let Some(access) = security
            .as_ref()
            .filter(|_| security_listed)
            .and_then(|status| security_account_text(status, view.now_unix_ms))
        {
            state = format!("{state} · {access}");
        }
        // A named account still says which sign-in it is, because the name is
        // the only thing left of it everywhere else.
        let mut detail = if account.name.is_some() {
            format!("{} · {state}", account.label)
        } else {
            state
        };
        // Removing the CLI login only takes it off this list, which is worth
        // being able to tell apart from removing an added account.
        if account.id == crate::DEFAULT_ACCOUNT {
            detail = panel_format("p0110", &[("detail", &detail)]);
        }
        // Pending confirmations (removal or limit reset) replace the row's detail with their
        // consequence and use the failure color, as do attempts that may not have succeeded.
        let mut attention = account_removal_asked(settings, provider, index);
        if attention {
            detail = account_removal_question(provider, account);
        } else if account_limit_reset_asked(settings, provider, index) {
            attention = true;
            detail = account_limit_reset_question(account);
        } else if let Some(note) = panel
            .reset_note
            .as_ref()
            .filter(|note| note.account == account.id)
        {
            // A finished attempt answers on the row it was asked from, in
            // the failure colour only when it may not have happened.
            attention = note.failed;
            detail = note.text.clone();
        }
        draw_fitted_text(
            canvas,
            font,
            left,
            area.y + theme.metric(41),
            &detail,
            available,
            detail_size,
            if attention {
                providers_error
            } else {
                account_detail_color
            },
        );
    }
    for action in account_actions(settings, provider) {
        let area = account_action_area_at(
            view.sidebar_width,
            width,
            top,
            list_top,
            settings,
            provider,
            action,
        );
        if account_action_visible(area, height) {
            render_account_button(
                canvas,
                font,
                area,
                &account_action_label(provider, action, settings),
                true,
            );
        }
    }
    if blocked {
        let action = crate::AccountAction::Add;
        render_account_button(
            canvas,
            font,
            account_action_area_at(
                view.sidebar_width,
                width,
                top,
                list_top,
                settings,
                provider,
                action,
            ),
            &account_action_label(provider, action, settings),
            false,
        );
        render_account_reason(
            canvas,
            font,
            view.sidebar_width,
            width,
            height,
            top,
            settings,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::*;

    /// One provider's accounts page, open, listing `count` accounts: the
    /// default one first and added ones after it.
    fn accounts_page(provider: crate::AccountProvider, count: usize) -> SettingsPanel {
        let mut settings = SettingsPanel {
            page: SettingsPage::Providers,
            accounts_open: Some(provider),
            ..SettingsPanel::default()
        };
        let accounts = &mut settings.accounts.get_mut(provider).accounts.accounts;
        *accounts = vec![accounts[0].clone(); count];
        for (index, account) in accounts.iter_mut().enumerate().skip(1) {
            account.id = format!("{index:032}");
            account.label = format!("account{index}@example.invalid");
        }
        settings
    }

    /// Measure the repeated geometry work of the open Codex page with its
    /// linked account-limit explanation. No provider or account store is read.
    #[test]
    #[ignore = "opt-in performance workload"]
    fn benchmark_codex_accounts_layout() {
        use crate::performance::support;
        let font = test_font();
        let settings = accounts_page(crate::AccountProvider::Codex, support::scale());
        support::measure(
            || {
                let minimum = settings_page_minimum_height(
                    &font,
                    DEFAULT_SIDEBAR_WIDTH,
                    900,
                    content_top(),
                    &settings,
                );
                assert!(minimum > 0);
                std::hint::black_box(minimum);
                settings
                    .accounts
                    .get(crate::AccountProvider::Codex)
                    .accounts
                    .accounts
                    .len() as u64
            },
            settings
                .accounts
                .get(crate::AccountProvider::Codex)
                .accounts
                .accounts
                .len(),
        );
    }

    #[test]
    fn account_reason_reuses_rows_for_sizing_pointer_queries_and_page_movement() {
        use std::sync::Arc;
        let font = test_font();
        let mut settings = accounts_page(crate::AccountProvider::Codex, 2);
        let sidebar = DEFAULT_SIDEBAR_WIDTH;
        let top = settings_page_content_top(sidebar, 900, content_top());
        let (_, initial) = account_reason_layout(&font, sidebar, 900, top, &settings).unwrap();
        let first = initial[0].0.clone();
        for _ in 0..3 {
            settings_page_minimum_height(&font, sidebar, 900, content_top(), &settings);
            settings_panel_target(
                &font,
                (850.0, 500.0),
                sidebar,
                900,
                900,
                content_top(),
                &settings,
            );
            provider_page_links(&font, sidebar, 900, 900, top, &settings);
            let (_, repeated) = account_reason_layout(&font, sidebar, 900, top, &settings).unwrap();
            assert!(
                Arc::ptr_eq(&first, &repeated[0].0),
                "unchanged geometry was remeasured"
            );
        }
        let (_, moved) = account_reason_layout(&font, sidebar, 900, top + 45, &settings).unwrap();
        assert!(Arc::ptr_eq(&first, &moved[0].0));
        assert_eq!(moved[0].1, initial[0].1 + 45);
        settings.provider_scroll = 1;
        assert!(account_reason_layout(&font, sidebar, 900, top, &settings).is_none());
        settings.provider_scroll = 0;
        settings.accounts_open = Some(crate::AccountProvider::Claude);
        assert!(account_reason_layout(&font, sidebar, 900, top, &settings).is_none());
        settings.accounts_open = Some(crate::AccountProvider::Codex);
        let (_, restored) = account_reason_layout(&font, sidebar, 900, top, &settings).unwrap();
        assert!(Arc::ptr_eq(&first, &restored[0].0));
        let (_, narrow) = account_reason_layout(&font, sidebar, 640, top, &settings).unwrap();
        assert!(!Arc::ptr_eq(&first, &narrow[0].0));
        assert!(narrow.len() > initial.len());
    }

    #[test]
    fn account_reason_remeasures_when_language_font_or_typography_changes() {
        use seeddesk_ui::appearance::{self, InterfaceFont, Snapshot, TextSize};
        use std::sync::Arc;
        struct Restore(Snapshot);
        impl Drop for Restore {
            fn drop(&mut self) {
                appearance::adopt(self.0.clone());
            }
        }
        let _restore = Restore(appearance::current());
        appearance::adopt(Snapshot::default());
        let font = test_font();
        let settings = accounts_page(crate::AccountProvider::Codex, 1);
        let first = |font: &Font| {
            account_reason_layout(font, DEFAULT_SIDEBAR_WIDTH, 900, 100, &settings)
                .unwrap()
                .1[0]
                .0
                .clone()
        };
        seeddesk_locale::presentation::with_preferences(
            &seeddesk_locale::Preferences::default(),
            || {
                let original = first(&font);
                let preferences = seeddesk_locale::Preferences {
                    language: seeddesk_locale::Language::German,
                    ..Default::default()
                };
                seeddesk_locale::presentation::with_preferences(&preferences, || {
                    let german = first(&font);
                    assert!(!Arc::ptr_eq(&original, &german));
                    assert!(german.text.starts_with("Es kann nur ein Codex-Konto"));
                    assert!(Arc::ptr_eq(&german, &first(&font)));
                });
                let english = first(&font);
                assert!(english.text.starts_with("Only one Codex account"));
                let mut snapshot = Snapshot::default();
                snapshot.preferences.text_size = TextSize::LARGEST;
                appearance::adopt(snapshot.clone());
                let larger = first(&font);
                assert!(!Arc::ptr_eq(&english, &larger));
                assert!(larger.size > english.size);
                snapshot.preferences.interface_font = InterfaceFont::Serif;
                appearance::adopt(snapshot);
                let serif = first(&font);
                assert!(!Arc::ptr_eq(&larger, &serif));
                assert!(Arc::ptr_eq(&serif, &first(&font)));
                let other_font = Font::from_bytes(InterfaceFont::Serif.bytes()).unwrap();
                assert!(!Arc::ptr_eq(&serif, &first(&other_font)));
            },
        );
    }

    #[test]
    fn an_account_is_given_priority_from_its_own_row() {
        let font = test_font();
        use crate::AccountAction as Action;
        for provider in crate::AccountProvider::ALL {
            let mut settings = accounts_page(provider, 2);
            for index in 0..2 {
                assert!(account_actions(&settings, provider).contains(&Action::Priority(index)));
            }
            assert_eq!(
                account_action_label(provider, Action::Priority(1), &settings),
                "Priority"
            );
            let now = now_unix_ms();
            let account = &mut settings.accounts.get_mut(provider).accounts.accounts[1];
            account.priority = true;
            let state = account_state_text(provider, account, now);
            assert!(state.starts_with("Priority · "), "{state}");
            assert_eq!(
                account_action_label(provider, Action::Priority(1), &settings),
                "No priority"
            );
            assert_eq!(
                account_action_label(provider, Action::Priority(0), &settings),
                "Priority",
                "only the account given priority says so"
            );
            assert!(!account_state_text(
                provider,
                &settings.accounts.get(provider).accounts.accounts[0],
                now
            )
            .contains("Priority"));

            let sidebar = DEFAULT_SIDEBAR_WIDTH;
            let top = settings_page_content_top(sidebar, 900, content_top());
            let area = account_action_area(
                &font,
                sidebar,
                900,
                top,
                &settings,
                provider,
                Action::Priority(1),
            );
            assert_eq!(
                settings_panel_target(
                    &font,
                    (
                        f64::from(area.x + area.width / 2),
                        f64::from(area.y + area.height / 2),
                    ),
                    sidebar,
                    900,
                    900,
                    content_top(),
                    &settings,
                ),
                Some(ClickTarget::SettingsAccount(provider, Action::Priority(1)))
            );
        }
    }

    #[test]
    fn a_claude_account_is_marked_as_having_mythos_from_its_own_row() {
        let font = test_font();
        use crate::AccountAction as Action;
        for provider in crate::AccountProvider::ALL {
            let mut settings = accounts_page(provider, 2);
            let offered = |settings: &SettingsPanel, index| {
                account_actions(settings, provider).contains(&Action::Mythos(index))
            };
            let claude = provider == crate::AccountProvider::Claude;
            assert_eq!([0, 1].map(|index| offered(&settings, index)), [claude; 2]);
            if !claude {
                continue;
            }
            let now = now_unix_ms();
            let described = |settings: &SettingsPanel, index: usize| {
                let account = &settings.accounts.get(provider).accounts.accounts[index];
                let status = crate::security_account_status(provider, account, now).unwrap();
                (
                    SecurityBadge::of(Some(&status)).map(SecurityBadge::label),
                    security_account_text(&status, now),
                )
            };
            assert_eq!(
                account_action_label(provider, Action::Mythos(1), &settings),
                "Add Mythos"
            );
            assert_eq!(described(&settings, 1), (None, None));
            settings.accounts.get_mut(provider).accounts.accounts[1].mythos = true;
            assert_eq!(
                account_action_label(provider, Action::Mythos(1), &settings),
                "Remove Mythos"
            );
            assert_eq!(
                described(&settings, 1),
                (Some("Mythos"), Some("Marked as having Mythos".to_owned()))
            );
            assert_eq!(described(&settings, 0), (None, None));

            let sidebar = DEFAULT_SIDEBAR_WIDTH;
            let top = settings_page_content_top(sidebar, 900, content_top());
            let area = account_action_area(
                &font,
                sidebar,
                900,
                top,
                &settings,
                provider,
                Action::Mythos(1),
            );
            assert_eq!(
                settings_panel_target(
                    &font,
                    (
                        f64::from(area.x + area.width / 2),
                        f64::from(area.y + area.height / 2),
                    ),
                    sidebar,
                    900,
                    900,
                    content_top(),
                    &settings,
                ),
                Some(ClickTarget::SettingsAccount(provider, Action::Mythos(1)))
            );
        }
    }

    #[test]
    fn codex_offers_no_further_account_once_one_is_listed() {
        use crate::AccountAction as Action;
        const TERMS_OF_USE: &str = "https://openai.com/policies/terms-of-use/#using-our-services";
        const SIGN_IN_TERMS: &str = "https://openai.com/policies/sign-in-with-chatgpt-terms/";
        let font = test_font();
        let sidebar = DEFAULT_SIDEBAR_WIDTH;
        let codex = crate::AccountProvider::Codex;
        let centre = |area: Area| {
            (
                f64::from(area.x + area.width / 2),
                f64::from(area.y + area.height / 2),
            )
        };

        for listed in [1, 2] {
            let mut settings = accounts_page(codex, listed);
            let actions = account_actions(&settings, codex);
            assert!(!actions.contains(&Action::Add), "{actions:?}");
            for index in 0..listed {
                for action in [
                    Action::Toggle(index),
                    Action::Priority(index),
                    Action::Rename(index),
                    Action::Remove(index),
                ] {
                    assert!(actions.contains(&action), "{action:?} stays: {actions:?}");
                }
            }
            if listed > 1 {
                assert!(actions.contains(&Action::MoveDown(0)));
                assert!(actions.contains(&Action::MoveUp(1)));
            }
            assert_eq!(blocked_account_adding(&settings), Some(codex));
            assert!(!ClickTarget::BlockedAddAccount(codex).is_button());

            for width in [640, 900] {
                settings.page_scroll = 0;
                let top = settings_page_content_top(sidebar, width, content_top());
                let add =
                    account_action_area(&font, sidebar, width, top, &settings, codex, Action::Add);
                let target = |settings: &SettingsPanel, position| {
                    settings_panel_target(
                        &font,
                        position,
                        sidebar,
                        width,
                        900,
                        content_top(),
                        settings,
                    )
                };
                assert_eq!(
                    target(&settings, centre(add)),
                    Some(ClickTarget::BlockedAddAccount(codex))
                );
                let (column, lines) =
                    account_reason_layout(&font, sidebar, width, top, &settings).unwrap();
                let (first, first_top) = &lines[0];
                assert!(
                    first
                        .text
                        .starts_with("Only one Codex account can be connected."),
                    "{:?}",
                    first.text
                );
                let (left, _) = manager_content_column(sidebar, width);
                if width == 900 {
                    assert_eq!(column, add.x + add.width + 12, "beside the control");
                    assert!(
                        *first_top >= add.y && first_top + first.height <= add.y + add.height,
                        "the first line is level with the control"
                    );
                } else {
                    assert_eq!(column, left, "too narrow beside it, so under it");
                    assert!(*first_top >= add.y + add.height);
                }
                let (last, last_top) = lines.last().unwrap();
                let bottom = last_top + last.height;
                for index in 0..listed {
                    let name =
                        account_name_area(&font, sidebar, width, top, &settings, codex, index);
                    assert!(name.y >= bottom, "the accounts stand below the explanation");
                    for action in [Action::Toggle(index), Action::Remove(index)] {
                        let area = account_action_area(
                            &font, sidebar, width, top, &settings, codex, action,
                        );
                        assert!(area.y >= bottom);
                        settings.page_scroll =
                            (area.y + seeddesk_ui::appearance::metric(48) + 16 - 900).max(0);
                        let sheet = settings_page_layout(
                            &font,
                            sidebar,
                            width,
                            900,
                            content_top(),
                            &settings,
                        );
                        let area = account_action_area(
                            &font,
                            sidebar,
                            width,
                            sheet.page_top,
                            &settings,
                            codex,
                            action,
                        );
                        assert_eq!(
                            target(&settings, centre(area)),
                            Some(ClickTarget::SettingsAccount(codex, action))
                        );
                    }
                }

                settings.page_scroll = 0;
                let links = provider_page_links(&font, sidebar, width, 900, top, &settings);
                let mut named: Vec<(String, String)> = Vec::new();
                for link in &links {
                    assert!(link.area.x >= column && link.area.y >= *first_top);
                    // A link broken across lines reads as its pieces with
                    // the space the break fell on between them.
                    match named.last_mut() {
                        Some((destination, text)) if **destination == *link.destination => {
                            text.push(' ');
                            text.push_str(link.text.trim());
                        }
                        _ => {
                            named.push((link.destination.to_string(), link.text.trim().to_owned()))
                        }
                    }
                }
                assert_eq!(
                    named,
                    [
                        (TERMS_OF_USE.to_owned(), "Terms of Use".to_owned()),
                        (
                            SIGN_IN_TERMS.to_owned(),
                            "Sign in with ChatGPT Terms".to_owned()
                        ),
                    ],
                    "at {width}"
                );
                for (index, link) in links.iter().enumerate() {
                    assert_eq!(
                        provider_page_link_at(
                            &font,
                            centre(link.area),
                            sidebar,
                            width,
                            900,
                            top,
                            &settings
                        ),
                        Some(index)
                    );
                }
            }
            let top = settings_page_content_top(sidebar, 900, content_top());
            assert!(
                provider_page_links(&font, sidebar, 900, top, top, &settings).is_empty(),
                "a reason the window cannot show has no links to press"
            );
        }

        // In a 640x480 window the explanation pushes the listed account off-screen, so scrolling
        // one extra step hides the explanation and brings the account back into view.
        let mut smallest = accounts_page(codex, 1);
        let (width, height) = (640, 480);
        let top = settings_page_content_top(sidebar, width, content_top());
        let toggle = |settings: &SettingsPanel| {
            account_action_area(
                &font,
                sidebar,
                width,
                top,
                settings,
                codex,
                Action::Toggle(0),
            )
        };
        assert!(!account_action_visible(toggle(&smallest), height));
        assert_eq!(account_scroll_limit(&smallest, codex), 1);
        smallest.provider_scroll = 1;
        assert_eq!(account_rows_skipped(&smallest), 0);
        assert!(account_reason_layout(&font, sidebar, width, top, &smallest).is_none());
        smallest.page_scroll = i32::MAX;
        let sheet = settings_page_layout(&font, sidebar, width, height, content_top(), &smallest);
        let area = account_action_area(
            &font,
            sidebar,
            width,
            sheet.page_top,
            &smallest,
            codex,
            Action::Toggle(0),
        );
        assert_eq!(area.y, account_row_top(sheet.page_top, 0, 0));
        assert_eq!(
            settings_panel_target(
                &font,
                centre(area),
                sidebar,
                width,
                height,
                content_top(),
                &smallest
            ),
            Some(ClickTarget::SettingsAccount(codex, Action::Toggle(0)))
        );
        // The account-row reveal may scroll the Add control above the
        // viewport. Reveal that control itself before testing its greyed hit.
        smallest.page_scroll = 0;
        let first = settings_page_layout(&font, sidebar, width, height, content_top(), &smallest);
        let first_add = account_action_area(
            &font,
            sidebar,
            width,
            first.page_top,
            &smallest,
            codex,
            Action::Add,
        );
        smallest.page_scroll = (first_add.y - first.viewport.y).max(0);
        let sheet = settings_page_layout(&font, sidebar, width, height, content_top(), &smallest);
        let add = account_action_area(
            &font,
            sidebar,
            width,
            sheet.page_top,
            &smallest,
            codex,
            Action::Add,
        );
        assert!(add.y >= sheet.viewport.y && add.y + add.height <= height);
        assert_eq!(
            settings_panel_target(
                &font,
                centre(add),
                sidebar,
                width,
                height,
                content_top(),
                &smallest
            ),
            Some(ClickTarget::BlockedAddAccount(codex)),
            "the control stays greyed out while the explanation is scrolled away"
        );

        let mut empty = accounts_page(codex, 1);
        empty.accounts.get_mut(codex).accounts.accounts.clear();
        assert_eq!(account_scroll_limit(&empty, codex), 0);
        assert_eq!(blocked_account_adding(&empty), None);
        assert_eq!(
            account_actions(&empty, codex),
            [Action::Manage, Action::Add]
        );
        assert_eq!(
            account_sign_in_text(codex, empty.accounts.get(codex)),
            "Complete sign-in in your browser; no chat prompt is sent."
        );
        let top = settings_page_content_top(sidebar, 900, content_top());
        assert!(provider_page_links(&font, sidebar, 900, 900, top, &empty).is_empty());
        let add = account_action_area(&font, sidebar, 900, top, &empty, codex, Action::Add);
        assert_eq!(
            settings_panel_target(&font, centre(add), sidebar, 900, 900, content_top(), &empty),
            Some(ClickTarget::SettingsAccount(codex, Action::Add))
        );

        let claude = crate::AccountProvider::Claude;
        for listed in [1, crate::MAX_PROVIDER_ACCOUNTS - 1] {
            let settings = accounts_page(claude, listed);
            assert_eq!(blocked_account_adding(&settings), None);
            assert!(account_actions(&settings, claude).contains(&Action::Add));
            assert!(account_sign_in_text(claude, settings.accounts.get(claude))
                .starts_with("Connect up to 128 accounts."));
            assert!(provider_page_links(&font, sidebar, 900, 900, top, &settings).is_empty());
        }
    }

    #[test]
    fn accounts_hidden_buttons_cannot_pause_an_account() {
        let font = test_font();
        for provider in crate::AccountProvider::ALL {
            let mut settings = accounts_page(provider, crate::MAX_PROVIDER_ACCOUNTS);
            let sidebar = DEFAULT_SIDEBAR_WIDTH;
            for width in [640, 900] {
                let top = settings_page_content_top(sidebar, width, content_top());
                let action = crate::AccountAction::Toggle(1);
                let area =
                    account_action_area(&font, sidebar, width, top, &settings, provider, action);
                let position = (
                    f64::from(area.x + area.width / 2),
                    f64::from(area.y + area.height / 2),
                );
                let button_only_height = area.y + area.height + 16;
                assert_eq!(
                    settings_panel_target(
                        &font,
                        position,
                        sidebar,
                        width,
                        button_only_height,
                        content_top(),
                        &settings
                    ),
                    None,
                    "the button fits but its account detail is clipped, so neither is painted"
                );
                assert_eq!(
                    settings_panel_target(
                        &font,
                        position,
                        sidebar,
                        width,
                        button_only_height + 16,
                        content_top(),
                        &settings
                    ),
                    Some(ClickTarget::SettingsAccount(provider, action))
                );

                settings.provider_scroll = account_scroll_limit(&settings, provider);
                settings.page_scroll = i32::MAX;
                let top =
                    settings_page_layout(&font, sidebar, width, 480, content_top(), &settings)
                        .page_top;
                let action = crate::AccountAction::Toggle(crate::MAX_PROVIDER_ACCOUNTS - 1);
                let area =
                    account_action_area(&font, sidebar, width, top, &settings, provider, action);
                assert_eq!(
                    settings_panel_target(
                        &font,
                        (f64::from(area.x + 10), f64::from(area.y + 10)),
                        sidebar,
                        width,
                        480,
                        content_top(),
                        &settings
                    ),
                    Some(ClickTarget::SettingsAccount(provider, action)),
                    "scrolling reaches the final account even at minimum window height"
                );
                settings.provider_scroll = 0;
                settings.page_scroll = 0;
            }
        }
    }

    #[test]
    fn an_account_is_renamed_from_the_row_its_name_stands_on() {
        let font = test_font();
        for provider in crate::AccountProvider::ALL {
            let mut settings = accounts_page(provider, 3);
            let sidebar = DEFAULT_SIDEBAR_WIDTH;
            for width in [640, 900] {
                let top = settings_page_content_top(sidebar, width, content_top());
                let name = account_name_area(&font, sidebar, width, top, &settings, provider, 1);
                let area = |action| {
                    account_action_area(&font, sidebar, width, top, &settings, provider, action)
                };
                let rename = area(crate::AccountAction::Rename(1));
                let toggle = area(crate::AccountAction::Toggle(1));
                let again = area(crate::AccountAction::SignInAgain(1));
                assert!(name.x + name.width <= again.x);
                assert!(again.x + again.width <= rename.x);
                assert!(rename.x + rename.width <= toggle.x);
                assert_eq!(name.y, toggle.y);
                let centre = |area: Area| {
                    (
                        f64::from(area.x + area.width / 2),
                        f64::from(area.y + area.height / 2),
                    )
                };
                let target = |area: Area| {
                    settings_panel_target(
                        &font,
                        centre(area),
                        sidebar,
                        width,
                        900,
                        content_top(),
                        &settings,
                    )
                };
                assert_eq!(
                    target(name),
                    Some(ClickTarget::SettingsAccountName(provider, 1))
                );
                assert_eq!(
                    target(rename),
                    Some(ClickTarget::SettingsAccount(
                        provider,
                        crate::AccountAction::Rename(1)
                    ))
                );
                assert_eq!(
                    target(toggle),
                    Some(ClickTarget::SettingsAccount(
                        provider,
                        crate::AccountAction::Toggle(1)
                    ))
                );
            }

            // Checks that the Rename/Save control updates only for the account currently being
            // renamed, not adjacent rows.
            let action = crate::AccountAction::Rename(1);
            assert_eq!(account_action_label(provider, action, &settings), "Rename");
            let id = settings.accounts.get(provider).accounts.accounts[1]
                .id
                .clone();
            settings.accounts.get_mut(provider).focused_rename = Some(id.clone());
            settings.accounts.get_mut(provider).renames.insert(
                id.clone(),
                crate::AccountRename {
                    id,
                    editor: Editor::with_text("Work".to_owned()),
                    revision: 1,
                    state: crate::AccountRenameState::Editing,
                },
            );
            assert_eq!(
                account_action_label(provider, action, &settings),
                "Save name"
            );
            assert_eq!(
                account_action_label(provider, crate::AccountAction::Rename(2), &settings),
                "Rename"
            );
            assert_eq!(
                account_being_renamed(&settings, provider, 1).map(Editor::text),
                Some("Work")
            );
            assert!(account_being_renamed(&settings, provider, 0).is_none());
        }
    }

    #[test]
    fn a_codex_account_signed_in_again_offers_the_cli_login_instead() {
        let font = test_font();
        let sidebar = DEFAULT_SIDEBAR_WIDTH;
        let width = 900;
        let top = settings_page_content_top(sidebar, width, content_top());
        let provider = crate::AccountProvider::Codex;
        let use_cli = crate::AccountAction::UseCliLogin;
        let mut settings = accounts_page(provider, 3);
        assert!(!account_actions(&settings, provider).contains(&use_cli));

        let start = |settings: &mut SettingsPanel, repairing: Option<&str>| {
            let login = crate::CodexLogin::for_test(repairing);
            let panel = settings.accounts.get_mut(provider);
            panel.login_progress = Some(login.progress());
            panel.login = Some(crate::AccountLogin::Codex(login));
        };
        start(&mut settings, None);
        assert!(
            !account_actions(&settings, provider).contains(&use_cli),
            "an account being added has no CLI login to use instead"
        );

        let repaired = settings.accounts.get(provider).accounts.accounts[1]
            .id
            .clone();
        start(&mut settings, Some(&repaired));
        let actions = account_actions(&settings, provider);
        assert!(actions.contains(&use_cli));
        assert_eq!(
            account_action_label(provider, use_cli, &settings),
            "Use CLI login"
        );
        let areas = [
            crate::AccountAction::Cancel,
            crate::AccountAction::Open,
            crate::AccountAction::Copy,
            use_cli,
        ]
        .map(|action| account_action_area(&font, sidebar, width, top, &settings, provider, action));
        let (left, available) = manager_content_column(sidebar, width);
        for pair in areas.windows(2) {
            assert_eq!(pair[0].y, pair[1].y);
            assert!(pair[0].x + pair[0].width < pair[1].x, "{pair:?}");
        }
        assert!(areas[0].x >= left);
        assert!(areas[3].x + areas[3].width <= left + available);
        let centre = (
            f64::from(areas[3].x + areas[3].width / 2),
            f64::from(areas[3].y + areas[3].height / 2),
        );
        assert_eq!(
            settings_panel_target(&font, centre, sidebar, width, 900, content_top(), &settings),
            Some(ClickTarget::SettingsAccount(provider, use_cli))
        );
    }

    /// Added accounts use isolated profiles that no terminal targets, so they re-authenticate from
    /// their row while the user's own CLI login is repaired in a terminal (one sign-in at a time).
    #[test]
    fn only_an_added_account_offers_to_sign_in_again() {
        let font = test_font();
        let sidebar = DEFAULT_SIDEBAR_WIDTH;
        let width = 900;
        let top = settings_page_content_top(sidebar, width, content_top());
        let press = |settings: &SettingsPanel, provider, index| {
            let area = account_action_area(
                &font,
                sidebar,
                width,
                top,
                settings,
                provider,
                crate::AccountAction::SignInAgain(index),
            );
            settings_panel_target(
                &font,
                (
                    f64::from(area.x + area.width / 2),
                    f64::from(area.y + area.height / 2),
                ),
                sidebar,
                width,
                900,
                content_top(),
                settings,
            )
        };
        for provider in crate::AccountProvider::ALL {
            let settings = accounts_page(provider, 3);
            assert_eq!(
                press(&settings, provider, 1),
                Some(ClickTarget::SettingsAccount(
                    provider,
                    crate::AccountAction::SignInAgain(1)
                ))
            );
            assert_eq!(
                account_action_label(provider, crate::AccountAction::SignInAgain(1), &settings),
                "Sign in again"
            );
            assert!(
                !matches!(
                    press(&settings, provider, 0),
                    Some(ClickTarget::SettingsAccount(
                        _,
                        crate::AccountAction::SignInAgain(_)
                    ))
                ),
                "the person's own login has no Sign in again here"
            );
        }

        let provider = crate::AccountProvider::Claude;
        let mut settings = accounts_page(provider, 3);
        let panel = settings.accounts.get_mut(provider);
        panel.login = Some(crate::AccountLogin::Claude(crate::ClaudeLogin::for_test()));
        panel.login_progress = Some(crate::LoginProgress::Waiting {
            url: format!("{}?state=test", crate::CLAUDE_SIGN_IN_ADDRESSES[0]),
            code: None,
        });
        assert!(!account_actions(&settings, provider)
            .iter()
            .any(|action| matches!(action, crate::AccountAction::SignInAgain(_))));
        assert!(account_actions(&settings, provider).contains(&crate::AccountAction::Copy));
        assert_eq!(
            account_action_label(provider, crate::AccountAction::Copy, &settings),
            "Copy link"
        );
        let code = account_code_area(sidebar, width, top);
        assert_eq!(
            settings_panel_target(
                &font,
                (f64::from(code.x + 20), f64::from(code.y + code.height / 2)),
                sidebar,
                width,
                900,
                content_top(),
                &settings
            ),
            Some(ClickTarget::SettingsAccountCode(provider))
        );
        let first_row = account_name_area(&font, sidebar, width, top, &settings, provider, 0);
        assert!(
            code.y + code.height < first_row.y,
            "the code field stands above the listed accounts"
        );
    }

    /// Keys route to an open account-name editor, else to a Claude sign-in code field (except Tab,
    /// which still moves off the page), else to the page; Codex sign-in displays a code and never
    /// captures keys.
    #[test]
    fn providers_keys_go_to_the_field_a_person_is_typing_into() {
        use crate::ProvidersKey;
        let page = SettingsPanel {
            page: SettingsPage::Providers,
            ..SettingsPanel::default()
        };
        assert_eq!(page.providers_key(Keysym::a), ProvidersKey::Page);

        for (provider, code, owner) in [
            (
                crate::AccountProvider::Claude,
                None,
                ProvidersKey::SignInCode,
            ),
            (
                crate::AccountProvider::Codex,
                Some("ABCD-1234".to_owned()),
                ProvidersKey::Page,
            ),
        ] {
            let mut settings = accounts_page(provider, 2);
            let panel = settings.accounts.get_mut(provider);
            panel.login = Some(crate::AccountLogin::Claude(crate::ClaudeLogin::for_test()));
            panel.login_progress = Some(crate::LoginProgress::Waiting {
                url: "https://example.invalid/sign-in".into(),
                code,
            });
            for keysym in [Keysym::a, Keysym::Return, Keysym::BackSpace, Keysym::Down] {
                assert_eq!(
                    settings.providers_key(keysym),
                    owner,
                    "{provider:?} {keysym:?}"
                );
            }
            assert_eq!(settings.providers_key(Keysym::Tab), ProvidersKey::Page);

            // A page that is not open holds no key, even with its sign-in
            // waiting behind it.
            settings.accounts_open = None;
            assert_eq!(settings.providers_key(Keysym::a), ProvidersKey::Page);
            settings.accounts_open = Some(provider);

            let id = settings.accounts.get(provider).accounts.accounts[1]
                .id
                .clone();
            settings.accounts.get_mut(provider).focused_rename = Some(id.clone());
            settings.accounts.get_mut(provider).renames.insert(
                id.clone(),
                crate::AccountRename {
                    id,
                    editor: Editor::default(),
                    revision: 1,
                    state: crate::AccountRenameState::Editing,
                },
            );
            assert_eq!(
                settings.providers_key(Keysym::Tab),
                ProvidersKey::AccountName
            );
            assert_eq!(settings.providers_key(Keysym::a), ProvidersKey::AccountName);
        }
    }

    #[test]
    fn an_account_is_removed_from_its_own_row_once_confirmed() {
        let font = test_font();
        use crate::AccountAction as Action;
        let sidebar = DEFAULT_SIDEBAR_WIDTH;
        for provider in crate::AccountProvider::ALL {
            let mut settings = accounts_page(provider, 3);
            let actions = account_actions(&settings, provider);
            for index in 0..3 {
                assert!(actions.contains(&Action::Remove(index)));
                assert_eq!(
                    account_action_label(provider, Action::Remove(index), &settings),
                    "Remove"
                );
            }

            let accounts = settings.accounts.get(provider).accounts.accounts.clone();
            settings.accounts.get_mut(provider).removing = Some(accounts[1].id.clone());
            assert_eq!(
                account_action_label(provider, Action::Remove(1), &settings),
                "Confirm"
            );
            assert_eq!(
                account_action_label(provider, Action::Remove(2), &settings),
                "Remove",
                "only the account asked about is confirmed"
            );
            let question = account_removal_question(provider, &accounts[1]);
            assert!(question.contains(accounts[1].display_name()));
            assert!(
                question.contains("delete its CLI profile: its sign-in"),
                "{question}"
            );
            assert_eq!(
                question.contains("Open in CLI conversations"),
                provider != crate::AccountProvider::Claude,
                "{question}"
            );
            assert_eq!(
                question.contains("Its conversations stay"),
                provider == crate::AccountProvider::Claude,
                "{question}"
            );
            let question = account_removal_question(provider, &accounts[0]);
            assert!(question.contains(&format!(
                "take {} off this list",
                accounts[0].display_name()
            )));
            assert!(question.contains("Your CLI stays signed in"));

            // A row's every control fits at its own width only in a wide
            // window; narrower ones narrow them all alike.
            for width in [640, 900, 1000, 1200] {
                let top = settings_page_content_top(sidebar, width, content_top());
                let area = |action| {
                    account_action_area(&font, sidebar, width, top, &settings, provider, action)
                };
                let row: Vec<Area> = (provider == crate::AccountProvider::Codex)
                    .then(|| area(Action::UseLimitReset(1)))
                    .into_iter()
                    .chain([
                        area(Action::MoveUp(1)),
                        area(Action::MoveDown(1)),
                        area(Action::SignInAgain(1)),
                    ])
                    .chain([area(Action::Rename(1))])
                    .chain(
                        (provider == crate::AccountProvider::Claude)
                            .then(|| area(Action::Mythos(1))),
                    )
                    .chain([
                        area(Action::Priority(1)),
                        area(Action::Toggle(1)),
                        area(Action::Remove(1)),
                    ])
                    .collect();
                let name = account_name_area(&font, sidebar, width, top, &settings, provider, 1);
                let (left, available) = manager_content_column(sidebar, width);
                assert!(name.x + name.width <= row[0].x);
                for pair in row.windows(2) {
                    assert!(pair[0].x + pair[0].width <= pair[1].x, "{width}: {pair:?}");
                }
                // An added account's row shows Sign in again and the four
                // controls after it whatever else it has, so no room kept
                // for a control it lacks opens a gap between them.
                for pair in row[row.len() - 5..].windows(2) {
                    assert_eq!(
                        pair[0].x + pair[0].width + 8,
                        pair[1].x,
                        "{width}: {pair:?}"
                    );
                }
                assert!(row
                    .iter()
                    .all(|control| control.y == name.y && control.width > 0));
                let remove = *row.last().unwrap();
                assert_eq!(remove.x + remove.width, left + available);
                if width == 1200 {
                    assert_eq!(
                        remove.width,
                        AccountRowControl::Remove.width(),
                        "a row with room draws its controls at their own widths"
                    );
                }
                assert_eq!(
                    settings_panel_target(
                        &font,
                        (
                            f64::from(remove.x + remove.width / 2),
                            f64::from(remove.y + remove.height / 2),
                        ),
                        sidebar,
                        width,
                        900,
                        content_top(),
                        &settings,
                    ),
                    Some(ClickTarget::SettingsAccount(provider, Action::Remove(1)))
                );
            }

            // The question is held by the account, so a list that moved
            // under it never hands it to the account now in its place.
            settings
                .accounts
                .get_mut(provider)
                .accounts
                .accounts
                .remove(1);
            assert_eq!(
                account_action_label(provider, Action::Remove(1), &settings),
                "Remove"
            );

            let panel = settings.accounts.get_mut(provider);
            panel.login = Some(crate::AccountLogin::Claude(crate::ClaudeLogin::for_test()));
            assert!(!account_actions(&settings, provider)
                .iter()
                .any(|action| matches!(action, Action::Remove(_))));

            let mut empty = accounts_page(provider, 1);
            empty.accounts.get_mut(provider).accounts.accounts.clear();
            assert_eq!(
                account_actions(&empty, provider),
                [Action::Manage, Action::Add]
            );
        }
    }

    #[test]
    fn an_account_is_moved_up_and_down_from_its_own_row() {
        let font = test_font();
        use crate::AccountAction as Action;
        let sidebar = DEFAULT_SIDEBAR_WIDTH;
        for provider in crate::AccountProvider::ALL {
            let mut settings = accounts_page(provider, 3);
            let actions = account_actions(&settings, provider);
            assert!(!actions.contains(&Action::MoveUp(0)));
            assert!(actions.contains(&Action::MoveDown(0)));
            assert!(actions.contains(&Action::MoveUp(1)));
            assert!(actions.contains(&Action::MoveDown(1)));
            assert!(actions.contains(&Action::MoveUp(2)));
            assert!(!actions.contains(&Action::MoveDown(2)));
            assert_eq!(
                account_action_label(provider, Action::MoveUp(1), &settings),
                "Up"
            );
            assert_eq!(
                account_action_label(provider, Action::MoveDown(1), &settings),
                "Down"
            );

            for width in [640, 900] {
                let top = settings_page_content_top(sidebar, width, content_top());
                let area = |action| {
                    account_action_area(&font, sidebar, width, top, &settings, provider, action)
                };
                let name = account_name_area(&font, sidebar, width, top, &settings, provider, 1);
                let up = area(Action::MoveUp(1));
                let down = area(Action::MoveDown(1));
                let next = area(Action::SignInAgain(1));
                assert!(name.x + name.width <= up.x, "{width}");
                assert!(up.x + up.width <= down.x, "{width}");
                assert!(down.x + down.width <= next.x, "{width}");
                assert!(up.width > 0 && up.y == name.y && down.y == name.y);
                assert_eq!(area(Action::MoveDown(0)).x, down.x);
                for action in [Action::MoveUp(1), Action::MoveDown(1)] {
                    let control = area(action);
                    assert_eq!(
                        settings_panel_target(
                            &font,
                            (
                                f64::from(control.x + control.width / 2),
                                f64::from(control.y + control.height / 2),
                            ),
                            sidebar,
                            width,
                            900,
                            content_top(),
                            &settings,
                        ),
                        Some(ClickTarget::SettingsAccount(provider, action))
                    );
                }
                // A press where the first row's Up would stand reaches no
                // control at all.
                let missing = area(Action::MoveUp(0));
                assert_eq!(
                    settings_panel_target(
                        &font,
                        (
                            f64::from(missing.x + missing.width / 2),
                            f64::from(missing.y + missing.height / 2),
                        ),
                        sidebar,
                        width,
                        900,
                        content_top(),
                        &settings,
                    ),
                    None
                );
            }

            settings
                .accounts
                .get_mut(provider)
                .accounts
                .accounts
                .truncate(1);
            assert!(!account_actions(&settings, provider)
                .iter()
                .any(|action| matches!(action, Action::MoveUp(_) | Action::MoveDown(_))));
        }
    }

    #[test]
    fn a_codex_account_with_a_banked_reset_offers_to_use_it_once_confirmed() {
        let font = test_font();
        use crate::AccountAction as Action;
        let provider = crate::AccountProvider::Codex;
        let offered = |settings: &SettingsPanel| -> Vec<Action> {
            account_actions(settings, provider)
                .into_iter()
                .filter(|action| matches!(action, Action::UseLimitReset(_)))
                .collect()
        };
        let mut settings = accounts_page(provider, 3);
        assert!(
            offered(&settings).is_empty(),
            "nothing offers a reset Codex has not reported"
        );

        // The CLI login's count comes from the provider's own reading, and an
        // added account's from its own; a count of zero offers nothing.
        let panel = settings.accounts.get_mut(provider);
        panel.cli_limit_resets = Some(1);
        panel.accounts.accounts[1].limit_resets_available = Some(0);
        panel.accounts.accounts[2].limit_resets_available = Some(2);
        assert_eq!(
            offered(&settings),
            [Action::UseLimitReset(0), Action::UseLimitReset(2)]
        );
        for index in [0, 2] {
            assert_eq!(
                account_action_label(provider, Action::UseLimitReset(index), &settings),
                "Use reset"
            );
        }
        assert_eq!(account_limit_resets_text(1), "1 banked reset");
        assert_eq!(account_limit_resets_text(2), "2 banked resets");

        let accounts = settings.accounts.get(provider).accounts.accounts.clone();
        settings.accounts.get_mut(provider).resetting = Some(accounts[2].id.clone());
        assert_eq!(
            account_action_label(provider, Action::UseLimitReset(2), &settings),
            "Confirm"
        );
        assert_eq!(
            account_action_label(provider, Action::UseLimitReset(0), &settings),
            "Use reset"
        );
        let question = account_limit_reset_question(&accounts[2]);
        assert!(question.contains(accounts[2].display_name()));
        assert!(question.contains("start over"));

        let panel = settings.accounts.get_mut(provider);
        panel.resetting = None;
        panel.limit_reset = Some(crate::CodexLimitReset::for_test(&accounts[2].id, "key"));
        assert_eq!(
            account_action_label(provider, Action::UseLimitReset(2), &settings),
            "Using reset…"
        );

        // An attempt Codex never answered keeps the control that repeats it,
        // whatever the account's count now says.
        let panel = settings.accounts.get_mut(provider);
        panel.limit_reset = None;
        panel.accounts.accounts[2].limit_resets_available = Some(0);
        panel.unanswered_reset = Some((accounts[2].id.clone(), "key".to_owned()));
        assert_eq!(
            offered(&settings),
            [Action::UseLimitReset(0), Action::UseLimitReset(2)]
        );
        assert_eq!(
            account_action_label(provider, Action::UseLimitReset(2), &settings),
            "Retry reset"
        );

        let sidebar = DEFAULT_SIDEBAR_WIDTH;
        for width in [640, 900] {
            let top = settings_page_content_top(sidebar, width, content_top());
            let area = account_action_area(
                &font,
                sidebar,
                width,
                top,
                &settings,
                provider,
                Action::UseLimitReset(2),
            );
            assert_eq!(
                settings_panel_target(
                    &font,
                    (
                        f64::from(area.x + area.width / 2),
                        f64::from(area.y + area.height / 2),
                    ),
                    sidebar,
                    width,
                    900,
                    content_top(),
                    &settings,
                ),
                Some(ClickTarget::SettingsAccount(
                    provider,
                    Action::UseLimitReset(2)
                ))
            );
        }

        let mut claude = accounts_page(crate::AccountProvider::Claude, 2);
        claude
            .accounts
            .get_mut(crate::AccountProvider::Claude)
            .accounts
            .accounts[1]
            .limit_resets_available = Some(2);
        assert!(!account_actions(&claude, crate::AccountProvider::Claude)
            .iter()
            .any(|action| matches!(action, Action::UseLimitReset(_))));
    }

    #[test]
    fn each_provider_opens_its_own_accounts_page() {
        let font = test_font();
        let mut settings = SettingsPanel {
            page: SettingsPage::Providers,
            ..SettingsPanel::default()
        };
        let sidebar = DEFAULT_SIDEBAR_WIDTH;
        for width in [640, 900] {
            let top = settings_page_content_top(sidebar, width, content_top());
            let codex = account_action_area(
                &font,
                sidebar,
                width,
                top,
                &settings,
                crate::AccountProvider::Codex,
                crate::AccountAction::Manage,
            );
            let claude = account_action_area(
                &font,
                sidebar,
                width,
                top,
                &settings,
                crate::AccountProvider::Claude,
                crate::AccountAction::Manage,
            );
            assert!(
                claude.x + claude.width <= codex.x,
                "the two buttons stand side by side"
            );
            let (left, available) = manager_content_column(sidebar, width);
            assert!(
                claude.x >= left + themed_metric(|s| s.settings.provider_heading_reserve),
                "the buttons leave the heading its room"
            );
            assert!(codex.x + codex.width <= left + available);
            for (provider, area) in [
                (crate::AccountProvider::Codex, codex),
                (crate::AccountProvider::Claude, claude),
            ] {
                assert_eq!(
                    settings_panel_target(
                        &font,
                        (f64::from(area.x + 10), f64::from(area.y + 10)),
                        sidebar,
                        width,
                        900,
                        content_top(),
                        &settings
                    ),
                    Some(ClickTarget::SettingsAccount(
                        provider,
                        crate::AccountAction::Manage
                    ))
                );
                assert_eq!(
                    account_action_label(provider, crate::AccountAction::Manage, &settings),
                    format!("{} accounts", provider.label())
                );
            }
        }
        settings.accounts_open = Some(crate::AccountProvider::Claude);
        assert_eq!(
            account_action_label(
                crate::AccountProvider::Claude,
                crate::AccountAction::Manage,
                &settings
            ),
            "Back to providers"
        );
        assert!(account_actions(&settings, crate::AccountProvider::Codex).is_empty());
    }

    #[test]
    fn a_swept_mount_path_is_addressed_where_its_row_draws_it() {
        let layout = two_row_settings_layout();
        let band = layout.path_band(0);
        let remove = layout.remove_area(0);
        assert!(
            band.x > layout.body.x && band.x + band.width <= remove.x,
            "the selectable path stands inside the row and stops before Remove"
        );
        assert!(
            band.y >= layout.row_top(0)
                && band.y + band.height <= layout.row_top(0) + settings_mount_row_height(),
            "and the band a sweep highlights is the band the text is drawn in"
        );
    }

    #[test]
    fn a_mount_row_that_fits_is_selected_character_by_character() {
        let font = test_font();
        let path = "/tmp/short";
        let line = FittedPathLine::of(&font, path, 600, settings_path_text_size());
        assert_eq!(line.drawn, path, "the whole path fits in the row");
        assert_eq!(line.spelled, path.len());
        assert_eq!(
            line.byte_at(
                &font,
                path,
                text_width(&font, "/tmp", settings_path_text_size())
            ),
            4,
            "a press lands on the character boundary nearest to it"
        );
        assert_eq!(
            line.byte_at(&font, path, 10_000.0),
            path.len(),
            "and a sweep past the last glyph reaches the end of the path"
        );
        let (start, end) = line.columns(&font, path, 0..4);
        assert_eq!(start, 0);
        assert_eq!(
            end,
            text_width(&font, "/tmp", settings_path_text_size()).round() as i32,
            "the highlight covers exactly the glyphs the selection does"
        );
    }

    #[test]
    fn an_ellipsis_only_path_can_still_be_swept_in_full() {
        let font = test_font();
        let path = "MMMMMMMMMMMM";
        let width = text_width(&font, "…", header_worktree_path_size()).ceil() as i32;
        let line = FittedPathLine::of(&font, path, width, header_worktree_path_size());
        assert_eq!(
            line.drawn, "…",
            "the fixture leaves room only for the ellipsis"
        );
        assert_eq!(line.byte_at(&font, path, 0.0), path.len());
        assert_eq!(
            line.byte_at(&font, path, -1.0),
            0,
            "dragging left of the ellipsis reaches the path's start"
        );
    }

    #[test]
    fn every_settings_page_leaves_the_sidebar_live() {
        let font = test_font();
        let sidebar = DEFAULT_SIDEBAR_WIDTH;
        let width = i32::try_from(INITIAL_WIDTH).unwrap();
        let height = i32::try_from(INITIAL_HEIGHT).unwrap();
        let content_top = content_top();
        let chat = (40.0, f64::from(chat_list_top(true) + 10));
        let new_chat = (40.0, 30.0);
        for page in [
            SettingsPage::General,
            SettingsPage::Storage,
            SettingsPage::Providers,
            SettingsPage::Backup,
            SettingsPage::Servers,
        ] {
            let settings = SettingsPanel {
                page,
                ..SettingsPanel::default()
            };
            assert_eq!(
                settings_panel_target(&font, chat, sidebar, width, height, content_top, &settings),
                None,
                "{page:?} must not swallow a press on a chat row"
            );
            assert_eq!(
                settings_panel_target(
                    &font,
                    new_chat,
                    sidebar,
                    width,
                    height,
                    content_top,
                    &settings
                ),
                None,
                "{page:?} must not swallow New chat"
            );
            assert_eq!(
                click_target(
                    chat,
                    sidebar,
                    INITIAL_WIDTH,
                    INITIAL_HEIGHT,
                    0,
                    &[0, 1],
                    false,
                    false,
                    false,
                ),
                Some(ClickTarget::Chat(0)),
                "a settings miss falls through to the same sidebar hit the other pages use"
            );
        }

        let providers = SettingsPanel {
            page: SettingsPage::Providers,
            ..SettingsPanel::default()
        };
        let backend = Backend::ALL[0];
        let button = provider_button_area(
            sidebar,
            width,
            settings_page_content_top(sidebar, width, content_top),
            backend,
            0,
        );
        assert_eq!(
            settings_panel_target(
                &font,
                (
                    f64::from(button.x + button.width / 2),
                    f64::from(button.y + button.height / 2),
                ),
                sidebar,
                width,
                height,
                content_top,
                &providers,
            ),
            Some(ClickTarget::SettingsProvider(backend)),
            "the enable control itself still belongs to Providers"
        );
        let tabs = settings_tabs_layout(sidebar, width, content_top);
        assert_eq!(
            settings_panel_target(
                &font,
                (
                    f64::from(tabs.general.x + tabs.general.width / 2),
                    f64::from(tabs.general.y + tabs.general.height / 2),
                ),
                sidebar,
                width,
                height,
                content_top,
                &providers,
            ),
            Some(ClickTarget::SettingsGeneralPage)
        );
    }

    #[test]
    fn general_and_storage_scrollbars_reserve_their_full_input_gutters() {
        let font = crate::tests_prelude::test_font();
        let previous = seeddesk_ui::appearance::current();
        for size in seeddesk_ui::appearance::TextSize::CHECKED {
            let mut snapshot = previous.clone();
            snapshot.preferences.text_size = size;
            seeddesk_ui::appearance::adopt(snapshot);
            for height in [480, 1000] {
                for count in [0, 1, 40] {
                    for notice in [0, 42] {
                        let raw_top = crate::header_height(280, 640) + 18 + notice;
                        let surface =
                            crate::ContentViewport::new(280, 640, height, raw_top, i32::MAX);
                        let top = raw_top + surface.map_or(0, |layout| layout.origin);
                        let height =
                            surface.map_or(height, |layout| layout.page_height + layout.origin);
                        let page = settings_page_content_top(280, 640, top);
                        for scroll in [0, 100, usize::MAX] {
                            let layout = settings_layout(280, 640, height, page, count, scroll);
                            assert_eq!(
                                layout.scrollbar.thumb().is_some(),
                                layout.scrollbar.total > layout.scrollbar.visible
                                    && layout.scrollbar.visible > 0
                            );
                            assert!(
                                layout.scrollbar.offset >= 0
                                    && layout.scrollbar.offset
                                        <= (layout.scrollbar.total - layout.scrollbar.visible)
                                            .max(0)
                            );
                            assert!(
                                layout.body.x + layout.body.width
                                    < layout.scrollbar.x - SCROLLBAR_GRIP
                            );
                            assert!(
                                layout.path_field.y >= layout.viewport.y + layout.viewport.height
                            );
                            let mut settings = SettingsPanel {
                                mounts: (0..count)
                                    .map(|index| PathBuf::from(format!("/mount/{index}")))
                                    .collect(),
                                scroll,
                                ..SettingsPanel::default()
                            };
                            for (target, area) in [
                                (ClickTarget::SettingsCpuTarget, layout.cpu_target),
                                (
                                    ClickTarget::SettingsCpuTargetDefault,
                                    layout.cpu_target_default,
                                ),
                            ]
                            .into_iter()
                            .chain(layout.general_controls())
                            {
                                assert!(
                                    area.x >= layout.viewport.x
                                        && area.x + area.width
                                            <= layout.viewport.x + layout.viewport.width
                                );
                                let position = (f64::from(area.x + 1), f64::from(area.y + 1));
                                let hit = settings_panel_target(
                                    &font, position, 280, 640, height, top, &settings,
                                );
                                if layout.contains_control(area) {
                                    assert_eq!(hit, Some(target));
                                } else {
                                    assert_ne!(hit, Some(target));
                                }
                            }
                            settings.page = SettingsPage::Storage;
                            let storage = worktree_storage_layout(280, 640, height, page);
                            let bar = storage.scrollbar(count, scroll);
                            assert_eq!(
                                bar.thumb().is_some(),
                                count > storage.capacity
                                    && storage.capacity > 0
                                    && storage.body.height > 0
                            );
                            if storage.capacity > 0 {
                                assert_eq!(
                                    storage.first_visible(usize::MAX, count),
                                    count.saturating_sub(storage.capacity)
                                );
                            }
                            assert!(storage.body.x + storage.body.width < bar.x - SCROLLBAR_GRIP);
                        }
                    }
                }
            }
        }
        seeddesk_ui::appearance::adopt(previous);
    }
    #[test]
    fn a_scrolling_general_body_keeps_its_tabs_pinned_when_three_rows_fit() {
        let previous = seeddesk_ui::appearance::current();
        seeddesk_ui::appearance::adopt(seeddesk_ui::appearance::Snapshot::default());
        let font = crate::tests_prelude::test_font();
        let top = crate::header_height(230, 1280) + seeddesk_ui::appearance::metric(18);
        let mut settings = SettingsPanel {
            mounts: (0..20)
                .map(|index| PathBuf::from(format!("/mount-{index}")))
                .collect(),
            ..SettingsPanel::default()
        };
        let page_top = settings_page_content_top(230, 1280, top);
        let first = settings_layout(230, 1280, 720, page_top, 20, 0);
        assert_eq!(first.viewport.y, page_top);
        assert!(first.scrollbar.thumb().is_some());
        let tabs = settings_tabs_layout(230, 1280, top).tabs();
        settings.scroll = (first.scrollbar.total - first.scrollbar.visible) as usize;
        let after = settings_page_layout(&font, 230, 1280, 720, top, &settings);
        assert_eq!(after.tabs_top, top);
        assert_eq!(settings_tabs_layout(230, 1280, after.tabs_top).tabs(), tabs);
        seeddesk_ui::appearance::adopt(previous);
    }

    #[test]
    fn narrow_large_text_settings_tabs_and_general_controls_remain_reachable() {
        let font = crate::tests_prelude::test_font();
        let previous = seeddesk_ui::appearance::current();
        let mut scrolled_pages = 0;
        for size in seeddesk_ui::appearance::TextSize::CHECKED {
            let mut snapshot = previous.clone();
            snapshot.preferences.text_size = size;
            seeddesk_ui::appearance::adopt(snapshot);
            let raw_top = crate::header_height(280, 640) + seeddesk_ui::appearance::metric(18);
            let surface = crate::ContentViewport::new(280, 640, 480, raw_top, i32::MAX);
            let top = raw_top + surface.map_or(0, |layout| layout.origin);
            let height = surface.map_or(480, |layout| layout.page_height + layout.origin);
            let mut settings = SettingsPanel {
                mounts: vec![PathBuf::from("/first"), PathBuf::from("/last")],
                ..SettingsPanel::default()
            };
            let natural_page = settings_page_content_top(280, 640, top);
            let initial = settings_layout(280, 640, height, natural_page, 2, 0);
            let scroll_tabs = initial.viewport.y < natural_page;
            assert_eq!(
                initial.viewport.y,
                if scroll_tabs { top } else { natural_page }
            );
            for (_, _, tab) in settings_tabs_layout(280, 640, top).tabs() {
                settings.scroll = (tab.y - top).max(0) as usize;
                let sheet = settings_page_layout(&font, 280, 640, height, top, &settings);
                let target_tab = settings_tabs_layout(280, 640, sheet.tabs_top)
                    .tabs()
                    .into_iter()
                    .find(|(_, _, area)| {
                        area.x == tab.x
                            && area.y
                                == tab.y
                                    - if scroll_tabs {
                                        settings.scroll as i32
                                    } else {
                                        0
                                    }
                    })
                    .unwrap()
                    .2;
                assert!(target_tab.y >= top && target_tab.y + target_tab.height <= height);
                assert!(settings_panel_target(
                    &font,
                    (f64::from(target_tab.x + 1), f64::from(target_tab.y + 1)),
                    280,
                    640,
                    height,
                    top,
                    &settings
                )
                .is_some());
            }
            for target in [
                initial.cpu_target,
                initial.cpu_target_default,
                initial.absolute_remove_area(1),
            ]
            .into_iter()
            .chain(initial.general_controls().into_iter().map(|(_, area)| area))
            {
                settings.scroll = (target.y - initial.viewport.y).max(0) as usize;
                let layout = settings_layout(280, 640, height, natural_page, 2, settings.scroll);
                let offset = layout.scrollbar.offset as i32;
                let revealed = Area {
                    y: target.y - offset,
                    ..target
                };
                assert!(
                    layout.contains_control(revealed),
                    "{size:?}: {revealed:?} not in {:?}",
                    layout.viewport
                );
            }
            for page in [
                SettingsPage::Storage,
                SettingsPage::Providers,
                SettingsPage::Backup,
                SettingsPage::Servers,
            ] {
                settings.page = page;
                settings.page_scroll = 0;
                let sheet = settings_page_layout(&font, 280, 640, height, top, &settings);
                // A page the narrow header leaves room for whole has nothing
                // to scroll its tabs out of.
                if !sheet.scrollbar.is_some_and(|bar| bar.thumb().is_some()) {
                    continue;
                }
                scrolled_pages += 1;
                for (_, _, tab) in settings_tabs_layout(280, 640, top).tabs() {
                    settings.page_scroll = tab.y - top;
                    let sheet = settings_page_layout(&font, 280, 640, height, top, &settings);
                    assert_eq!(sheet.tabs_top, top - settings.page_scroll);
                }
            }
        }
        assert!(scrolled_pages > 0, "no narrow page scrolled its tabs");
        seeddesk_ui::appearance::adopt(previous);
    }
}
