use super::{
    assert_await_microphone_feed, clocked_pcm, facts, keep_file, keep_media_evidence,
    microphone_tone, pcm_facts, peak_level, playback_loopback_index, recorder_source_outputs, tone,
    wait_for, Process, UnfedPcm, Wake, EVIDENCE_LOG_BYTES, EVIDENCE_PCM_BYTES,
    MIN_AWAIT_MICROPHONE_FRAMES, PLAYBACK_LOOPBACK,
};
use crate::evidence::End;
use serde_json::{json, Value};
use std::{cell::RefCell, fs, path::Path, process::Command, thread, time::Duration};

#[test]
fn unfed_pcm_requires_the_selected_backends_exact_absence_of_signal() {
    for (facts, results) in [
        ("pulse\nempty\npulseaudio\n", [true, false, false]),
        (
            "pipewire\nexact-zero\nPulseAudio (on PipeWire 1.6.9)\n",
            [true, true, false],
        ),
    ] {
        let expectation = UnfedPcm::from_fixture_facts(facts);
        for (pcm, expected) in [b"".as_slice(), &[0, 0, 0], &[0, 0, 1]]
            .into_iter()
            .zip(results)
        {
            assert_eq!(
                std::panic::catch_unwind(|| expectation.assert_no_signal(pcm)).is_ok(),
                expected,
                "facts={facts:?}, pcm={pcm:?}"
            );
        }
    }
}

#[test]
fn an_unfed_check_refuses_a_previously_fed_microphone_even_when_its_pcm_is_silent() {
    for (expectation, fresh_results) in [
        (UnfedPcm::PulseAudioEmpty, [true, false, false]),
        (UnfedPcm::PipeWireExactZero, [true, true, false]),
    ] {
        for (pcm, fresh_result) in [b"".as_slice(), &[0, 0, 0], &[0, 0, 1]]
            .into_iter()
            .zip(fresh_results)
        {
            assert_eq!(
                std::panic::catch_unwind(|| expectation.assert_unfed(false, pcm)).is_ok(),
                fresh_result,
                "a fresh fixture retains its exact backend expectation"
            );
            let refused = std::panic::catch_unwind(|| expectation.assert_unfed(true, pcm))
                .expect_err("a fed fixture cannot prove an unfed source, even from silence");
            assert_eq!(
                refused.downcast_ref::<&str>().copied().or_else(|| {
                    refused.downcast_ref::<String>().map(String::as_str)
                }),
                Some("fixture misuse: an unfed microphone check requires a source that was never fed")
            );
        }
    }
}

#[test]
fn unfed_pcm_cannot_infer_a_provider_from_missing_or_conflicting_fixture_facts() {
    for facts in [
        "",
        "pulse\nexact-zero\npulseaudio\n",
        "pipewire\nempty\nPulseAudio (on PipeWire 1.6.9)\n",
        "pulse\nempty\npulseaudio\nextra\n",
        "unknown\nexact-zero\npulseaudio\n",
    ] {
        assert!(std::panic::catch_unwind(|| UnfedPcm::from_fixture_facts(facts)).is_err());
    }
}

#[test]
fn finite_pcm_cannot_flood_a_read_ahead_source_or_catch_up_after_a_stall() {
    #[derive(Default)]
    struct Device {
        queued: Vec<u8>,
        delivered: Vec<u8>,
        elapsed: Duration,
        periods: usize,
    }

    let samples = tone(440.0, 48_000 * 6 + 1_000);
    let device = RefCell::new(Device::default());
    clocked_pcm(
        &samples,
        |period| {
            let mut device = device.borrow_mut();
            assert!(
                device.queued.len() + period.len() <= 4_800 * 4,
                "FIFO reads must not flood the source's bounded delivery queue"
            );
            device.queued.extend_from_slice(period);
            device.periods += 1;
        },
        || device.borrow().elapsed,
        |period| {
            let mut device = device.borrow_mut();
            assert_eq!(
                period,
                Duration::from_nanos((device.queued.len() / 4) as u64 * 1_000_000_000 / 48_000)
            );
            // A stopped consumer resumes without the producer dumping every
            // period that would have elapsed while it was stopped.
            if device.periods == 3 {
                device.elapsed += Duration::from_secs(20);
            }
            device.elapsed += period;
            let delivered = std::mem::take(&mut device.queued);
            device.delivered.extend(delivered);
        },
    );
    let device = device.into_inner();
    assert!(device.queued.is_empty());
    assert_eq!(
        device.delivered, samples,
        "no dropped or repeated source samples"
    );
    assert_eq!(device.periods, 61);
    assert_eq!(
        device.elapsed,
        Duration::from_secs(26) + Duration::from_nanos(20_833_333)
    );
}

