use super::*;
use crate::attachments::video_thumbnail_with_timeout;
use crate::frontend::chat_interaction::chat_at_worktree_path;
use crate::frontend::headless::HeadlessMutator;
use crate::frontend::state::{
    expand_recovered_video_paths, spawn_frontend_draft_worker_with_thumbnail_timeout,
    RestoredChatDraft, RestoredFrontendDrafts,
};

#[track_caller]
fn write_and_restore_draft(
    store: &ChatStore,
    frontend: &str,
    checkpoint: &DurableFrontendDraftFile,
) -> RestoredFrontendDrafts {
    replace_frontend_draft_file(store, 0, checkpoint).unwrap();
    restore_frontend_drafts(store, frontend, &test_font(), video_thumbnail).unwrap()
}

#[track_caller]
fn set_provider_enabled(window: &HeadlessMutator, agent: ChatAgent, enabled: bool) {
    MutatorSettingsStore::open(&window.mutator.project_root)
        .unwrap()
        .set_provider_enabled(agent.backend().unwrap(), enabled)
        .unwrap();
}

fn saved_video_draft(mark: char, leaf: String) -> DurableDraftPicture {
    DurableDraftPicture {
        leaf: Some(leaf),
        ..draft_picture(mark)
    }
}

fn png_with_large_ancillary_chunk(bytes: usize) -> Vec<u8> {
    let small = seeddesk_core::png::encode_rgba(2, 2, &[7; 16]).unwrap();
    let mut png = small[..small.len() - 12].to_vec();
    png.extend_from_slice(&u32::try_from(bytes).unwrap().to_be_bytes());
    let chunk = png.len();
    png.extend_from_slice(b"ruSt");
    png.resize(png.len() + bytes, b'Z');
    let table: [u32; 256] = std::array::from_fn(|v| {
        (0..8).fold(v as u32, |crc, _| {
            (crc >> 1) ^ (0xedb88320_u32 & 0_u32.wrapping_sub(crc & 1))
        })
    });
    let checksum = !png[chunk..].iter().fold(u32::MAX, |crc, b| {
        (crc >> 8) ^ table[((crc ^ u32::from(*b)) & 255) as usize]
    });
    png.extend_from_slice(&checksum.to_be_bytes());
    png.extend_from_slice(&small[small.len() - 12..]);
    png
}

fn manual_provisional_window() -> (
    HeadlessMutator,
    super::super::filesystem::FilesystemExecutor,
    usize,
    String,
    ChatAgent,
) {
    let (temporary, root) = test_repository_with_providers();
    let mut w = HeadlessMutator::open_in(temporary, root);
    w.settle_filesystem();
    let previous = w.store_chat("0000000000000000000000000000d218");
    let prev_id = w.mutator.chats[previous].identity();
    let prev_num = open_chat_log(&w.mutator.chat_store.log_path(prev_id))
        .unwrap()
        .unwrap()
        .header
        .chat;
    w.mutator.next_chat_id = prev_num.saturating_add(1);
    w.mutator.transition_active_chat(Some(previous));
    w.settle_filesystem();
    let exec = w.take_disk_queue();
    let agent = crate::PickerChoice::ALL[0].agent();
    w.mutator.start_new_chat(agent).unwrap();
    let provisional = w.mutator.active_chat.unwrap();
    let identity = w.mutator.chats[provisional].identity().to_owned();
    (w, exec, previous, identity, agent)
}

fn store_has_creation(store: &ChatStore, identity: &str, number: u64) -> bool {
    store.log_path(identity).exists()
        && open_chat_log(&store.log_path(identity))
            .unwrap()
            .is_some_and(|l| l.header.uuid == identity && l.header.chat == number)
}

fn wishlist_draft_window() -> (
    HeadlessMutator,
    crate::harness_wishlist::WishlistStore,
    String,
    String,
) {
    use crate::harness_wishlist::{Contributor, WishlistStore};
    let mut w = HeadlessMutator::open();
    let store = WishlistStore::open(&w.mutator.chat_store.shared_state_directory).unwrap();
    let a = store
        .add(
            Contributor::chat(&"a".repeat(32)),
            "A",
            "Gap A",
            "Keep A",
            "Help A",
        )
        .unwrap()
        .id;
    let b = store
        .add(
            Contributor::chat(&"b".repeat(32)),
            "B",
            "Gap B",
            "Keep B",
            "Help B",
        )
        .unwrap()
        .id;
    w.focus();
    w.mutator.open_wishlist_entry(&a);
    w.settle_filesystem();
    w.mutator
        .insert_wishlist_comment_text("é original question");
    let panel = w.mutator.wishlist.as_mut().unwrap();
    panel.comment.place_caret(0, false);
    panel.comment.place_caret(2, true);
    w.mutator.wishlist_comment_changed();
    (w, store, a, b)
}

