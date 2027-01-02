use crate::blend_shape;
use crate::bubble_block_drop;
use crate::bubble_left;
use crate::character_advance;
use crate::chat_background_tasks_block;
use crate::chat_badge_accent_color;
use crate::chat_badge_box;
use crate::chat_has_withdrawable_queued_proposal;
use crate::circle_distance;
use crate::conversation_top;
use crate::draw_centered_text;
use crate::draw_chat_badge;
use crate::draw_chevron;
use crate::draw_picture_thumbnail;
use crate::draw_scrollbar;
use crate::draw_text;
use crate::draw_text_right_aligned;
use crate::fill;
use crate::fill_rect;
use crate::fill_selection;
use crate::fit_text_forms;
use crate::fit_text_prefix;
use crate::fitted_size;
use crate::hover_card_heading_height;
use crate::hover_card_line_height;
use crate::hover_card_text_size;
use crate::layout_transcript;
use crate::local_civil_time;
use crate::localization::{format_message, plural_message, text};
use crate::manager_event_timestamp;
use crate::markdown;
use crate::message_label_size;
use crate::message_speaker_label;
use crate::message_time_label;
use crate::mix_color;
use crate::mutator_theme;
use crate::notice_height_for_lines;
use crate::notice_lines;
use crate::now_unix_ms;
use crate::prepared_account_offers;
use crate::proposal_stages_by_chat;
use crate::read_manager_log;
use crate::remaining_merges_label;
use crate::render_changed_files;
use crate::render_conversation;
use crate::repair_decision_path_count;
use crate::rounded_rect;
use crate::rounded_rect_clipped;
use crate::running_gate_label;
use crate::scrollbar_width;
use crate::segment_distance;
use crate::storage_bytes_label;
use crate::text_width;
use crate::tint_rounded_area;
use crate::triangle_distance;
use crate::turn_takes_a_message;
use crate::ui::skins::{self, looks};
use crate::usage_time_lines;
use crate::usage_time_text;
use crate::veil_rect;
use crate::window_background_color;
use crate::workspace_line_with_vm;
use crate::wrap_text;
use crate::AgentModel;
use crate::Area;
use crate::AttentionSilence;
use crate::Backend;
use crate::BackgroundTasksBlock;
use crate::BackupStatus;
use crate::CandidateAction;
use crate::Canvas;
use crate::ChangedFile;
use crate::Chat;
use crate::ChatAgent;
use crate::ChatEntry;
use crate::ChatMergeIndicator;
use crate::ChatSpend;
use crate::ChatStatus;
use crate::ChatTemplate;
use crate::CivilTime;
use crate::CodeCopyView;
use crate::CodeHit;
use crate::Color;
use crate::DiagnosticConsentWire;
use crate::FindControl;
use crate::FindView;
use crate::FlakeCheckStanding;
use crate::FlakeGateRunWire;
use crate::FlakeGateWire;
use crate::FlakeSignOffRequest;
use crate::FlakeSignOffScope;
use crate::Font;
use crate::GateEstimate;
use crate::GateEta;
use crate::ManagerDetailBuilder;
use crate::ManagerEntry;
use crate::ManagerEntryDetail;
use crate::ManagerEntryKind;
use crate::ManagerOutcome;
use crate::ManagerSegment;
use crate::MergeManagerModel;
use crate::MergeSource;
use crate::MessageBlock;
use crate::MutatorTheme;
use crate::NewAppField;
use crate::NewAppForm;
use crate::PickerChoice;
use crate::PickerGrid;
use crate::PointerPress;
use crate::PreparedChatConsentWire;
use crate::PreparedControl;
use crate::PressPlace;
use crate::ProviderActivityBlockKey;
use crate::RepeatPlace;
use crate::RepeatSchedule;
use crate::ScrollBand;
use crate::Scrollbar;
use crate::SettingsPage;
use crate::SettingsPanel;
use crate::SharedLiveness;
use crate::SoakConsentWire;
use crate::StoppableValidation;
use crate::Thumbnail;
use crate::TranscriptEnd;
use crate::TranscriptInlayKey;
use crate::UsageRow;
use crate::UsageTimeLine;
use crate::VmControlView;
use crate::VmScreenPanel;
use crate::WorkspaceSpaceWarning;
use crate::CHANGED_FILES_FIRST_ROW_LINE;
use crate::CHANGED_FILES_PADDING;
use crate::HEADER_ACTION_RIGHT;
use crate::HEADER_CONTROL_GAP;
use crate::HOVER_CARD_PADDING;
use crate::MESSAGE_LABEL_GAP;
use crate::NOTICE_BOTTOM_GAP;
use crate::NOTICE_HORIZONTAL_INSET;
use crate::NOTICE_VERTICAL_PADDING;
use crate::WINDOW_CONTROL_GAP;
use crate::WINDOW_CONTROL_SIZE;
use crate::{ManagerDetailMode, ManagerDetailScroll};
use anyhow::{Context, Result};
use seeddesk_core::{
    build_identity::build_id,
    model::{Point as WidgetPoint, Rect as WidgetRect},
    widget_inspection::{
        validate_widget_payload, WidgetInspectionPayload, WidgetNode, WidgetRegion, WidgetSource,
        WidgetSourcePurpose, MAX_WIDGET_LABEL_CHARS,
    },
};
use seeddesk_ui::appearance::skin::{Look, State};
use seeddesk_ui::text_edit::{
    byte_offset_at_x, text_field_command, wrap_offsets, Editor, LineSelection, TextFieldCommand,
    TextFieldKey, TextFieldModifiers, TextPosition,
};
use seeddesk_workflow::gate_slots::{
    DEFAULT_TEST_WORKER_CPU_TARGET_PERCENT, MAX_TEST_WORKER_CPU_TARGET_PERCENT,
    MIN_TEST_WORKER_CPU_TARGET_PERCENT,
};
use seeddesk_workflow::live_gate::GateJobCounts;
use seeddesk_workflow::merge_manager_protocol::{ManagerPhase, ManagerSnapshot};
use smithay_client_toolkit::seat::keyboard::{KeyEvent, Keysym, Modifiers};
use std::{collections::BTreeSet, mem, ops::Range, time::Duration};

