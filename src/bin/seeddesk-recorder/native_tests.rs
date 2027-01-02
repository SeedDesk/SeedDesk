//! Real PCM, recorder/FFmpeg and saver scenarios on one explicitly driven clock.

use super::*;
use seeddesk::clock::harness::HarnessClock;
use seeddesk_test_seal::media::{
    level, media_output, pcm, peak_level, wait_for, Invocation, Process, Pulse, Receipt,
    RecorderClock, Recording, RecordingSpec, Source, CHILD, GUARD, MICROPHONE, SYSTEM,
};
use std::{
    os::unix::net::UnixStream,
    sync::{Mutex, OnceLock},
};

const SAMPLE_FRAMES: usize = 48_000 * 6;

fn recording(pulse: &Pulse, clock: &'static HarnessClock, spec: RecordingSpec<'_>) -> Recording {
    recording_with(pulse, clock, spec, None)
}

fn recording_with(
    pulse: &Pulse,
    clock: &'static HarnessClock,
    spec: RecordingSpec<'_>,
    encoders: Option<&EncoderFixture>,
) -> Recording {
    Recording::start_with_encoders(
        pulse,
        &env::current_exe().unwrap(),
        RecorderClock {
            path: clock.path(),
            consent_started_micros: u64::try_from(
                seeddesk::clock::behaviour_monotonic().as_micros(),
            )
            .unwrap(),
        },
        spec,
        encoders.map(|encoders| serde_json::to_string(encoders).unwrap()),
    )
}

/// Overrides FFmpeg's encoder listing (`offered` appended), NVIDIA `cuda_device`, and GPU probe
/// outcomes for the owned recorder.
/// Software encoders still run their real probe so any fallback is one the host can actually run.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct EncoderFixture {
    offered: String,
    render_node: u32,
    cuda_device: u32,
    starting: Vec<String>,
}

/// The encoder choice `record` waits for: the machine's own, unless the
/// owned invocation describes the encoders instead.
pub(super) fn encoder_choice(target: h264::Target) -> thread::JoinHandle<Result<h264::Choice>> {
    let fixture = invocation()
        .and_then(|invocation| invocation.encoder_fixture.as_deref())
        .map(|fixture| {
            serde_json::from_str::<EncoderFixture>(fixture).expect("a recorder encoder fixture")
        });
    thread::spawn(move || match fixture {
        None => H264Encoder::detect(h264::Gpu::from_environment(), target),
        Some(fixture) => H264Encoder::detect_with(
            Some(h264::Gpu::nvidia(fixture.render_node, fixture.cuda_device)),
            &fixture.offered,
            |encoder| {
                if encoder.on_gpu() {
                    fixture
                        .starting
                        .iter()
                        .any(|name| name == encoder.ffmpeg_name())
                } else {
                    encoder.starts(target)
                }
            },
        ),
    })
}

fn frame(
    recording: &mut Recording,
    clock: &HarnessClock,
    started: Duration,
    millis: u64,
    color: [u8; 4],
) {
    let elapsed = clock.elapsed() - started;
    clock.advance(Duration::from_millis(millis).checked_sub(elapsed).unwrap());
    recording.write_frame(color);
    assert_eq!(recording.accepted_frame(), millis);
}

fn close(recording: &mut Recording, clock: &HarnessClock, started: Duration, millis: u64) {
    let elapsed = clock.elapsed() - started;
    clock.advance(Duration::from_millis(millis).checked_sub(elapsed).unwrap());
    recording.close_input();
}

fn invocation() -> Option<&'static Invocation> {
    static VALUE: OnceLock<Option<Invocation>> = OnceLock::new();
    VALUE
        .get_or_init(|| {
            env::var(CHILD)
                .ok()
                .map(|value| serde_json::from_str(&value).expect("the owned recorder invocation"))
        })
        .as_ref()
}

fn channel() -> Option<&'static Mutex<UnixStream>> {
    static CHANNEL: OnceLock<Option<Mutex<UnixStream>>> = OnceLock::new();
    CHANNEL
        .get_or_init(|| {
            invocation()?.control.as_ref().map(|path| {
                let stream = UnixStream::connect(path).expect("connect the recorder observer");
                stream.set_read_timeout(Some(GUARD)).unwrap();
                stream.set_write_timeout(Some(GUARD)).unwrap();
                Mutex::new(stream)
            })
        })
        .as_ref()
}

fn receipt(stream: &mut UnixStream, value: &Receipt) -> io::Result<()> {
    serde_json::to_writer(&mut *stream, value)?;
    stream.write_all(b"\n")
}

/// Called after source-reader custody and the ordinary consent watchdog are
/// installed, before the encoder exists. A connected source is not PCM-ready.
pub(super) fn before_encoder(audio: &[AudioCapture]) -> Result<()> {
    let Some(channel) = channel() else {
        return Ok(());
    };
    let sources = audio
        .iter()
        .map(|capture| {
            let metadata = capture.scratch.file.metadata().unwrap();
            Source {
                pid: capture.child.as_ref().expect("real Pulse reader").id(),
                scratch: capture.scratch.path.clone(),
                device: metadata.dev(),
                inode: metadata.ino(),
            }
        })
        .collect();
    // Drop stream lock before blocking so consent watchdog can send SourcesClosed.
    let mut reader = {
        let mut stream = channel.lock().unwrap();
        receipt(&mut stream, &Receipt::Sources { sources })?;
        stream.try_clone()?
    };
    let mut release = [0];
    reader
        .read_exact(&mut release)
        .context("wait for the fixture encoder release on the observer socket")?;
    anyhow::ensure!(release == *b"R", "the owner did not release the encoder");
    Ok(())
}

/// Reuses the fault build's actual first-packet boundary. No fixture receipt
/// exists while the encoder is held; later packet stats are drained, not saved.
pub(super) fn encoded_packet(line: &[u8]) -> Result<()> {
    if let Some(path) = invocation().and_then(|invocation| invocation.packets.as_ref()) {
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(path)?;
        output.write_all(line)?;
        output.write_all(b"\n")?;
    }
    Ok(())
}

/// Called only after a whole RGBA frame reached the production encoder pipe.
/// This orders manual timestamp changes; it never claims an encoded packet.
pub(super) fn frame_accepted(millis: u64) -> io::Result<()> {
    if let Some(channel) = channel() {
        receipt(&mut channel.lock().unwrap(), &Receipt::Frame { millis })?;
    }
    Ok(())
}

/// Called right after the consent watchdog confirms every sound reader exited
/// and publishes `SourcesClosed` on stdout.
pub(super) fn sources_closed() -> io::Result<()> {
    if let Some(channel) = channel() {
        receipt(&mut channel.lock().unwrap(), &Receipt::SourcesClosed)?;
    }
    Ok(())
}

