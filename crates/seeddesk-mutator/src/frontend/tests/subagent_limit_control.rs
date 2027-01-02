//! The Subagents section of the Settings card a chat's header raises, painted
//! by the production renderer. Naming a directory in `SEEDDESK_APP_FRAME_DIR`
//! keeps every state these tests paint as a PNG to look at.

use super::render_performance::{synthetic_chats, synthetic_mutator_view};
use super::*;
use crate::frontend::headless::frames;

const WIDTH: u32 = 1400;
const HEIGHT: u32 = 640;

fn chat_on(model: AgentModel) -> (TempDir, Vec<ChatEntry>) {
    chat_answered_by(ChatAgent::chosen(model))
}

fn chat_answered_by(agent: ChatAgent) -> (TempDir, Vec<ChatEntry>) {
    let (directory, store) = test_chat_store();
    let mut chats = synthetic_chats(&store, 1);
    chats[0].chat.agent = agent;
    (directory, chats)
}

fn paint(chats: &[ChatEntry], menu: Option<(&ChatSettingsMenu, Option<usize>)>) -> Vec<u8> {
    let font = test_font();
    let frame = mutator_frame_layout(WIDTH, HEIGHT, 1.0).unwrap();
    let settings = SettingsPanel::default();
    let manager = MergeManagerModel::default();
    let merges = BTreeSet::new();
    let mut view = synthetic_mutator_view(chats, &settings, &manager, &merges);
    view.chat_settings_offered = true;
    view.chat_settings_menu =
        menu.map(|(menu, hovered)| (menu.clone(), hovered.map(ChatSettingsItem::SubagentLimit)));
    let mut pixels = vec![0_u8; frame.bytes];
    let mut canvas = Canvas::over(&mut pixels, frame.width, frame.height, 1.0);
    render_mutator(&mut canvas, WIDTH, HEIGHT, &font, &view);
    pixels
}

fn pixel(pixels: &[u8], x: i32, y: i32) -> Color {
    let index = (y * WIDTH as i32 + x) as usize * 4;
    Color(pixels[index + 2], pixels[index + 1], pixels[index])
}

fn count(pixels: &[u8], area: Area, color: Color) -> usize {
    (area.y..area.y + area.height)
        .flat_map(|y| (area.x..area.x + area.width).map(move |x| (x, y)))
        .filter(|&(x, y)| pixel(pixels, x, y) == color)
        .count()
}

fn control_area(chats: &[ChatEntry]) -> Area {
    header_settings_area(
        DEFAULT_SIDEBAR_WIDTH,
        WIDTH,
        false,
        chats[0].agent_is_running(),
        false,
        false,
        false,
    )
}

fn menu_under(chats: &[ChatEntry]) -> ChatSettingsMenu {
    let area = control_area(chats);
    ChatSettingsMenu {
        chats: vec![chats[0].identity().to_owned()],
        scroll: 0,
        pi_model_list: None,
        at: (area.x, area.y + area.height),
        subagent_choices: crate::subagent_limit_applies(chats[0].chat.agent),
        models: None,
        pressed: None,
        shown: ChatSettingsShown::of(&[&chats[0]]),
    }
}

fn card_and_chips(menu: &ChatSettingsMenu) -> (Area, Vec<(usize, Area)>) {
    let layout = chat_settings_menu_layout(menu, WIDTH, HEIGHT);
    (layout.card, layout.subagent_chips)
}