#[test]
fn draft_checkpoints_recovery_and_corrupt_preservation() {
    {
        let (_t, store) = test_chat_store();
        let frontend = "550e8400-e29b-41d4-a716-446655440000";
        let id = "41414141414141414141414141414141";
        seeddesk_atomic_file::write(store.log_path(id), b"").unwrap();
        let mut draft = durable_test_draft("h\u{e9}llo", 1, 3);
        draft.pending_submit = Some(pending_submission(
            "550e8400-e29b-41d4-a716-446655440099",
            "h\u{e9}llo",
        ));
        let cp = draft_checkpoint_with(frontend, Some(id), [(id, draft)]);
        let restored = write_and_restore_draft(&store, frontend, &cp);
        assert_eq!(restored.checkpoint, cp);
        assert_eq!(restored.checkpoint.active_chat.as_deref(), Some(id));
        let ed = &restored.chats[id].input;
        assert_eq!(
            (ed.text(), ed.caret(), ed.selection()),
            ("h\u{e9}llo", 1, Some(1..3))
        );
        assert_eq!(
            restored.chats[id]
                .pending_submit
                .as_ref()
                .unwrap()
                .request_id,
            "550e8400-e29b-41d4-a716-446655440099"
        );

        // Empty selected chat survives without inventing a draft.
        let fe2 = "550e8400-e29b-41d4-a716-446655440012";
        let id2 = "64646464646464646464646464646464";
        seeddesk_atomic_file::write(store.log_path(id2), b"").unwrap();
        let cp2 = draft_checkpoint_with(fe2, Some(id2), Vec::<(String, DurableChatDraft)>::new());
        let r2 = write_and_restore_draft(&store, fe2, &cp2);
        assert_eq!(r2.checkpoint.active_chat.as_deref(), Some(id2));
        assert!(r2.chats.is_empty());

        // Archived active chat and its unsent draft survive replacement.
        let fe3 = "550e8400-e29b-41d4-a716-446655440011";
        let id3 = "63636363636363636363636363636363";
        seeddesk_atomic_file::write(store.log_path(id3), b"").unwrap();
        store.write_chat_archived(id3, true).unwrap();
        let text = "unsent while archived elsewhere";
        let cp3 = draft_checkpoint_with(
            fe3,
            Some(id3),
            [(id3, durable_test_draft(text, text.len(), text.len()))],
        );
        let r3 = write_and_restore_draft(&store, fe3, &cp3);
        assert_eq!(
            (
                r3.checkpoint.active_chat.as_deref(),
                r3.checkpoint.revision,
                r3.chats[id3].input.text()
            ),
            (Some(id3), 1, text)
        );
    }

    // Restored active-chat identity resolution waits for exact row and yields to explicit selection.
    {
        let selected = "62626262626262626262626262626262";
        let other = "61616161616161616161616161616161";
        assert_eq!(
            resolve_restored_active_chat(selected, None, [(0, other)].into_iter()),
            RestoredActiveChatResolution::Pending
        );
        assert_eq!(
            resolve_restored_active_chat(selected, None, [(0, other), (1, selected)].into_iter()),
            RestoredActiveChatResolution::Select(1)
        );
        assert_eq!(
            resolve_restored_active_chat(selected, Some(0), [].into_iter()),
            RestoredActiveChatResolution::Discard
        );
        assert_eq!(
            resolve_restored_active_chat(selected, None, [(3, selected)].into_iter()),
            RestoredActiveChatResolution::Select(3)
        );
        assert_eq!(
            checkpoint_active_chat_identity(None, [(0, other)].into_iter(), Some(selected))
                .as_deref(),
            Some(selected)
        );
        assert_eq!(
            checkpoint_active_chat_identity(
                Some(0),
                [(0, other), (1, selected)].into_iter(),
                Some(selected)
            )
            .as_deref(),
            Some(other)
        );
    }

    {
        let (_t, store) = test_chat_store();
        let mark = char::from_u32(PICTURE_MARK_FIRST).unwrap();
        let fe1 = "550e8400-e29b-41d4-a716-446655440021";
        let id1 = "71717171717171717171717171717171";
        let linked = "72727272727272727272727272727272";
        seeddesk_atomic_file::write(store.log_path(id1), b"").unwrap();
        let link = DraftChatLink {
            identity: linked.to_owned(),
            title: "Earlier investigation".to_owned(),
        };
        let draft = draft_with_pictures(
            format!("Compare {mark}"),
            vec![DurableDraftPicture {
                chat: Some(link.clone()),
                ..draft_picture(mark)
            }],
            Vec::new(),
        );
        let restored = write_and_restore_draft(
            &store,
            fe1,
            &draft_checkpoint_with(fe1, Some(id1), [(id1, draft)]),
        );
        let d = &restored.chats[id1];
        assert_eq!(
            (d.pictures.len(), d.pictures[0].chat.as_ref()),
            (1, Some(&link))
        );
        assert!(d.pictures[0].width > 0 && d.pictures[0].height > 0);
        assert_eq!(
            resolve_pictures(d.input.text(), &d.pictures),
            format!("Compare [Chat: Earlier investigation](chat:{linked})")
        );

        let fe2 = "550e8400-e29b-41d4-a716-446655440022";
        let id2 = "73737373737373737373737373737373";
        seeddesk_atomic_file::write(store.log_path(id2), b"").unwrap();
        let wref = DraftWishlistReference {
            id: "74".repeat(16),
            title: "Keep useful evidence".to_owned(),
            context: "The complete saved context".to_owned(),
        };
        let mut wdraft = durable_test_draft(&format!("Consider {mark}"), 0, 0);
        wdraft.pictures.push(DurableDraftPicture {
            wishlist: Some(wref.clone()),
            ..draft_picture(mark)
        });
        let wcp = draft_checkpoint_with(fe2, None, [(id2, wdraft)]);
        replace_frontend_draft_file(&store, 0, &wcp).unwrap();
        let font = test_font();
        let wr = restore_frontend_drafts(&store, fe2, &font, video_thumbnail).unwrap();
        assert_eq!(wr.checkpoint, wcp);
        let pics = &wr.chats[id2].pictures;
        assert_eq!(
            (pics.len(), pics[0].mark, pics[0].wishlist.as_ref()),
            (1, mark, Some(&wref))
        );
        assert_eq!(
            (pics[0].width, pics[0].height),
            wishlist_badge_size(&font, &wref)
        );
        assert!(pics[0].path.as_os_str().is_empty());
        assert!(resolve_pictures(wr.chats[id2].input.text(), pics).contains(&wref.context));
    }

    // Staged PNG restores without publishing; repeated recovery leaves shared store empty.
    {
        let (_t, store) = test_chat_store();
        let bytes = seeddesk_core::png::encode_rgba(1, 1, &[10, 20, 30, 255]).unwrap();
        let mark = char::from_u32(PICTURE_MARK_FIRST).unwrap();

        let fe1 = "550e8400-e29b-41d4-a716-446655440003";
        let id1 = "42424242424242424242424242424242";
        seeddesk_atomic_file::write(store.log_path(id1), b"").unwrap();
        let dir1 = store.attachment_directory(id1).unwrap();
        let mut prep1 = PreparedAttachment::stage(&dir1, png_kind(), &bytes, 7).unwrap();
        let ref1 = prep1.reference().clone();
        let mut d1 = draft_with_pictures(
            format!("look {mark}"),
            vec![DurableDraftPicture {
                leaf: Some(ref1.leaf.clone()),
                ..draft_picture(mark)
            }],
            vec![ref1.clone()],
        );
        d1.editor.caret = 7;
        d1.editor.anchor = 7;
        replace_frontend_draft_file(&store, 0, &draft_checkpoint_with(fe1, None, [(id1, d1)]))
            .unwrap();
        prep1.checkpoint_committed();
        drop(prep1);
        assert!(!dir1.join(&ref1.leaf).exists());
        let r1 = restore_frontend_drafts(&store, fe1, &test_font(), video_thumbnail).unwrap();
        assert!(!dir1.join(&ref1.leaf).exists());
        assert_eq!(
            (r1.chats[id1].input.text(), r1.chats[id1].pictures.len()),
            (format!("look {mark}").as_str(), 1)
        );

        let fe2 = "550e8400-e29b-41d4-a716-446655440063";
        let id2 = "63636363636363636363636363636363";
        seeddesk_atomic_file::write(store.log_path(id2), b"").unwrap();
        let dir2 = store.attachment_directory(id2).unwrap();
        let prep2 = PreparedAttachment::stage(&dir2, png_kind(), &bytes, 61).unwrap();
        let path2 = prep2.final_path();
        let text2 = path2.to_str().unwrap().to_owned();
        let mut d2 = durable_test_draft(&text2, text2.len(), text2.len());
        d2.stages.push(prep2.reference().clone());
        let res = super::super::state::execute_frontend_draft_operation(
            &store,
            FrontendDraftOperation::Checkpoint {
                expected_revision: 0,
                checkpoint: Box::new(draft_checkpoint_with(fe2, None, [(id2, d2)])),
                prepared: Some(prep2),
            },
            Duration::ZERO,
        );
        assert!(matches!(
            res,
            FrontendDraftOperationResult::Checkpointed {
                publication: Some((_, None)),
                ..
            }
        ));
        for _ in 0..2 {
            let r2 = restore_frontend_drafts(&store, fe2, &test_font(), video_thumbnail).unwrap();
            assert_eq!(r2.chats[id2].input.text(), text2);
            assert!(!path2.exists());
            assert_eq!(
                fs::read(crate::attachments::draft_attachment_source(&path2).unwrap()).unwrap(),
                bytes
            );
            assert_eq!(fs::read_dir(&dir2).unwrap().count(), 0);
        }
    }

    // Corrupt v1, unknown modern v2, unreadable wishlist recovery, deleted orphan chats, and >2 MiB pending draft.
    {
        let (_t, store) = test_chat_store();
        let fe = "550e8400-e29b-41d4-a716-446655440004";
        let id = "43434343434343434343434343434343";
        let path = frontend_draft_path(&store, fe).unwrap();
        seeddesk_atomic_file::write(&path, b"not-json").unwrap();
        assert!(read_frontend_draft_file(&store, fe).is_err());
        assert!(
            restore_frontend_drafts(&store, fe, &test_font(), video_thumbnail)
                .unwrap()
                .chats
                .is_empty()
        );
        assert_eq!(fs::read(&path).unwrap(), b"not-json");
        crate::discard_frontend_recovery(&store, fe).unwrap();
        let r = write_and_restore_draft(
            &store,
            fe,
            &draft_checkpoint_with(fe, Some(id), [(id, durable_test_draft("orphan", 6, 6))]),
        );
        assert_eq!(r.checkpoint.active_chat, None);
        assert!(r.checkpoint.chats.is_empty() && r.chats.is_empty());

        let fe_v2 = "550e8400-e29b-41d4-a716-446655440218";
        let v2_path = frontend_draft_v2_path(&store, fe_v2).unwrap();
        let v2_bytes = br#"{"schema":99,"frontend":"550e8400-e29b-41d4-a716-446655440218","revision":1,"chats":{}}"#;
        seeddesk_atomic_file::write(&v2_path, v2_bytes).unwrap();
        assert!(
            restore_frontend_drafts(&store, fe_v2, &test_font(), video_thumbnail)
                .unwrap()
                .problem
                .is_some()
        );
        assert_eq!(fs::read(&v2_path).unwrap(), v2_bytes);

        use super::super::wishlist_drafts::{read_wishlist_recovery, wishlist_recovery_path};
        let fe_w = "550e8400-e29b-41d4-a716-446655440241";
        let w_path = wishlist_recovery_path(&store, fe_w).unwrap();
        let w_bytes = br#"{"schema":99,"not_yet_understood":true}"#;
        seeddesk_atomic_file::write(&w_path, w_bytes).unwrap();
        assert!(read_wishlist_recovery(&store, fe_w).is_err());
        assert_eq!(fs::read(&w_path).unwrap(), w_bytes);

        let fe_big = "550e8400-e29b-41d4-a716-446655440100";
        let id_big = "41414141414141414141414141414142";
        seeddesk_atomic_file::write(store.log_path(id_big), b"").unwrap();
        let text = "complete β界 message\n".repeat(160 * 1024);
        assert!(text.len() > 2 * 1024 * 1024);
        let mut big = durable_test_draft(&text, text.len(), text.len());
        big.pending_submit = Some(pending_submission(
            "550e8400-e29b-41d4-a716-446655440101",
            text.clone(),
        ));
        let cp_big = draft_checkpoint_with(fe_big, None, [(id_big, big)]);
        let r_big = write_and_restore_draft(&store, fe_big, &cp_big);
        assert_eq!(r_big.chats[id_big].input.text(), text);
        assert_eq!(
            r_big.chats[id_big].pending_submit.as_ref().unwrap().text,
            text
        );
        assert_eq!(r_big.checkpoint, cp_big);
    }

    // Video path expansion keeps Unicode and selection directions; failed recovery thumbnail preserves paths and pending submit.
    {
        let failed = char::from_u32(PICTURE_MARK_FIRST).unwrap();
        let other = char::from_u32(PICTURE_MARK_FIRST + 1).unwrap();
        let ok = char::from_u32(PICTURE_MARK_FIRST + 2).unwrap();
        let paths = BTreeMap::from([
            (failed, "/資料/第一 video.mp4".to_owned()),
            (other, "/資料/第二.mp4".to_owned()),
        ]);
        let text = format!("é{failed}界{failed}{other} {ok}終");
        let expected =
            format!("é /資料/第一 video.mp4 界 /資料/第一 video.mp4  /資料/第二.mp4 {ok}終");
        let before_first = "é".len();
        let after_first = before_first + failed.len_utf8();
        let expanded_after = "é /資料/第一 video.mp4 ".len();
        for (caret, anchor, ec, ea) in [
            (before_first, after_first, before_first, expanded_after),
            (after_first, before_first, expanded_after, before_first),
            (text.len(), 0, expected.len(), 0),
            (0, text.len(), 0, expected.len()),
        ] {
            let ed = expand_recovered_video_paths(&text, caret, anchor, &paths).unwrap();
            assert_eq!(
                (ed.text(), ed.caret(), ed.selection()),
                (expected.as_str(), ec, Some(ec.min(ea)..ec.max(ea)))
            );
        }
        let same = expand_recovered_video_paths(&text, before_first, after_first, &BTreeMap::new())
            .unwrap();
        assert_eq!(
            (same.text(), same.caret(), same.selection()),
            (text.as_str(), before_first, Some(before_first..after_first))
        );
        assert!(expand_recovered_video_paths(&text, 1, 0, &paths).is_err());

        let (_t, store) = test_chat_store();
        let fe = "550e8400-e29b-41d4-a716-446655440618";
        let id = "61616161616161616161616161610618";
        seeddesk_atomic_file::write(store.log_path(id), b"").unwrap();
        let dir = store.attachment_directory(id).unwrap();
        let fpath = dir.join("failed.mp4");
        let spath = dir.join("success.mp4");
        seeddesk_atomic_file::write(&fpath, b"original video bytes").unwrap();
        seeddesk_atomic_file::write(&spath, b"other video bytes").unwrap();
        let vtext = format!("é{failed}界 {other}");
        let mut saved = durable_test_draft(&vtext, vtext.len(), 0);
        saved.pictures = vec![
            saved_video_draft(failed, "failed.mp4".to_owned()),
            saved_video_draft(other, "success.mp4".to_owned()),
        ];
        let pending = pending_submission(
            "550e8400-e29b-41d4-a716-446655440619",
            "the already resolved request stays verbatim",
        );
        saved.pending_submit = Some(pending.clone());
        replace_frontend_draft_file(&store, 0, &draft_checkpoint_with(fe, None, [(id, saved)]))
            .unwrap();
        let old_bytes = fs::read(frontend_draft_path(&store, fe).unwrap()).unwrap();
        let restored = restore_frontend_drafts(&store, fe, &test_font(), |p| {
            if p == fpath {
                anyhow::bail!("injected decoder timeout");
            }
            Ok(DrawnPicture {
                width: 1,
                height: 1,
                image: Thumbnail::new(1, 1, vec![1, 2, 3]),
            })
        })
        .unwrap();
        let d = &restored.chats[id];
        assert_eq!(d.input.text(), format!("é {} 界 {other}", fpath.display()));
        assert_eq!((d.pictures.len(), d.pictures[0].mark), (1, other));
        assert!(d.notice.as_deref().unwrap().contains("preview of a video"));
        assert_eq!(
            (
                d.pending_submit.as_ref().unwrap().request_id.as_str(),
                d.pending_submit.as_ref().unwrap().text.as_str()
            ),
            (pending.request_id.as_str(), pending.text.as_str())
        );
        assert_eq!(
            resolve_pictures(d.input.text(), &d.pictures),
            format!("é {} 界 {}", fpath.display(), spath.display())
        );
        assert_eq!(fs::read(&fpath).unwrap(), b"original video bytes");
        assert_eq!(
            fs::read(frontend_draft_path(&store, fe).unwrap()).unwrap(),
            old_bytes
        );
    }
}

