use super::*;
use crate::tests_prelude::*;
use crate::{apply_transcript_record, TranscriptRecord};
use std::io::Write;

fn final_record(item: &str, text: &str) -> TranscriptRecord {
    TranscriptRecord::Final {
        item: item.to_owned(),
        text: text.to_owned(),
        model: None,
        at_unix_ms: Some(2),
    }
}

struct HistoryFixture {
    _temporary: TempDir,
    store: ChatStore,
    identity: &'static str,
}

impl HistoryFixture {
    fn new(identity: &'static str, records: &[TranscriptRecord]) -> Self {
        let (_temporary, store) = test_chat_store();
        let mut recorder = store
            .create_recorder(&test_created_record(identity, 1))
            .unwrap();
        for record in records {
            recorder.record(record).unwrap();
        }
        Self {
            _temporary,
            store,
            identity,
        }
    }

    fn log_path(&self) -> PathBuf {
        self.store.log_path(self.identity)
    }

    fn append_raw(&self, bytes: &[u8]) {
        OpenOptions::new()
            .append(true)
            .open(self.log_path())
            .unwrap()
            .write_all(bytes)
            .unwrap();
    }

    #[track_caller]
    fn read(
        &self,
        index: Option<HistoryIndex>,
        anchor: HistoryAnchor,
        target: Option<&HistoryTarget>,
    ) -> (HistoryIndex, HistoryWindow) {
        read_history_window(
            &self.log_path(),
            self.identity,
            index,
            anchor,
            target,
            || true,
        )
        .unwrap()
    }

    #[track_caller]
    fn read_opening(&self) -> (HistoryIndex, HistoryWindow) {
        self.read(None, HistoryAnchor::default(), None)
    }
}

fn window_text_bytes(window: &HistoryWindow) -> usize {
    window
        .messages
        .iter()
        .map(|message| message.text.len())
        .sum()
}

#[test]
fn indexed_history_replays_the_same_messages_after_recurring_items_and_model_changes() {
    let mut records = vec![
        TranscriptRecord::User {
            item: Some("opening".to_owned()),
            text: "the original opening".to_owned(),
            at_unix_ms: Some(1),
        },
        TranscriptRecord::Notice {
            item: "notice".to_owned(),
            text: "before".to_owned(),
            at_unix_ms: Some(2),
        },
        TranscriptRecord::Delta {
            item: "delta".to_owned(),
            text: "first ".to_owned(),
            model: None,
            at_unix_ms: Some(3),
        },
    ];
    for message in 0..1100 {
        records.push(final_record(
            &format!("answer-{message}"),
            &format!("distinct answer {message}"),
        ));
    }
    records.extend([
        TranscriptRecord::NoticeUpdate {
            item: "notice".to_owned(),
            text: "after".to_owned(),
        },
        TranscriptRecord::Delta {
            item: "delta".to_owned(),
            text: "second".to_owned(),
            model: None,
            at_unix_ms: Some(4),
        },
        TranscriptRecord::Final {
            item: "delta".to_owned(),
            text: "complete recurring answer".to_owned(),
            model: None,
            at_unix_ms: Some(5),
        },
        TranscriptRecord::Failure {
            text: "failed (repeated 3 times)".to_owned(),
            at_unix_ms: Some(6),
        },
        TranscriptRecord::Failure {
            text: "failed".to_owned(),
            at_unix_ms: Some(7),
        },
        TranscriptRecord::Failure {
            text: "failed".to_owned(),
            at_unix_ms: Some(8),
        },
        TranscriptRecord::Mixed {
            from: AgentModel::ClaudeOpus,
        },
        TranscriptRecord::Solo {
            model: AgentModel::ClaudeOpus,
            fed: 0,
        },
        TranscriptRecord::NoticeDelta {
            item: "streamed".to_owned(),
            text: "first ".to_owned(),
            at_unix_ms: Some(9),
        },
        TranscriptRecord::NoticeDelta {
            item: "streamed".to_owned(),
            text: "second".to_owned(),
            at_unix_ms: None,
        },
    ]);
    let fixture = HistoryFixture::new("00000000000000000000000000002238", &records);
    let mut full = Vec::new();
    for record in &records {
        apply_transcript_record(&mut full, record);
    }
    let (mut index, opening) = fixture.read_opening();
    assert_eq!(
        index.len(),
        full.len(),
        "recurring old IDs keep their original ordinals"
    );
    assert_eq!(opening.messages[0].text, "the original opening");
    assert_eq!(opening.messages[1].text, "after");
    assert_eq!(opening.messages[2].text, "complete recurring answer");
    let mut anchor = HistoryAnchor::default();
    loop {
        let (next_index, window) = fixture.read(Some(index), anchor, None);
        for (rank, message) in window.messages.iter().enumerate() {
            let expected = &full[window.base + rank];
            assert_eq!(
                (
                    message.speaker,
                    &message.item_id,
                    &message.text,
                    message.model,
                    message.at_unix_ms
                ),
                (
                    expected.speaker,
                    &expected.item_id,
                    &expected.text,
                    expected.model,
                    expected.at_unix_ms
                )
            );
        }
        index = next_index;
        let Some(next) = window.next() else {
            break;
        };
        anchor = next;
    }
    assert_eq!(full.last().unwrap().text, "first second");
    assert_eq!(full.last().unwrap().at_unix_ms, Some(9));
    assert_eq!(full[full.len() - 2].text, "failed (repeated 5 times)");
    let old_horizon = index.horizon;
    fixture.append_raw(b"{\"record\":");
    let (index, _) = fixture.read(Some(index), HistoryAnchor::default(), None);
    assert_eq!(
        index.horizon, old_horizon,
        "an incomplete suffix is not part of the index"
    );
}

