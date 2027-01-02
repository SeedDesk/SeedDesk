# Native recorder integration

`seeddesk-test-seal::media` runs production recorder `record`/`save`, native Pulse readers, H.264 encoding, and AAC joining/decoding. Supply the exact recorder test executable built with `harness-clock` (provided by the root all-features build; the no-default-features job checks the recorder's other tests).

- **`Pulse::start`**: owns a foreground daemon, private socket/configuration/runtime, 440 Hz microphone FIFO, and output sink/monitor fed by owned 880 Hz playback (both producers run in every consent combination; never contacts the person's sound server or loads hardware modules). Readiness requires actual finite tone-bearing PCM: a connection, silence, or elapsed startup time is insufficient. The microphone's finite tone is loud enough that its one-second recorded witness survives real pipe-source scheduling gaps while staying within the shared producer's mixing headroom. Independent microphone observers make Pulse drain every finite producer byte, then retire and restore the original source-output set; output samplers also retire their trees and connections. Recorder reader PIDs and source-output identities must match requested source indices, independently of reported source counts. Excluded and revoked sources remain active without reopening consent.
- **`Recording::start(pulse, executable, clock, spec)`**: uses the caller's shared clock and exact consent timestamp; never installs or advances time. The seal isolates the copy; `seeddesk-test-seal::process` owns every recorder, FFmpeg, probe, decoder, saver, and control-command descendant. Success requires normal exit and descendant-retirement evidence before directory removal; panic cleanup has independent custody/bounds. Kernel peer credentials bind the observer socket to the owned recorder birth before receipts are read.
- **Test hooks** (absent from production builds):
  - `before_encoder`: reports scratch inodes/readers after the consent watchdog starts and holds encoding. Observe empty PCM on PulseAudio or exact-zero PCM on PipeWire while the microphone producer is held, then actual selected-source PCM after feeding it. Monitor readiness must already be proven and playback stays alive until explicitly retired.
  - `frame_accepted`: acknowledges an RGBA write to normal encoder input; wait for it before advancing `HarnessClock`. Separately require FFmpeg's `-stats_enc_post` receipt with nonzero packet size before ordinary stop; this observer changes no codec or buffering option.
- **Timing & schedules**: Media time determines duration: the four-choice schedule supplies red/green/blue frames over six controlled seconds, and the video-only case adds a two-second still tail. Pulse timestamps and `-t` do not imply exact sample counts; prove PCM in the sample domain and final A/V length against controlled recorder time (wall-clock bounds catch stalls only; because the real PulseAudio/PipeWire daemon produces audio in real time while `HarnessClock` is frozen, startup silence and severe host scheduling lag can still affect captured sample and revocation boundaries alongside those stall bounds).
  - The source's matrix covers consent combinations, quality/frame-rate/geometry, decoded markers, source isolation, and A/V alignment.
  - Both-source schedule: Pulse stays kernel-confirmed stopped until recorder/FFmpeg exit, then its exact source-output retirement is observed independently. Saver completion leaves only the finished file, with drafts, sidecars, and sensitive PCM removed.
  - Delayed-encoder schedule: receives PCM, queues a frame, revokes consent, and observes the exact Pulse source-output disappear before encoding resumes. Later 1320 Hz production must change neither scratch nor final AAC. Decode the held tail and run the normal saver; the independently encoded single-frame tail uses no B-frame reordering, the prefix remains stream-copied, and short and long prefixes keep the same duration allowance and normal-exit requirement.
- **Scope**: These recorder-only scenarios prove source arguments and real private-sink PCM/codec integration. Software composition/readback has a separate [headless recording witness](../../../src/compositor/headless/full_media.rs). Default-source discovery, sink switching, desktop-switch playback, authenticated request identity, lock pixels, device permissions, and KMS remain separate session/VM witnesses.
- **`HeadlessSession::start_recording(&pulse, spec)`**: resolves the exact recorder entry in `target/test-jobs/rust/root-all-features.json`, a declared headless-job prerequisite. Missing, ambiguous, or unavailable artifacts refuse; it never builds or scans hashed executables. It shares the session clock and stamps consent at the call; use `Recording::start` for an already-owned timestamp.
  - `take_capture_writer` transfers the only writer as `OwnedFd`; the broker owns revocation/drain/closure. Local producers use `submit_frame` and `close_input`, then the separate acceptance receipt.
  - `await_encoded_packet` requires actual encoding. `finish_and_save` requires EOF, normal encoder/saver exits, source retirement, and scratch removal, returning the published file for assertions.
  - Keep Pulse alive through completion; run one recording at a time per private sealed home. The adapter regression uses direct known pixels and a held encoder to verify writer transfer, EOF, and a frame accepted at two seconds on the session clock; it makes no broker-composition claim.

```rust
let mut recording = session.start_recording(&pulse, spec);
let capture_writer = recording.take_capture_writer();
recording.release_encoder();
// Give capture_writer to the broker's capture request.
let accepted_millis = recording.accepted_frame();
```

Run focused diagnosis through the pool:

```sh
make focused CMD='./scripts/cargo.sh test --release --all-features --bin seeddesk-recorder native_tests::'
```

Normal acceptance selects recorder scenarios and the headless media regressions; their sources are Flake Gate flagged, and shared fixture changes select both jobs.