#[test]
fn draft_worker_attachment_staging_and_video_thumbnails() {
    // Worker reports failed attachment staging without dying.
    {
        let (_t, store) = test_chat_store();
        let (tx, req_rx) = mpsc::sync_channel(2);
        let (res_tx, rx) = mpsc::sync_channel(2);
        for id in ["not-a-chat", "still-not-a-chat"] {
            tx.send(FrontendDraftOperation::StageAttachment {
                chat_identity: id.to_owned(),
                kind: png_kind(),
                bytes: SCREEN_PNG.to_vec(),
                drawn: None,
            })
            .unwrap();
        }
        drop(tx);
        super::super::state::run_frontend_draft_worker_loop(
            store,
            req_rx,
            res_tx,
            VIDEO_THUMBNAIL_TIMEOUT,
            None,
        );
        assert!(matches!(
            rx.try_recv().unwrap(),
            FrontendDraftOperationResult::Failed {
                operation: "attachment staging",
                prepared: None,
                ..
            }
        ));
        assert!(matches!(
            rx.try_recv().unwrap(),
            FrontendDraftOperationResult::Failed { .. }
        ));
    }

    {
        let (temp, store) = test_chat_store();
        let source = temp.path().join("context.json");
        seeddesk_atomic_file::write(&source, br#"{"answer":42}"#).unwrap();
        let (tx, req_rx) = mpsc::sync_channel(2);
        let (res_tx, rx) = mpsc::sync_channel(2);
        tx.send(FrontendDraftOperation::StageDroppedFile {
            chat_identity: "51515151515151515151515151515151".to_owned(),
            source,
            appearance: WindowAppearance::of_this_thread(),
        })
        .unwrap();
        drop(tx);
        super::super::state::run_frontend_draft_worker_loop(
            store,
            req_rx,
            res_tx,
            VIDEO_THUMBNAIL_TIMEOUT,
            None,
        );
        let FrontendDraftOperationResult::AttachmentStaged {
            prepared,
            presentation:
                StagedAttachmentPresentation::File {
                    video: false,
                    thumbnail: None,
                },
        } = rx.try_recv().unwrap()
        else {
            panic!("expected staged file");
        };
        assert_eq!(
            fs::read(
                pinned_directory_path(&prepared.stage_directory)
                    .join(ATTACHMENT_FILE_STAGE_PAYLOAD_NAME)
            )
            .unwrap(),
            br#"{"answer":42}"#
        );
    }

    // Dropped video gets a still thumbnail (loaded deadline) and preserves payload on zero timeout.
    for (name, id, timeout, expect_thumb) in [
        (
            "walkthrough.MP4",
            "52525252525252525252525252525252",
            TEST_LOADED_PROCESS_DEADLINE,
            true,
        ),
        (
            "waiting.MP4",
            "53535353535353535353535353535353",
            Duration::ZERO,
            false,
        ),
    ] {
        let (temp, store) = test_chat_store();
        let source = temp.path().join(name);
        write_test_video(&source);
        let original = fs::read(&source).unwrap();
        let (tx, req_rx) = mpsc::sync_channel(1);
        let (res_tx, rx) = mpsc::sync_channel(1);
        spawn_frontend_draft_worker_with_thumbnail_timeout(store, req_rx, res_tx, timeout, None)
            .unwrap();
        tx.send(FrontendDraftOperation::StageDroppedFile {
            chat_identity: id.to_owned(),
            source,
            appearance: WindowAppearance::of_this_thread(),
        })
        .unwrap();
        let res = if expect_thumb {
            rx.recv_timeout(test_budget(TEST_LOADED_PROCESS_DEADLINE * 2))
                .expect("video staging")
        } else {
            receive_fixture_completion(&rx).expect("video timeout staging")
        };
        let FrontendDraftOperationResult::AttachmentStaged {
            prepared,
            presentation: StagedAttachmentPresentation::File { video, thumbnail },
        } = res
        else {
            panic!("expected staged video for {name}");
        };
        assert!(video, "{name}");
        let final_path = prepared.final_path();
        if expect_thumb {
            let thumb = thumbnail.unwrap_or_else(|| {
                panic!(
                    "missing still frame: {:?}",
                    crate::recorded_diagnostics()
                        .into_iter()
                        .filter(|l| l.starts_with("mutator_video_thumbnail_unavailable"))
                        .collect::<Vec<_>>()
                )
            });
            assert_eq!(
                fs::read(
                    pinned_directory_path(&prepared.stage_directory)
                        .join(ATTACHMENT_FILE_STAGE_PAYLOAD_NAME)
                )
                .unwrap(),
                original
            );
            assert!(thumb.width > 0 && thumb.height > 0 && thumb.width <= PICTURE_MAX_WIDTH);
            let published = prepared.publish_before_transcript().unwrap();
            assert_eq!(published, final_path);
            assert_eq!(fs::read(&published).unwrap(), original);
            video_thumbnail_with_timeout(&published, TEST_LOADED_PROCESS_DEADLINE)
                .expect("durable path drawable");
            let mark = next_picture_mark(&[]).unwrap();
            let sent = resolve_pictures(
                &mark.to_string(),
                &[DraftPicture {
                    mark,
                    widget: None,
                    chat: None,
                    wishlist: None,
                    path: final_path.clone(),
                    video: true,
                    width: thumb.width,
                    height: thumb.height,
                    image: thumb.image,
                }],
            );
            assert_eq!(sent, final_path.display().to_string());
            assert!(sent.ends_with(name));
        } else {
            assert!(thumbnail.is_none());
            assert_eq!(
                fs::read(prepared.publish_before_transcript().unwrap()).unwrap(),
                original
            );
        }
    }
}

#[test]
fn clipboard_mimes_pipes_oversized_pictures_and_uri_lists() {
    {
        let orig = "x".repeat(1024 * 1024 + 17);
        let mut ed = Editor::with_text(orig.clone());
        let mut hist = EditHistory::default();
        assert!(
            hist.try_insert(&mut ed, 'é').unwrap() && hist.try_paste(&mut ed, "paste").unwrap()
        );
        assert_eq!(ed.text(), format!("{orig}épaste"));
        assert!(hist.try_undo(&mut ed).unwrap());
        assert_eq!(ed.text(), format!("{orig}é"));
    }

    assert_eq!(
        preferred_text_mime(&[
            "image/png".into(),
            "text/plain".into(),
            "UTF8_STRING".into()
        ]),
        Some("UTF8_STRING")
    );
    assert_eq!(preferred_text_mime(&["image/png".into()]), None);
    assert_eq!(preferred_text_mime(&[]), None);
    for (offered, want_mime, is_image) in [
        (
            &["text/plain;charset=utf-8", "text/plain", "image/png"][..],
            Some("text/plain;charset=utf-8"),
            false,
        ),
        (
            &["text/plain", "image/png", "text/plain;charset=utf-8"],
            Some("text/plain;charset=utf-8"),
            false,
        ),
        (
            &[
                "application/pdf",
                "text/plain",
                "application/unknown",
                "image/png",
                "text/plain;charset=utf-8",
            ],
            Some("text/plain;charset=utf-8"),
            false,
        ),
        (
            &["image/jpeg", "text/plain", "image/png"],
            Some("image/png"),
            true,
        ),
        (
            &[
                "application/pdf",
                "image/jpeg",
                "application/unknown",
                "text/plain",
                "image/png",
            ],
            Some("image/png"),
            true,
        ),
        (
            &["image/png", seeddesk_ui::clipboard::PICTURE_TEXT_MIME_TYPE],
            Some("image/png"),
            true,
        ),
        (
            &[seeddesk_ui::clipboard::PICTURE_TEXT_MIME_TYPE, "image/png"],
            Some("image/png"),
            true,
        ),
        (&["image/png"], Some("image/png"), true),
        (
            &["application/pdf", "text/plain", "image/png"],
            Some("text/plain"),
            false,
        ),
        (&["application/pdf"], None, false),
        (&[], None, false),
    ] {
        let vec: Vec<String> = offered.iter().map(|s| (*s).to_owned()).collect();
        let form = preferred_paste_form(&vec);
        assert_eq!(form.map(|f| f.mime_type()), want_mime, "{offered:?}");
        if let Some(form) = form {
            assert_eq!(matches!(form, PasteForm::Image(_)), is_image, "{offered:?}");
            if is_image {
                assert!(matches!(form, PasteForm::Image(k) if k.extension == "png"));
            }
        }
    }

    for kind in CLIPBOARD_IMAGE_KINDS {
        assert_eq!(
            preferred_image_kind(&[kind.mime_type.to_owned()]),
            Some(kind)
        );
        for other in CLIPBOARD_IMAGE_KINDS {
            assert_eq!(
                kind.mime_type == other.mime_type,
                kind.signature.starts_with(other.signature)
            );
        }
    }
    let png = preferred_image_kind(&["image/png".into()]).unwrap();
    let cap2 = seeddesk_core::png::encode_rgba(2, 2, &[9; 16]).unwrap();
    assert!(cap2.starts_with(png.signature) && !b"<html>not a picture".starts_with(png.signature));
    assert_eq!(offered_mime_summary(&["image/png".into()]), "image/png");
    assert_eq!(offered_mime_summary(&[]), "nothing");
    let flood: Vec<_> = (0..64)
        .map(|i| format!("application/x-ünicode-{i}-{}", "z".repeat(64)))
        .collect();
    let summary = offered_mime_summary(&flood);
    assert_eq!(summary.chars().count(), 160);
    assert!(summary.starts_with("application/x-ünicode-0-"));
    let bad_utf8 = [b"before".as_slice(), &[0xff, 0xe2, 0x82], b"after"].concat();
    assert_eq!(
        crate::frontend::clipboard::clipboard_text_from_bytes(bad_utf8).unwrap(),
        "before\u{fffd}\u{fffd}after"
    );

    // Pipe reads (text, image, >2 MiB non-blocking writer thread) and oversized (>4 MP) picture preservation.
    assert_eq!(
        read_clipboard_pipe(written_clipboard_pipe(b"pasted text")).unwrap(),
        "pasted text"
    );
    let cap4 = seeddesk_core::png::encode_rgba(4, 4, &[7; 64]).unwrap();
    assert_eq!(
        read_clipboard_image(written_clipboard_pipe(&cap4)).unwrap(),
        cap4
    );
    assert!(
        matches!(read_clipboard_content(written_clipboard_pipe(&cap4), PasteForm::Image(png)).unwrap(), PastedContent::Image { bytes, .. } if bytes == cap4)
    );
    {
        let payload = vec![0x5a_u8; 2 * 1024 * 1024 + 1];
        let expected = payload.clone();
        let (tx, rx) = crate::events::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(written_clipboard_pipe(&payload));
        });
        let pipe = receive_fixture_completion(&rx).expect("pipe handed over");
        let mut read = Vec::new();
        std::io::Read::read_to_end(
            &mut crate::frontend::clipboard::clipboard_pipe_file(pipe),
            &mut read,
        )
        .unwrap();
        assert_eq!(read, expected);
    }
    {
        const W: u32 = 2050;
        const H: u32 = 2048;
        assert!(u64::from(W) * u64::from(H) > 4 * 1024 * 1024);
        let oversized =
            seeddesk_core::png::encode_rgba(W, H, &vec![0x25; W as usize * H as usize * 4])
                .unwrap();
        assert!(picture_thumbnail(png, &oversized).is_ok());
        let PastedContent::Image { kind, bytes, drawn } =
            read_clipboard_content(written_clipboard_pipe(&oversized), PasteForm::Image(png))
                .unwrap()
        else {
            panic!("expected image");
        };
        let drawn = drawn.expect("normalized thumbnail");
        assert_eq!((kind.mime_type, &bytes), ("image/png", &oversized));
        let dec = decode_png(&bytes, CHAT_PICTURE_DECODE_LIMITS).unwrap();
        assert_eq!((dec.width, dec.height), (W, H));
        let temp = tempfile::tempdir().unwrap();
        let stored = temp.path().join("paste-oversized.png");
        seeddesk_atomic_file::write(&stored, bytes).unwrap();
        assert_eq!(read_transcript_picture(&stored), Some(drawn));
    }

    assert_eq!(
        parse_dropped_file_uri_list(
            b"# File Explorer selection\r\n\r\nfile://localhost/tmp/report%20final.%E2%82%AC\r\n"
        )
        .unwrap(),
        [PathBuf::from("/tmp/report final.€")]
    );
    assert_eq!(
        parse_dropped_file_uri_list(
            b"file:///tmp/one\r\n# a comment\r\nfile:///tmp/two\r\nfile:///tmp/a%20third\r\n"
        )
        .unwrap(),
        ["/tmp/one", "/tmp/two", "/tmp/a third"].map(PathBuf::from),
        "every file of the drop, in the order it names them"
    );
    assert_eq!(
        read_dropped_file_uris(written_clipboard_pipe(b"file:///tmp/a%2Bb.bin\r\n")).unwrap(),
        [PathBuf::from("/tmp/a+b.bin")]
    );
    for (offered, fragment) in [
        (&b""[..], "did not name a file"),
        (&b"https://example.test/file"[..], "only a local file"),
        (&b"file://elsewhere/tmp/file"[..], "only a local file"),
        (&b"file:///tmp/a%2"[..], "incomplete escape"),
        (&b"file:///tmp/a%GG"[..], "invalid escape"),
        (&b"file:///tmp/a%00b"[..], "zero byte"),
        (&b"file:///tmp/a\0b"[..], "zero byte"),
        (&b"file:///tmp/a?revision=2"[..], "query or fragment"),
        (
            &b"file:///tmp/one\nhttps://example.test/two\n"[..],
            "only a local file",
        ),
    ] {
        assert!(parse_dropped_file_uri_list(offered)
            .unwrap_err()
            .to_string()
            .contains(fragment));
    }

    let DrawnPicture {
        width,
        height,
        image,
    } = picture_thumbnail(png_kind(), SCREEN_PNG).unwrap();
    let box_h = PICTURE_ROWS * input_line_height() - PICTURE_INSET * 2;
    assert!(width > 0 && height > 0 && width <= PICTURE_MAX_WIDTH && height <= box_h);
    assert!((f64::from(width) / f64::from(height) - 2.0).abs() < 0.2);
    assert_eq!(
        (image.width, image.height),
        (
            (width * PICTURE_SAMPLE) as u32,
            (height * PICTURE_SAMPLE) as u32
        )
    );
    assert_eq!(
        image.rgb.len(),
        image.width as usize * image.height as usize * 3
    );
    assert_eq!(fitted_size(4000, 100, 190, 66).unwrap(), (190, 5));
    assert_eq!(fitted_size(100, 4000, 190, 66).unwrap(), (2, 66));
    assert_eq!(fitted_size(1, 100_000, 190, 66).unwrap(), (1, 66));
    assert!(fitted_size(0, 10, 190, 66).is_err());
    for kind in CLIPBOARD_IMAGE_KINDS
        .iter()
        .filter(|k| k.mime_type != "image/png")
    {
        assert!(picture_thumbnail(kind, SCREEN_PNG).is_err());
    }
}