pub(super) fn held_tail_failed(error: &anyhow::Error) {
    if invocation().is_some() {
        let detail = format!("{error:#}").chars().take(2_048).collect::<String>();
        eprintln!("owned recorder held-tail stage failed: {detail}");
    }
}

#[test]
#[ignore = "owned subprocess entry; the native scenarios invoke it explicitly"]
fn recorder_process() {
    assert!(seeddesk_test_seal::is_sealed());
    let invocation = invocation().expect("an owned invocation, never a standalone test");
    let result = run(&invocation.arguments);
    if let Err(error) = &result {
        eprintln!("owned recorder failed: {error:#}");
    }
    std::process::exit(
        result
            .err()
            .map_or(0, |error| RecordingFailure::of(&error) as i32),
    );
}

fn assert_video(
    path: &Path,
    width: usize,
    height: usize,
    rate: u64,
    millis: u64,
    colors: &[[u8; 4]],
) {
    let directory = tempfile::tempdir().unwrap();
    let mut command = media_command(FFPROBE);
    command
        .args([
            "-v",
            "error",
            "-show_streams",
            "-show_format",
            "-of",
            "json",
        ])
        .arg(path);
    let value: serde_json::Value =
        serde_json::from_slice(&Process::spawn(&command, directory.path(), None).finish()).unwrap();
    let streams = value["streams"].as_array().unwrap();
    let video = streams
        .iter()
        .find(|stream| stream["codec_type"] == "video")
        .unwrap();
    assert_eq!(video["codec_name"], "h264");
    assert_eq!(video["pix_fmt"], "yuv420p");
    assert_eq!(video["color_primaries"], "bt709");
    assert_eq!(video["color_transfer"], "bt709");
    assert_eq!(video["color_space"], "bt709");
    assert_eq!(video["color_range"], "tv");
    assert_eq!(
        (video["width"].as_u64(), video["height"].as_u64()),
        (Some((width & !1) as u64), Some((height & !1) as u64))
    );
    assert_eq!(video["r_frame_rate"], format!("{rate}/1"));
    let duration = video["duration"].as_str().unwrap().parse::<f64>().unwrap();
    assert!(
        (duration * 1000.0 - millis as f64).abs() <= 1000.0 / rate as f64 + 1.0,
        "producer duration {millis} became {duration}"
    );
    for audio in streams
        .iter()
        .filter(|stream| stream["codec_type"] == "audio")
    {
        assert_eq!(audio["codec_name"], "aac");
        let start = audio["start_time"]
            .as_str()
            .unwrap()
            .parse::<f64>()
            .unwrap();
        let audio_duration = audio["duration"].as_str().unwrap().parse::<f64>().unwrap();
        assert!(
            start.abs() < 0.001 && (audio_duration - duration).abs() < 0.025,
            "A/V alignment: {audio:?}, {video:?}"
        );
    }
    let rgba = media_output(
        directory.path(),
        &[
            "-map", "0:v:0", "-f", "rawvideo", "-pix_fmt", "rgba", "pipe:1",
        ],
        path,
    );
    let frame_bytes = (width & !1) * (height & !1) * 4;
    assert_eq!(rgba.len() % frame_bytes, 0);
    let decoded = rgba
        .chunks_exact(frame_bytes)
        .map(|frame| [frame[0], frame[1], frame[2], frame[3]])
        .collect::<Vec<_>>();
    let matches = |actual: &[u8; 4], expected: &[u8; 4]| {
        (0..3).all(|channel| {
            actual[channel].abs_diff((srgb_to_bt709(expected[channel]) * 255.0).round() as u8) <= 12
        })
    };
    let mut position = 0;
    for expected in colors {
        let offset = decoded[position..]
            .iter()
            .position(|actual| matches(actual, expected))
            .expect("fresh ordered decoded color marker");
        position += offset + 1;
    }
    assert!(
        decoded[position..]
            .iter()
            .all(|actual| matches(actual, colors.last().unwrap())),
        "the final capture marker changed during its held tail"
    );
    assert!(
        decoded
            .iter()
            .all(|actual| colors.iter().any(|expected| matches(actual, expected))),
        "unexpected or stale pixels in encoded output"
    );
}

#[test]
fn real_pcm_and_encoded_video_preserve_all_four_consent_choices() {
    seeddesk_test_seal::seal_test!();
    let directory = tempfile::tempdir().unwrap();
    let clock = HarnessClock::install(directory.path());
    for (microphone, system, quality, width, height, rate) in [
        (false, false, "balanced", 24, 20, 30),
        (true, false, "smaller", 17, 15, 24),
        (false, true, "high", 33, 25, 60),
        (true, true, "balanced", 25, 21, 30),
    ] {
        // Each case proves its own unfed source. A reused PipeWire source can
        // still deliver the preceding case's finite 440 Hz feed from its queue.
        let mut pulse = Pulse::start();
        let started = clock.elapsed();
        let mut recording = recording(
            &pulse,
            clock,
            RecordingSpec {
                microphone,
                system,
                quality,
                width,
                height,
                rate,
            },
        );
        let selected = [microphone.then_some(MICROPHONE), system.then_some(SYSTEM)]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>();
        recording.connected(&pulse, &selected);
        // Connection cannot satisfy PCM readiness, and a queued launch cannot
        // satisfy encoded readiness. The microphone and encoder remain held.
        for (source, name) in recording.sources().iter().zip(&selected) {
            if *name == MICROPHONE {
                pulse.assert_unfed_microphone(&pcm(source));
            }
        }
        assert!(!recording.packet_observer_exists());
        // Both real sources produce in every case. An independent monitor
        // sampler proves playback during this case, including microphone-only.
        // Exact subscription checks and decoded tones establish exclusion.
        pulse.feed_microphone_clocked(440.0, SAMPLE_FRAMES, |supplied| {
            clock.advance(supplied.checked_sub(clock.elapsed() - started).unwrap());
        });
        pulse.prove_output_tone();
        let frequencies = [microphone.then_some(440.0), system.then_some(880.0)]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>();
        recording.await_tones(&frequencies);
        recording.release_encoder();
        let video_start = u64::try_from((clock.elapsed() - started).as_millis()).unwrap();
        let colors = [[230, 20, 20, 255], [20, 230, 20, 255], [20, 20, 230, 255]];
        for index in 0..=rate * 6 {
            frame(
                &mut recording,
                clock,
                started,
                video_start + index * 1000 / rate,
                colors[(index / (rate * 2)).min(2) as usize],
            );
        }
        recording.await_encoded_packet();
        if microphone && system {
            pulse.pause();
        }
        // Exercise a normally encoded prefix followed by a held still tail as
        // well as the separate single-frame delayed-start regression below.
        let millis = video_start
            + if microphone || system {
                6_000 + 1000 / rate
            } else {
                8_000
            };
        close(&mut recording, clock, started, millis);
        if microphone && system {
            // Reaped native readers do not imply Pulse consumed their socket
            // EOF. Hold the server through real recorder completion, then let
            // finish_and_save await its independent connection retirement.
            recording.await_recorder_exit();
            pulse.resume();
        }
        let saved = recording.finish_and_save(&pulse);
        assert_video(&saved, width, height, rate, millis, &colors);
        if microphone || system {
            let samples = media_output(
                directory.path(),
                &[
                    "-map", "0:a:0", "-f", "s16le", "-ac", "2", "-ar", "48000", "pipe:1",
                ],
                &saved,
            );
            assert!(samples.len() >= 48_000 * 4);
            let mic = peak_level(&samples, 440.0);
            let output = peak_level(&samples, 880.0);
            assert!(
                if microphone {
                    mic > 1000.0
                } else {
                    mic < output / 20.0
                },
                "microphone privacy: {mic}, {output}"
            );
            assert!(
                if system {
                    output > 1000.0
                } else {
                    output < mic / 20.0
                },
                "system privacy: {mic}, {output}"
            );
        } else {
            let mut command = media_command(FFPROBE);
            command
                .args([
                    "-v",
                    "error",
                    "-select_streams",
                    "a",
                    "-show_entries",
                    "stream=index",
                    "-of",
                    "csv=p=0",
                ])
                .arg(&saved);
            assert!(
                Process::spawn(&command, directory.path(), None)
                    .finish()
                    .is_empty(),
                "video-only consent encoded an audio stream"
            );
        }
        fs::remove_file(saved).unwrap();
        pulse.stop();
    }
}