#[test]
fn every_utf8_portion_of_an_oversized_opening_remains_reachable() {
    let opening = format!("opening {} final original bytes", "é猫🚀".repeat(40000));
    assert!(opening.len() > crate::MAX_RETAINED_MESSAGE_BYTES);
    let fixture = HistoryFixture::new(
        "00000000000000000000000000002239",
        &[
            TranscriptRecord::User {
                item: Some("opening".to_owned()),
                text: opening.clone(),
                at_unix_ms: Some(1),
            },
            final_record("last", "latest answer"),
        ],
    );
    let (mut index, mut window) = fixture.read_opening();
    let mut copied = String::new();
    loop {
        assert!(window_text_bytes(&window) <= HISTORY_WINDOW_BYTES);
        let message = &window.messages[0];
        assert_eq!(message.text, opening[window.portions[0].clone()]);
        // Adjacent pages deliberately overlap; consume each original byte
        // once while proving the whole message remains reachable.
        let consumed = copied.len().saturating_sub(window.portions[0].start);
        copied.push_str(&message.text[consumed..]);
        let Some(next) = window.next().filter(|next| next.message == 0) else {
            break;
        };
        (index, window) = fixture.read(Some(index), next, None);
    }
    assert_eq!(
        copied, opening,
        "portion boundaries never drop or substitute original bytes"
    );
    let previous = window.previous().unwrap();
    let (_, previous_window) = fixture.read(Some(index), previous, None);
    assert_eq!(
        previous_window.messages[0].text,
        opening[previous_window.portions[0].clone()]
    );
    assert!(previous_window.portions[0].start < window.portions[0].start);
}

#[test]
fn a_released_reader_stops_its_metadata_read_without_writing_the_log() {
    let fixture = HistoryFixture::new("00000000000000000000000000002240", &[]);
    let before = std::fs::read(fixture.log_path()).unwrap();
    assert!(read_history_window(
        &fixture.log_path(),
        fixture.identity,
        None,
        HistoryAnchor::default(),
        None,
        || false
    )
    .is_err());
    assert_eq!(std::fs::read(fixture.log_path()).unwrap(), before);
}

#[test]
fn a_multibyte_tail_at_the_window_allowance_never_overfills_the_window() {
    let opening = "猫".repeat(30_000);
    let mut records = vec![final_record("opening", &opening)];
    for ordinal in 1..=15 {
        records.push(final_record(
            &format!("later-{ordinal}"),
            &"x".repeat(HISTORY_PORTION_BYTES),
        ));
    }
    let fixture = HistoryFixture::new("00000000000000000000000000002241", &records);
    let (_, window) = fixture.read(
        None,
        HistoryAnchor {
            message: 0,
            byte: usize::MAX,
        },
        None,
    );
    assert_eq!(window.portions[0].start, 24_462);
    assert_eq!(window.messages[0].text, opening[window.portions[0].clone()]);
    assert!(window_text_bytes(&window) <= HISTORY_WINDOW_BYTES);
    assert!(
        window.next().is_some(),
        "messages beyond this bounded window stay reachable"
    );
}