#[test]
fn rich_marks_widget_inspection_transcript_inlays_and_field_layout() {
    let font = test_font();
    let mark = next_picture_mark(&[]).unwrap();

    assert!(is_picture_mark(mark) && mark.is_control() && !mark.is_whitespace());
    assert_eq!(
        sanitize_pasted_message(&format!("/home/x.png{mark}/home/y.png")),
        "/home/x.png /home/y.png"
    );
    assert_eq!(sanitize_clipboard_text(&mark.to_string()), " ");
    let pics = vec![picture(mark, "/state/paste-7.png", 40, 20)];
    assert_eq!(
        resolve_pictures("open /home/x.png please", &pics),
        "open /home/x.png please"
    );
    assert_eq!(
        resolve_pictures(&format!("look {mark} here"), &pics),
        "look /state/paste-7.png here"
    );
    assert_eq!(resolve_pictures(&format!("a{mark}b"), &[]), "ab");

    {
        let payload = WidgetInspectionPayload {
            build_id: build_id().to_owned(),
            nodes: vec![mutator_widget_node(
                "Mutator window",
                "window",
                true,
                Area {
                    x: 0,
                    y: 0,
                    width: 10,
                    height: 10,
                },
                vec![WidgetSource::at(
                    build_id(),
                    file!(),
                    line!(),
                    column!(),
                    WidgetSourcePurpose::HitTest,
                )],
            )],
        };
        let enc = encode_widget_inspection_payload(&payload, (5.0, 5.0)).unwrap();
        assert_eq!(
            serde_json::from_str::<WidgetInspectionPayload>(&enc).unwrap(),
            payload
        );
        assert!(format!(
            "{:#}",
            encode_widget_inspection_payload(&payload, (10.0, 5.0)).unwrap_err()
        )
        .contains("every widget hierarchy level must contain"));

        let source = |line, purpose| WidgetSource {
            build_id: "deadbeef".into(),
            file: "crates/seeddesk-mutator/src/main.rs".into(),
            line,
            column: 7,
            purpose,
        };
        let node = |label: &str, role: &str, line| WidgetNode {
            label: label.into(),
            role: role.into(),
            interactive: role == "button",
            sources: vec![
                source(line, WidgetSourcePurpose::Draw),
                source(line + 1, WidgetSourcePurpose::Action),
            ],
            region: WidgetRegion::logical(WidgetRect {
                x: 10,
                y: 20,
                width: 80,
                height: 30,
            }),
        };
        let mut item = picture(mark, "", PICTURE_MAX_WIDTH, 50);
        item.widget = Some(WidgetSelection {
            inspection: seeddesk_core::widget_inspection::WidgetInspection {
                application_id: "org.seeddesk.Mutator".into(),
                build_id: "abc123".into(),
                desktop_ancestors: 1,
                nodes: vec![
                    node("Header", "container", 100),
                    node("Point at...", "button", 200),
                ],
            },
            window: None,
            selected: 1,
        });
        let resolved = resolve_pictures(&format!("Make this greener: {mark}"), &[item]);
        for expected in [
            "application=org.seeddesk.Mutator build=abc123 selected=2/2",
            "1. Header (container, visual) [SeedDesk desktop]",
            "2. Point at... (button, interactive selected) [application-supplied]",
            "draw: crates/seeddesk-mutator/src/main.rs:200:7 (build deadbeef)",
            "action: crates/seeddesk-mutator/src/main.rs:201:7 (build deadbeef)",
        ] {
            assert!(resolved.contains(expected), "{resolved}");
        }
        assert!(!resolved.contains(mark));
    }

    {
        let temp = tempfile::tempdir().unwrap();
        let pic1 = attached_picture(temp.path(), "agent-picture-1.png");
        let mut c = Chat::new(ChatAgent::chosen(AgentModel::ClaudeOpus));
        c.messages.push(ChatMessage {
            speaker: Speaker::Agent,
            text: pic1.display().to_string(),
            item_id: Some("seeddesk-picture:test".into()),
            model: Some(AgentModel::ClaudeOpus),
            at_unix_ms: None,
        });
        c.picture_cache
            .borrow_mut()
            .prime(&pic1, read_transcript_picture(&pic1).unwrap());
        let (w, h) = (980, 720);
        let tr = test_layout_transcript(&font, &c, w, h);
        let key = TranscriptInlayKey { block: 0, inlay: 0 };
        let off = tr.offset_from_end(c.scroll);
        let mini = placed_inlay_area(&tr, DEFAULT_SIDEBAR_WIDTH, w, off, key).unwrap();
        assert_eq!(
            placed_inlay_at(
                &tr,
                DEFAULT_SIDEBAR_WIDTH,
                w,
                off,
                f64::from(mini.x + mini.width / 2),
                f64::from(mini.y + mini.height / 2)
            ),
            Some(TranscriptInlayHit { key, picture: true })
        );
        assert!(ClickTarget::TranscriptPicture(key).is_button());
        let dec = read_full_transcript_picture(&pic1, (1600, 1080)).unwrap();
        assert_eq!((dec.width, dec.height), (80, 40));
        let fit = read_full_transcript_picture(&pic1, (10, 5)).unwrap();
        assert_eq!((fit.width, fit.height), (10, 5));
        assert_eq!(read_full_transcript_picture(&pic1, (80, 40)).unwrap(), dec);
        let viewer = picture_viewer_layout(DEFAULT_SIDEBAR_WIDTH, w as u32, h as u32);
        let full = viewer.fitted_picture(&dec).unwrap();
        assert!(
            viewer.card.contains(
                f64::from(full.x + full.width / 2),
                f64::from(full.y + full.height / 2)
            ) && full.width > mini.width
        );

        let pic2 = attached_picture(temp.path(), "agent-picture-2.png");
        let mut c2 = chat();
        assert!(c2.complete_assistant_item("answer", "Here is what I found."));
        assert!(c2.complete_assistant_item("seeddesk-picture:test", &pic2.display().to_string()));
        assert_eq!(
            (
                c2.messages.len(),
                c2.messages[0].text.as_str(),
                c2.messages[1].speaker
            ),
            (2, "Here is what I found.", Speaker::Agent)
        );
        c2.picture_cache
            .borrow_mut()
            .prime(&pic2, read_transcript_picture(&pic2).unwrap());
        let l2 = test_layout_transcript(&font, &c2, w, h);
        assert_eq!(l2.blocks.len(), 2);
        assert!(matches!(
            &l2.blocks[1].inlays[0].kind,
            MessageInlayKind::Picture(_)
        ));

        let exp = format_widget_selection(&pointed_widget("Codex usage"));
        let mut c3 = Chat::new(ChatAgent::chosen(AgentModel::ClaudeOpus));
        c3.messages.push(test_message(
            Speaker::User,
            format!("Why is this wrong?\n{exp}"),
        ));
        let l3 = test_layout_transcript(&font, &c3, w, h);
        let off3 = l3.offset_from_end(c3.scroll);
        let area = placed_inlay_area(&l3, DEFAULT_SIDEBAR_WIDTH, w, off3, key).unwrap();
        assert_eq!(
            placed_inlay_at(
                &l3,
                DEFAULT_SIDEBAR_WIDTH,
                w,
                off3,
                f64::from(area.x) + 2.0,
                f64::from(area.y) + 2.0
            ),
            Some(TranscriptInlayHit {
                key,
                picture: false
            })
        );
        assert_eq!(
            placed_inlay_at(
                &l3,
                DEFAULT_SIDEBAR_WIDTH,
                w,
                off3,
                f64::from(area.x) - 2.0,
                f64::from(area.y) + 2.0
            ),
            None
        );
        assert!(!ClickTarget::TranscriptInlay(key).is_button());
        assert_eq!(laid_out_inlay_expansion(&l3, key), Some(&*exp));
        let lines = message_inlay_card_lines(&font, &exp, w, h);
        assert!(lines
            .first()
            .is_some_and(|f| exp.starts_with(f.trim_end_matches('…'))));
        assert_eq!(lines.len(), exp.lines().count());
        let card = message_inlay_card(&font, w, h, area, &lines);
        assert!(
            card.x >= HOVER_CARD_MARGIN
                && card.y >= HOVER_CARD_MARGIN
                && card.x + card.width <= w - HOVER_CARD_MARGIN
                && card.y + card.height <= h - HOVER_CARD_MARGIN
        );
        let deep = (1..=40)
            .map(|l| format!("  {l}. a level of the hierarchy"))
            .collect::<Vec<_>>()
            .join("\n");
        let cramped = message_inlay_card_lines(&font, &deep, 320, 160);
        assert!(
            cramped.len() < deep.lines().count()
                && cramped.last().is_some_and(|l| l.contains("more lines"))
        );
        assert!(
            message_inlay_card(&font, 320, 160, area, &cramped).height
                <= 160 - HOVER_CARD_MARGIN * 2
        );

        let pic3 = attached_picture(temp.path(), "paste-1.png");
        let msg = format!("see {} here", pic3.display());
        let mut c4 = Chat::new(ChatAgent::chosen(AgentModel::ClaudeOpus));
        c4.messages.push(test_message(Speaker::User, msg.clone()));
        c4.picture_cache
            .borrow_mut()
            .prime(&pic3, read_transcript_picture(&pic3).unwrap());
        let l4 = test_layout_transcript(&font, &c4, 1600, 900);
        assert_eq!(l4.blocks[0].lines.len(), 1);
        assert!(l4.blocks[0].lines[0].text.chars().any(is_picture_mark));
        let mut swept = LineSelection::begin(TextPosition { line: 0, byte: 0 });
        swept.drag_to(TextPosition {
            line: 0,
            byte: l4.blocks[0].lines[0].text.len(),
        });
        assert_eq!(
            try_selected_transcript_text(swept, &l4, usize::MAX).unwrap(),
            msg
        );

        let written = "one two three four five six seven eight nine ten eleven twelve\nthirteen";
        let mut c5 = Chat::new(ChatAgent::chosen(AgentModel::ClaudeOpus));
        for text in [written, "fourteen"] {
            c5.messages.push(test_message(Speaker::User, text));
        }
        let l5 = test_layout_transcript(&font, &c5, 420, 720);
        let bl = &l5.blocks[0].lines;
        assert!(bl.len() > 2);
        let copied = |to: TextPosition| {
            let mut s = LineSelection::begin(TextPosition { line: 0, byte: 0 });
            s.drag_to(to);
            try_selected_transcript_text(s, &l5, usize::MAX).unwrap()
        };
        assert_eq!(
            copied(TextPosition {
                line: bl.len() - 1,
                byte: bl[bl.len() - 1].text.len()
            }),
            written
        );
        let partial = copied(TextPosition {
            line: 1,
            byte: bl[1].text.len(),
        });
        assert!(written.starts_with(&partial) && !partial.contains('\n'));
        let next = &l5.blocks[1].lines;
        assert_eq!(
            copied(TextPosition {
                line: bl.len() + next.len() - 1,
                byte: next[next.len() - 1].text.len()
            }),
            format!("{written}\nfourteen")
        );
    }

    {
        let width = i32::try_from(INITIAL_WIDTH).unwrap();
        let pictures = vec![picture(mark, "/state/paste-7.png", 100, 50)];
        assert_eq!(
            draft_advance(&font, input_text_size(), &pictures)(mark),
            (100 + PICTURE_GAP * 2) as f32
        );
        let ten = mark.to_string().repeat(10);
        let lines = message_field_lines(&font, &ten, &pictures, DEFAULT_SIDEBAR_WIDTH, width);
        let room = input_text_width(DEFAULT_SIDEBAR_WIDTH, width) as f32;
        assert!(
            lines.len() > 1
                && lines.iter().all(|l| draft_width(
                    &font,
                    &ten[l.clone()],
                    input_text_size(),
                    &pictures
                ) <= room)
        );
        let written = format!("look {mark} at\nthis");
        let wlines = message_field_lines(&font, &written, &pictures, DEFAULT_SIDEBAR_WIDTH, width);
        assert_eq!(
            draft_line_rows(&written, &wlines, &pictures),
            vec![PICTURE_ROWS, 1]
        );
        assert_eq!(
            draft_line_rows("plain\ntext", &[0..5, 6..10], &pictures),
            vec![1, 1]
        );
        assert_eq!(draft_line_rows(&written, &wlines, &[]), vec![1, 1]);

        let wide = picture(mark, "/state/paste-1.png", PICTURE_MAX_WIDTH, 11);
        let square = picture(mark, "/state/paste-2.png", 40, 40);
        let tall = picture(
            mark,
            "/state/paste-3.png",
            100,
            PICTURE_ROWS * input_line_height() - PICTURE_INSET * 2,
        );
        assert_eq!(
            (
                picture_line_rows(&wide),
                picture_line_rows(&square),
                picture_line_rows(&tall)
            ),
            (1, 2, PICTURE_ROWS)
        );
        let w2 = format!("look {mark} at");
        let w2l = message_field_lines(
            &font,
            &w2,
            std::slice::from_ref(&wide),
            DEFAULT_SIDEBAR_WIDTH,
            width,
        );
        assert_eq!(
            draft_line_rows(&w2, &w2l, std::slice::from_ref(&wide)),
            vec![1]
        );
        let second = char::from_u32(u32::from(mark) + 1).unwrap();
        let mut tall2 = tall.clone();
        tall2.mark = second;
        let both = format!("{mark}{second}");
        assert_eq!(
            draft_line_rows(
                &both,
                std::slice::from_ref(&(0..both.len())),
                &[wide.clone(), tall2]
            ),
            vec![PICTURE_ROWS]
        );
        let baseline = |rows: i32| (rows - 1) * input_line_height() + input_text_baseline();
        for (rows, item) in [(1, &wide), (2, &square), (PICTURE_ROWS, &tall)] {
            let top = picture_top(0, rows, item.height);
            assert!(
                top >= 0
                    && top + item.height <= rows * input_line_height()
                    && top + item.height >= baseline(rows)
            );
        }
        assert_eq!(picture_top(0, PICTURE_ROWS, tall.height), PICTURE_INSET);

        assert_eq!(
            try_attachment_message_text(&Editor::with_text("look at".into()), &mark.to_string())
                .unwrap(),
            format!(" {mark} ")
        );
        let path = "/state/mutator-attachments/chat/paste-7.png";
        assert_eq!(
            try_attachment_message_text(&Editor::with_text("look at".into()), path).unwrap(),
            format!(" {path} ")
        );
        assert_eq!(
            try_attachment_message_text(&Editor::with_text("look at ".into()), path).unwrap(),
            format!("{path} ")
        );
        assert_eq!(
            try_attachment_message_text(&Editor::default(), path).unwrap(),
            format!("{path} ")
        );
        let mut ed = Editor::with_text("look at that thing".into());
        ed.move_to_start(false);
        ed.move_word_right(false);
        ed.move_word_right(true);
        assert_eq!(ed.selected_text(), Some(" at"));
        assert_eq!(
            try_attachment_message_text(&ed, path).unwrap(),
            format!(" {path}")
        );
    }
}