/// Tests mid-start fallback when a GPU encoder passes its probe then fails opening the device,
/// keeping the first frame, timeline, and colour.
/// Passes a non-existent CUDA device so real FFmpeg rejects NVENC after reading initial frames
/// regardless of host GPU or NVENC support.
#[test]
fn a_gpu_encoder_that_fails_as_the_recording_starts_hands_it_to_software() {
    seeddesk_test_seal::seal_test!();
    let directory = tempfile::tempdir().unwrap();
    let clock = HarnessClock::install(directory.path());
    let pulse = Pulse::start();
    let started = clock.elapsed();
    let (width, height, rate) = (24, 20, 30);
    let mut recording = recording_with(
        &pulse,
        clock,
        RecordingSpec {
            microphone: false,
            system: false,
            quality: "balanced",
            width,
            height,
            rate,
        },
        Some(&EncoderFixture {
            offered: " V....D h264_nvenc           NVIDIA NVENC H.264 encoder (codec h264)\n"
                .to_owned(),
            render_node: 128,
            cuda_device: 4096,
            starting: vec!["h264_nvenc".to_owned()],
        }),
    );
    recording.connected(&pulse, &[]);
    recording.release_encoder();
    let video_start = u64::try_from((clock.elapsed() - started).as_millis()).unwrap();
    let colors = [[230, 20, 20, 255], [20, 230, 20, 255], [20, 20, 230, 255]];
    for index in 0..=rate * 6 {
        frame(
            &mut recording,
            clock,
            started,
            video_start + index * 1000 / rate,
            colors[(index / (rate * 2)).min(2) as usize],
        );
    }
    recording.await_encoded_packet();
    let millis = video_start + 8_000;
    close(&mut recording, clock, started, millis);
    let saved = recording.finish_and_save(&pulse);
    assert_video(&saved, width, height, rate, millis, &colors);
    fs::remove_file(saved).unwrap();
    pulse.stop();
}

/// Verifies a test failing while the encoder is held preserves consented PCM, observer captures,
/// recorder/Pulse logs, and a consent/frame/stage manifest under its job run.
/// The failure output must also name that preserved directory.
#[test]
fn a_failing_recorder_test_keeps_its_pcm_logs_and_manifest_below_the_job_run() {
    const NAME: &str =
        "native_tests::a_failing_recorder_test_keeps_its_pcm_logs_and_manifest_below_the_job_run";
    if seeddesk_test_seal::is_sealed() {
        let directory = tempfile::tempdir().unwrap();
        let clock = HarnessClock::install(directory.path());
        let mut pulse = Pulse::start();
        let started = clock.elapsed();
        let mut recording = recording(
            &pulse,
            clock,
            RecordingSpec {
                microphone: true,
                system: true,
                quality: "balanced",
                width: 24,
                height: 20,
                rate: 30,
            },
        );
        recording.connected(&pulse, &[MICROPHONE, SYSTEM]);
        pulse.feed_microphone_clocked(440.0, SAMPLE_FRAMES, |supplied| {
            clock.advance(supplied.checked_sub(clock.elapsed() - started).unwrap());
        });
        recording.await_tones(&[440.0, 880.0]);
        panic!("intentional failure with the encoder held");
    }
    let checkout = tempfile::tempdir().unwrap();
    let root = checkout
        .path()
        .join(".artifacts/test-jobs/runs/fixture/1/failure-evidence");
    fs::create_dir_all(&root).unwrap();
    let errors = seeddesk_test_seal::run_sealed_expecting_failure(NAME, &root);
    assert!(
        errors.contains("intentional failure with the encoder held"),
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
            "failure evidence of {NAME} is kept in {}",
            directory.display()
        )),
        "{errors}"
    );
    let manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(directory.join("manifest.json")).unwrap()).unwrap();
    let facts = &manifest["facts"];
    assert_eq!(
        facts["consent"],
        serde_json::json!({"microphone": true, "system": true})
    );
    assert_eq!(
        facts["last_completed_stage"],
        "a complete recorded source tone interval"
    );
    assert!(facts["waiting_for"].is_null());
    assert_eq!(facts["encoder_released"], false);
    assert_eq!(facts["microphone_feed"]["frames_supplied"], SAMPLE_FRAMES);
    for (index, kind, tone) in [(0, "microphone", 440.0), (1, "system", 880.0)] {
        let source = &facts["recorder_sources"][index];
        let file = format!("recorder-{index}-{kind}.s16le");
        assert_eq!(source["file"], file.as_str());
        assert_eq!(source["kind"], kind);
        assert_eq!(source["expected_tone_hz"], tone);
        let level = source["pcm"]["peak_one_second_level"][format!("{tone}")]
            .as_f64()
            .unwrap();
        assert!(level > 9_000.0, "{source}");
        let pcm = fs::read(directory.join(&file)).unwrap();
        assert!(
            peak_level(&pcm, tone) > 9_000.0,
            "the kept {file} holds its tone"
        );
    }
    let files = manifest["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| file["file"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    for expected in [
        "recorder.stderr",
        "pulse-server.stderr",
        "tone-producer.stderr",
        "pulse-events.log",
        "provider-facts",
        "observer-0-monitor.s16le",
        "observer-1-microphone-440hz.s16le",
    ] {
        assert!(
            files.iter().any(|file| file == expected),
            "{expected}: {files:?}"
        );
        assert!(directory.join(expected).is_file(), "{expected}");
    }
    // As the fixture itself judged it: a 100 ms interval of the fed tone.
    let observer = fs::read(directory.join("observer-1-microphone-440hz.s16le")).unwrap();
    assert!(observer
        .as_chunks::<{ 4_800 * 4 }>()
        .0
        .iter()
        .any(|samples| level(samples, 440.0) > 9_000.0));
}