#[test]
fn clocked_pcm_absorbs_sleep_and_write_overshoot_without_cumulative_drift() {
    #[derive(Default)]
    struct Clock {
        elapsed: Duration,
        delivered: Vec<u8>,
        waits: Vec<Duration>,
    }

    let samples = tone(440.0, 48_000 * 6);
    let clock = RefCell::new(Clock::default());
    clocked_pcm(
        &samples,
        |period| {
            let mut clock = clock.borrow_mut();
            clock.elapsed += Duration::from_millis(2);
            clock.delivered.extend_from_slice(period);
        },
        || clock.borrow().elapsed,
        |wait| {
            let mut clock = clock.borrow_mut();
            clock.waits.push(wait);
            clock.elapsed += wait + Duration::from_millis(3);
        },
    );
    let clock = clock.into_inner();
    assert_eq!(clock.delivered, samples);
    assert_eq!(clock.waits.len(), 60);
    assert_eq!(clock.waits[0], Duration::from_millis(100));
    assert!(
        clock.waits[1..]
            .iter()
            .all(|&wait| wait == Duration::from_millis(95)),
        "{:?}",
        clock.waits
    );
    assert_eq!(clock.elapsed, Duration::from_millis(6_005));
}

#[test]
fn clocked_pcm_resets_its_schedule_when_supply_or_wait_stalls_a_full_period() {
    #[derive(Default)]
    struct Clock {
        elapsed: Duration,
        periods: usize,
        delivered: Vec<u8>,
        waits: Vec<Duration>,
    }

    let samples = tone(440.0, 4_800 * 5);
    let clock = RefCell::new(Clock::default());
    clocked_pcm(
        &samples,
        |period| {
            let mut clock = clock.borrow_mut();
            if clock.periods == 1 {
                clock.elapsed += Duration::from_millis(250);
            }
            clock.periods += 1;
            clock.delivered.extend_from_slice(period);
        },
        || clock.borrow().elapsed,
        |wait| {
            let mut clock = clock.borrow_mut();
            clock.waits.push(wait);
            clock.elapsed += wait;
            if clock.periods == 3 {
                clock.elapsed += Duration::from_millis(100);
            }
        },
    );
    let clock = clock.into_inner();
    assert_eq!(clock.delivered, samples);
    assert_eq!(clock.waits, [Duration::from_millis(100); 5]);
    assert_eq!(clock.elapsed, Duration::from_millis(850));
}

#[test]
fn a_sparse_microphone_tone_window_still_proves_the_recorded_source() {
    let mut pcm = microphone_tone(440.0, 28_800);
    pcm.resize(48_000 * 4, 0);
    assert!(
        peak_level(&pcm, 440.0) > 9_000.0,
        "a 60% tone window survives the 9000 witness at feed amplitude"
    );
    assert!(
        peak_level(&pcm, 880.0) < 500.0,
        "a different tone stays far below the 9000 tone threshold"
    );
}

#[test]
fn a_complete_tone_between_sparse_gaps_is_independent_of_chunk_alignment() {
    for prefix in [1, 4_800, 24_000, 31_200, 47_999] {
        let mut pcm = vec![0; prefix * 4];
        pcm.extend(tone(440.0, 48_000));
        pcm.resize(48_000 * 3 * 4, 0);
        assert!(peak_level(&pcm, 440.0) > 9_900.0, "prefix={prefix}");
        assert!(
            peak_level(&pcm, 880.0) < 50.0,
            "a different tone is not evidence"
        );
    }
}