#[test]
fn the_card_marks_only_the_chosen_limit_under_an_outlined_control() {
    let (_directory, mut chats) = chat_on(AgentModel::CodexSol);
    let closed = paint(&chats, None);
    frames::keep(
        "codex-closed",
        &closed,
        WIDTH,
        header_height(DEFAULT_SIDEBAR_WIDTH, INITIAL_WIDTH) as u32,
    );
    let control = control_area(&chats);
    let middle = control.y + control.height / 2;
    assert_ne!(
        pixel(&closed, control.x, middle),
        pixel(&closed, control.x + 2, middle),
        "the control's edge is an outline around a fill of another colour"
    );

    let menu = menu_under(&chats);
    let (card, chips) = card_and_chips(&menu);
    assert!(
        card.y >= control.y + control.height,
        "the card hangs below the control that raised it"
    );
    assert_eq!(chips.len(), SUBAGENT_LIMIT_CHOICES.len());
    let chosen_fill = |pixels: &[u8], index: usize| {
        let area = chips.iter().find(|(choice, _)| *choice == index).unwrap().1;
        // A band at the chip's left end, clear of its rounded corners and
        // of its text.
        let inset = Area {
            x: area.x + 3,
            y: area.y + area.height / 2 - 1,
            width: 4,
            height: 2,
        };
        count(pixels, inset, pixel(pixels, inset.x, inset.y)) == 8
            && pixel(pixels, inset.x, inset.y)
                == themed(|palette| palette.overlays.chat_settings_chip_chosen)
    };
    let auto = paint(&chats, Some((&menu, None)));
    frames::keep("codex-open-auto", &auto, WIDTH, HEIGHT);
    let filled = (0..SUBAGENT_LIMIT_CHOICES.len())
        .filter(|&index| chosen_fill(&auto, index))
        .collect::<Vec<_>>();
    assert_eq!(filled, [0], "a chat with no limit chosen has Auto chosen");

    let twenty = SUBAGENT_LIMIT_CHOICES
        .iter()
        .position(|limit| *limit == Some(20))
        .unwrap();
    chats[0].chat.subagent_limit.limit = Some(20);
    // The window lays the card out again from the chat every frame.
    let menu = menu_under(&chats);
    let chosen = paint(&chats, Some((&menu, Some(1))));
    frames::keep("codex-open-20", &chosen, WIDTH, HEIGHT);
    let filled = (0..SUBAGENT_LIMIT_CHOICES.len())
        .filter(|&index| chosen_fill(&chosen, index))
        .collect::<Vec<_>>();
    assert_eq!(filled, [twenty], "only the chosen limit's chip is filled");
}

#[test]
fn a_claude_chat_names_its_default_and_an_applied_change_shows_in_amber() {
    let (_directory, mut chats) = chat_on(AgentModel::ClaudeOpus);
    assert!(crate::subagent_limit_applies(chats[0].chat.agent));
    let menu = menu_under(&chats);
    let open = paint(&chats, Some((&menu, Some(0))));
    frames::keep("claude-open", &open, WIDTH, HEIGHT);
    assert_eq!(
        subagent_limit_auto_caption(ChatAgent::chosen(AgentModel::ClaudeOpus)),
        "Claude's default, 20"
    );

    let (quiet_card, _) = card_and_chips(&menu);

    // A change being applied keeps the agent running, so Stop comes into the
    // header and the control moves; the window hangs the card from where the
    // control stands now, as `menu_under` does here.
    chats[0].chat.subagent_limit.limit = Some(5);
    chats[0].chat.subagent_limit_pending = true;
    let menu = menu_under(&chats);
    let applying = paint(&chats, Some((&menu, None)));
    frames::keep("claude-applying", &applying, WIDTH, HEIGHT);
    let (card, _) = card_and_chips(&menu);
    assert_eq!(
        card.x,
        control_area(&chats)
            .x
            .min(WIDTH as i32 - CHAT_MENU_MARGIN - card.width)
    );
    assert!(
        count(
            &applying,
            control_area(&chats),
            subagent_limit_pending_text_color()
        ) > 0,
        "the header's name is amber while the change is applied"
    );
    assert!(
        count(&applying, card, subagent_limit_pending_text_color()) > 0,
        "the card's note is amber while the change is applied"
    );
    assert_eq!(
        count(&open, quiet_card, subagent_limit_pending_text_color()),
        0,
        "nothing on the card is amber while nothing is being applied"
    );
}

#[test]
fn a_mixed_chat_offers_the_card_with_its_chosen_limit() {
    let (_directory, mut chats) = chat_answered_by(ChatAgent::Mixed);
    assert!(crate::subagent_limit_applies(chats[0].chat.agent));
    chats[0].chat.subagent_limit.limit = Some(5);
    let menu = menu_under(&chats);
    let open = paint(&chats, Some((&menu, None)));
    frames::keep("mixed-open", &open, WIDTH, HEIGHT);
    let (card, chips) = card_and_chips(&menu);
    let five = SUBAGENT_LIMIT_CHOICES
        .iter()
        .position(|limit| *limit == Some(5))
        .unwrap();
    let chip = chips.iter().find(|(choice, _)| *choice == five).unwrap().1;
    assert_eq!(
        pixel(&open, chip.x + 4, chip.y + chip.height / 2),
        themed(|palette| palette.overlays.chat_settings_chip_chosen),
        "the card is painted for a mixed chat, with its chosen limit filled in"
    );
    assert_eq!(
        count(&open, card, subagent_limit_pending_text_color()),
        0,
        "a mixed chat never has a change being applied"
    );
}