#[test]
fn closing_consent_disconnects_real_pcm_while_encoder_start_is_held() {
    seeddesk_test_seal::seal_test!();
    let directory = tempfile::tempdir().unwrap();
    let clock = HarnessClock::install(directory.path());
    let mut pulse = Pulse::start();
    let started = clock.elapsed();
    let mut recording = recording(
        &pulse,
        clock,
        RecordingSpec {
            microphone: true,
            system: false,
            quality: "balanced",
            width: 8,
            height: 8,
            rate: 30,
        },
    );
    let outputs = recording.connected(&pulse, &[MICROPHONE]);
    assert_eq!(outputs.len(), 1);
    pulse.feed_microphone_clocked(440.0, SAMPLE_FRAMES, |supplied| {
        clock.advance(supplied.checked_sub(clock.elapsed() - started).unwrap());
    });
    recording.await_tones(&[440.0]);
    assert!(
        !recording.packet_observer_exists(),
        "the encoder was not actually held"
    );
    let millis = u64::try_from((clock.elapsed() - started).as_millis()).unwrap();
    let color = [230, 20, 20, 255];
    recording.write_frame(color);
    close(&mut recording, clock, started, millis);
    wait_for(
        "the exact sensitive source output retiring before encoder release",
        &[pulse.changes()],
        || {
            let current = pulse.source_outputs();
            current
                .iter()
                .all(|(id, _, _)| !outputs.contains(id))
                .then_some(())
        },
    );
    let before = pcm(&recording.sources()[0]);
    // This producer completes after revocation. Its forbidden marker cannot
    // enter the scratch or the final AAC, even though video is still blocked.
    pulse.feed_microphone(1320.0, 48_000);
    assert_eq!(pcm(&recording.sources()[0]), before);
    recording.await_sources_closed();
    assert!(
        recording
            .stdout()
            .lines()
            .any(|line| line == "{\"recording\":\"sources_closed\"}"),
        "sources_closed must be published on stdout before the encoder is released"
    );
    recording.release_encoder();
    assert_eq!(recording.accepted_frame(), millis);
    let saved = recording.finish_and_save(&pulse);
    assert_video(&saved, 8, 8, 30, millis, &[color]);
    let samples = media_output(
        directory.path(),
        &[
            "-map", "0:a:0", "-f", "s16le", "-ac", "2", "-ar", "48000", "pipe:1",
        ],
        &saved,
    );
    assert!(samples.len() >= 48_000 * 4);
    assert!(peak_level(&samples, 440.0) > 1000.0);
    assert!(
        peak_level(&samples, 1320.0) < 50.0,
        "post-revocation PCM reached AAC"
    );
    fs::remove_file(saved).unwrap();
    pulse.stop();
}

#[test]
fn closing_consent_without_sound_reports_sources_closed_while_encoder_start_is_held() {
    seeddesk_test_seal::seal_test!();
    let directory = tempfile::tempdir().unwrap();
    let clock = HarnessClock::install(directory.path());
    let pulse = Pulse::start();
    let started = clock.elapsed();
    let mut recording = recording(
        &pulse,
        clock,
        RecordingSpec {
            microphone: false,
            system: false,
            quality: "balanced",
            width: 8,
            height: 8,
            rate: 30,
        },
    );
    recording.connected(&pulse, &[]);
    assert!(
        !recording.packet_observer_exists(),
        "the encoder was not actually held"
    );
    let millis = 500;
    let color = [20, 200, 80, 255];
    recording.write_frame(color);
    close(&mut recording, clock, started, millis);
    recording.await_sources_closed();
    assert!(
        recording
            .stdout()
            .lines()
            .any(|line| line == "{\"recording\":\"sources_closed\"}"),
        "sources_closed must be published at once when no sound source was selected"
    );
    assert!(
        !recording.packet_observer_exists(),
        "sources_closed must arrive before encoder release"
    );
    recording.release_encoder();
    assert_eq!(recording.accepted_frame(), millis);
    let saved = recording.finish_and_save(&pulse);
    assert_video(&saved, 8, 8, 30, millis, &[color]);
    fs::remove_file(saved).unwrap();
    pulse.stop();
}

#[test]
fn an_exited_audio_reader_reports_its_source_and_first_missing_sample_without_stopping_video() {
    seeddesk_test_seal::seal_test!();
    let (input, peer) = UnixStream::pair().unwrap();
    let file = tempfile::tempfile().unwrap();
    file.set_len(48_000 * 2 * 2 * 3_125 / 1000).unwrap();
    let mut child = Command::new("/bin/true").spawn().unwrap();
    let started = seeddesk::clock::behaviour();
    let watch = AudioWatch::new(&child, DesktopCaptureAudioSource::Microphone, &file).unwrap();
    child.wait().unwrap();
    let losses = Arc::new(Mutex::new(Vec::new()));
    let stopped = Arc::new(AtomicU64::new(0));
    // Both events are ready when the watcher starts: source loss is processed
    // before the separate consent EOF. Joining observes the actual event.
    drop(peer);
    spawn_capture_stop_watchdog(
        input.as_raw_fd(),
        started,
        Vec::new(),
        stopped,
        Arc::new(AtomicBool::new(false)),
        Arc::new(vec![watch]),
        losses.clone(),
    )
    .unwrap()
    .join()
    .unwrap();
    assert_eq!(
        *losses.lock().unwrap(),
        vec![DesktopCaptureAudioLoss {
            source: DesktopCaptureAudioSource::Microphone,
            from_millis: 3_125,
        }]
    );
    assert_eq!(audio_sample_millis(48_000 * 2 * 2), 1_000);
    let (input, peer) = UnixStream::pair().unwrap();
    let mut child = Command::new("/bin/true").spawn().unwrap();
    let watch = AudioWatch::new(&child, DesktopCaptureAudioSource::System, &file).unwrap();
    child.wait().unwrap();
    drop(peer);
    let losses = Arc::new(Mutex::new(Vec::new()));
    spawn_capture_stop_watchdog(
        input.as_raw_fd(),
        started,
        Vec::new(),
        Arc::new(AtomicU64::new(1)),
        Arc::new(AtomicBool::new(false)),
        Arc::new(vec![watch]),
        losses.clone(),
    )
    .unwrap()
    .join()
    .unwrap();
    assert!(
        losses.lock().unwrap().is_empty(),
        "intentional Stop is not reader failure"
    );

    // The relay can finish before the watchdog gets its next turn. Its final
    // nonblocking check must preserve a loss that already happened at Stop.
    let mut child = Command::new("/bin/true").spawn().unwrap();
    file.set_len(48_000 * 2 * 2 * 3_250 / 1000).unwrap();
    let watch = AudioWatch::new(&child, DesktopCaptureAudioSource::System, &file).unwrap();
    child.wait().unwrap();
    let losses = Mutex::new(Vec::new());
    let stopped = AtomicU64::new(0);
    report_ended_audio(&[watch], &stopped, &losses);
    assert_eq!(
        *losses.lock().unwrap(),
        vec![DesktopCaptureAudioLoss {
            source: DesktopCaptureAudioSource::System,
            from_millis: 3_250,
        }]
    );
}

