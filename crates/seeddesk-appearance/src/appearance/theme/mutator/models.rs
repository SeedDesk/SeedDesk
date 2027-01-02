//! The accents that tell the agent models a chat runs on apart, wherever the
//! window names one.

use super::super::readability::{Distinct, PairGroup, Status};
use super::super::Color;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelPalette {
    /// The accent of a chat answered by several models, which belongs to none
    /// of them.
    pub mixed: Color,
    pub codex: Color,
    pub claude: Color,
    /// The accent retained for existing themes and retired Cursor chat records.
    pub cursor: Color,
    pub gemini: Color,
    /// The accent of a chat answered by Pi on the person's own
    /// OpenAI-compatible endpoint.
    #[serde(default = "default_pi")]
    pub pi: Color,
    /// What marks Daybreak Blue: the badge on an account with confirmed
    /// Blue access, and a Blue model's picker tile and chat card line.
    pub daybreak_blue: Color,
    /// What marks Mythos, as `daybreak_blue` marks Daybreak Blue: the badge
    /// on an account with confirmed access, and a Mythos model's picker tile
    /// and chat card line.
    pub mythos: Color,
}

impl ModelPalette {
    pub const ORIGINAL: Self = Self {
        mixed: Color::rgb(179, 157, 255),
        codex: Color::rgb(112, 199, 168),
        claude: Color::rgb(239, 145, 109),
        cursor: Color::rgb(113, 170, 255),
        gemini: Color::rgb(233, 196, 106),
        pi: Color::rgb(180, 215, 90),
        daybreak_blue: Color::rgb(111, 207, 255),
        mythos: Color::rgb(255, 159, 198),
    };
}

fn default_pi() -> Color {
    Color::rgb(180, 215, 90)
}

const PROVIDERS: &[&str] = &[
    "mutator.models.codex",
    "mutator.models.claude",
    "mutator.models.cursor",
    "mutator.models.gemini",
    "mutator.models.pi",
];

const ALL_MODELS: &[&str] = &[
    "mutator.models.mixed",
    "mutator.models.codex",
    "mutator.models.claude",
    "mutator.models.cursor",
    "mutator.models.gemini",
    "mutator.models.pi",
];

pub(in crate::appearance::theme) const PAIR_GROUPS: &[PairGroup] = &[
    // The model on a chat's sidebar row, in a pane's title strip, as the
    // speaker's name over an answer, on a prepared opening's model lines, and
    // on the Settings pages.
    PairGroup::text(
        ALL_MODELS,
        &[
            "mutator.sidebar.row_fill",
            "mutator.sidebar.row_selected",
            "mutator.sidebar.row_carried",
            "mutator.window.pane_title_fill",
            "mutator.window.pane_title_hover",
            "mutator.window.background",
            "mutator.window.pane_fill",
        ],
    ),
    // A provider's name in the usage panel.
    PairGroup::text(PROVIDERS, &["mutator.sidebar.background"]),
    // A handover tile's backend dot, and the ring round the turn holder's tile.
    PairGroup::mark(
        PROVIDERS,
        &[
            "mutator.transcript.handover_tile",
            "mutator.transcript.handover_holder_tile",
            "mutator.transcript.message_field_band",
        ],
    ),
    // The ring round the picker's highlighted tile.
    PairGroup::mark(ALL_MODELS, &["mutator.card.fill"]),
    // The Daybreak Blue and Mythos badges and their words: beside an
    // account's name in the usage panel and on Settings, on a picker tile at
    // rest and highlighted, and on a chat's card.
    PairGroup::text(
        &["mutator.models.daybreak_blue", "mutator.models.mythos"],
        &[
            "mutator.sidebar.background",
            "mutator.window.background",
            "mutator.window.pane_fill",
            "mutator.dialogs.picker_tile",
            "mutator.dialogs.picker_tile_highlight",
            "mutator.menu.fill",
        ],
    ),
];

pub(in crate::appearance::theme) const STATUS: &[Status] = &[];

/// The models' colours, which tell them apart where nothing else does: the
/// backends' dots side by side on the picker's Mixed tile and a handover
/// tile.
pub(in crate::appearance::theme) const DISTINCT: &[Distinct] = &[Distinct {
    meaning: "the agent models",
    roles: &[
        "mutator.models.mixed",
        "mutator.models.codex",
        "mutator.models.claude",
        "mutator.models.cursor",
        "mutator.models.gemini",
        "mutator.models.pi",
    ],
}];