#[test]
fn a_short_tone_or_incomplete_window_cannot_prove_a_complete_interval() {
    assert_eq!(peak_level(&[], 440.0), 0.0);
    assert_eq!(peak_level(&tone(440.0, 47_999), 440.0), 0.0);
    let mut pcm = vec![0; 24_000 * 4];
    pcm.extend(tone(440.0, 24_000));
    pcm.resize(48_000 * 2 * 4, 0);
    assert!(peak_level(&pcm, 440.0) < 5_100.0);
}

#[test]
fn await_tones_refuses_microphone_feeds_within_the_timing_refresh_frontier() {
    for short in [
        None,
        Some(0),
        Some(48_000 * 2),
        Some(48_000 * 3),
        Some(MIN_AWAIT_MICROPHONE_FRAMES - 1),
    ] {
        let refused = std::panic::catch_unwind(|| assert_await_microphone_feed(short))
            .expect_err("short microphone feeds cannot survive PipeWire's 2 s re-anchor frontier");
        let message = refused
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| refused.downcast_ref::<&str>().copied())
            .unwrap_or("");
        assert!(
            message.contains("fixture misuse: awaiting a recorded microphone tone"),
            "unexpected panic message for {short:?}: {message:?}"
        );
    }
    assert_await_microphone_feed(Some(MIN_AWAIT_MICROPHONE_FRAMES));
    assert_await_microphone_feed(Some(48_000 * 6));
}

fn internal_stream(module: u64, source: u64) -> Value {
    json!({"index": 34, "owner_module": module.to_string(), "client": null,
           "source": source, "properties": {"media.name": "owned loopback"}})
}

#[test]
fn recorder_counts_exclude_only_the_admitted_internal_playback_stream() {
    for module in [4, 536_870_915] {
        let modules = format!(
            "0\tmodule-native-protocol-unix\tsocket=/fixture/native\t\n\
             {module}\tmodule-loopback\t{PLAYBACK_LOOPBACK}\t\n"
        );
        assert_eq!(playback_loopback_index(&modules), module);
        let outputs = [
            internal_stream(module, 32),
            json!({"index": 35, "owner_module": "0", "client": 7, "source": 31,
                   "properties": {"application.process.id": "123"}}),
        ];
        assert_eq!(
            recorder_source_outputs(&outputs, (module, 32)),
            [(35, 123, 31)]
        );
    }
}

#[test]
#[should_panic(expected = "an unowned source output has no process ID")]
fn an_anonymous_foreign_stream_cannot_disappear_from_recorder_counts() {
    recorder_source_outputs(&[internal_stream(5, 32)], (4, 32));
}

#[test]
#[should_panic(expected = "the owned loopback changed source")]
fn a_loopback_moved_to_the_microphone_cannot_disappear_from_recorder_counts() {
    recorder_source_outputs(&[internal_stream(4, 31)], (4, 32));
}

#[test]
#[should_panic(expected = "the owned loopback became a client recording")]
fn a_client_stream_cannot_claim_the_internal_module_to_escape_recorder_counts() {
    let mut output = internal_stream(4, 32);
    output["client"] = 7.into();
    output["properties"]["application.process.id"] = "123".into();
    recorder_source_outputs(&[output], (4, 32));
}

#[test]
#[should_panic(expected = "the exact owned playback loopback module")]
fn a_different_loopback_cannot_supply_the_owned_module_identity() {
    playback_loopback_index(
        "4\tmodule-loopback\tsource=fixture_microphone sink=fixture_output\t\n",
    );
}

/// Test fixture with a continuously logging child and oversized synthetic capture; on failure,
/// retains bounded evidence after retiring the child and before dropping the temp directory.
struct SyntheticFixture {
    child: Process,
    capture: Vec<u8>,
    _directory: tempfile::TempDir,
}

impl Drop for SyntheticFixture {
    fn drop(&mut self) {
        if !thread::panicking() {
            return;
        }
        self.child.retire_after_failure();
        keep_media_evidence(|sink, facts| {
            keep_file(
                sink,
                "child.stderr",
                &self.child.errors,
                EVIDENCE_LOG_BYTES,
                End::Tail,
            );
            facts.recorder_sources = vec![json!({
                "file": "capture.s16le",
                "pcm": pcm_facts(&self.capture, &facts.tones()),
            })];
            sink.keep_bytes(
                "capture.s16le",
                &self.capture,
                EVIDENCE_PCM_BYTES,
                End::Head,
            )
            .expect("keep the synthetic capture");
        });
    }
}