mod chat_search;
mod dialogs;
mod flake_hunt;
mod header;
mod inspection;
mod manager;
mod model;
mod overlays;
pub(crate) mod panels_localization;
mod panes;
mod plan_card;
mod plan_view;
pub(crate) mod quarantine;
mod release_gate;
mod security_models;
mod settings;
mod sidebar;
mod status;
mod targets;
mod test_jobs;
mod wishlist;

pub(crate) use chat_search::*;
pub(crate) use dialogs::*;
pub(crate) use flake_hunt::*;
pub(crate) use header::*;
pub(crate) use inspection::*;
pub(crate) use manager::*;
pub(crate) use model::*;
pub(crate) use overlays::*;
pub(crate) use panes::*;
pub(crate) use plan_card::*;
pub(crate) use plan_view::*;
pub(crate) use quarantine::*;
pub(crate) use release_gate::*;
pub(crate) use security_models::*;
pub(crate) use settings::*;
pub(crate) use sidebar::*;
pub(crate) use status::*;
pub(crate) use targets::*;
pub(crate) use test_jobs::*;
pub(crate) use wishlist::*;

/// Paint a skinned button and center its single-line label at `baseline`.
#[allow(clippy::too_many_arguments)]
pub(in crate::ui::view) fn draw_skinned_button(
    canvas: &mut Canvas<'_>,
    font: &Font,
    area: Area,
    look: &Look,
    state: State,
    baseline: i32,
    label: &str,
    size: f32,
    color: Color,
) {
    skins::on(canvas).button(area, look, state);
    draw_centered_text(
        canvas,
        font,
        area.x + area.width / 2,
        baseline,
        label,
        size,
        color,
    );
}

