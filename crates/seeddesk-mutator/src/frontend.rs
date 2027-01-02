use crate::a_field_holds_the_caret;
use crate::accept_unexpected_repair_decision;
use crate::account_being_renamed;
use crate::account_code_area;
use crate::account_menu_layout;
use crate::account_menu_press;
use crate::account_menu_target;
use crate::account_name_area;
use crate::account_name_text_size;
use crate::agent_is_only_starting_up;
use crate::agent_is_running_for_state;
use crate::agent_is_working;
use crate::approve_dependency_release;
use crate::archive_concerns;
use crate::archive_confirmation_layout;
use crate::archive_confirmation_press;
use crate::archive_menu_item;
use crate::archive_toggle_area;
use crate::archive_view_toggle_area;
use crate::archive_workspace_filter_area;
use crate::archive_workspace_filter_band;
use crate::arrows_walk_the_message_history;
use crate::attention_events;
use crate::attention_press_area;
use crate::attention_sign_shown;
use crate::attention_snapshot;
use crate::attention_snapshot_published;
use crate::authoritative_gate_status_text;
use crate::background_tasks_stop_area;
use crate::backup_layout;
use crate::best_worktree_storage_location;
use crate::bounded_chat_control_text;
use crate::brief_publication_problem;
use crate::bubble_block_drop;
use crate::bubble_left;
use crate::bubble_text_inset;
use crate::call;
use crate::candidate_advisory_card_layout;
use crate::candidate_advisory_target;
use crate::candidate_control_target;
use crate::caret_is_visible;
use crate::changed_files_drawn_lines;
use crate::changed_files_layout;
use crate::changed_files_line_at;
use crate::changed_files_line_text;
use crate::changed_files_position_at;
use crate::chat_background_tasks_block;
use crate::chat_badge_size;
use crate::chat_change_is_running;
use crate::chat_drop_row;
use crate::chat_group_menu_item;
use crate::chat_group_to_join;
use crate::chat_has_conflict;
use crate::chat_has_pending_manager_work;
use crate::chat_host_round_trip;
use crate::chat_host_snapshot_is_safe_to_retire;
use crate::chat_host_wire_fingerprint;
use crate::chat_identity_in_proposal;
use crate::chat_list_row_top;
use crate::chat_list_scrollbar;
use crate::chat_list_top;
use crate::chat_menu_items;
use crate::chat_menu_layout;
use crate::chat_menu_lengths_wanted;
use crate::chat_menu_press;
use crate::chat_menu_rows_diagnostic;
use crate::chat_menu_target;
use crate::chat_pane_band;
use crate::chat_pane_grid;
use crate::chat_pane_layout;
use crate::chat_repair_awaits_person;
use crate::chat_revision_is_reported;
use crate::chat_revision_was_accepted;
use crate::chat_row_button_area;
use crate::chat_row_button_band;
use crate::chat_row_click_renames;
use crate::chat_row_height;
use crate::chat_selection_after_press;
use crate::chat_selection_changes_view;
use crate::chat_status_from_wire;
use crate::chat_title_text;
use crate::chat_title_text_size;
use crate::chat_worktree_leaf_identity;
use crate::chats_attention_states;
use crate::chats_wanting_attention;
use crate::checkout_git_stdout;
use crate::child_chat_menu_items;
use crate::clamped_sidebar_first_visible;
use crate::closed_up_chat_count;
use crate::closed_up_scroll;
use crate::coalesced_repeat_start;
use crate::code_copy_control;
use crate::collapse_control_runs;
use crate::command_failure;
use crate::conversation_top;
use crate::convert_chat_picture_to_png;
use crate::current_seeddesk_session;
use crate::decline_dependency_landing;
use crate::decode_png;
use crate::diagnostic_consent_key_target;
use crate::diagnostic_consent_layout;
use crate::diagnostic_detail;
use crate::diagnostic_line;
use crate::diagnostic_paste_stopped;
use crate::diagnostic_usage_polling;
use crate::displayed_candidate_action;
use crate::dragged_message_field_rows;
use crate::dragged_row_top;
use crate::dragged_sidebar_width;
use crate::duplicate_chat_attachments;
use crate::duplicate_chat_attachments_for_messages;
use crate::elapsed_milliseconds;
use crate::end_merge_repair_attempt;
use crate::ensure_mixed_history_attachment;
use crate::escape_outcome;
use crate::events::mpsc::{self, Receiver, Sender, SyncSender, TryRecvError, TrySendError};
use crate::expire_awaited_chats;
use crate::find_bar_layout;
use crate::find_text_size;
use crate::flake_gate_layout;
use crate::flake_gate_required_color;
use crate::flake_gate_required_status_text;
use crate::flake_gate_rows;
use crate::flake_gate_status_text;
use crate::flake_gate_target;
use crate::flake_sign_off_key_target;
use crate::flake_sign_off_layout;
use crate::flake_sign_off_target;
use crate::frame_rows;
use crate::gate_elapsed_label;
use crate::generated_host_command_item_prefix;
use crate::grouped_chat_order;
use crate::handover_layout;
use crate::handover_menu_layout;
use crate::handover_menu_press;
use crate::handover_menu_target;
use crate::handover_target;
use crate::header_action_area;
use crate::header_candidate_advisory_area;
use crate::header_changes_area;
use crate::header_controls_space;
use crate::header_height;
use crate::header_point_area;
use crate::header_point_source;
use crate::header_restart_area;
use crate::header_restart_source;
use crate::header_status_line_area;
use crate::header_stop_area;
use crate::header_vm_area;
use crate::header_watch_vm_area;
use crate::header_worktree_path_area;
use crate::header_worktree_path_text_area;
use crate::hosted_chat_status_text;
use crate::in_listed_order;
use crate::inlay_area;
use crate::is_chat_identity;
use crate::is_video_attachment_leaf;
use crate::kept_message_field_rows;
use crate::key_repeat_place;
use crate::key_repeats;
use crate::laid_out_code;
use crate::landed_chat_identities;
use crate::layout_transcript;
use crate::listed_chat_positions;
use crate::manager_back_area;
use crate::manager_decision_layout;
use crate::manager_dependency_approve_label;
use crate::manager_dependency_decline_label;
use crate::manager_dependency_draft_text;
use crate::manager_dependency_layout_from;
use crate::manager_detail_layout;
use crate::manager_entry_identity;
use crate::manager_entry_text;
use crate::manager_event_row_height;
use crate::manager_list_layout;
use crate::manager_stop_label;
use crate::manager_stop_layout;
use crate::markdown;
use crate::merge_manager_button_area;
use crate::merge_manager_executable;
use crate::merge_repair_concluded;
use crate::merge_repair_phase;
use crate::message_advance;
use crate::message_enter_step;
use crate::message_field_area;
use crate::message_field_edge_band;
use crate::message_field_first_line;
use crate::message_field_revealing_line;
use crate::message_field_text_top;
use crate::message_field_top;
use crate::message_speaker_label;
use crate::message_text_width;
use crate::missing_log_proves_chat_deleted;
use crate::mixed_handover_prompt;
use crate::mixed_history_note;
use crate::multi_chat_menu_disabled;
use crate::multi_chat_menu_items;
use crate::mutator_text_field_command;
use crate::mutator_widget_node;
use crate::new_app_description_rows;
use crate::new_app_description_scrollbar;
use crate::new_app_field_text_size;
use crate::new_app_field_text_width;
use crate::new_app_interactive_box;
use crate::new_app_line_height;
use crate::new_app_location_list_layout;
use crate::new_app_location_list_rows;
use crate::new_chat_button_area;
use crate::next_attention_chat;
use crate::next_picture_mark;
use crate::next_picture_mark_after;
use crate::next_snapshot_refresh_hold;
use crate::now_unix_ms;
use crate::nul_paths;
use crate::open_chat_log;
use crate::open_message_button_area;
use crate::opening_messages;
use crate::overdue_background_tasks_status_text;
use crate::pane_transcript_geometry;
use crate::picker_layout;
use crate::picture_menu_layout;
use crate::picture_menu_press;
use crate::picture_menu_target;
use crate::picture_thumbnail;
use crate::picture_viewer_layout;
use crate::placed_code_block_at;
use crate::placed_inlay_at;
use crate::placed_link_at;
use crate::placed_transcript_lines;
use crate::prepared_account_choices;
use crate::prepared_account_offers;
use crate::prepared_chat_consent_key_target;
use crate::prepared_chat_consent_layout;
use crate::prepared_chat_target_identity_at;
use crate::prepared_control_area;
use crate::prepared_control_at;
use crate::provider_activity_toggle_area;
use crate::provider_path_area;
use crate::provider_save_path_area;
use crate::queued_delete_button_area;
use crate::queued_gate_status_text;
use crate::read_frontend_draft_file;
use crate::reclaim_archived_chat;
use crate::record_duplicated_log;
use crate::recover_prepared_attachment;
use crate::register_merge_repair_chat;
use crate::rename_text_width;
use crate::render_mutator;
use crate::render_vm_screen_window;
use crate::repetitions_owed;
use crate::replace_frontend_draft_file;
use crate::required_directory;
use crate::required_file;
use crate::restart_control_target;
use crate::returned_opening;
use crate::review_pr_button_area;
use crate::sanitize_chat_name;
use crate::sanitize_clipboard_text;
use crate::sanitize_pasted_message;
use crate::sanitize_usage_text;
use crate::scrolled_history_offset;
use crate::select_worktree_storage_directory;
use crate::settings_layout;
use crate::settings_mount_row_height;
#[cfg(test)]
use crate::settings_page_content_top;
use crate::settings_path_text_size;
use crate::settings_tabs_layout;
use crate::settle_projection_mutation;
use crate::shared_tail_pending_limit;
use crate::short_oid;
use crate::sidebar_chat_capacity;
use crate::sidebar_divider_band;
use crate::soak_consent_key_target;
use crate::soak_consent_layout;
use crate::spawn_active_generation_probe;
use crate::spawn_chat_storage_worker;
use crate::spawn_chat_store_observation;
use crate::spawn_restart_probe;
use crate::spawn_shared_workspace_observation;
use crate::spawn_usage_poller;
use crate::starts_label;
use crate::status_color;
use crate::stepped_chat_selection;
use crate::stepped_match;
use crate::stop_manager_validation;
use crate::sync_directory;
use crate::terminate_process_tree;
use crate::text_menu_layout;
use crate::text_menu_press;
use crate::text_menu_target;
use crate::thinking_step;
use crate::title_bar_press_travels;
use crate::transcript_band;
use crate::transcript_inspection_nodes;
use crate::transcript_jump_layout;
use crate::transcript_mark_area;
use crate::transcript_mark_at;
use crate::transcript_mark_rail_width;
use crate::transcript_marks_for_chat;
use crate::transcript_page;
use crate::transcript_position_at;
use crate::transcript_top;
use crate::try_resolve_pictures_bounded;
use crate::try_selected_changed_files_text;
use crate::try_selected_lines_text;
use crate::try_selected_transcript_text;
use crate::try_wait_observed_child;
use crate::usage_menu_layout;
use crate::usage_menu_press;
use crate::usage_menu_target;
use crate::usage_panel_rows;
use crate::validate_attachment_leaf;
use crate::vm_bridge;
use crate::vm_lease;
use crate::vm_screen_age_phrase;
use crate::vm_screen_header_height;
use crate::widget_badge_size;
use crate::window_control_area;
use crate::window_control_at;
use crate::wishlist_badge_size;
use crate::wishlist_menu_layout;
use crate::wishlist_menu_target;
use crate::with_pane_density;
use crate::withdraw_proposal;
use crate::withdrawable_queued_proposal_id;
use crate::worktree_storage_layout;
use crate::worktree_storage_names;
use crate::worktree_storage_path_at_base;
use crate::wrapped_field_first_line;
use crate::wrapped_field_revealing_line;
use crate::AccountMenu;
use crate::AccountMenuItem;
use crate::ActiveClaim;
use crate::ActiveGenerationProbe;
use crate::ActiveGenerationProbeResult;
use crate::ActivityTail;
use crate::AgentExecutables;
use crate::AgentModel;
use crate::ArchiveConcern;
use crate::ArchiveConfirmation;
use crate::ArchiveState;
use crate::ArchivedChatReclaim;
use crate::Area;
use crate::AttachmentStageReference;
use crate::AttentionSettling;
use crate::AttentionSign;
use crate::AttentionSilence;
use crate::AwaitedChatRead;
use crate::Backend;
use crate::BandControl;
use crate::BaseAdvance;
use crate::CandidateAction;
use crate::CandidateRequest;
use crate::Canvas;
use crate::CaretState;
use crate::CarriedChatsView;
use crate::ChangedFilesPanel;
use crate::Chat;
use crate::ChatAgent;
use crate::ChatAttentionState;
use crate::ChatExcuse;
use crate::ChatHostWireCommand;
use crate::ChatHostWirePayload;
use crate::ChatHostWireResponse;
use crate::ChatLinkDragView;
use crate::ChatMenu;
use crate::ChatMenuItem;
use crate::ChatMenuState;
use crate::ChatMergeIndicator;
use crate::ChatMessage;
use crate::ChatPaneView;
use crate::ChatRowPress;
use crate::ChatSelection;
use crate::ChatSidecarQuery;
use crate::ChatStatus;
use crate::ChatStorageRequest;
use crate::ChatStorageResult;
use crate::ChatStorageUsage;
use crate::ChatStore;
use crate::ChatStoreObservationResult;
use crate::ChatTemplate;
use crate::ChatTemplateRevision;
use crate::ChatTemplateStore;
use crate::ChatWorkLocation;
use crate::ChatWorkspace;
use crate::ClickTarget;
use crate::CodeCopyView;
use crate::CodeHit;
use crate::Color;
use crate::ConcernedChat;
use crate::ConversationCore;
use crate::CoordinatorDecisionWire;
use crate::Damage;
use crate::DeviceRect;
use crate::DiagnosticConsentWire;
use crate::DiagnosticDecisionWire;
use crate::DiagnosticReviewRequest;
use crate::DiffReviewRequest;
use crate::DraftChatLink;
use crate::DraftPicture;
use crate::DraftProjectionSnapshot;
use crate::DraftWishlistReference;
use crate::DuplicatedFrom;
use crate::DurableChatDraft;
use crate::DurableDraftPicture;
use crate::DurableFrontendDraftFile;
use crate::DurableHostStop;
use crate::DurableProvisionalCreation;
use crate::EditHistory;
use crate::EnterStep;
use crate::EscapeOutcome;
use crate::EscapeState;
use crate::FileReviewRequest;
use crate::FindControl;
use crate::FindView;
use crate::FittedPathLine;
use crate::FlakeCheckWire;
use crate::FlakeGatePanel;
use crate::FlakeGateRow;
use crate::FlakeGateRunWire;
use crate::FlakeGateWire;
use crate::FlakeSignOffRequest;
use crate::FlakeSignOffScope;
use crate::FlakeSignOffTarget;
use crate::Font;
use crate::FramePlan;
use crate::GateEta;
use crate::GuardianHostClient;
use crate::GuardianHostedChatDescriptor;
use crate::GuardianRequestFailure;
use crate::HandoverMenu;
use crate::HandoverMenuItem;
use crate::HeaderLayout;
use crate::HoverMarks;
use crate::HoveredButton;
use crate::LoadedChatLog;
use crate::ManagerDetailBuilder;
use crate::ManagerDetailLayout;
use crate::ManagerEntryDetail;
use crate::ManagerFeedMessage;
use crate::MergeManagerAdapter;
use crate::MergeManagerHold;
use crate::MergeManagerModel;
use crate::MergeRepairInstruction;
use crate::MergeRepairPhase;
use crate::MergeSource;
use crate::MessageInlayKind;
use crate::MessageReviewRequest;
use crate::MessageStanding;
use crate::MultiChatView;
use crate::MutatorRepairBinding;
use crate::MutatorSettingsStore;
use crate::MutatorView;
use crate::MutatorWindowPresence;
use crate::NewAppLocationListLayout;
use crate::NotepadReviewRequest;
use crate::PaneDensity;
use crate::PendingSharedOpening;
use crate::PendingSharedSubmission;
use crate::PiModelListLayout;
use crate::PickerChoice;
use crate::PickerGrid;
use crate::PickerLayout;
use crate::PictureMenu;
use crate::PictureMenuItem;
use crate::PictureViewer;
use crate::PreparedAttachment;
use crate::PreparedChatConsentIdentity;
use crate::PreparedChatConsentPresentation;
use crate::PreparedChatConsentWire;
use crate::PreparedChatDecisionWire;
use crate::PreparedControl;
use crate::PreparedFleet;
use crate::PreparedMessagesRead;
use crate::PreviewStanding;
use crate::ProjectionMutationOutcome;
use crate::ProposalConflictDispatch;
use crate::ProposalConflictMerge;
use crate::ProviderActivityBlockKey;
use crate::PublishedAttachmentBundle;
use crate::QueuedMessage;
use crate::RestartControlState;
use crate::RestartProbe;
use crate::RestartProbeAnswer;
use crate::RestartProbeResult;
use crate::RestartReadiness;
use crate::RetainedBackgroundTask;
use crate::RunningGeneration;
use crate::ScrollBand;
use crate::Scrollbar;
use crate::ScrollbarPress;
use crate::SettingsLayout;
use crate::SettingsRevision;
use crate::Signature;
use crate::SoakConsentWire;
use crate::SoakDecisionWire;
use crate::Speaker;
use crate::StartsStep;
use crate::TemplateDialogView;
use crate::TemplateMessageView;
use crate::Thumbnail;
use crate::TranscriptEnd;
use crate::TranscriptFind;
use crate::TranscriptHit;
use crate::TranscriptInlayKey;
use crate::TranscriptLayout;
use crate::TranscriptMark;
use crate::TranscriptMarkKind;
use crate::TranscriptPublication;
use crate::TranscriptRecord;
use crate::TranscriptScroll;
use crate::TranscriptTail;
use crate::UsageMenu;
use crate::UsageMenuItem;
use crate::UsagePolling;
use crate::UsageReading;
use crate::UsageRow;
use crate::UsageStore;
use crate::VmControlActionWire;
use crate::VmScreenWindowRequest;
use crate::VmStatusWire;
use crate::WindowAppearance;
use crate::WindowControl;
use crate::WindowQuestion;
use crate::WishlistMenuItem;
use crate::WorkspaceCleanupOutcome;
use crate::WorkspaceCleanupResult;
use crate::WorkspaceObservation;
use crate::WorkspaceObservationResult;
use crate::WorkspaceSpaceWarning;
use crate::WorktreeStorageLocation;
use crate::WriteConfirmation;
use crate::AWAITED_CHAT_PROBE_LIFETIME;
use crate::BACKGROUND_TASKS_STOP_LABEL;
use crate::CHAT_HOST_ADMISSION_RETRY;
use crate::CHAT_LOG_SCHEMA;
use crate::CHAT_PICTURE_DECODE_LIMITS;
use crate::CHAT_ROW_GAP;
use crate::CHAT_STORAGE_IDLE_RECHECK_INTERVAL;
use crate::CLIPBOARD_IMAGE_KINDS;
use crate::DEFAULT_FLAKE_REPETITIONS;
use crate::FIND_FIELD_TEXT_INSET;
use crate::FLAKE_GATE_PAGE_ROWS;
use crate::HANDOVER_PROVIDER_EXIT_PENDING;
use crate::INITIAL_HEIGHT;
use crate::INITIAL_WIDTH;
use crate::INPUT_TEXT_LEFT;
use crate::MAX_AGENT_READ_ONLY_MOUNT_BYTES;
use crate::MAX_AUXILIARY_EVENTS_PER_LOOP;
use crate::MAX_CHAT_NAME_FILE_BYTES;
use crate::MAX_CHAT_TAIL_READ_BYTES_PER_POLL;
use crate::MAX_GUARDIAN_RECOVERIES_PER_LOOP;
use crate::MAX_PREPARED_FLEET_CHATS;
use crate::MAX_PREPARED_STARTS;
use crate::MAX_RETAINED_SHARED_TAIL_BYTES;
use crate::MAX_SHARED_CHAT_LOG_OPENS_PER_POLL;
use crate::MAX_TRANSCRIPT_FIND_BYTES;
use crate::MERGE_AGENT_STILL_WORKING;
use crate::NEW_APP_FIELD_PADDING;
use crate::NEW_APP_TEXT_INSET;
use crate::PICTURE_DECODE_LOCK;
use crate::RETARGET_PROVIDER_EXIT_PENDING;
use crate::SETTINGS_MOUNT_ROW_GAP;
use crate::SHARED_SUBMISSION_RETRY_MAX;
use crate::SIDEBAR_PADDING;
use crate::TO_MIXED_AGENT_STILL_WORKING;
use crate::TO_SOLO_AGENT_STILL_WORKING;
use crate::TO_SOLO_PROVIDER_EXIT_PENDING;
use crate::USAGE_POLLER_CLAIM_INTERVAL;
use crate::USAGE_VIEW_REFRESH_INTERVAL;
use crate::VIDEO_THUMBNAIL_TIMEOUT;
use crate::WORKSPACE_REFRESH_INTERVAL;
use crate::{
    arranged_chat_depths, chat_block, chat_subtree_end, chat_tree_indent, chat_tree_toggle_band,
    tree_gathering_order_through, ListedChatRow, TreeChat,
};
use crate::{blocked_conflict_reports, proposal_conflict_dispatches};
use crate::{header_takeover_area, takeover_buttons, takeover_panel_area, TakeoverAction};
#[cfg(feature = "fault-injection")]
use crate::{hold_slow_mutator_observation, toggle_mutator_slow_observation};
use crate::{read_content_bytes, read_owned_file};
use crate::{
    read_transcript_picture, read_transcript_picture_file, submitted_item_prefix, video_thumbnail,
    video_thumbnail_from_file, HistoryNavigation,
};
use crate::{FrameMonitor, FrameSite};
use crate::{ManagerDetailMode, ManagerDetailScroll};
use anyhow::{bail, ensure, Context, Result};
use seeddesk_core::widget_inspection::WidgetNode;
use seeddesk_core::{
    application_performance_protocol::{
        encode_process_role_roots, ApplicationProcessRole, ApplicationProcessRoleRoot,
        APPLICATION_PERFORMANCE_PROTOCOL_VERSION, MAX_APPLICATION_PROCESS_ROLE_ROOTS,
    },
    build_identity::build_id,
    shell_protocol::MUTATOR_CLIENT_APP_ID,
    system::PERFORMANCE_DIRECTORY,
    widget_inspection::{
        WidgetInspectionPayload, WidgetSelection, WidgetSource, WidgetSourcePurpose,
    },
};
use seeddesk_protocol_clients::{
    application_performance::{
        seeddesk_application_performance_manager_v1::SeeddeskApplicationPerformanceManagerV1 as ApplicationPerformanceManager,
        seeddesk_application_performance_recorder_v1::{
            self, SeeddeskApplicationPerformanceRecorderV1 as ApplicationPerformanceRecorder,
        },
    },
    host_card::{
        seeddesk_host_card_manager_v1::SeeddeskHostCardManagerV1 as HostCardManager,
        seeddesk_host_card_v1::SeeddeskHostCardV1 as HostCard,
    },
    press_trigger::{
        seeddesk_press_trigger_manager_v1::SeeddeskPressTriggerManagerV1 as PressTriggerManager,
        seeddesk_press_trigger_v1::SeeddeskPressTriggerV1 as PressTrigger,
    },
    widget_inspector::{
        seeddesk_widget_inspector_manager_v1::SeeddeskWidgetInspectorManagerV1 as WidgetInspectorManager,
        seeddesk_widget_inspector_v1::SeeddeskWidgetInspectorV1 as WidgetInspector,
        seeddesk_widget_pick_v1::SeeddeskWidgetPickV1 as WidgetPick,
    },
    window_menu::{
        seeddesk_window_menu_manager_v1::SeeddeskWindowMenuManagerV1 as WindowMenuManager,
        seeddesk_window_menu_v1::SeeddeskWindowMenuV1 as WindowMenu,
    },
};
use seeddesk_ui::text_edit::{
    Editor, LineSelection, TextFieldCommand, TextFieldEdit, TextPosition,
};
use seeddesk_ui::{ButtonInteraction, FrameScheduler, LatestValue, PointerIcon};
use seeddesk_workflow::live_gate::GateJobCounts;
use seeddesk_workflow::merge_manager_protocol::{
    ManagerEventKind, ManagerPhase, ManagerResponse, ManagerSnapshot, ProposalStatus,
    RepairChatBinding, RepairStatus,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use smithay_client_toolkit::data_device_manager::ReadPipe;
use smithay_client_toolkit::{
    activation::{ActivationState, RequestData as ActivationRequestData},
    compositor::CompositorState,
    data_device_manager::{
        data_device::DataDevice, data_offer::DragOffer, data_source::CopyPasteSource,
        DataDeviceManagerState,
    },
    output::OutputState,
    reexports::{
        calloop::EventLoop,
        calloop_wayland_source::WaylandSource,
        protocols::wp::{
            cursor_shape::v1::client::wp_cursor_shape_device_v1::{Shape, WpCursorShapeDeviceV1},
            fractional_scale::v1::client::{
                wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
                wp_fractional_scale_v1::WpFractionalScaleV1,
            },
            viewporter::client::{wp_viewport::WpViewport, wp_viewporter::WpViewporter},
        },
        protocols::xdg::activation::v1::client::xdg_activation_token_v1::XdgActivationTokenV1,
    },
    registry::RegistryState,
    seat::{
        keyboard::{KeyEvent, Keysym, Modifiers, RepeatInfo},
        pointer::cursor_shape::CursorShapeManager,
        SeatState,
    },
    shell::{
        xdg::{
            window::{Window, WindowDecorations},
            XdgShell,
        },
        WaylandSurface,
    },
    shm::{
        slot::{Buffer, SlotPool},
        Shm,
    },
};
use std::io::Write;
use std::os::unix::process::CommandExt;
use std::process::Stdio;
use std::sync::Mutex;
mod accessibility;
#[cfg(test)]
pub(crate) use accessibility::ReachableControl;
pub(crate) use accessibility::{KeyRing, ScreenReader};
mod broadcast;
mod chat_groups;
mod chat_interaction;
mod chat_reactions;
pub(crate) use chat_reactions::{stamp_word, RowReaction};
mod chat_row_card;
mod chat_search;
mod chat_trees;
mod clipboard;
mod consent;
use consent::ApprovalCard;
mod decisions;
pub(crate) use decisions::BusyDecisionRetry;
#[cfg(test)]
use decisions::{
    busy_press_notice, step_busy_decision, BUSY_DECISION_RETRY_BUDGET,
    BUSY_DECISION_RETRY_MAX_DELAY,
};
use decisions::{
    decision_diagnostic_name, hold_unsent_decision, unstarted_chat_press_notice, BusyDecisionStep,
    PressedControl,
};
mod children;
pub(crate) use children::ChildFollower;
mod general_settings;
pub(crate) mod quarantine;
#[cfg(test)]
pub(crate) use general_settings::general_row;
pub(crate) use general_settings::{
    general_control_text, general_targets, load_general_settings, stepper_moves, GeneralRow,
    MaintainerWork, RowKind, SettingId, StepDirection, Stepper, GENERAL_ROWS, GENERAL_ROW_COUNT,
};
mod terminal_starts;
pub(crate) use terminal_starts::TerminalStartFollower;
mod plan_card;
mod plan_view;
mod question_routing;
pub(crate) mod questions;
use questions::{ConversationGeometry, OpenConversation};
pub(crate) use questions::{QuestionControl, QuestionFieldView, QuestionFooter, QuestionViewport};
mod conflict_hand_back;
pub(crate) mod filesystem;
pub(crate) mod international;
mod keyboard;
pub(crate) use conflict_hand_back::ConflictHandBackDriver;
mod merge_repair;
mod multi_selection;
pub(crate) use merge_repair::MergeRepairDriver;
#[cfg(test)]
use merge_repair::{
    next_merge_repair_step, repair_chat_finished, MergeRepairStep, RepairChatView,
    MERGE_REPAIR_STEP_HOLD,
};
mod header_panel;
mod held_lists;
mod manager_operations;
mod navigation;
pub(crate) mod notice;
use notice::Notice;
pub(crate) mod keep_going;
mod operation_performance;
mod operations;
mod panels;
mod pi_models;
mod pointer;
mod polling;
mod readiness;
mod render;
mod scheduler_feed;
mod selection_performance;
mod servers;
mod shown_text;
mod template_message;
use operation_performance::Operation;
mod flake_hunt;
mod release_gate;
mod test_jobs;
mod waits;
mod wishlist;
pub(crate) mod wishlist_drafts;
use wishlist_drafts::{WishlistCommentDraft, WishlistRecovery};
mod workspace_space;
mod workspace_storage;
use workspace_space::WorkspaceSpaceProbe;
use workspace_storage::ManagerStorage;
mod touch;
pub(crate) mod wayland;
mod window_control;
pub(crate) use clipboard::{
    bounded_settings_path_text, composed_pasted_draft, copy_clipboard_bytes,
    editor_bytes_after_replacement, offered_mime_summary, preferred_paste_form,
    prepare_pasted_picture, read_clipboard_content, read_dropped_file_uris,
    split_pasted_references, try_attachment_message_text, PastedDraftReferences, PastedReference,
    PastedRun, PreparedWishlist,
};
#[cfg(test)]
use clipboard::{decode_wishlist_clipboard, wishlist_snapshot};
use clipboard::{
    legacy_wishlist_ids, preferred_draft_paste_form, prepare_wishlist_references,
    RICH_WISHLIST_MIME,
};
mod limits;
pub(crate) use limits::{
    header_vm_failed_color, header_vm_off_color, header_vm_pending_color, header_vm_ready_color,
    noticed_host_probe_visits, ACTIVE_GENERATION_PROBE_INTERVAL,
    ARCHIVED_HOST_RETIREMENT_RETRY_INTERVAL, CHAT_DRAG_FAST_SCROLL_INTERVAL,
    CHAT_DRAG_SCROLL_INTERVAL, CHAT_DRAG_THRESHOLD, CHAT_DROP_SETTLE,
    CHAT_HOST_HEALTH_CHECK_INTERVAL, CHAT_HOST_RECOVERY_RETRY_INITIAL,
    CHAT_HOST_RECOVERY_RETRY_MAX, CHAT_HOST_RECOVERY_STABLE_WINDOW, CHAT_NAME_TOO_LONG_PASTED,
    CHAT_NAME_TOO_LONG_TYPED, CHAT_PUBLICATION_RETRY_INTERVAL, CHAT_SEARCH_PASTE_TARGET,
    CHAT_TEMPLATE_POLL_INTERVAL, CLIPBOARD_TEXT_MIME_TYPES, DEFAULT_SIDEBAR_WIDTH,
    FILE_DROP_MIME_TYPE, HOST_EXCHANGE_SLOW_AFTER, HOST_OPERATION_WORKERS,
    HOST_SNAPSHOT_RETRY_INITIAL, MAX_AUXILIARY_WINDOWS, MAX_AWAITED_CHATS, MAX_CHAT_RENAME_BYTES,
    MAX_FILE_DROP_URI_LIST_BYTES, MAX_FRONTEND_DRAFT_OPERATIONS, MAX_FRONTEND_GUARDIAN_OPERATIONS,
    MAX_FRONTEND_HOST_OPERATIONS, MAX_INACTIVE_TRANSCRIPT_BYTES, MAX_KEY_REPEAT_RATE,
    MAX_MUTATOR_DEVICE_EXTENT, MAX_MUTATOR_FONT_BYTES, MAX_MUTATOR_FRAME_BUFFERS,
    MAX_MUTATOR_FRAME_BYTES, MAX_MUTATOR_POOL_RETAINED_BYTES, MAX_NEW_APP_SLUG_BYTES,
    MAX_NEW_APP_TITLE_BYTES, MAX_PASTES_PER_LOOP, MAX_PENDING_FILE_DROPS,
    MAX_QUEUED_CHAT_CHANGE_NOTICES, MAX_QUEUED_TRANSCRIPT_RESTORES, MAX_SHARED_TAILS_PER_POLL,
    MAX_TRANSCRIPT_RESTORE_CATCHUP_POLLS, MAX_WAITING_HOST_OPERATIONS_PER_CHAT,
    MAX_WORKSPACE_CLEANUPS, MAX_WORKSPACE_CLEANUP_SCANS_PER_POLL, MINIMUM_WINDOW,
    NOTEPAD_REVIEW_ARGUMENT, PREPARED_WITHOUT_MODEL, RESTART_PROBE_INTERVAL,
    SELECTED_CHATS_PASTE_TARGET, SHARED_SETTINGS_RETRY, SHARED_SUBMISSION_RETRY_INITIAL,
    TEMPLATE_MESSAGE_PASTE_TARGET_PREFIX, TEMPLATE_MESSAGE_SAVE_DELAY,
    TEMPLATE_NAME_PASTE_TARGET_PREFIX, VM_CONTROL_DECISION_HOLD, VM_SCREEN_REFRESH_INTERVAL,
    VM_SCREEN_STALE_AFTER, VM_SCREEN_WINDOW_ARGUMENT, WISHLIST_COMMENT_PASTE_TARGET,
    WORKSPACE_SPACE_POLL_INTERVAL,
};
mod control_readiness;
mod restart;
mod runtime;
pub(crate) use runtime::{mutator_panic_detail, run};
mod change_authors;
pub(crate) use change_authors::{describe_attribution, ChangedFilesAuthors, FileAuthors};
mod changed_files;
mod flake_gate;
#[cfg(test)]
pub(crate) use changed_files::spawn_changed_files_operation_worker;
#[cfg(test)]
pub(crate) use changed_files::{
    changed_file_diff as read_changed_file_diff, read_changes_without_worktree,
    ChangeReview as ChangedFileReview, FileChange as ChangedFileStatus,
};
pub(crate) use changed_files::{
    ChangedFile, ChangedFilesOperation, ChangedFilesOperationOutput, ChangedFilesOperationRequest,
    ChangedFilesOperationResult, ChangedFilesRepository, ChangedLines,
    PendingChangedFilesOperation, PendingChangedFilesOperationKind,
};
mod auxiliary;
mod directory_open;
mod metadata_publication;
pub(crate) use auxiliary::{
    choose_where_to_save_in_file_explorer, open_notepad_review, parse_file_review_target,
    reap_auxiliary_children, run_in_seedterm, spawn_diagnostic_review, spawn_diff_review,
    spawn_file_review, spawn_message_review, spawn_vm_screen_window, spawn_vm_screen_worker,
    vm_control_appearance, vm_control_decided_appearance, vm_control_decision_is_settled,
    vm_control_is_offered_for, vm_decision_answer, vm_screen_control_is_offered_for,
    vm_status_summary, workspace_line_with_vm, PendingAuxiliaryWindow, PendingWebAddress,
    SaveDestination, SaveQuestion, SelectionVmControl, TerminalPurpose, VmControlView, VmPhaseWord,
    VmScreenPanel, VmScreenRequest, VmScreenResult, VmScreenWindow,
};
#[cfg(test)]
pub(crate) use auxiliary::{open_directory_in_file_explorer, read_full_transcript_picture};
mod chat_catalog;
mod chat_collection;
pub(crate) use chat_catalog::{
    arrange_chats, below_the_descent_of, chat_block_destination, chat_group_keys, chat_tree_depths,
    gather_chat_blocks, host_released_a_standing_message, install_restored_transcript,
    move_range_in_list, project_queued_messages, queue_transcript_restore, shared_entry_from_log,
    sort_chats_by_creation, spawn_frontend_guardian_operation_pump, spawn_transcript_restore,
    tail_shared_chat, tail_shared_chat_with_pending_limit, transcript_projection_is_behind,
    ChatCatalogPass, ListedDescent, PendingTranscriptRestore, TranscriptRestoreResult,
};
mod host_lanes;
pub(crate) use host_lanes::{
    host_operation_queue, spawn_frontend_host_operation_pump, HostOperationIntake,
    HostOperationQueue,
};
#[cfg(test)]
pub(crate) use host_lanes::{slow_host_exchange_line, LaneTable};
mod chat_lifecycle;
#[cfg(test)]
pub(crate) use chat_lifecycle::new_app_instruction;
pub(crate) use chat_lifecycle::{
    app_directory_name, new_app_refusal, try_new_app_instruction, NewAppField, NewAppForm,
    NewAppLocation, NewAppLocationList, NewAppRefusal,
};
mod chat_state;
pub(crate) use chat_state::{
    accepted_opening_copies, advance_accepted_shared_submission, announce_frontend_hold_again,
    archived_host_retirement_revision, await_frontend_handover_owner_observation,
    begin_pending_shared_opening, chat_operation_route, due_frontend_handover_retry,
    due_frontend_held_retry, due_frontend_instruction_retry, finish_opening_copies_fence,
    frontend_duplicate_command, frontend_duplicate_was_reserved, frontend_host_operation_kind,
    guardian_attachment_is_new, guardian_recovery_candidates, handover_blocker_for,
    hold_frontend_host_operation_until_started, host_silence_is_new, opening_copies_checkpointed,
    owner_observation_completes_archived_host_retirement, owner_observation_is_adoptable,
    owner_observation_retires_private_host, pending_frontend_operation_blocks_handover,
    project_accepted_frontend_stop, project_accepted_handover, project_accepted_stop,
    project_authoritative_gate_progress, project_host_retirement_response,
    record_guardian_recovery_failure, record_guardian_recovery_success,
    refresh_shared_owner_entry_before_handover, refused_operation_is_reported_in_the_band,
    request_opening_copies_fence, reread_whole_host_account, reserve_frontend_host_operation,
    reserve_frontend_host_operation_with_id, reset_restarted_host_frontend_state,
    retire_frontend_private_host, retry_delay_phrase, schedule_frontend_handover_retry,
    schedule_frontend_held_retry, schedule_frontend_instruction_retry,
    schedule_frontend_owner_gone_retry, schedule_guardian_recovery_retry,
    settle_frontend_handover_owner_observation, settle_frontend_host_operation,
    settle_frontend_stop_owner_observation, shared_handover_action,
    shared_recovery_authorized_by_guardian, shared_snapshot_since_revision,
    shared_submission_action, shared_submission_retry_delay, submission_host_start_action,
    take_back_pending_submission, take_fenced_opening_copies, take_frontend_held_announcement,
    AcceptedSharedSubmission, AutoMergeRequest, ChatEntry, ChatOperationRoute,
    FrontendGuardianOperation, FrontendGuardianOperationRequest, FrontendGuardianOperationResult,
    FrontendHostOperationKind, FrontendHostOperationRequest, FrontendHostOperationResult,
    FrontendHostStartPurpose, GuardianRecoveryBackoff, HandoverBlocker, HandoverOwnerObservation,
    ObservedGate, OpeningCopiesFence, SharedChat, SharedHandoverAction, SharedLiveness,
    SharedSubmissionAction, SubmissionHostStartAction, AGENT_REST_SETTLES_AFTER,
    CHAT_FAILURE_REPEAT_INTERVAL, HELD_FRONTEND_OPERATION_KINDS, MAX_MARKDOWN_LAYOUT_CACHE_BYTES,
    MAX_MUTATOR_DRAFT_PROJECTION_BYTES, MAX_MUTATOR_UI_PROJECTION_BYTES,
    MAX_TRANSCRIPT_PICTURE_CACHE_BYTES, MERGE_HELD_NOTICE,
};
mod recovery;
pub(crate) use recovery::{
    recovery_action_area, recovery_heading_top, recovery_records_bottom, render_recovery_records,
    RecoveryRecords,
};
mod backup;
pub(crate) use backup::{BackupStatus, BackupWork};
mod chat_settings;
mod security_models;
mod state;
mod subagent_limits;
#[cfg(test)]
use changed_files::{
    changed_file_diff, changed_file_diff_with, chat_work, describe_chat_work, describe_file_review,
    numstat_lines, own_commit_counts, own_commit_statuses, parse_branch_reflog, untracked_lines,
    BranchHistoryFacts, ChangeReview, ChatWork, DiffContext, FileChange, RebaseRecord,
    WorktreeChange, BINARY_SNIFF_BYTES,
};
#[cfg(test)]
use chat_catalog::{
    group_block, group_gathering_order, restore_stored_chats, sort_chats_by_stored_place,
    stand_queued_messages,
};
#[cfg(test)]
use chat_state::{
    frontend_operation_is_held, guardian_chat_host_recovery_delay, AcceptedOpeningCopies,
    SharedSubmissionRetry, TO_MIXED_HELD_NOTICE, TO_SOLO_HELD_NOTICE,
};
use chat_state::{
    new_chat_placeholder_entry, prepared_chat_placeholder_entry,
    reread_host_account_with_turn_on_its_way, SharedChatJournals,
};
#[cfg(test)]
use clipboard::{
    parse_dropped_file_uri_list, preferred_image_kind, preferred_text_mime, read_clipboard_image,
    read_clipboard_pipe,
};
pub(crate) use restart::{LaunchRestartArming, RestartNotices};
mod usage_wait;
use restart::{RestartBuildResult, RestartRequestResult};
#[cfg(test)]
use runtime::duplicate_close_on_exec;
#[cfg(test)]
pub(crate) use state::restore_frontend_drafts;
#[cfg(test)]
use state::ChatRowPart;
pub(crate) use state::{
    buffer_allocation_bytes, checkpoint_active_chat_identity, message_field_edge_is_taken,
    mutator_buffer_slot_available, mutator_frame_layout, pool_allocation_fits,
    resolve_restored_active_chat, sidebar_divider_is_taken, spawn_frontend_draft_worker,
    spawn_video_thumbnail_worker, AccountPanels, AccountRename, AccountRenameState, AccountsPanel,
    ChatDrag, ChatDragAction, ChatRename, ClipboardImageKind, ClipboardPaste, ClipboardSource,
    CoordinatorPress, DiagnosticConsentIdentity, DragTarget, DrawnPicture, FieldSweep,
    FileDropTransfer, FrontendDraftOperation, FrontendDraftOperationResult, GitIdentityField,
    GroupHold, HeldKey, MessageFieldEdgeDrag, Mutator, MutatorBuffer, MutatorFrameLayout,
    PanelPasteRefusal, PasteDestination, PasteForm, PastedContent, PointerPress, PressKey,
    PressPlace, ProvidersKey, RepeatPlace, RepeatSchedule, RestoredActiveChatResolution,
    RestoredFrontendDrafts, RetiredBufferPool, ScrollbarDrag, SettingsPage, SettingsPanel,
    SidebarDividerDrag, SoakConsentIdentity, StagedAttachmentPresentation, SweptWord,
    TemplateDialog, TemplateMessageField, TitleBarPress, VideoThumbnailRequest, VmControlDecision,
    WindowMenuEntry,
};
use state::{
    named_cursor, DroppedFiles, FrontendWorkers, HeaderReveal, SettlingChatDrop,
    WorkspaceCleanupInputs,
};
pub(crate) use usage_wait::UsageWaitHosts;

use std::sync::atomic::{AtomicBool, Ordering};
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet, VecDeque},
    ffi::{OsStr, OsString},
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, Read},
    mem,
    ops::Range,
    os::{
        fd::{AsFd, AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::{
            ffi::{OsStrExt, OsStringExt},
            fs::{MetadataExt, OpenOptionsExt},
        },
    },
    path::{Path, PathBuf},
    process::{Child, Command},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};
use wayland_client::{
    globals::registry_queue_init,
    protocol::{wl_keyboard, wl_pointer, wl_seat, wl_shm},
    Connection, Proxy, QueueHandle,
};

/// The real frontend struct on a stub desk, for tests of what only the whole
/// window can express. `docs/agents/reference/TESTING.md` says when to reach for it.
#[cfg(test)]
pub(crate) mod headless;
#[cfg(test)]
mod tests;

use crate::{
    click_target_for_usage, sidebar_slot_target, usage_adjusted_height, usage_panel_area_for_rows,
    usage_row_index_at, usage_widget_nodes_for_rows,
};
