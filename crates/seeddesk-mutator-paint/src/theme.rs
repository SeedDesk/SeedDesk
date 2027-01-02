//! Mutator look values come from theme::mutator roles (Original matches pre-theme defaults),
//! already accent-resolved by follow where readability checked them; painters never recolour roles,
//! and Color::presented applies high contrast separately.
//! Appearance is thread-local (seeddesk_ui::appearance::adopt), so workers painting for a window
//! must adopt its WindowAppearance.

use crate::Color;
use seeddesk_ui::appearance::{
    self as appearance,
    theme::{
        self,
        mutator::{Fraction, MutatorPalette, MutatorShape, MutatorSpacing, MutatorTypography},
    },
    Role, Snapshot,
};

impl Color {
    /// The colour a theme names, without its opacity: the Mutator paints its
    /// interface opaque, and the veils that are not say so themselves
    /// ([`themed_veil`]).
    pub fn from_theme(color: theme::Color) -> Self {
        let [red, green, blue] = color.rgb_channels();
        Self(red, green, blue)
    }
}

pub fn themed(role: impl FnOnce(&MutatorPalette) -> theme::Color) -> Color {
    Color::from_theme(theme::with(|theme| role(&theme.palette.mutator)))
}

/// Reads the shell's remote_control_tint role directly rather than copying it, so chat rows and
/// controlled windows never drift apart.
pub fn themed_window_tint(tint: u8) -> Color {
    Color::from_theme(theme::with(|theme| {
        theme.palette.shell.remote_control_tint(tint)
    }))
}

pub fn themed_veil(role: impl FnOnce(&MutatorPalette) -> theme::Color) -> (Color, u8) {
    let veil = theme::with(|theme| role(&theme.palette.mutator));
    (Color::from_theme(veil), veil.alpha())
}

pub fn themed_text(role: impl FnOnce(&MutatorTypography) -> f32) -> f32 {
    seeddesk_ui::appearance::text_pixels(theme::with(|theme| role(&theme.typography.mutator)))
}

pub fn themed_metric(role: impl FnOnce(&MutatorSpacing) -> i32) -> i32 {
    seeddesk_ui::appearance::metric(theme::with(|theme| role(&theme.spacing.mutator)))
}

/// One of the Mutator's corner radii in the current theme, in logical pixels
/// as written: a corner the Mutator scales with the person's text size says so
/// where it is drawn.
pub fn themed_radius(role: impl FnOnce(&MutatorShape) -> i32) -> i32 {
    theme::with(|theme| role(&theme.shape.mutator))
}

pub fn themed_fraction(role: impl FnOnce(&MutatorShape) -> Fraction) -> f32 {
    theme::with(|theme| role(&theme.shape.mutator)).0
}

/// Returns the theme/user focus role when set, falling back to the model's own identity colour
/// (which no part's follow ever recolours).
pub fn themed_focus_or(own: Color) -> Color {
    theme::with(|theme| theme.accent.role(Role::Focus)).map_or(own, Color::from_theme)
}

/// The conversation-bubble text size, which selection geometry is measured
/// against. Markdown sizes everything else in a message from it, so a heading
/// grows with the body it heads.
pub fn message_text_size() -> f32 {
    themed_text(|typography| typography.transcript.message)
}

/// The one-pixel frame around a drawn picture, which is what tells a dark
/// screenshot's own edge from the field it is drawn on.
pub fn picture_frame_color() -> Color {
    themed(|palette| palette.transcript.picture_frame)
}

pub fn failure_bubble_color() -> Color {
    themed(|palette| palette.transcript.failure_bubble)
}

pub fn failure_accent_color() -> Color {
    themed(|palette| palette.transcript.failure_accent)
}

pub fn gate_running_bubble_color() -> Color {
    themed(|palette| palette.status.gate_running_bubble)
}

pub fn gate_running_accent_color() -> Color {
    themed(|palette| palette.status.running)
}