#[test]
fn key_repeat_panic_details_codex_contract_and_worktree_paste_references() {
    // Key repeat places, disable handling, and clock-wrap release duration.
    for (picker, field, find, expected) in [
        (false, None, false, Some(RepeatPlace::Window)),
        (true, None, false, None),
        (
            true,
            Some(NewAppField::Title),
            false,
            Some(RepeatPlace::NewAppField(NewAppField::Title)),
        ),
        (
            true,
            Some(NewAppField::Description),
            false,
            Some(RepeatPlace::NewAppField(NewAppField::Description)),
        ),
        (true, Some(NewAppField::Models), false, None),
        (false, None, true, Some(RepeatPlace::FindQuery)),
        (true, None, true, None),
        (
            true,
            Some(NewAppField::Title),
            true,
            Some(RepeatPlace::NewAppField(NewAppField::Title)),
        ),
    ] {
        assert_eq!(key_repeat_place(picker, field, find), expected);
    }
    assert_ne!(
        key_repeat_place(true, Some(NewAppField::Title), false),
        key_repeat_place(true, Some(NewAppField::Description), false)
    );
    assert_ne!(
        key_repeat_place(true, Some(NewAppField::Title), false),
        key_repeat_place(false, None, false)
    );
    assert_ne!(
        key_repeat_place(false, None, true),
        key_repeat_place(false, None, false)
    );
    assert_eq!(RepeatSchedule::from_info(RepeatInfo::Disable), None);

    let mut press = key(Keysym::BackSpace, None);
    press.raw_code = 14;
    press.time = u32::MAX - 1_199;
    let held = HeldKey {
        event: press,
        place: RepeatPlace::Window,
        pressed: seeddesk_core::clock::behaviour(),
        delivered: 0,
    };
    let mut release = key(Keysym::BackSpace, None);
    release.raw_code = 14;
    release.time = 400;
    let held_for = held.release_duration(&release).unwrap();
    assert_eq!(
        (held_for, repetitions_owed(schedule(), held_for)),
        (Duration::from_millis(1_600), 26)
    );
    release.raw_code = 15;
    assert_eq!(held.release_duration(&release), None);

    let s_panic = std::panic::catch_unwind(|| panic!("render invariant failed")).unwrap_err();
    assert_eq!(
        mutator_panic_detail(s_panic.as_ref()),
        "render invariant failed"
    );
    let o_panic = std::panic::catch_unwind(|| std::panic::panic_any(42_u32)).unwrap_err();
    assert_eq!(
        mutator_panic_detail(o_panic.as_ref()),
        "non-string panic payload"
    );
    let contract = crate::agents::MUTATOR_DEVELOPER_INSTRUCTIONS;
    let req = thread_start_request(
        Path::new("/workspace/SeedDesk"),
        AgentModel::CodexSol,
        contract,
    );
    assert_eq!(
        (
            &req["method"],
            req.pointer("/params/cwd"),
            req.pointer("/params/developerInstructions")
        ),
        (
            &json!("thread/start"),
            Some(&json!("/workspace/SeedDesk")),
            Some(&json!(contract))
        )
    );

    // Pasted worktree paths -> chat references, strict matching, and mark exhaustion fallback.
    let held_id = "00000000000000000000000000000003";
    let worktree = PathBuf::from(format!("/tmp/fixture-worktrees/SeedDesk/chat-1-{held_id}"));
    let pasted = format!("Compare {} with this one", worktree.display());
    let runs = split_pasted_references(&pasted, |cand| {
        chat_at_worktree_path(
            [(held_id, false, false)],
            |i| (i == 0).then_some(worktree.as_path()),
            Path::new(cand),
        )
        .map(PastedReference::Chat)
    });
    assert_eq!(
        runs,
        vec![
            PastedRun::Text("Compare "),
            PastedRun::Reference {
                word: worktree.to_str().unwrap(),
                reference: PastedReference::Chat(0)
            },
            PastedRun::Text(" with this one")
        ]
    );
    let mark = char::from_u32(PICTURE_MARK_FIRST).unwrap();
    let mut marks = [mark].into_iter();
    let comp = composed_pasted_draft(&runs, || marks.next()).unwrap();
    assert_eq!(
        (comp.text.as_str(), comp.links),
        (
            format!("Compare {mark} with this one").as_str(),
            vec![(mark, PastedReference::Chat(0))]
        )
    );
    let pic = DraftPicture {
        mark,
        widget: None,
        chat: Some(DraftChatLink {
            identity: held_id.into(),
            title: "Printer discovery".into(),
        }),
        wishlist: None,
        path: PathBuf::new(),
        video: false,
        width: 10,
        height: 10,
        image: Thumbnail::new(1, 1, vec![0, 0, 0]),
    };
    assert_eq!(
        resolve_pictures(&comp.text, &[pic]),
        format!("Compare [Chat: Printer discovery](chat:{held_id}) with this one")
    );

    let deleting = "00000000000000000000000000000007";
    let storage = "/home/seeddesk/projects/.seeddesk-mutator-worktrees/SeedDesk";
    let worktrees = [
        PathBuf::from(format!("{storage}/chat-54-{held_id}")),
        PathBuf::from(format!("{storage}/chat-55-{deleting}")),
    ];
    let split = |text: &str| {
        split_pasted_references(text, |cand| {
            chat_at_worktree_path(
                [(held_id, false, false), (deleting, false, true)],
                |i| worktrees.get(i).map(PathBuf::as_path),
                Path::new(cand),
            )
            .map(PastedReference::Chat)
        })
        .into_iter()
        .filter_map(|r| match r {
            PastedRun::Reference {
                reference: PastedReference::Chat(c),
                ..
            } => Some(c),
            _ => None,
        })
        .collect::<Vec<_>>()
    };
    for (input, expected) in [
        (format!("{storage}/chat-54-{held_id}"), vec![0]),
        (format!("{storage}/chat-54-{held_id}/src/main.rs"), vec![]),
        (format!("{storage}/chat-55-{deleting}"), vec![]),
        (format!("/tmp/fixture-worktrees/SeedDesk/chat-54-{held_id}"), vec![]),
        (format!("{storage}/chat-54-99999999999999999999999999999999"), vec![]),
        (format!("see-{storage}/chat-54-{held_id}"), vec![]),
        (format!("`{storage}/chat-54-{held_id}/`, and"), vec![0]),
        (format!("{storage}/chat-54-{held_id}\n{storage}/chat-55-{deleting}\n{storage}/chat-54-{held_id}"), vec![0, 0]),
    ] {
        assert_eq!(split(&input), expected, "{input}");
    }

    let path = worktree.to_str().unwrap();
    let last_mark = char::from_u32(PICTURE_MARK_LAST).unwrap();
    let mut one = [last_mark].into_iter();
    let exhaust = composed_pasted_draft(
        &[
            PastedRun::Reference {
                word: path,
                reference: PastedReference::Chat(0),
            },
            PastedRun::Text(" and "),
            PastedRun::Reference {
                word: path,
                reference: PastedReference::Chat(0),
            },
        ],
        || one.next(),
    )
    .unwrap();
    assert_eq!(
        (exhaust.text, exhaust.links),
        (
            format!("{last_mark} and {path}"),
            vec![(last_mark, PastedReference::Chat(0))]
        )
    );
}

#[test]
fn headless_large_clipboard_pictures_and_extreme_composer_slices() {
    seeddesk_test_seal::seal_test!();

    {
        let mut w = HeadlessMutator::open();
        let id = "92929292929292929292929292929292";
        let idx = w.store_chat(id);
        w.mutator.select_chat(idx);
        let text = "A complete pasted line.\n".repeat(64 * 1024);
        assert!(text.len() > 1024 * 1024);
        assert!(w.mutator.set_clipboard(text.clone()));
        assert_eq!(
            w.mutator.copy_source.as_ref().unwrap().1.bytes(),
            text.as_bytes()
        );
        w.mutator.paste_clipboard();
        assert_eq!(w.mutator.chats[idx].chat.input.text(), text);
        assert!(
            w.mutator.chats[idx]
                .chat
                .message_field_layout(
                    &w.mutator.font,
                    w.mutator.sidebar_width,
                    w.mutator.width as i32
                )
                .loading
        );
        let content = read_clipboard_content(
            written_clipboard_pipe(text.as_bytes()),
            PasteForm::Text("text/plain;charset=utf-8"),
        )
        .unwrap();
        w.mutator.chats[idx].chat.input.select_all();
        let dest = w.mutator.paste_destination(id);
        deliver_paste_event(&mut w, dest, id, Ok(content));
        assert_eq!(w.mutator.chats[idx].chat.input.text(), text);
        let mut cp = DurableFrontendDraftFile::empty("550e8400-e29b-41d4-a716-446655440092");
        cp.chats
            .insert(id.into(), durable_test_draft(&text, text.len(), text.len()));
        cp.validate(&cp.frontend).unwrap();
    }

    // Clipboard read failure preserves existing edit and reports notice.
    {
        let mut w = HeadlessMutator::open();
        let id = "93939393939393939393939393939393";
        let idx = w.store_chat(id);
        w.mutator.select_chat(idx);
        w.mutator.deliver_paste(id, "keep my draft");
        w.mutator.chats[idx].chat.input.select_all();
        let before = w.mutator.chats[idx].chat.input.clone();
        let dest = w.mutator.paste_destination(id);
        deliver_paste_event(
            &mut w,
            dest,
            id,
            Err(io::Error::other("Not enough memory to read the clipboard")),
        );
        assert_eq!(w.mutator.chats[idx].chat.input, before);
        assert!(w
            .mutator
            .notice
            .as_deref()
            .is_some_and(|n| n.contains("Not enough memory")));
    }

    // >32 MiB PNG attaches whole and preserves SHA-256 hash.
    {
        let mut w = HeadlessMutator::open();
        let id = "94949494949494949494949494949494";
        let idx = w.store_chat(id);
        w.mutator.select_chat(idx);
        let png = png_with_large_ancillary_chunk(33 * 1024 * 1024 + 7);
        let expected_len = png.len();
        let expected_hash = <sha2::Sha256 as sha2::Digest>::digest(&png);
        let content = read_clipboard_content(
            written_clipboard_pipe(&png),
            PasteForm::Image(&CLIPBOARD_IMAGE_KINDS[0]),
        )
        .unwrap();
        drop(png);
        let PastedContent::Image { kind, bytes, drawn } = content else {
            panic!("expected PNG")
        };
        assert_eq!(bytes.len(), expected_len);
        assert!(drawn.is_some());
        w.mutator.deliver_attachment(id, kind, bytes, drawn, None);
        let drafts = crate::frontend::headless::Lane::Drafts;
        assert_eq!(
            (w.run(drafts), w.deliver(drafts)),
            ("stage-attachment".to_owned(), "stage-attachment".to_owned())
        );
        let FrontendDraftOperationResult::AttachmentStaged {
            prepared,
            presentation,
        } = w
            .mutator
            .workers
            .draft_operation_receiver
            .try_recv()
            .unwrap()
        else {
            panic!("staging refused");
        };
        assert!(w
            .mutator
            .insert_staged_attachment(id, &prepared, presentation));
        let path = prepared.publish_before_transcript().unwrap();
        let stored = read_owned_file(&path, "regression picture").unwrap();
        assert_eq!(
            (
                stored.len(),
                <sha2::Sha256 as sha2::Digest>::digest(&stored)
            ),
            (expected_len, expected_hash)
        );
        assert_eq!(
            w.mutator.chats[idx].chat.draft_message().trim(),
            path.display().to_string()
        );
    }

    // Extreme single-row drafts stay responsive to Left/Right and painting while loading.
    for text in [
        " ".repeat(5_000_000),
        format!("a{}", "\u{301}".repeat(1_000_000)),
    ] {
        let mut w = HeadlessMutator::open();
        w.focus();
        let idx = w.store_chat("41414141414141414141414141414143");
        w.mutator.active_chat = Some(idx);
        w.mutator.chats[idx].chat.input = Editor::with_text(text.clone());
        assert!(
            w.mutator.chats[idx]
                .chat
                .message_field_layout(
                    &w.mutator.font,
                    w.mutator.sidebar_width,
                    w.mutator.width as i32
                )
                .loading
        );
        for key in [Keysym::Left, Keysym::Right] {
            let before = w.mutator.chats[idx].chat.input.caret();
            w.press_key(key, None);
            let after = w.mutator.chats[idx].chat.input.caret();
            if key == Keysym::Left {
                assert!(after < before);
            } else {
                assert!(after > before && after == text.len());
            }
            w.draw();
            let _frame = w.window_frame();
            assert!(
                w.mutator.chats[idx]
                    .chat
                    .draft_geometry
                    .borrow()
                    .geometry
                    .loading
            );
            assert_eq!(w.mutator.chats[idx].chat.input.text(), text);
        }
    }
}