#[test]
fn a_truncated_itemless_system_row_resolves_to_its_original_text() {
    let original = format!(
        "original system opening {} unique suffix",
        "猫".repeat(100_000)
    );
    let fixture = HistoryFixture::new(
        "00000000000000000000000000002242",
        &[TranscriptRecord::System {
            text: original.clone(),
            at_unix_ms: Some(12),
        }],
    );
    let TranscriptRecord::Created {
        agent: Some(agent), ..
    } = test_created_record(fixture.identity, 1)
    else {
        panic!("the fixture declares its agent")
    };
    let mut core = crate::ConversationCore::new(agent);
    core.messages.push(ChatMessage {
        speaker: Speaker::System,
        text: original.clone(),
        item_id: None,
        model: None,
        at_unix_ms: Some(12),
    });
    core.trim_retained_transcript();
    assert!(core.truncated_transcript_ordinals.contains(&0));
    let target = HistoryTarget::in_messages(&core.messages, 0, true).unwrap();
    let (_, window) = fixture.read(None, HistoryAnchor::default(), Some(&target));
    assert_eq!(window.base, 0);
    assert_eq!(
        window.messages[0].text,
        original[window.portions[0].clone()]
    );
    assert!(window.messages[0]
        .text
        .starts_with("original system opening"));
}

#[test]
fn a_failure_row_resolves_when_its_durable_repeat_count_has_advanced() {
    let records = (0..5)
        .map(|repeat| TranscriptRecord::Failure {
            text: "the same failure".to_owned(),
            at_unix_ms: Some(12 + repeat),
        })
        .collect::<Vec<_>>();
    let fixture = HistoryFixture::new("00000000000000000000000000002243", &records);
    let mut live = Vec::new();
    for record in &records[..2] {
        apply_transcript_record(&mut live, record);
    }
    let target = HistoryTarget::in_messages(&live, 0, false).unwrap();
    let (_, window) = fixture.read(None, HistoryAnchor::default(), Some(&target));
    assert_eq!(live[0].text, "the same failure (repeated 2 times)");
    assert_eq!(
        window.messages[0].text,
        "the same failure (repeated 5 times)"
    );
}

#[test]
fn corruption_leaves_the_complete_opening_readable_and_marks_the_boundary() {
    let fixture = HistoryFixture::new(
        "00000000000000000000000000002244",
        &[final_record("opening", "the complete original opening")],
    );
    let mut suffix = b"unparseable record\n".to_vec();
    suffix.extend_from_slice(
        &serde_json::to_vec(&final_record("after", "not a readable suffix")).unwrap(),
    );
    suffix.push(b'\n');
    fixture.append_raw(&suffix);
    let before = std::fs::read(fixture.log_path()).unwrap();
    let (index, window) = fixture.read_opening();
    assert_eq!(window.messages[0].text, "the complete original opening");
    assert_eq!(window.messages[1].text, CORRUPT_HISTORY);
    assert_eq!(window.messages.len(), 2);
    assert!(index.corrupt_at.is_some());
    assert_eq!(std::fs::read(fixture.log_path()).unwrap(), before);
}

#[test]
fn a_failed_window_keeps_its_index_and_an_opening_window_reads_only_its_records() {
    let opening = (0..64)
        .map(|ordinal| final_record(&format!("first-{ordinal}"), "opening text"))
        .collect::<Vec<_>>();
    let fixture = HistoryFixture::new("00000000000000000000000000002245", &opening);
    let opening_end = std::fs::metadata(fixture.log_path()).unwrap().len();
    fixture
        .store
        .open_recorder(fixture.identity)
        .unwrap()
        .record(&final_record("large-later", &"x".repeat(300_000)))
        .unwrap();
    let target = HistoryTarget::in_messages(
        &[ChatMessage {
            speaker: Speaker::Agent,
            item_id: Some("not-recorded".to_owned()),
            text: "a stale requested row".to_owned(),
            model: None,
            at_unix_ms: None,
        }],
        0,
        false,
    )
    .unwrap();
    let result = read_history_window_retaining_index(
        &fixture.log_path(),
        fixture.identity,
        None,
        HistoryAnchor::default(),
        Some(&target),
        || true,
    );
    assert!(
        result.outcome.is_err(),
        "the requested row is not in this log"
    );
    let index = result
        .index
        .expect("the completed metadata pass remains cached");
    assert_eq!(index.len(), 65);
    let (_, window) = fixture.read(Some(index), HistoryAnchor::default(), None);
    assert_eq!(window.messages.len(), 64);
    assert_eq!(
        window.read_horizon, opening_end,
        "the opening pass stops before the distant large message"
    );
}