/// Fit `text` to `max_width` with `fit_text_prefix` and draw it at `(x, y)`.
#[allow(clippy::too_many_arguments)]
pub(in crate::ui::view) fn draw_fitted_text(
    canvas: &mut Canvas<'_>,
    font: &Font,
    x: i32,
    y: i32,
    text: &str,
    max_width: i32,
    size: f32,
    color: Color,
) {
    let fitted = fit_text_prefix(font, text, max_width, size);
    draw_text(canvas, font, x, y, &fitted, size, color);
}

pub(crate) fn render_mutator(
    canvas: &mut Canvas<'_>,
    width: u32,
    height: u32,
    font: &Font,
    view: &MutatorView,
) {
    fill(canvas, window_background_color());
    let pixel_width = i32::try_from(width).unwrap_or(i32::MAX);
    let pixel_height = i32::try_from(height).unwrap_or(i32::MAX);
    render_sidebar(canvas, pixel_height, font, view);
    let header = |canvas: &mut Canvas<'_>| {
        render_header(canvas, pixel_width, font, view);
        if let Some(notice) = view.notice {
            render_notice(canvas, view.sidebar_width, pixel_width, font, notice);
        }
    };
    if let Some(layout) = view.content_viewport {
        canvas.clipped(layout.viewport, |canvas| {
            canvas.translated(layout.origin, header)
        });
    } else if let Some(layout) = view.question_viewport.filter(|layout| layout.extra > 0) {
        canvas.clipped(layout.viewport, |canvas| {
            canvas.translated(layout.origin, header)
        });
    } else {
        header(canvas);
    }
    let content = |canvas: &mut Canvas<'_>| {
        let pixel_height = view
            .content_viewport
            .map_or(pixel_height, |layout| layout.page_height + layout.origin);
        let height = pixel_height as u32;
        let content_top = conversation_top(font, view.notice, view.sidebar_width, pixel_width)
            + view.content_viewport.map_or(0, |layout| layout.origin);
        // The open Quarantine chat's card takes its band off the top of the
        // conversation, under the notice band, before anything else is laid
        // out there.
        let content_top = match &view.quarantine_card {
            Some((card, hover)) => {
                render_quarantine_card(canvas, font, card, *hover);
                content_top + card.band
            }
            None => content_top,
        };
        if let Some((panel, hovered)) = view.chat_search {
            render_chat_search(
                canvas,
                (
                    view.content_viewport.map_or(width, |layout| {
                        (layout.viewport.x + layout.viewport.width).max(1) as u32
                    }),
                    height,
                ),
                font,
                view.sidebar_width,
                content_top,
                panel,
                ChatSearchChrome {
                    caret_visible: view.caret_visible && view.focused,
                    hovered,
                    now_unix_ms: view.now_unix_ms,
                },
            );
        } else if let Some(layout) = view.flake_hunt {
            render_flake_hunt(canvas, width, font, view.sidebar_width, content_top, layout);
        } else if let Some((layout, hovered)) = view.release_gate {
            render_release_gate(
                canvas,
                (width, height),
                font,
                view.sidebar_width,
                content_top,
                layout,
                hovered,
            );
        } else if let Some((panel, layout)) = view.test_jobs {
            render_test_jobs(
                canvas,
                (width, height),
                font,
                view.sidebar_width,
                content_top,
                panel,
                layout,
            );
        } else if let Some(panel) = view.wishlist {
            render_wishlist(
                canvas,
                (width, height),
                font,
                view.sidebar_width,
                content_top,
                panel,
                WishlistChrome {
                    focused: view.focused,
                    caret_visible: view.caret_visible,
                    hovered_menu_item: view.wishlist_menu_item,
                },
            );
        } else if let Some(multi) = view
            .multi
            .as_ref()
            .filter(|_| !view.manager_open && !view.settings_open)
        {
            render_chat_panes(
                canvas,
                pixel_width,
                pixel_height,
                font,
                view,
                multi,
                view.caret_visible
                    && view.rename.is_none()
                    && view.new_app.is_none()
                    && view.review_pr.is_none()
                    && view.keep_going_dialog.is_none()
                    && view.template_dialog.is_none(),
            );
        } else {
            match (
                view.manager_open,
                view.settings_open,
                view.active_chat.map(|index| &view.chats[index]),
            ) {
                (true, _, _) => {
                    render_merge_manager(canvas, pixel_width, pixel_height, font, view, content_top)
                }
                (false, true, _) => {
                    render_settings(canvas, pixel_width, pixel_height, font, view, content_top)
                }
                (false, false, Some(entry)) => {
                    let suggestion = entry.offered_prompt_suggestion().map(|suggestion| {
                        crate::prompt_suggestion_placeholder(
                            font,
                            suggestion,
                            view.sidebar_width,
                            pixel_width,
                        )
                    });
                    // A suggestion fills the empty field's placeholder, overridden by an active
                    // question card so the field indicates it writes the card's answer.
                    let placeholder = view
                        .question_field
                        .as_ref()
                        .map(|field| field.placeholder.to_owned())
                        .or(suggestion)
                        .unwrap_or_else(|| {
                            match entry.chat.agent {
                                // A mixed chat has no single recipient so its placeholder describes
                                // sending, except while a model is answering in a turn that accepts
                                // messages, when it targets that voice.
                                ChatAgent::Mixed => match entry
                                    .chat
                                    .voice
                                    .filter(|_| turn_takes_a_message(&entry.chat.status))
                                {
                                    Some(model) => format_message(
                                        "placeholder.model",
                                        &[("model", &model.full_label())],
                                    ),
                                    None => text("placeholder.mixed").to_owned(),
                                },
                                // A chat whose window is not running takes a
                                // message too: sending it starts the window
                                // again, as the header says.
                                agent => format_message(
                                    "placeholder.agent",
                                    &[("agent", agent.label_for_addressing())],
                                ),
                            }
                        });
                    render_conversation(
                        canvas,
                        view.sidebar_width,
                        pixel_width,
                        pixel_height,
                        font,
                        &entry.chat,
                        view.question_field
                            .as_ref()
                            .map(|field| (field.draft, field.dock)),
                        view.dragged_field_rows,
                        view.question_viewport,
                        &entry.shared.questions,
                        &placeholder,
                        content_top,
                        view.focused,
                        // While a rename or a New App form is typed, that field holds
                        // the one caret; the message field keeps its draft but not
                        // the caret.
                        view.caret_visible
                            && view.rename.is_none()
                            && view.new_app.is_none()
                            && view.review_pr.is_none()
                            && view.keep_going_dialog.is_none()
                            && view.find.is_none()
                            && view.template_dialog.is_none(),
                        view.thinking_step,
                        chat_background_tasks_block(entry),
                        view.handover_offered,
                        &crate::handover_models(
                            &view.settings.enabled_providers,
                            view.security_offer,
                            entry.chat.holds_the_turn(),
                        ),
                        view.hovered_transcript_jump,
                        view.hovered_transcript_mark,
                        view.hovered_transcript_inlay,
                        view.code_copy,
                        view.find,
                        &prepared_account_offers(&entry.chat, &view.settings.accounts),
                        view.plan_card,
                    );
                }
                (false, false, None) => render_empty_state(
                    canvas,
                    view.sidebar_width,
                    pixel_width,
                    pixel_height,
                    font,
                    content_top,
                    !view.settings.enabled_providers.is_empty(),
                ),
            }
        }
    };
    if let Some(layout) = view.content_viewport {
        canvas.clipped(layout.viewport, content);
        draw_scrollbar(canvas, layout.scrollbar);
    } else {
        content(canvas);
    }
    if let Some(highlighted) = view.picker {
        render_picker(
            canvas,
            view.sidebar_width,
            width,
            height,
            font,
            highlighted,
            &view.settings.enabled_providers,
            view.security_offer,
            view.duplicating,
            view.fleet_picker,
            view.flake_hunt_picker,
            view.new_app,
            view.new_app_location_hover,
            view.caret_visible,
            view.picker_pi_model.as_ref(),
            view.pi_model_list_hovered,
        );
    }
    if let Some(review) = &view.review_pr {
        render_review_pr(
            canvas,
            font,
            review.dialog,
            &review.layout,
            width,
            height,
            review.running,
            view.caret_visible && view.focused,
            review.hovered_item,
        );
    }
    if let Some(dialog) = view.template_dialog {
        render_template_dialog(
            canvas,
            view.sidebar_width,
            width,
            height,
            font,
            dialog,
            view.caret_visible,
        );
    }
    if let Some((dialog, layout)) = &view.keep_going_dialog {
        render_keep_going_dialog(
            canvas,
            font,
            dialog,
            layout,
            width,
            height,
            view.caret_visible && view.focused,
        );
    }
    if let Some((panel, hovered)) = view.changed_files {
        render_changed_files(
            canvas,
            view.sidebar_width,
            width,
            height,
            font,
            panel,
            hovered,
        );
    }
    // The Flake Gate panel stands where the changed-file card does, over the
    // conversation and under every trusted card: the sign-off card it raises
    // is one of those, and a press must reach whatever is on top.
    if let Some((panel, gate, hovered)) = view.flake_gate {
        render_flake_gate(
            canvas,
            view.sidebar_width,
            width,
            height,
            font,
            gate,
            panel,
            hovered,
        );
    }
    if let Some(paint) = view.plan_view {
        render_plan_view(canvas, font, view.sidebar_width, width, height, paint);
    }
    // A narrow header's open panel stands over the conversation and the
    // panels in its column, and under every card and menu, moved with the
    // header wherever the header itself scrolls.
    if view.header_panel {
        let panel = |canvas: &mut Canvas<'_>| render_header_panel(canvas, pixel_width, font, view);
        let scrolled = view
            .content_viewport
            .map(|layout| (layout.origin, layout.viewport))
            .or_else(|| {
                view.question_viewport
                    .filter(|layout| layout.extra > 0)
                    .map(|layout| (layout.origin, layout.viewport))
            });
        match scrolled {
            // Below the scrolled band's top edge, over the band and whatever
            // stands under it.
            Some((origin, band)) => canvas.clipped(
                Area {
                    height: (pixel_height - band.y).max(0),
                    ..band
                },
                |canvas| canvas.translated(origin, panel),
            ),
            None => panel(canvas),
        }
    }
    if let Some(viewer) = view.picture_viewer {
        render_picture_viewer(canvas, view.sidebar_width, width, height, font, viewer);
    }
    if let Some(drag) = &view.chat_link_drag {
        render_chat_link_drag(canvas, pixel_width, pixel_height, font, drag);
    }
    // Hovered usage-row card renders above the conversation and non-trusted cards to reflect the
    // current pointer, and is withheld under any standing menu or trusted card.
    if let Some((index, row)) = view
        .hovered_usage_row
        .and_then(|index| view.usage.get(index).map(|row| (index, row)))
    {
        let lines = usage_time_lines(row);
        let account_facts = usage_card_account_facts(row, view.now_unix_ms);
        let row_area = usage_row_area_for_rows(
            usage_panel_area_for_rows(
                view.sidebar_width,
                height,
                view.usage.len(),
                view.maintainer_mode,
            ),
            index,
            view.usage.len(),
        );
        if !lines.is_empty() {
            render_usage_hover_card(
                canvas,
                view.sidebar_width,
                width,
                height,
                font,
                row_area,
                &lines,
                row.stale.as_deref(),
                account_facts.as_deref(),
            );
        }
    }
    // The card of the chat row the pointer rests on stands beside the
    // sidebar like the usage card, and under every menu and trusted card,
    // none of which a resting pointer may cover.
    if let Some((index, row)) = view.chat_row_card {
        render_chat_row_card(canvas, font, width, height, view, index, row);
    }
    // The chat-row menu stands over everything it was opened from and shades
    // none of it: a menu is read against the row it belongs to.
    if let Some((menu, hovered)) = view.chat_menu {
        render_chat_menu(canvas, width, height, font, menu, hovered);
    }
    // A picture's menu stands over the picture it was opened on, the
    // complete-picture card included, exactly as the chat-row menu does.
    if let Some((menu, hovered)) = view.picture_menu {
        render_picture_menu(canvas, width, height, font, menu, hovered);
    }
    if let Some((menu, hovered)) = view.handover_menu {
        render_handover_menu(canvas, width, height, font, menu, hovered);
    }
    if let Some((menu, hovered)) = view.text_menu {
        render_text_menu(canvas, width, height, font, menu, hovered);
    }
    if let Some((menu, hovered)) = view.usage_menu {
        render_usage_menu(canvas, width, height, font, menu, hovered);
    }
    if let Some((menu, hovered)) = &view.chat_settings_menu {
        render_chat_settings_menu(
            canvas,
            width,
            height,
            font,
            menu,
            *hovered,
            view.pi_model_list_hovered,
        );
    }
    if let Some((menu, hovered)) = view.account_menu {
        render_account_menu(canvas, width, height, font, menu, hovered);
    }
    // The window question shades the whole window, the sidebar included: the
    // row or Settings card it is about is there, and a card that left it live
    // would offer the very control the question is waiting on. It is drawn
    // under the trusted cards because a press reaches whatever is on top, and
    // routing asks them first for the same reason.
    if let Some(question) = view.window_question {
        render_archive_confirmation(canvas, width, height, font, question);
    }
    if let Some(state) = view
        .window_control
        .filter(|state| view.window_control_open || state.pending.is_some())
    {
        render_window_control(
            canvas,
            width,
            height,
            font,
            state,
            view.window_control_presented,
        );
    }
    // At most one of the diagnostic, soak, sign-off and Prepare-chat cards is
    // in the view: the frontend selects the one that routing also answers.
    if let Some(consent) = view.diagnostic_consent {
        render_diagnostic_consent(
            canvas,
            width,
            height,
            font,
            consent,
            view.diagnostic_consent_presented,
        );
    }
    if let Some(consent) = view.soak_consent {
        render_soak_consent(
            canvas,
            width,
            height,
            font,
            consent,
            view.soak_consent_presented,
        );
    }
    if let Some(request) = view.flake_sign_off {
        render_flake_sign_off(
            canvas,
            width,
            height,
            font,
            request,
            view.flake_sign_off_presented,
            view.flake_sign_off_scroll,
        );
    }
    if let Some(consent) = view.prepared_chat_consent {
        render_prepared_chat_consent(
            canvas,
            view.sidebar_width,
            width,
            height,
            font,
            consent,
            view.prepared_chat_consent_presentation,
            view.prepared_chat_body_scroll,
        );
    }
    // Window controls and the attention badge render last above everything, including modal
    // title-bar shades, so controls stay clickable and waiting-for-human alerts stay visible.
    if let Some(sign) = view.attention {
        render_attention_badge(
            canvas,
            font,
            pixel_width,
            view.hovered_attention,
            sign,
            view.waiting_count,
        );
    }
    render_window_controls(canvas, pixel_width, view);
    if let Some(button) = view.hovered_button {
        tint_rounded_area(canvas, button.area, button.radius, button.clip);
    }
    let candidate_anchor = upper_screen_area(
        header_action_area(view.sidebar_width, width),
        view.content_viewport,
        view.question_viewport,
    );
    if let Some(reason) = view.blocked_try_tooltip {
        render_blocked_try_tooltip(candidate_anchor, canvas, width, height, font, reason);
    }
    if view.build_preview_tooltip {
        render_build_preview_tooltip(candidate_anchor, canvas, width, height, font);
    }
    if let Some(detail) = view.restart_tooltip {
        render_restart_tooltip(
            canvas,
            view.sidebar_width,
            width,
            height,
            font,
            detail,
            view.restart_control
                .map_or(text("Restart SeedDesk"), RestartControlState::label),
        );
    }
    if let Some(detail) = view.candidate_advisory_details {
        render_candidate_advisory_card(candidate_anchor, canvas, width, height, font, detail);
    }
}