#[test]
fn headless_video_recovery_delayed_restoration_and_personal_openings() {
    seeddesk_test_seal::seal_test!();

    // Recovered staged video survives next checkpoint, lock-refusal error, and second recovery.
    {
        let mut w = HeadlessMutator::open();
        let id = "62626262626262626262626262620618";
        let idx = w.store_chat(id);
        w.mutator.select_chat(idx);
        w.settle_filesystem();
        let store = w.mutator.chat_store.clone();
        let fe = w.mutator.draft_checkpoint.frontend.clone();
        let dir = store.attachment_directory(id).unwrap();
        let src = store.directory.join("源 video.mp4");
        seeddesk_atomic_file::write(&src, b"staged whole video").unwrap();
        let mut prep = PreparedAttachment::stage_dropped_file(&dir, &src, 618).unwrap();
        let path = prep.final_path();
        let reference = prep.reference().clone();
        let mark = char::from_u32(PICTURE_MARK_FIRST).unwrap();
        let text = format!("keep {mark}");
        let mut draft = durable_test_draft(&text, text.len(), 0);
        draft
            .pictures
            .push(saved_video_draft(mark, reference.leaf.clone()));
        draft.stages.push(reference.clone());
        let base_rev = read_frontend_draft_file(&store, &fe).unwrap().revision;
        let mut cp = DurableFrontendDraftFile::empty(&fe);
        cp.revision = base_rev + 1;
        cp.chats.insert(id.to_owned(), draft);
        replace_frontend_draft_file(&store, base_rev, &cp).unwrap();
        prep.checkpoint_committed();
        w.mutator.chats[idx].chat.input = Editor::with_text(format!("keep {}", path.display()));
        assert!(w.mutator.draft_references_prepared_attachment(&prep));
        w.mutator.chats[idx].chat.input = Editor::default();
        drop(prep);
        assert!(!path.exists());
        let restored = restore_frontend_drafts(&store, &fe, &test_font(), |_| {
            anyhow::bail!("injected timeout")
        })
        .unwrap();
        assert!(!path.exists());
        assert_eq!(
            fs::read(crate::attachments::draft_attachment_source(&path).unwrap()).unwrap(),
            b"staged whole video"
        );
        w.mutator.draft_checkpoint = restored.checkpoint;
        w.mutator
            .deferred_attachment_stages
            .push_back(reference.clone());
        w.mutator.restored_drafts = restored.chats;
        w.mutator.apply_restored_drafts();
        assert!(w
            .mutator
            .notice
            .as_deref()
            .unwrap()
            .contains("preview of a video"));
        let visible = w.mutator.chats[idx].chat.input.text().to_owned();
        assert_eq!(visible, format!("keep {}", path.display()));
        let mut next = w.mutator.current_draft_checkpoint().unwrap();
        assert!(next.chats[id].pictures.is_empty() && next.chats[id].stages == [reference]);
        next.revision = base_rev + 2;
        let lock = frontend_draft_lock_path(&store, &fe).unwrap();
        fs::remove_file(&lock).unwrap();
        fs::create_dir(&lock).unwrap();
        assert!(replace_frontend_draft_file(&store, base_rev + 1, &next).is_err());
        assert_eq!(
            read_frontend_draft_file(&store, &fe).unwrap().revision,
            base_rev + 1
        );
        assert_eq!(w.mutator.chats[idx].chat.input.text(), visible);
        fs::remove_dir(&lock).unwrap();
        replace_frontend_draft_file(&store, base_rev + 1, &next).unwrap();
        let second = restore_frontend_drafts(&store, &fe, &test_font(), |_| {
            panic!("plain path must not thumbnail")
        })
        .unwrap();
        assert_eq!(
            (second.chats[id].input.text(), &second.chats[id].notice),
            (visible.as_str(), &None)
        );
        assert_eq!(
            resolve_pictures(second.chats[id].input.text(), &second.chats[id].pictures),
            visible
        );
    }

    // Recovery preview notice waits for its chat and is consumed once.
    {
        let mut w = HeadlessMutator::open();
        let sel = w.store_chat("63636363636363636363636363630618");
        let rec = w.store_chat("64646464646464646464646464640618");
        w.mutator.select_chat(sel);
        w.mutator.notice = Some(crate::frontend::notice::Notice::raw(
            "an unrelated failure".into(),
        ));
        let id = w.mutator.chats[rec].identity().to_owned();
        w.mutator.restored_drafts.insert(id.clone(), RestoredChatDraft {
            personal_opening: false,
            provisional: None,
            notice: Some("The previews of 2 videos in this unsent message could not be restored, so the message now names their files instead.".into()),
            input: Editor::with_text("keep both file paths".into()),
            pictures: Vec::new(),
            pending_submit: None,
        });
        w.mutator.apply_restored_drafts();
        assert_eq!(w.mutator.notice.as_deref(), Some("an unrelated failure"));
        assert!(w.mutator.restored_draft_notices.contains_key(&id));
        w.mutator.select_chat(rec);
        assert!(w
            .mutator
            .notice
            .as_deref()
            .unwrap()
            .contains("previews of 2 videos"));
        assert!(!w.mutator.restored_draft_notices.contains_key(&id));
        w.mutator.select_chat(sel);
        w.mutator.select_chat(rec);
        assert_eq!(w.mutator.notice, None);
    }

    // Delayed chat restoration preserves every utility page opened since startup, and explicit nav supersedes refused restore.
    {
        let pages: [fn(&mut Mutator); 8] = [
            Mutator::open_test_jobs,
            Mutator::open_flake_hunt,
            Mutator::open_release_gate,
            Mutator::open_wishlist,
            Mutator::select_merge_manager,
            Mutator::select_settings,
            Mutator::toggle_archive_view,
            Mutator::open_picker,
        ];
        let page = |m: &Mutator| {
            (
                m.test_jobs.is_some(),
                m.flake_hunt.is_some(),
                m.release_gate_open,
                m.wishlist.is_some(),
                m.manager_open,
                m.settings_open,
                m.archive_open,
                m.picker.is_some(),
            )
        };
        let sel_of = |m: &Mutator| {
            (
                m.test_jobs.as_ref().map(|p| p.tab),
                m.flake_hunt.as_ref().and_then(|p| p.repair_model),
                m.release_gate_open,
                m.wishlist.as_ref().and_then(|p| p.selected.clone()),
                m.manager_detail.as_ref().map(|e| e.key),
                m.settings.page,
                m.archive_workspaces_only,
            )
        };
        for (i, open) in pages.into_iter().enumerate() {
            let mut h = HeadlessMutator::open();
            h.mutator.settings.enabled_providers = Backend::ALL.into();
            let id = "0000000000000000000000000000f579";
            h.mutator.restored_active_chat = Some(id.into());
            h.mutator.apply_restored_drafts();
            assert_eq!(h.mutator.active_chat, None);
            open(&mut h.mutator);
            match i {
                0 => h.mutator.test_jobs.as_mut().unwrap().tab = crate::TestJobsTab::Queue,
                1 => {
                    h.mutator.flake_hunt.as_mut().unwrap().repair_model =
                        Some(AgentModel::CodexSol61)
                }
                3 => {
                    let store = crate::harness_wishlist::WishlistStore::open(
                        &h.mutator.chat_store.shared_state_directory,
                    )
                    .unwrap();
                    let entry = store
                        .add(
                            crate::harness_wishlist::Contributor::chat(&"c".repeat(32)),
                            "Selected entry",
                            "Gap",
                            "Keep",
                            "Help",
                        )
                        .unwrap();
                    h.mutator.open_wishlist_entry(&entry.id);
                    h.settle_filesystem();
                }
                4 => {
                    h.mutator.manager_detail = Some(crate::manager::ManagerEntryDetail {
                        key: 77,
                        title: "A retained manager entry".into(),
                        title_source: None,
                        proposal: None,
                        identity: "fixture entry".into(),
                        identity_facts: None,
                        lines: vec!["Read this captured output".into()],
                        scroll: 0usize.into(),
                        mode: crate::manager::ManagerDetailMode::Held,
                        newer_output: false,
                        refresh_on_follow: false,
                        content_revision: 1,
                        wrapped_rows: Default::default(),
                        following: None,
                        selection: None,
                    });
                }
                5 => h.mutator.select_settings_page(SettingsPage::Storage),
                6 => h.mutator.archive_workspaces_only = true,
                _ => {}
            }
            let before = page(&h.mutator);
            assert!(
                [before.0, before.1, before.2, before.3, before.4, before.5, before.6, before.7][i]
            );
            let sel_before = sel_of(&h.mutator);
            let idx = h.store_chat(id);
            h.mutator.poll_frontend_drafts();
            assert_eq!(
                (h.mutator.active_chat, &h.mutator.restored_active_chat),
                (Some(idx), &None)
            );
            assert_eq!((page(&h.mutator), sel_of(&h.mutator)), (before, sel_before));
            h.mutator.select_chat(idx);
            assert!(
                h.mutator.test_jobs.is_none()
                    && h.mutator.flake_hunt.is_none()
                    && !h.mutator.release_gate_open
                    && h.mutator.wishlist.is_none()
            );
        }

        let mut h = HeadlessMutator::open();
        let id = "0000000000000000000000000000f57a";
        let idx = h.store_chat(id);
        h.mutator.restored_active_chat = Some(id.into());
        h.settle_filesystem();
        h.settle_filesystem();
        h.mutator
            .filesystem(
                format!("archive:{id}"),
                crate::frontend::filesystem::ProgressLabel::navigation("progress.Saving…"),
                || (),
                |_, _| {},
            )
            .unwrap();
        h.mutator.apply_restored_drafts();
        assert_eq!(
            (
                h.mutator.active_chat,
                h.mutator.restored_active_chat.as_deref()
            ),
            (None, Some(id))
        );
        step_filesystem(&mut h);
        let other = h.store_chat("0000000000000000000000000000f57b");
        h.mutator.select_chat(other);
        h.mutator.apply_restored_drafts();
        assert_eq!(
            (h.mutator.active_chat, &h.mutator.restored_active_chat),
            (Some(other), &None)
        );
        assert_ne!(h.mutator.active_chat, Some(idx));
    }

    {
        let mut w = HeadlessMutator::open();
        let idx = w.store_chat(&"a".repeat(32));
        let id = w.mutator.chats[idx].identity().to_owned();
        let fe = w.mutator.draft_checkpoint.frontend.clone();
        let store = w.mutator.chat_store.clone();
        let mut draft = durable_test_draft("personal opening", 16, 16);
        draft.personal_opening = true;
        let wire = serde_json::to_value(&draft).unwrap();
        assert_eq!(wire["personal_opening"], true);
        assert_eq!(
            serde_json::from_value::<DurableChatDraft>(wire).unwrap(),
            draft
        );
        let base = read_frontend_draft_file(&store, &fe).unwrap();
        let mut desired = base.clone();
        desired.revision += 1;
        desired.chats.insert(id.clone(), draft.clone());
        replace_frontend_draft_file(&store, base.revision, &desired).unwrap();
        let restored = restore_frontend_drafts(&store, &fe, &test_font(), video_thumbnail).unwrap();
        assert!(
            restored.checkpoint.chats[&id].personal_opening && restored.chats[&id].personal_opening
        );
        assert_eq!(restored.chats[&id].input.text(), "personal opening");
        draft.personal_opening = false;
        assert!(serde_json::to_value(&draft)
            .unwrap()
            .get("personal_opening")
            .is_none());

        let mut w2 = HeadlessMutator::open();
        let idx2 = w2.store_chat(&"b".repeat(32));
        let id2 = w2.mutator.chats[idx2].identity().to_owned();
        w2.mutator.flake_hunt_view = None;
        let before = w2.mutator.frontend_draft_fingerprint();
        assert!(w2.mutator.chats[idx2].chat.input.text().is_empty());
        w2.mutator.note_person_wrote_to_chat(idx2);
        assert!(
            w2.mutator.has_personal_opening(&id2)
                && w2.mutator.chats[idx2].chat.input.text().is_empty()
        );
        assert_ne!(w2.mutator.frontend_draft_fingerprint(), before);
        assert!(w2.mutator.current_draft_checkpoint().unwrap().chats[&id2].personal_opening);
    }
}

#[test]
fn trying_a_failed_chat_creation_again_keeps_its_pi_model() {
    seeddesk_test_seal::seal_test!();
    let (temporary, root) = test_repository_with_providers();
    let mut w = HeadlessMutator::open_in(temporary, root);
    w.settle_filesystem();
    w.focus();
    let exec = w.take_disk_queue();
    let agent = ChatAgent::chosen(AgentModel::first_offered(Backend::Pi));
    let chosen = crate::ChatHostPiModelWire {
        provider: "seeddesk-local".to_owned(),
        id: "two".to_owned(),
        name: "Two".to_owned(),
    };
    w.mutator
        .start_new_chat_with_pi_model(agent, Some(chosen.clone()))
        .unwrap();
    let index = w.mutator.active_chat.unwrap();
    let identity = w.mutator.chats[index].identity().to_owned();
    w.type_text("unsent opening");
    set_provider_enabled(&w, agent, false);
    step_disk(&mut w, &exec);
    assert!(matches!(
        w.mutator.chats[index].shared.liveness,
        SharedLiveness::NewChatFailed { .. }
    ));
    assert_eq!(
        w.mutator.chats[index].shared.pi_model_choice,
        Some(chosen.clone())
    );

    set_provider_enabled(&w, agent, true);
    w.mutator.submit_input();
    step_disk(&mut w, &exec);
    assert_eq!(
        w.mutator.chats[index].shared.liveness,
        SharedLiveness::Dormant
    );
    assert_eq!(w.mutator.chats[index].shared.pi_model_choice, Some(chosen));
    assert_eq!(
        w.mutator
            .chat_store
            .read_pi_model_setting(&identity)
            .unwrap()
            .map(|setting| setting.id)
            .as_deref(),
        Some("two")
    );
}