/// Verifies a failing sealed test retains a truncated capture, child log, and stages/facts manifest
/// under the job run, prints that directory, and still retires its child.
#[test]
fn a_failing_synthetic_media_fixture_keeps_bounded_evidence_below_its_job_run() {
    const NAME: &str =
        "media::tests::a_failing_synthetic_media_fixture_keeps_bounded_evidence_below_its_job_run";
    if crate::is_sealed() {
        let directory = tempfile::tempdir().unwrap();
        facts().consent = Some((true, false));
        facts().expected_tones = vec![440.0];
        let mut command = Command::new("/bin/sh");
        command.args([
            "-c",
            "echo 'synthetic fixture log' >&2; exec sleep infinity",
        ]);
        let mut fixture = SyntheticFixture {
            child: Process::spawn(&command, directory.path(), None),
            capture: tone(440.0, 48_000 * 50),
            _directory: directory,
        };
        let errors = fixture.child.errors.clone();
        let logged = [Wake::files(&errors), fixture.child.reports()];
        wait_for("the synthetic child logging", &logged, || {
            fixture.child.running();
            (!fs::read(&errors).unwrap().is_empty()).then_some(())
        });
        wait_for(
            "the synthetic failure",
            &[Wake::files(&errors)],
            || -> Option<()> { panic!("intentional synthetic fixture failure") },
        );
        unreachable!("the synthetic failure panics");
    }
    let checkout = tempfile::tempdir().unwrap();
    let root = checkout
        .path()
        .join(".artifacts/test-jobs/runs/fixture/1/failure-evidence");
    fs::create_dir_all(&root).unwrap();
    let errors = crate::run_sealed_expecting_failure(NAME, &root);
    assert!(
        errors.contains("intentional synthetic fixture failure"),
        "{errors}"
    );
    let kept = fs::read_dir(&root)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect::<Vec<_>>();
    let [directory] = kept.as_slice() else {
        panic!("one evidence directory for the one failing test: {kept:?}")
    };
    assert!(
        errors.contains(&format!(
            "failure evidence of {NAME} is kept in {} (manifest manifest.json)",
            directory.display()
        )),
        "the output names where the evidence is: {errors}"
    );
    assert!(
        errors.contains("retired=Ok(") && errors.contains("complete: true"),
        "the fixture's child was retired: {errors}"
    );
    let manifest: Value =
        serde_json::from_slice(&fs::read(directory.join("manifest.json")).unwrap()).unwrap();
    assert_eq!(manifest["test"], NAME);
    let facts = &manifest["facts"];
    assert_eq!(
        facts["consent"],
        json!({"microphone": true, "system": false})
    );
    assert_eq!(facts["last_completed_stage"], "the synthetic child logging");
    assert_eq!(facts["waiting_for"], "the synthetic failure");
    let source = &facts["recorder_sources"][0]["pcm"];
    assert_eq!(source["frames"], 48_000 * 50);
    assert_eq!(source["seconds"].as_array().unwrap().len(), 50);
    assert!(source["peak_one_second_level"]["440"].as_f64().unwrap() > 9_900.0);
    assert!(source["seconds"][0]["levels"]["880"].as_f64().unwrap() < 50.0);
    let files = manifest["files"].as_array().unwrap();
    let capture = files
        .iter()
        .find(|file| file["file"] == "capture.s16le")
        .unwrap();
    assert_eq!(capture["source_bytes"], 48_000 * 50 * 4);
    assert_eq!(capture["kept_bytes"], EVIDENCE_PCM_BYTES);
    assert_eq!(capture["truncated"], "head");
    let pcm = fs::read(directory.join("capture.s16le")).unwrap();
    assert_eq!(pcm.len() as u64, EVIDENCE_PCM_BYTES);
    assert_eq!(pcm, tone(440.0, 48_000 * 50)[..pcm.len()]);
    let log = fs::read_to_string(directory.join("child.stderr")).unwrap();
    assert_eq!(log, "synthetic fixture log\n");
    assert!(files
        .iter()
        .any(|file| file["file"] == "child.stderr" && file["truncated"].is_null()));
    assert!(!Path::new(&root).join("manifest.json").exists());
}