/// Two encoded packets span a day without encoding millions of duplicate
/// frames. This drives the production finalizer, inode-bound sidecar and Save.
#[test]
fn a_sparse_recording_beyond_one_day_reaches_its_sidecar_and_save() {
    seeddesk_test_seal::seal_test!();
    long_recording_fixture(None);
}

#[test]
#[ignore = "opt-in workload measuring 1 GiB finalization; no timing threshold"]
fn measure_large_recording_finalization() {
    seeddesk_test_seal::seal_test!();
    long_recording_fixture(Some(1 << 30));
}

fn long_recording_fixture(measurement_bytes: Option<u64>) {
    let directory = tempfile::tempdir().unwrap();
    if measurement_bytes.is_some() {
        HarnessClock::install(directory.path()).measure_real_time();
    }
    let mut video = CaptureScratch::new("long.mp4").unwrap();
    let mut command = video_encoder_command();
    command.args([
        "-map",
        "0:v:0",
        "-c:v",
        h264::host().ffmpeg_name(),
        "-pix_fmt",
        "yuv420p",
        "-fps_mode",
        "passthrough",
        "-f",
        "mp4",
        "-y",
    ]);
    command.args(h264::host().frame_arguments(8, 8, BT709_RGB_TO_YUV));
    command.arg(&video.path);
    let mut input = Vec::new();
    let mut moments = [0, 86_401_000].into_iter();
    {
        let mut stream = monotonic_video::VideoStream::new(&mut input, 8, 8, 1, || {
            Duration::from_millis(moments.next().unwrap())
        })
        .unwrap();
        stream.write_all(&[230, 20, 20, 255].repeat(64)).unwrap();
        stream.write_all(&[20, 230, 20, 255].repeat(64)).unwrap();
    }
    let input_path = directory.path().join("sparse.mkv");
    seeddesk_atomic_file::write(&input_path, &input).unwrap();
    Process::spawn(
        &command,
        directory.path(),
        Some(File::open(input_path).unwrap().into()),
    )
    .finish();
    if h264::host().needs_frame_padding(8, 8) {
        video = remux_visible_video(&mut video, 8, 8).unwrap();
    }
    let duration = probed_file_duration(&video.file).unwrap();
    assert!(duration > 86_400_000);
    // Only the opt-in diagnostic writes a large file. Populate the trailing
    // bytes rather than measuring a sparse logical length; the ordinary
    // regression stays a few kilobytes and asserts no timing bound.
    if let Some(bytes) = measurement_bytes {
        let current = video.file.seek(SeekFrom::End(0)).unwrap();
        io::copy(
            &mut io::repeat(0).take(bytes.saturating_sub(current)),
            &mut video.file,
        )
        .unwrap();
        video.file.sync_all().unwrap();
    }
    let original_bytes = video.file.metadata().unwrap().len();
    for (name, consent, failure) in [
        ("whole", duration, None),
        (
            "owed",
            duration + MAX_ADDED_TAIL_MILLIS + 1,
            Some(RecordingFailure::HeldTailFailed),
        ),
    ] {
        let output = draft_directory()
            .unwrap()
            .join(format!(".draft-{name}-{}.mp4", uuid::Uuid::new_v4()));
        let mut file = create_exclusive_draft(&output).unwrap();
        let began = measurement_bytes.map(|_| seeddesk::clock::measurement());
        let result = finish_capture(
            &output,
            &mut file,
            &mut video,
            &mut [],
            CaptureFormat {
                width: 8,
                height: 8,
                frame_rate: 1,
                quality: "balanced",
                encoder: h264::host(),
                preset: "medium",
                crf: 23,
                microphone: false,
                system: false,
            },
            consent,
            &Mutex::new(Vec::new()),
            None,
        );
        if let Some(began) = began {
            eprintln!(
                "recorder finalization case={name} bytes={original_bytes} allocated_bytes={} seconds={:.3}",
                video.file.metadata().unwrap().blocks() * 512,
                seeddesk::clock::measured_since(began).as_secs_f64()
            );
        }
        assert_eq!(
            result.err().map(|error| RecordingFailure::of(&error)),
            failure
        );
        let metadata = read_sidecar(&output).unwrap();
        assert_eq!(metadata.duration_millis, duration);
        validate_draft_inode(&metadata, &file).unwrap();
        assert_eq!(file.metadata().unwrap().len(), original_bytes);
        let destination = session_home().unwrap().join("Videos");
        let saved_name = format!("{name}-{}.mp4", uuid::Uuid::new_v4());
        save(&[
            output.clone().into_os_string(),
            destination.as_os_str().to_owned(),
            saved_name.clone().into(),
        ])
        .unwrap();
        let saved = destination.join(saved_name);

        assert_eq!(probed_duration(saved.to_str().unwrap()), Some(duration));
        assert_eq!(fs::metadata(&saved).unwrap().len(), original_bytes);
        if name == "whole" {
            let replacement = CaptureScratch::new("long.mp4").unwrap();
            fs::remove_file(&replacement.path).unwrap();
            fs::hard_link(&saved, &replacement.path).unwrap();
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .open(&replacement.path)
                .unwrap();
            video = replacement;
            video.file = file;
        }
        fs::remove_file(saved).unwrap();
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum FinishFault {
    Copy,
    Flush,
    Move,
    Sidecar,
}
thread_local! { static FINISH_FAULT: std::cell::Cell<Option<FinishFault>> = const {std::cell::Cell::new(None)}; }
pub(super) fn fail_io_at(stage: FinishFault) -> io::Result<()> {
    if FINISH_FAULT.with(|fault| fault.get() == Some(stage)) {
        Err(io::Error::from(io::ErrorKind::StorageFull))
    } else {
        Ok(())
    }
}
pub(super) fn fail_at(stage: FinishFault) -> Result<()> {
    Ok(fail_io_at(stage)?)
}

fn playable_working_video(home: &Path) -> CaptureScratch {
    let parent = seeddesk::recording_store::directory(home);
    fs::create_dir_all(&parent).unwrap();
    let mut scratch =
        CaptureScratch(seeddesk::recording_store::Scratch::new_in(&parent, "video.mp4").unwrap());
    let mut command = media_command(FFMPEG);
    command
        .args([
            "-nostdin",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=red:s=8x8:r=10",
            "-t",
            "0.2",
            "-c:v",
            h264::host().ffmpeg_name(),
            "-pix_fmt",
            "yuv420p",
            "-f",
            "mp4",
            "-y",
        ])
        .args(h264::host().frame_arguments(8, 8, BT709_RGB_TO_YUV))
        .arg(&scratch.path);
    let fixture = tempfile::tempdir().unwrap();
    Process::spawn(&command, fixture.path(), None).finish();
    if h264::host().needs_frame_padding(8, 8) {
        remux_visible_video(&mut scratch, 8, 8).unwrap()
    } else {
        scratch
    }
}

#[test]
fn finishing_io_failures_keep_media_and_a_new_start_recovers_it_without_a_sidecar() {
    seeddesk_test_seal::seal_test!();
    let home = tempfile::tempdir().unwrap();
    for fault in [
        FinishFault::Copy,
        FinishFault::Flush,
        FinishFault::Move,
        FinishFault::Sidecar,
    ] {
        let mut video = playable_working_video(home.path());
        let room = video.room().to_owned();
        let output = seeddesk::recording_store::directory(home.path())
            .join(format!(".draft-io-{}.mp4", uuid::Uuid::new_v4()));
        let mut file = create_exclusive_draft(&output).unwrap();
        FINISH_FAULT.with(|f| f.set(Some(fault)));
        let result = if fault == FinishFault::Copy {
            copy_scratch_to_output(&mut video, &mut file)
        } else {
            finish_capture(
                &output,
                &mut file,
                &mut video,
                &mut [],
                CaptureFormat {
                    width: 8,
                    height: 8,
                    frame_rate: 10,
                    quality: "balanced",
                    encoder: h264::host(),
                    preset: "medium",
                    crf: 23,
                    microphone: false,
                    system: false,
                },
                200,
                &Mutex::new(Vec::new()),
                None,
            )
        };
        FINISH_FAULT.with(|f| f.set(None));
        let error = result.expect_err("the injected I/O failure must be reached");
        assert!(
            error.chain().any(|cause| cause
                .downcast_ref::<io::Error>()
                .is_some_and(|error| error.kind() == io::ErrorKind::StorageFull)),
            "the finishing stage must fail at its injected I/O, not an earlier stage: {error:#}"
        );
        assert!(fs::read_dir(&room)
            .unwrap()
            .filter_map(|e| e.ok())
            .any(|e| e.path().extension().is_some_and(|x| x == "mp4")
                && seeddesk::recording_store::probe(&e.path()).is_ok()));
        let live = seeddesk::recording_store::recover(home.path()).unwrap();
        assert!(room.exists(), "recovery must not claim a live recorder");
        drop(video);
        let recovered = seeddesk::recording_store::recover(home.path()).unwrap();
        assert!(
            !room.exists(),
            "the next start takes back the playable working copy"
        );
        assert_eq!(
            live.drafts.len(),
            0,
            "a running recorder's inode is not recovered through another name"
        );
        assert_eq!(
            recovered.drafts.len(),
            1,
            "one recovered recording is counted once"
        );
        for draft in live.drafts.into_iter().chain(recovered.drafts) {
            let _ = fs::remove_file(draft.with_extension("json"));
            let _ = fs::remove_file(draft);
        }
        let _ = fs::remove_file(output);
    }
}

#[test]
fn video_only_finish_moves_the_inode_and_counts_unreadable_orphans() {
    seeddesk_test_seal::seal_test!();
    let home = tempfile::tempdir().unwrap();
    let mut video = playable_working_video(home.path());
    let inode = video.file.metadata().unwrap();
    let output = seeddesk::recording_store::directory(home.path())
        .join(format!(".draft-move-{}.mp4", uuid::Uuid::new_v4()));
    let mut file = create_exclusive_draft(&output).unwrap();
    finish_capture(
        &output,
        &mut file,
        &mut video,
        &mut [],
        CaptureFormat {
            width: 8,
            height: 8,
            frame_rate: 10,
            quality: "balanced",
            encoder: h264::host(),
            preset: "medium",
            crf: 23,
            microphone: false,
            system: false,
        },
        200,
        &Mutex::new(Vec::new()),
        None,
    )
    .unwrap();
    assert_eq!(
        (
            file.metadata().unwrap().dev(),
            file.metadata().unwrap().ino()
        ),
        (inode.dev(), inode.ino())
    );
    validate_draft_inode(&read_sidecar(&output).unwrap(), &file).unwrap();
    let mut unreadable = CaptureScratch(
        seeddesk::recording_store::Scratch::new_in(
            &seeddesk::recording_store::directory(home.path()),
            "video.mp4",
        )
        .unwrap(),
    );
    unreadable
        .file
        .write_all(b"unreadable but retained")
        .unwrap();
    let room = unreadable.room().to_owned();
    drop(unreadable);
    let recovered = seeddesk::recording_store::recover(home.path()).unwrap();
    assert!(recovered.unreadable >= 1);
    assert!(room.join("video.mp4").exists());
    fs::remove_dir_all(room).unwrap();
    fs::remove_file(output.with_extension("json")).unwrap();
    fs::remove_file(output).unwrap();
}

#[test]
fn recovery_rejoins_selected_pcm_with_its_own_video_and_counts_the_unsaved_draft() {
    seeddesk_test_seal::seal_test!();
    let home = tempfile::tempdir().unwrap();
    let video = playable_working_video(home.path());
    let mut sound = video.companion("microphone.pcm").unwrap();
    let pcm = (0..9600)
        .flat_map(|sample| {
            let value = ((f64::from(sample) * 440.0 * std::f64::consts::TAU / 48000.0).sin()
                * 8000.0) as i16;
            value.to_le_bytes().into_iter().chain(value.to_le_bytes())
        })
        .collect::<Vec<_>>();
    sound.file.write_all(&pcm).unwrap();
    let room = video.room().to_owned();
    drop(sound);
    drop(video);
    let result = seeddesk::recording_store::recover(home.path()).unwrap();
    assert_eq!(
        (result.drafts.len(), result.unreadable, result.kept),
        (1, 0, 0)
    );
    assert!(!room.exists());
    let metadata = read_sidecar(&result.drafts[0]).unwrap();
    assert!(metadata.microphone);
    assert!(!metadata.system);
    let decoded = media_output(
        home.path(),
        &[
            "-map", "0:a:0", "-f", "s16le", "-ac", "2", "-ar", "48000", "pipe:1",
        ],
        &result.drafts[0],
    );
    assert!(level(&decoded, 440.0) > 1000.0);
    let again = seeddesk::recording_store::recover(home.path()).unwrap();
    assert_eq!(
        again.drafts, result.drafts,
        "the existing unsaved draft is counted, without duplicating it"
    );
}

/// Exact synthetic timestamps make a one-frame final change shorter than the
/// old seek interval. Padding must hold that real final image through EOF.
#[test]
fn held_tails_keep_the_actual_final_image_including_short_and_reordered_prefixes() {
    seeddesk_test_seal::seal_test!();
    let directory = tempfile::tempdir().unwrap();
    HarnessClock::install(directory.path());
    for (rate, frames, final_change, b_frames) in [
        (30u64, 12usize, true, 0),
        (60, 24, true, 0),
        (30, 1, false, 0),
        (60, 3, true, 0),
        (30, 12, false, 0),
        (30, 12, true, 3),
    ] {
        let initial = [230, 20, 20, 255];
        let final_color = [20, 230, 20, 255];
        let mut input = Vec::new();
        let mut next = 0u64;
        {
            let mut stream = monotonic_video::VideoStream::new(&mut input, 8, 8, rate, || {
                let timestamp = Duration::from_nanos(next * 1_000_000_000 / rate);
                next += 1;
                timestamp
            })
            .unwrap();
            for frame in 0..frames {
                let color = if final_change && frame + 1 == frames {
                    final_color
                } else {
                    initial
                };
                stream.write_all(&color.repeat(64)).unwrap();
            }
        }
        let input_path = directory.path().join("prefix.mkv");
        seeddesk_atomic_file::write(&input_path, &input).unwrap();
        let mut video = CaptureScratch::new("final-image.mp4").unwrap();
        let mut command = video_encoder_command();
        command
            .args(["-map", "0:v:0"])
            .args(h264::host().frame_arguments(8, 8, &video_filter(rate)))
            .args(h264::host().arguments(18, "ultrafast"))
            .args([
                "-bf",
                &b_frames.to_string(),
                "-pix_fmt",
                "yuv420p",
                "-fps_mode",
                "passthrough",
                "-f",
                "mp4",
                "-y",
            ]);
        command.arg(&video.path);
        Process::spawn(
            &command,
            directory.path(),
            Some(File::open(input_path).unwrap().into()),
        )
        .finish();
        if h264::host().needs_frame_padding(8, 8) {
            video = remux_visible_video(&mut video, 8, 8).unwrap();
        }
        let duration = probed_file_duration(&video.file).unwrap();
        let target = duration + 600;
        let padded = pad_video_to_duration(
            &mut video,
            VideoProbe {
                duration,
                color: VideoColor::Bt709,
            },
            target,
            (8, 8, rate),
            h264::host(),
            "ultrafast",
            18,
        )
        .unwrap();
        let colors = if final_change {
            vec![initial, final_color]
        } else {
            vec![initial]
        };
        assert_video(&video.path, 8, 8, rate, duration, &colors);
        assert_video(&padded.path, 8, 8, rate, target, &colors);
    }
}

/// Independent scalar reference for the transfer part, including both toes.
/// No physical output transform participates in capture encoding.
fn srgb_to_bt709(value: u8) -> f64 {
    let srgb = f64::from(value) / 255.0;
    let linear = if srgb <= 0.04045 {
        srgb / 12.92
    } else {
        ((srgb + 0.055) / 1.055).powf(2.4)
    };
    if linear < 0.018 {
        4.5 * linear
    } else {
        1.099 * linear.powf(0.45) - 0.099
    }
}

#[test]
fn canonical_srgb_becomes_tagged_bt709_samples_in_prefix_and_held_tail() {
    seeddesk_test_seal::seal_test!();
    let directory = tempfile::tempdir().unwrap();
    HarnessClock::install(directory.path());
    // Neutrals detect range and transfer errors. Colored patches distinguish
    // the BT.709 matrix from an implicit SD matrix. End on a middle gray so
    // applying the sRGB transfer twice in the tail cannot pass.
    let colors = [
        [0, 0, 0, 255],
        [255, 255, 255, 255],
        [10, 10, 10, 255],
        [32, 32, 32, 255],
        [64, 64, 64, 255],
        [235, 235, 235, 255],
        [180, 70, 200, 255],
        [255, 0, 0, 255],
        [0, 255, 0, 255],
        [0, 0, 255, 255],
        [128, 128, 128, 255],
    ];
    let mut input = Vec::new();
    let mut next = 0;
    {
        let mut stream = monotonic_video::VideoStream::new(&mut input, 8, 8, 10, || {
            let timestamp = Duration::from_millis(next * 100);
            next += 1;
            timestamp
        })
        .unwrap();
        for color in colors {
            // Two frames per marker keep the last marker present at EOF under
            // the existing fps filter's rounding policy.
            stream.write_all(&color.repeat(64)).unwrap();
            stream.write_all(&color.repeat(64)).unwrap();
        }
    }
    let input_path = directory.path().join("colors.mkv");
    seeddesk_atomic_file::write(&input_path, &input).unwrap();
    let mut video = CaptureScratch::new("colors.mp4").unwrap();
    let mut command = video_encoder_command();
    command
        .args(h264::host().frame_arguments(8, 8, &video_filter(10)))
        .args(h264::host().arguments(18, "ultrafast"))
        .args(["-pix_fmt", "yuv420p", "-f", "mp4", "-y"])
        .arg(&video.path);
    Process::spawn(
        &command,
        directory.path(),
        Some(File::open(input_path).unwrap().into()),
    )
    .finish();
    if h264::host().needs_frame_padding(8, 8) {
        video = remux_visible_video(&mut video, 8, 8).unwrap();
    }
    let duration = probed_duration(video.path.to_str().unwrap()).unwrap();
    let source = probed_video(video.path.to_str().unwrap()).unwrap();
    assert_eq!(source.color, VideoColor::Bt709);
    let scratch = extract_last_frame(&mut video, source).unwrap();
    let png = fs::read(&scratch.path).unwrap();
    let mut at = 8;
    while at < png.len() {
        let length = u32::from_be_bytes(png[at..at + 4].try_into().unwrap()) as usize;
        assert_ne!(
            &png[at + 4..at + 8],
            b"sRGB",
            "BT.709 scratch was tagged as sRGB"
        );
        assert_ne!(
            &png[at + 4..at + 8],
            b"iCCP",
            "scratch acquired a physical-output profile"
        );
        at += 12 + length;
    }
    // The finalizer owns this fixed scratch leaf; retire the test extraction
    // before asking it to extract the same frame during real padding.
    fs::remove_file(&scratch.path).unwrap();
    drop(scratch);
    let padded = pad_video_to_duration(
        &mut video,
        source,
        duration + 600,
        (8, 8, 10),
        h264::host(),
        "ultrafast",
        18,
    )
    .unwrap();
    assert_unchanged_video_prefix(directory.path(), &video.path, &padded.path);
    for (path, millis) in [(&video.path, duration), (&padded.path, duration + 600)] {
        assert_video(path, 8, 8, 10, millis, &colors);
        let yuv = media_output(
            directory.path(),
            &[
                "-map", "0:v:0", "-f", "rawvideo", "-pix_fmt", "yuv420p", "pipe:1",
            ],
            path,
        );
        assert_eq!(yuv.len() % 96, 0);
        let expected: Vec<[f64; 3]> = colors
            .iter()
            .map(|color| {
                let [r, g, b] = [
                    srgb_to_bt709(color[0]),
                    srgb_to_bt709(color[1]),
                    srgb_to_bt709(color[2]),
                ];
                let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
                [
                    16.0 + 219.0 * y,
                    128.0 + 224.0 * (b - y) / 1.8556,
                    128.0 + 224.0 * (r - y) / 1.5748,
                ]
            })
            .collect();
        let samples: Vec<[u8; 3]> = yuv
            .as_chunks::<96>()
            .0
            .iter()
            .map(|frame| [frame[27], frame[64 + 5], frame[80 + 5]])
            .collect();
        let matches = |sample: &[u8; 3], expected: &[f64; 3]| {
            (0..3).all(|c| (f64::from(sample[c]) - expected[c]).abs() <= 3.0)
        };
        let mut at = 0;
        for color in &expected {
            at += samples[at..]
                .iter()
                .position(|sample| matches(sample, color))
                .unwrap_or_else(|| panic!("missing BT.709 YUV marker {color:?}: {samples:?}"))
                + 1;
        }
        assert!(
            samples[at..]
                .iter()
                .all(|sample| matches(sample, expected.last().unwrap())),
            "the held tail changed transfer or range: {samples:?}"
        );
    }
}

fn video_metadata(directory: &Path, path: &Path) -> serde_json::Value {
    let mut command = media_command(FFPROBE);
    command
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=codec_name,pix_fmt,color_range,color_space,color_transfer,color_primaries",
            "-of",
            "json",
        ])
        .arg(path);
    serde_json::from_slice(&Process::spawn(&command, directory, None).finish()).unwrap()
}