#[test]
fn provisional_new_chat_creation_retries_and_recovery() {
    seeddesk_test_seal::seal_test!();

    // Failed creation retains edited projection and retries the exact reserved number without submitting.
    {
        let (mut w, exec, _, id, agent) = manual_provisional_window();
        w.focus();
        w.type_text("unsent é opening");
        let idx = w.mutator.active_chat.unwrap();
        let mark = char::from_u32(PICTURE_MARK_FIRST).unwrap();
        w.mutator.chats[idx]
            .chat
            .pictures
            .push(picture(mark, "/state/preview.png", 10, 10));
        let proj = w.mutator.chats[idx]
            .chat
            .draft_projection_snapshot()
            .unwrap();
        let number = w.mutator.chats[idx].provisional_chat_number().unwrap();
        set_provider_enabled(&w, agent, false);
        step_disk(&mut w, &exec);
        assert!(matches!(
            w.mutator.chats[idx].shared.liveness,
            SharedLiveness::NewChatFailed { .. }
        ));
        assert!(w.mutator.chats[idx].chat.matches_draft_projection(&proj));
        assert!(w.mutator.chats[idx].worktree_path().as_os_str().is_empty());
        w.mutator.submit_input();
        assert_eq!(w.mutator.next_chat_id, number + 1);
        step_disk(&mut w, &exec);
        assert_eq!(
            w.mutator
                .chats
                .iter()
                .filter(|e| e.identity() == id)
                .count(),
            1
        );
        assert!(w.mutator.chats[idx].chat.matches_draft_projection(&proj));
        set_provider_enabled(&w, agent, true);
        w.mutator.submit_input();
        let committed = exec.execute_next().unwrap();
        assert!(store_has_creation(&w.mutator.chat_store, &id, number));
        exec.deliver(committed);
        w.mutator.poll_filesystem();
        assert_eq!(
            (
                &w.mutator.chats[idx].shared.liveness,
                w.mutator.chats[idx].identity()
            ),
            (&SharedLiveness::Dormant, id.as_str())
        );
        assert!(
            w.mutator.chats[idx].chat.matches_draft_projection(&proj)
                && w.guardian_request().is_none()
        );
    }

    {
        // Navigated away with draft keeps row without stealing selection.
        let (mut w, exec, prev, id, agent) = manual_provisional_window();
        let idx = w.mutator.active_chat.unwrap();
        w.mutator.chats[idx].chat.input = Editor::with_text("retained after navigation".into());
        w.mutator.select_chat(prev);
        set_provider_enabled(&w, agent, false);
        step_disk(&mut w, &exec);
        assert_eq!(
            (
                w.mutator.active_chat,
                w.mutator.chats[idx].identity(),
                w.mutator.chats[idx].chat.input.text()
            ),
            (Some(prev), id.as_str(), "retained after navigation")
        );
        assert!(w.mutator.chats[idx].shared.liveness.is_provisional());
        assert!(w.mutator.notice.as_deref().unwrap().starts_with(
            "Could not create the chat. The message stays here; press Enter to retry."
        ));

        // Empty row with pending transfer stays provisional.
        let (mut w, exec, _, id, agent) = manual_provisional_window();
        w.mutator.pending_pastes.insert(id.clone());
        set_provider_enabled(&w, agent, false);
        step_disk(&mut w, &exec);
        assert!(w
            .mutator
            .chats
            .iter()
            .any(|e| e.identity() == id && e.shared.liveness.is_provisional()));

        // Truly empty row is not checkpointed and disappears with an error notice on failure.
        let (mut w, exec, prev, id, agent) = manual_provisional_window();
        assert!(!w
            .mutator
            .current_draft_checkpoint()
            .unwrap()
            .chats
            .contains_key(&id));
        w.mutator.select_chat(prev);
        set_provider_enabled(&w, agent, false);
        step_disk(&mut w, &exec);
        assert!(!w.mutator.chats.iter().any(|e| e.identity() == id));
        assert_eq!(w.mutator.active_chat, Some(prev));
        assert!(w
            .mutator
            .notice
            .as_deref()
            .unwrap()
            .starts_with("Could not create the chat:"));

        // Row with only a prepared opening is checkpointed and retained on failure.
        let (mut w, exec, _, id, agent) = manual_provisional_window();
        let idx = w.mutator.active_chat.unwrap();
        w.mutator.chats[idx]
            .chat
            .prepared
            .push("held opening".into());
        assert!(w
            .mutator
            .current_draft_checkpoint()
            .unwrap()
            .chats
            .contains_key(&id));
        set_provider_enabled(&w, agent, false);
        step_disk(&mut w, &exec);
        assert!(matches!(
            w.mutator.chats[idx].shared.liveness,
            SharedLiveness::NewChatFailed { .. }
        ));
        assert_eq!(w.mutator.chats[idx].chat.prepared, ["held opening"]);
    }

    // Enter while pending creation queues preparation in FIFO order.
    {
        let (mut w, exec, _, id, _) = manual_provisional_window();
        w.focus();
        w.type_text("opening before creation finishes");
        w.press_key(Keysym::Return, None);
        assert!(w
            .mutator
            .workers
            .filesystem
            .pending(&format!("prepared:{id}")));
        drain_disk_queue(&mut w, &exec);
        let entry = w.mutator.chats.iter().find(|e| e.identity() == id).unwrap();
        assert_eq!(entry.shared.liveness, SharedLiveness::Dormant);
        assert_eq!(entry.chat.prepared, ["opening before creation finishes"]);
        assert!(entry.chat.input.text().is_empty() && w.guardian_request().is_none());
    }

    // Provisional recovery writes v2 preserving v1 bytes and reconciles against published record on retry.
    {
        let (mut w, exec, prev, id, _) = manual_provisional_window();
        let idx = w.mutator.active_chat.unwrap();
        let fe = w.mutator.draft_checkpoint.frontend.clone();
        let store = w.mutator.chat_store.clone();
        let base = read_frontend_draft_file(&store, &fe).unwrap();
        let legacy = frontend_draft_path(&store, &fe).unwrap();
        let legacy_bytes = fs::read(&legacy).ok();
        w.mutator.chats[idx].chat.input = Editor::with_text("é restart opening".into());
        w.mutator.chats[idx].chat.input.place_caret(0, false);
        w.mutator.chats[idx].chat.input.place_caret(2, true);
        let number = w.mutator.chats[idx].provisional_chat_number().unwrap();
        let mut desired = w.mutator.current_draft_checkpoint().unwrap();
        desired.revision = base.revision + 1;
        replace_frontend_draft_file(&store, base.revision, &desired).unwrap();
        assert_eq!(fs::read(&legacy).ok(), legacy_bytes);
        assert!(crate::frontend_draft_v2_path(&store, &fe).unwrap().exists());
        let restored = restore_frontend_drafts(&store, &fe, &test_font(), video_thumbnail).unwrap();
        assert_eq!(restored.checkpoint, desired);
        assert_eq!(restored.chats[&id].input.selection(), Some(0..2));

        w.mutator.chats.remove(idx);
        w.mutator.active_chat = None;
        w.mutator.restored_active_chat = Some(id.clone());
        w.mutator.draft_checkpoint = restored.checkpoint;
        w.mutator.restored_drafts = restored.chats;
        w.mutator.apply_restored_drafts();
        let r_idx = w.mutator.active_chat.unwrap();
        assert_ne!(r_idx, prev);
        assert_eq!(
            (
                w.mutator.chats[r_idx].provisional_chat_number().unwrap(),
                w.mutator.chats[r_idx].chat.input.text()
            ),
            (number, "é restart opening")
        );
        assert!(matches!(
            w.mutator.chats[r_idx].shared.liveness,
            SharedLiveness::NewChatFailed { .. }
        ));
        assert!(w.mutator.chats[r_idx].shared.liveness.is_settling());

        drop(exec.execute_next().unwrap());
        let retry = w.take_disk_queue();
        w.mutator.submit_input();
        step_disk(&mut w, &retry);
        assert!(store_has_creation(&store, &id, number));
        assert!(!w.mutator.chats[r_idx].shared.liveness.is_provisional());
        assert_eq!(
            w.mutator
                .chats
                .iter()
                .filter(|e| e.identity() == id)
                .count(),
            1
        );
        let logs = store.scan_chat_logs().unwrap();
        assert_eq!(logs.iter().filter(|(i, _)| i == &id).count(), 1);
        assert_eq!(
            logs.iter()
                .filter(|(_, p)| open_chat_log(p)
                    .unwrap()
                    .is_some_and(|l| l.header.chat == number))
                .count(),
            1
        );
        assert_eq!(
            (
                w.mutator.next_chat_id,
                w.mutator.chats[r_idx].chat.input.text()
            ),
            (number + 1, "é restart opening")
        );
    }
}