pub fn gate_succeeded_bubble_color() -> Color {
    themed(|palette| palette.status.gate_succeeded_bubble)
}

pub fn gate_warning_bubble_color() -> Color {
    themed(|palette| palette.status.gate_warning_bubble)
}

pub fn gate_warning_accent_color() -> Color {
    themed(|palette| palette.status.attention)
}

pub fn gate_failed_bubble_color() -> Color {
    failure_bubble_color()
}

pub fn gate_failed_accent() -> Color {
    failure_accent_color()
}

pub fn canon_color() -> Color {
    themed(|palette| palette.status.landed)
}

pub fn mixed_accent_color() -> Color {
    themed(|palette| palette.models.mixed)
}

/// What a half-row sidebar button says: the first of its names, longest first,
/// that fits the room, and its last and shortest where none does, rather than
/// a name cut off mid-word.
pub fn sidebar_button_label(font: &crate::Font, room: i32, names: &[&'static str]) -> &'static str {
    let size = themed_text(|typography| typography.sidebar.panel_button);
    names
        .iter()
        .copied()
        .find(|name| crate::text_width(font, name, size) <= room as f32)
        .or_else(|| names.last().copied())
        .unwrap_or_default()
}

/// Captures thread-local appearance for worker threads, which otherwise default to Original at
/// default text size.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowAppearance(Snapshot);

impl WindowAppearance {
    pub fn of_this_thread() -> Self {
        Self(appearance::current())
    }

    pub fn draw<T>(&self, job: impl FnOnce() -> T) -> T {
        struct Restore(Option<Snapshot>);
        impl Drop for Restore {
            fn drop(&mut self) {
                if let Some(previous) = self.0.take() {
                    appearance::adopt(previous);
                }
            }
        }
        let _restore = Restore(Some(appearance::current()));
        appearance::adopt(self.0.clone());
        job()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use seeddesk_ui::appearance::{theme::readability, Accent};

    /// Verifies that accent-drawn Mutator roles follow that exact role so the window renders what
    /// readability checked, while identity colours (models, side queue, queue target) follow no
    /// accent.
    #[test]
    fn every_role_the_window_draws_in_an_accent_follows_it_and_identities_do_not() {
        let follows = readability::follows(&theme::Theme::original());
        for (path, role) in [
            ("mutator.plan.header_hover", Role::ActiveControl),
            ("mutator.transcript.answer_field_ring", Role::Accent),
            ("mutator.questions.choice_picked", Role::Selection),
            ("mutator.test_jobs.link", Role::Accent),
        ] {
            assert_eq!(
                follows.get(path).map(std::mem::discriminant),
                Some(std::mem::discriminant(&role)),
                "{path} follows {:?}, not {role:?}",
                follows.get(path)
            );
        }
        for path in [
            "mutator.models.codex",
            "mutator.models.claude",
            "mutator.models.cursor",
            "mutator.models.pi",
            "mutator.models.mixed",
            "mutator.models.daybreak_blue",
            "mutator.models.mythos",
            "mutator.sidebar.chat_side_queue",
            "mutator.sidebar.chat_high_priority",
            "mutator.test_jobs.feed_chat",
            "mutator.test_jobs.feed_merge_manager",
        ] {
            assert!(
                !follows.contains_key(path),
                "{path} follows {:?}",
                follows.get(path)
            );
        }
    }

    #[test]
    fn a_model_s_ring_takes_the_focus_colour_only_when_one_is_set() {
        let previous = appearance::current();
        let own = Color(12, 34, 56);
        appearance::adopt(Snapshot::default());
        assert_eq!(themed_focus_or(own), own);
        let mut chosen = Snapshot::default();
        chosen.preferences.accent = Accent::from_rgb([200, 40, 120]);
        appearance::adopt(chosen);
        let focus = theme::with(|theme| theme.accent.role(Role::Focus))
            .expect("a chosen accent sets the focus colour");
        assert_eq!(themed_focus_or(own), Color::from_theme(focus));
        appearance::adopt(previous);
    }
}