fn encoded_picture_slices(directory: &Path, path: &Path) -> Vec<Vec<u8>> {
    // Concat's default auto_convert inserts MP4-to-Annex-B conversion and can
    // repeat SPS/PPS in the first packet. Compare the actual coded pictures,
    // independent of packet framing and repeated non-picture parameter sets.
    let annex_b = media_output(
        directory,
        &[
            "-map",
            "0:v:0",
            "-c:v",
            "copy",
            "-bsf:v",
            "h264_mp4toannexb",
            "-f",
            "h264",
            "pipe:1",
        ],
        path,
    );
    let mut starts = Vec::new();
    let mut at = 0;
    while at + 3 <= annex_b.len() {
        let rest = &annex_b[at..];
        let length = if rest.starts_with(&[0, 0, 0, 1]) {
            4
        } else if rest.starts_with(&[0, 0, 1]) {
            3
        } else {
            0
        };
        if length == 0 {
            at += 1;
        } else {
            starts.push((at, at + length));
            at += length;
        }
    }
    starts
        .iter()
        .enumerate()
        .filter_map(|(index, (_, start))| {
            let end = starts.get(index + 1).map_or(annex_b.len(), |(end, _)| *end);
            let nal = &annex_b[*start..end];
            nal.first()
                .filter(|header| (1..=5).contains(&(**header & 0x1f)))
                .map(|_| nal.to_vec())
        })
        .collect()
}