#[test]
fn wishlist_comment_drafts_routing_recovery_and_close_fence() {
    seeddesk_test_seal::seal_test!();
    use crate::harness_wishlist::{Contributor, WishlistStore};

    // >2048-byte typing & owned paste, plus failed long-comment save retention.
    {
        let mut w = HeadlessMutator::open();
        let shared = w.mutator.chat_store.shared_state_directory.clone();
        let store = WishlistStore::open(&shared).unwrap();
        let entry = store
            .add(
                Contributor::chat(&"a".repeat(32)),
                "Fixture",
                "Gap",
                "Keep",
                "Help",
            )
            .unwrap();
        w.focus();
        w.mutator.open_wishlist_entry(&entry.id);
        w.settle_filesystem();
        w.mutator.wishlist.as_mut().unwrap().comment_focused = true;
        let ascii = "x".repeat(3000);
        w.mutator.insert_wishlist_comment_text(&ascii);
        assert_eq!(w.mutator.wishlist.as_ref().unwrap().comment.text(), ascii);
        w.mutator.wishlist.as_mut().unwrap().comment.select_all();
        let text = format!("{}\n{}", "é".repeat(1500), "more".repeat(700));
        assert!(w.mutator.set_clipboard(text.clone()));
        w.ctrl_key(Keysym::v);
        let expected = text.replace('\n', " ");
        assert_eq!(
            w.mutator.wishlist.as_ref().unwrap().comment.text(),
            expected
        );
        w.mutator.write_wishlist_comment();
        w.settle_filesystem();
        assert_eq!(store.entries().unwrap()[0].comments[0].text, expected);

        let mut w2 = HeadlessMutator::open();
        let sh2 = w2.mutator.chat_store.shared_state_directory.clone();
        let st2 = WishlistStore::open(&sh2).unwrap();
        let e2 = st2
            .add(
                Contributor::chat(&"a".repeat(32)),
                "Fixture",
                "Gap",
                "Keep",
                "Help",
            )
            .unwrap();
        w2.mutator.open_wishlist_entry(&e2.id);
        w2.settle_filesystem();
        let long = "é long comment ".repeat(500);
        w2.mutator.insert_wishlist_comment_text(&long);
        let path = sh2.join("mutator-harness-wishlist-v1/entries.json");
        let kept = sh2.join("previous-wishlist.json");
        fs::rename(&path, &kept).unwrap();
        fs::create_dir(&path).unwrap();
        w2.settle_filesystem();
        w2.mutator.write_wishlist_comment();
        step_filesystem(&mut w2);
        assert_eq!(w2.mutator.wishlist.as_ref().unwrap().comment.text(), long);
        fs::remove_dir(&path).unwrap();
        fs::rename(kept, path).unwrap();
        assert!(st2.entries().unwrap()[0].comments.is_empty());
    }

    // Every navigation preserves comment owner/text/caret/selection.
    {
        let (mut w, _, a, _) = wishlist_draft_window();
        let chat = w.store_chat("0000000000000000000000000000d241");
        let expected = w.mutator.wishlist.as_ref().unwrap().comment.clone();
        for nav in 0..5 {
            match nav {
                0 => w.mutator.open_wishlist(),
                1 => {
                    w.mutator.wishlist.as_mut().unwrap().comment_focused = true;
                    w.press_key(Keysym::Escape, None);
                    w.press_key(Keysym::Escape, None);
                }
                2 => w.mutator.select_chat(chat),
                3 => w.mutator.select_settings(),
                _ => w.mutator.act_on_wishlist(WishlistAction::Back),
            }
            w.mutator.open_wishlist_entry(&a);
            w.settle_filesystem();
            let p = w.mutator.wishlist.as_ref().unwrap();
            assert_eq!(
                (&p.comment, p.comment_owner.as_deref(), p.comment_focused),
                (&expected, Some(a.as_str()), false),
                "nav {nav}"
            );
        }
    }

    {
        let (mut w, store, a, b) = wishlist_draft_window();
        let expected_a = w.mutator.wishlist.as_ref().unwrap().comment.clone();
        w.mutator.act_on_wishlist(WishlistAction::Back);
        let b_idx = w
            .mutator
            .wishlist
            .as_ref()
            .unwrap()
            .entries
            .iter()
            .position(|e| e.id == b)
            .unwrap();
        w.mutator.act_on_wishlist(WishlistAction::Select(b_idx));
        assert!(w
            .mutator
            .wishlist
            .as_ref()
            .unwrap()
            .comment
            .text()
            .is_empty());
        w.mutator.insert_wishlist_comment_text("B's own question");
        w.mutator.act_on_wishlist(WishlistAction::Comment);
        w.settle_filesystem();
        let entries = store.entries().unwrap();
        assert!(entries
            .iter()
            .find(|e| e.id == a)
            .unwrap()
            .comments
            .is_empty());
        assert_eq!(
            entries.iter().find(|e| e.id == b).unwrap().comments[0].text,
            "B's own question"
        );
        w.mutator.open_wishlist_entry(&a);
        w.settle_filesystem();
        assert_eq!(w.mutator.wishlist.as_ref().unwrap().comment, expected_a);
        w.mutator.open_wishlist_entry(&b);
        w.settle_filesystem();
        w.mutator
            .insert_wishlist_comment_text("B's second question");
        w.mutator.wishlist.as_mut().unwrap().comment_focused = true;
        w.press_key(Keysym::Return, None);
        w.settle_filesystem();
        assert_eq!(
            store
                .entries()
                .unwrap()
                .iter()
                .find(|e| e.id == b)
                .unwrap()
                .comments
                .len(),
            2
        );
        assert_eq!(w.mutator.wishlist_comment_drafts[&a].editor, expected_a);

        // Delayed paste targeted at A cannot land in B after switching owners.
        let (mut w, _, a, b) = wishlist_draft_window();
        w.mutator.wishlist.as_mut().unwrap().comment_focused = true;
        let dest = w.mutator.paste_destination(WISHLIST_COMMENT_PASTE_TARGET);
        w.mutator.select_wishlist_comment_owner(Some(b));
        w.mutator.wishlist.as_mut().unwrap().comment_focused = true;
        deliver_paste_event(
            &mut w,
            dest,
            WISHLIST_COMMENT_PASTE_TARGET,
            Ok(PastedContent::Text("late A text".into())),
        );
        assert!(w
            .mutator
            .wishlist
            .as_ref()
            .unwrap()
            .comment
            .text()
            .is_empty());
        assert_eq!(
            w.mutator.wishlist_comment_drafts[&a].editor.text(),
            "é original question"
        );
    }

    // Hidden revision clearing vs newer edits, concurrent posts, and caret motion during post.
    {
        let (mut w, _, a, b) = wishlist_draft_window();
        w.settle_filesystem();
        let exec = w.take_disk_queue();
        let next_tx = |w: &mut HeadlessMutator| loop {
            let c = exec.execute_next().unwrap();
            if c.0 != "wishlist-layout" {
                return c;
            }
            exec.deliver(c);
            w.mutator.poll_filesystem();
        };
        w.mutator.write_wishlist_comment();
        let saved = next_tx(&mut w);
        assert_eq!(saved.0, format!("wishlist-comment:{a}"));
        w.mutator
            .wishlist
            .as_mut()
            .unwrap()
            .comment
            .place_caret("é original question".len(), false);
        w.mutator.insert_wishlist_comment_text(" newer");
        w.mutator.select_wishlist_comment_owner(Some(b.clone()));
        w.mutator.insert_wishlist_comment_text("B remains");
        exec.deliver(saved);
        w.mutator.poll_filesystem();
        assert_eq!(
            w.mutator.wishlist_comment_drafts[&a].editor.text(),
            "é original question newer"
        );
        assert_eq!(
            w.mutator.wishlist.as_ref().unwrap().comment.text(),
            "B remains"
        );
        w.mutator.select_wishlist_comment_owner(Some(a.clone()));
        w.mutator.write_wishlist_comment();
        let refresh = next_tx(&mut w);
        assert_eq!(refresh.0, "wishlist-read");
        exec.deliver(refresh);
        w.mutator.poll_filesystem();
        let saved = next_tx(&mut w);
        assert_eq!(saved.0, format!("wishlist-comment:{a}"));
        w.mutator.select_wishlist_comment_owner(Some(b));
        exec.deliver(saved);
        w.mutator.poll_filesystem();
        assert!(!w.mutator.wishlist_comment_drafts.contains_key(&a));
        assert_eq!(
            w.mutator.wishlist.as_ref().unwrap().comment.text(),
            "B remains"
        );

        let (mut w, store, a, b) = wishlist_draft_window();
        w.settle_filesystem();
        let exec = w.take_disk_queue();
        w.mutator.write_wishlist_comment();
        w.mutator.select_wishlist_comment_owner(Some(b.clone()));
        w.mutator.insert_wishlist_comment_text("B while A waits");
        w.mutator.write_wishlist_comment();
        assert!(w
            .mutator
            .workers
            .filesystem
            .pending(&format!("wishlist-comment:{a}")));
        assert!(w
            .mutator
            .workers
            .filesystem
            .pending(&format!("wishlist-comment:{b}")));
        drain_disk_queue(&mut w, &exec);
        let entries = store.entries().unwrap();
        assert_eq!(
            entries.iter().find(|e| e.id == a).unwrap().comments.len(),
            1
        );
        assert_eq!(
            entries.iter().find(|e| e.id == b).unwrap().comments[0].text,
            "B while A waits"
        );

        let (mut w, store, a, _) = wishlist_draft_window();
        let p = w.mutator.wishlist.as_mut().unwrap();
        p.comment.move_to_end(false);
        p.comment_focused = true;
        let rev = p.comment_revision;
        w.settle_filesystem();
        let exec = w.take_disk_queue();
        w.press_key(Keysym::Return, None);
        w.press_key(Keysym::Left, None);
        assert_eq!(w.mutator.wishlist.as_ref().unwrap().comment_revision, rev);
        drain_disk_queue(&mut w, &exec);
        assert!(w
            .mutator
            .wishlist
            .as_ref()
            .unwrap()
            .comment
            .text()
            .is_empty());
        assert_eq!(
            store
                .entries()
                .unwrap()
                .iter()
                .find(|e| e.id == a)
                .unwrap()
                .comments
                .len(),
            1
        );
    }

    // Removed entry retains comment until DiscardComment; wishlist recovery round-trips independently of chat checkpoint; close fence waits for latest revision.
    {
        let (mut w, store, a, _) = wishlist_draft_window();
        let expected = w.mutator.wishlist.as_ref().unwrap().comment.clone();
        store.delete(&a).unwrap();
        w.mutator.refresh_wishlist();
        w.settle_filesystem();
        let p = w.mutator.wishlist.as_ref().unwrap();
        assert!(p.removed.contains(&a) && p.comment == expected);
        let layout = w.mutator.wishlist_layout().unwrap();
        assert!(layout
            .buttons
            .iter()
            .any(|(act, _, _)| *act == WishlistAction::DiscardComment));
        assert!(!layout
            .buttons
            .iter()
            .any(|(act, _, _)| *act == WishlistAction::Comment));
        assert!(layout
            .detail
            .iter()
            .any(|l| l.text == "This entry was removed; this comment can no longer be posted."));
        w.mutator.act_on_wishlist(WishlistAction::DiscardComment);
        assert!(!w.mutator.wishlist_comment_drafts.contains_key(&a));
        assert!(!w
            .mutator
            .wishlist
            .as_ref()
            .unwrap()
            .entries
            .iter()
            .any(|e| e.id == a));

        use super::super::wishlist_drafts::{
            read_wishlist_recovery, wishlist_recovery_into_drafts, write_wishlist_recovery,
        };
        let (mut w, _, a, b) = wishlist_draft_window();
        let expected = w.mutator.wishlist.as_ref().unwrap().comment.clone();
        w.mutator.select_wishlist_comment_owner(Some(b.clone()));
        w.mutator.insert_wishlist_comment_text("B's saved recovery");
        let store = w.mutator.chat_store.clone();
        let fe = w.mutator.draft_checkpoint.frontend.clone();
        let before = fs::read(frontend_draft_path(&store, &fe).unwrap()).ok();
        let saved = w.mutator.current_wishlist_recovery().unwrap();
        write_wishlist_recovery(&store, &saved).unwrap();
        let restored = wishlist_recovery_into_drafts(read_wishlist_recovery(&store, &fe).unwrap());
        assert_eq!(
            (&restored[&a].editor, restored[&b].editor.text()),
            (&expected, "B's saved recovery")
        );
        assert_eq!(
            fs::read(frontend_draft_path(&store, &fe).unwrap()).ok(),
            before
        );

        let (mut w, _, _, _) = wishlist_draft_window();
        w.finish(crate::frontend::headless::Lane::Drafts);
        let crate::frontend::headless::ManualDraftWorker { requests, results } =
            crate::frontend::headless::ManualDraftWorker::install(&mut w);
        w.mutator.poll_frontend_drafts();
        while let Ok(req) = requests.try_recv() {
            results
                .send(super::super::state::execute_frontend_draft_operation(
                    &w.mutator.chat_store,
                    req,
                    Duration::ZERO,
                ))
                .unwrap();
            w.mutator.poll_frontend_drafts();
        }
        w.mutator.insert_wishlist_comment_text(" pending");
        w.mutator.close_window();
        assert!(!w.mutator.exit);
        let FrontendDraftOperation::WishlistCheckpoint(saved) = requests.try_recv().unwrap() else {
            panic!("wishlist recovery")
        };
        w.mutator.insert_wishlist_comment_text(" newer");
        results
            .send(FrontendDraftOperationResult::WishlistCheckpointed {
                revision: saved.revision,
                error: None,
            })
            .unwrap();
        w.mutator.poll_frontend_drafts();
        assert!(!w.mutator.exit);
        let FrontendDraftOperation::WishlistCheckpoint(latest) = requests.try_recv().unwrap()
        else {
            panic!("latest wishlist recovery")
        };
        assert!(latest.revision > saved.revision);
        results
            .send(FrontendDraftOperationResult::WishlistCheckpointed {
                revision: latest.revision,
                error: Some("injected disk failure".into()),
            })
            .unwrap();
        w.mutator.poll_frontend_drafts();
        assert!(!w.mutator.exit && !w.mutator.workers.filesystem.close_requested);
        assert!(w
            .mutator
            .wishlist
            .as_ref()
            .unwrap()
            .comment
            .text()
            .contains("newer"));
        w.mutator.close_window();
        let FrontendDraftOperation::WishlistCheckpoint(retry) = requests.try_recv().unwrap() else {
            panic!("retry wishlist recovery")
        };
        results
            .send(FrontendDraftOperationResult::WishlistCheckpointed {
                revision: retry.revision,
                error: None,
            })
            .unwrap();
        w.mutator.poll_frontend_drafts();
        assert!(!w.mutator.exit);
        let fence = requests.try_recv().unwrap();
        assert!(matches!(
            fence,
            FrontendDraftOperation::FenceRecovery { .. }
        ));
        results
            .send(super::super::state::execute_frontend_draft_operation(
                &w.mutator.chat_store,
                fence,
                Duration::ZERO,
            ))
            .unwrap();
        w.mutator.poll_frontend_drafts();
        assert!(w.mutator.exit);
    }
}

/// Guards against placeholder overflow on tall displays at 200% scale (small logical width):
/// truncates at the last whole word that fits inside the field, or shows unchanged when wide
/// enough, across all themes.
#[test]
fn a_narrow_message_field_ends_its_placeholder_at_a_word_inside_the_field() {
    seeddesk_test_seal::seal_test!();
    use seeddesk_ui::appearance::{self as visual, theme::ThemeName};
    let previous = visual::current();
    for theme in ["original", "paper", "sci-fi", "conversation-pit"] {
        let mut snapshot = visual::Snapshot::default();
        snapshot.preferences.theme = ThemeName::new(theme).unwrap();
        visual::adopt(snapshot);
        let mut window = HeadlessMutator::open();
        let index = window.store_chat("0000000000000000000000000000060a");
        window.mutator.select_chat(index);
        window.set_scale(2.0);
        let placeholder = crate::localization::format_message(
            "placeholder.agent",
            &[(
                "agent",
                window.mutator.chats[index]
                    .chat
                    .agent
                    .label_for_addressing(),
            )],
        );
        let placeholder = placeholder.as_str();
        assert!(placeholder.ends_with(" through its window…"));
        let placeholder_line = |window: &HeadlessMutator| {
            let lines = window.mutator.shown_text.shown.lines();
            lines
                .iter()
                .find(|line| {
                    line.whole.as_deref() == Some(placeholder) || &*line.text == placeholder
                })
                .cloned()
                .unwrap_or_else(|| {
                    panic!(
                        "{theme}: the window shows no message field placeholder; it shows {:?}",
                        lines
                            .iter()
                            .map(|line| line.text.to_string())
                            .collect::<Vec<_>>()
                    )
                })
        };

        window.resize(540, 900);
        window.keep_frame(&format!("{theme} narrow"));
        let line = placeholder_line(&window);
        let shown = line.text.to_string();
        let kept = shown.strip_suffix('…').unwrap_or_else(|| {
            panic!("{theme}: a shortened placeholder ends in an ellipsis: {shown:?}")
        });
        assert_ne!(
            &*shown, placeholder,
            "{theme}: the narrow field shortens it"
        );
        assert!(
            placeholder.starts_with(kept)
                && placeholder[kept.len()..].starts_with(' ')
                && !kept.ends_with(' '),
            "{theme}: the placeholder ends after a whole word: {shown:?}"
        );
        assert_eq!(
            line.whole.as_deref(),
            Some(placeholder),
            "{theme}: copying takes it whole"
        );
        let sidebar = window.mutator.sidebar_width;
        let width = i32::try_from(window.mutator.width).unwrap();
        let text_right = sidebar + INPUT_TEXT_LEFT + input_text_width(sidebar, width);
        let right = (text_right as f32 * window.mutator.scale).ceil() as i32;
        let extent = line.bounds();
        assert!(
            extent.x + extent.width <= right,
            "{theme}: the placeholder {shown:?} runs to {} past the text's room ending at {right}",
            extent.x + extent.width,
        );

        window.resize(1600, 900);
        window.keep_frame(&format!("{theme} wide"));
        let line = placeholder_line(&window);
        assert_eq!(
            &*line.text, placeholder,
            "{theme}: a wide field shows it whole"
        );
        assert_eq!(line.whole, None);
    }
    visual::adopt(previous);
}