fn assert_unchanged_video_prefix(directory: &Path, prefix: &Path, padded: &Path) {
    let before = video_metadata(directory, prefix);
    let after = video_metadata(directory, padded);
    assert_eq!(
        before["streams"], after["streams"],
        "stream-copy changed color metadata"
    );
    let slices = encoded_picture_slices(directory, prefix);
    assert!(!slices.is_empty());
    assert!(
        encoded_picture_slices(directory, padded).starts_with(&slices),
        "stream-copy changed coded picture slices"
    );
    let decode = |path| {
        media_output(
            directory,
            &[
                "-map", "0:v:0", "-f", "rawvideo", "-pix_fmt", "yuv420p", "pipe:1",
            ],
            path,
        )
    };
    assert!(
        decode(padded).starts_with(&decode(prefix)),
        "decoded prefix samples changed"
    );
}

#[test]
fn legacy_untagged_held_tails_preserve_pixels_metadata_and_prefix_slices() {
    seeddesk_test_seal::seal_test!();
    let directory = tempfile::tempdir().unwrap();
    HarnessClock::install(directory.path());
    let mut input = Vec::new();
    let mut next = 0;
    {
        let mut stream = monotonic_video::VideoStream::new(&mut input, 8, 8, 10, || {
            let timestamp = Duration::from_millis(next * 100);
            next += 1;
            timestamp
        })
        .unwrap();
        for color in [[230, 20, 70, 255], [64, 128, 200, 255]] {
            for _ in 0..3 {
                stream.write_all(&color.repeat(64)).unwrap();
            }
        }
    }
    let input_path = directory.path().join("legacy.mkv");
    seeddesk_atomic_file::write(&input_path, &input).unwrap();
    let mut video = CaptureScratch::new("legacy.mp4").unwrap();
    let mut command = media_command(FFMPEG);
    // Exactly the pre-contract path: implicit RGB->YUV conversion and no
    // color tags or transfer conversion, even though input was sRGB RGB.
    command
        .args([
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-copyts",
            "-f",
            "matroska",
            "-i",
            "pipe:0",
        ])
        .args(h264::host().frame_arguments(
            8,
            8,
            "crop=trunc(iw/2)*2:trunc(ih/2)*2,fps=10:start_time=0",
        ))
        .args(h264::host().arguments(18, "ultrafast"))
        .args(["-pix_fmt", "yuv420p", "-f", "mp4", "-y"])
        .arg(&video.path);
    Process::spawn(
        &command,
        directory.path(),
        Some(File::open(input_path).unwrap().into()),
    )
    .finish();
    let source = probed_video(video.path.to_str().unwrap()).unwrap();
    assert_eq!(source.color, VideoColor::Legacy);
    let padded = pad_video_to_duration(
        &mut video,
        source,
        source.duration + 600,
        (8, 8, 10),
        h264::host(),
        "ultrafast",
        18,
    )
    .unwrap();
    assert_eq!(
        probed_video(padded.path.to_str().unwrap()).unwrap().color,
        VideoColor::Legacy
    );
    assert_unchanged_video_prefix(directory.path(), &video.path, &padded.path);
    let decode = |path| {
        media_output(
            directory.path(),
            &[
                "-map", "0:v:0", "-f", "rawvideo", "-pix_fmt", "rgb24", "pipe:1",
            ],
            path,
        )
    };
    let before = decode(&video.path);
    let after = decode(&padded.path);
    assert!(
        after.len() >= before.len() + 5 * 192,
        "the held tail is missing"
    );
    let last = &before[before.len() - 192..];
    assert!(
        after[before.len()..]
            .as_chunks::<192>()
            .0
            .iter()
            .all(|frame| { frame.iter().zip(last).all(|(a, b)| a.abs_diff(*b) <= 4) }),
        "legacy final-frame color was reinterpreted"
    );
}
