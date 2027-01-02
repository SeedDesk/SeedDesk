//! Deterministic tests for the session-wide world module: one instance for
//! every display, event delivery, sound, sleep, quarantine and privacy. The
//! strings a window plucks live only here, as WebAssembly the engine knows
//! nothing about.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};

use seeddesk_scene::RectF;

use super::*;
use crate::test_support::wasm::{
    import_emit_sdf_box, op_call, op_drop, op_f32_add, op_f32_const, op_i32_const, op_i64_const,
    op_local_get, op_local_set, ValType, WasmBuilder, INFINITE_LOOP,
};
use crate::AccessibilityOverrides;

macro_rules! world_hang_guard {
    ($label:literal) => {
        seeddesk_test_seal::seal_test!();
        let _stall = seeddesk_test_seal::hang_guard::StallGuard::start(
            $label,
            std::time::Duration::from_secs(60),
        );
    };
}

const STRINGS: i32 = 7;
/// The fourth string stands on the edge the two displays share.
const FIRST_STRING_X: f32 = 1470.0;
const STRING_PITCH: f32 = 150.0;
/// How much of its full swing a string loses in a millisecond: exact in
/// binary, so it comes to rest after exactly 512 ms.
const DECAY_PER_MS: f32 = 1.0 / 512.0;
const RESTING_WIDTH: f32 = 2.0;

const LEFT: u32 = 1;
const RIGHT: u32 = 2;

// The module's memory: where the window was, whether it was seen at all,
// and how far each string swings.
const PREVIOUS_X: i32 = 0;
const SEEN: i32 = 4;
const SWING: i32 = 16;

const I32_LOAD: [u8; 3] = [0x28, 2, 0];
const I32_STORE: [u8; 3] = [0x36, 2, 0];
const F32_LOAD: [u8; 3] = [0x2A, 2, 0];
const F32_STORE: [u8; 3] = [0x38, 2, 0];
const I32_EQ: u8 = 0x46;
const I32_NE: u8 = 0x47;
const I32_LT_S: u8 = 0x48;
const F32_LT: u8 = 0x5D;
const F32_GT: u8 = 0x5E;
const I32_ADD: u8 = 0x6A;
const I32_SUB: u8 = 0x6B;
const I32_MUL: u8 = 0x6C;
const F32_SUB: u8 = 0x93;
const F32_MUL: u8 = 0x94;
const F32_MAX: u8 = 0x97;
const F32_CONVERT_I32: u8 = 0xB2;
const IF: [u8; 2] = [0x04, 0x40];
const END: u8 = 0x0B;
const SELECT: u8 = 0x1B;

/// Runs `inner` with local `index` counting from 0 to what `bound` pushes.
fn counted_loop(
    index: u32,
    body: &mut Vec<u8>,
    bound: impl Fn(&mut Vec<u8>),
    inner: impl FnOnce(&mut Vec<u8>),
) {
    op_i32_const(0, body);
    op_local_set(index, body);
    // block { loop { if !(index < bound) break; inner; index += 1; continue } }
    body.extend([0x02, 0x40, 0x03, 0x40]);
    op_local_get(index, body);
    bound(body);
    body.extend([I32_LT_S, 0x45, 0x0D, 1]);
    inner(body);
    op_local_get(index, body);
    op_i32_const(1, body);
    body.push(I32_ADD);
    op_local_set(index, body);
    body.extend([0x0C, 0, END, END]);
}

fn string_x(string: u32, body: &mut Vec<u8>) {
    op_local_get(string, body);
    body.push(F32_CONVERT_I32);
    op_f32_const(STRING_PITCH, body);
    body.push(F32_MUL);
    op_f32_const(FIRST_STRING_X, body);
    op_f32_add(body);
}

fn swing_address(string: u32, body: &mut Vec<u8>) {
    op_local_get(string, body);
    op_i32_const(4, body);
    body.push(I32_MUL);
    op_i32_const(SWING, body);
    body.push(I32_ADD);
}

struct WorldImports {
    event_count: u32,
    event_kind: u32,
    event_id: u32,
    event_value: u32,
    dt_ms: u32,
    viewport_x: u32,
    pointer_x: u32,
    next_wake: u32,
    synth: u32,
    sdf_box: u32,
}

fn world_imports(b: &mut WasmBuilder) -> WorldImports {
    use ValType::{F32, I32, I64};
    let mut import = |name: &str, params: &[ValType], results: &[ValType]| {
        b.import_func(HOST_MODULE_NAME, name, params, results)
    };
    WorldImports {
        event_count: import("host_event_count", &[], &[I32]),
        event_kind: import("host_event_kind", &[I32], &[I32]),
        event_id: import("host_event_id", &[I32], &[I64]),
        event_value: import("host_event_value", &[I32, I32], &[F32]),
        dt_ms: import("host_dt_ms", &[], &[F32]),
        viewport_x: import("host_viewport_x", &[], &[F32]),
        pointer_x: import("host_pointer_x", &[], &[F32]),
        next_wake: import("host_set_next_wake_ms", &[I32], &[]),
        synth: import(
            "audio_play_synth",
            &[I32, F32, F32, F32, F32, F32, F32, F32],
            &[I32],
        ),
        sdf_box: import_emit_sdf_box(b),
    }
}

/// Emits a white Background box `height` high whose `x` and `width` the two
/// closures push.
fn emit_box(
    sdf_box: u32,
    height: f32,
    body: &mut Vec<u8>,
    x: impl FnOnce(&mut Vec<u8>),
    width: impl FnOnce(&mut Vec<u8>),
) {
    op_i64_const(0, body);
    x(body);
    op_f32_const(0.0, body);
    width(body);
    for value in [height, 0.0, 1.0, 1.0, 1.0, 1.0] {
        op_f32_const(value, body);
    }
    op_i32_const(DecorationLayer::Background as i32, body);
    op_call(sdf_box, body);
    op_drop(body);
}

/// Seven strings that a window's left edge plucks as it crosses them. A
/// plucked string swings, is drawn wider while it does, and once all are at
/// rest the world sleeps.
fn strings_module() -> Vec<u8> {
    let mut b = WasmBuilder::default();
    let host = world_imports(&mut b);
    b.add_memory(1, Some(1));

    let (event, string, nth) = (0, 1, 2);
    let (here, before, loudest) = (3, 4, 5);
    let mut step = Vec::new();
    // Every string loses swing for the time since the last step.
    counted_loop(
        string,
        &mut step,
        |body| op_i32_const(STRINGS, body),
        |body| {
            swing_address(string, body);
            swing_address(string, body);
            body.extend(F32_LOAD);
            op_call(host.dt_ms, body);
            op_f32_const(DECAY_PER_MS, body);
            body.extend([F32_MUL, F32_SUB]);
            op_f32_const(0.0, body);
            body.push(F32_MAX);
            body.extend(F32_STORE);
        },
    );
    counted_loop(
        event,
        &mut step,
        |body| op_call(host.event_count, body),
        |body| {
            op_local_get(event, body);
            op_call(host.event_kind, body);
            op_i32_const(1, body);
            body.push(I32_EQ);
            body.extend(IF);
            op_local_get(event, body);
            op_i32_const(0, body);
            op_call(host.event_value, body);
            op_local_set(here, body);
            op_i32_const(SEEN, body);
            body.extend(I32_LOAD);
            body.extend(IF);
            op_i32_const(PREVIOUS_X, body);
            body.extend(F32_LOAD);
            op_local_set(before, body);
            counted_loop(
                nth,
                body,
                |body| op_i32_const(STRINGS, body),
                |body| {
                    // In the order the window meets them: from the right when
                    // it moves left.
                    op_i32_const(STRINGS - 1, body);
                    op_local_get(nth, body);
                    body.push(I32_SUB);
                    op_local_get(nth, body);
                    op_local_get(here, body);
                    op_local_get(before, body);
                    body.extend([F32_LT, SELECT]);
                    op_local_set(string, body);
                    op_local_get(before, body);
                    string_x(string, body);
                    body.push(F32_LT);
                    op_local_get(here, body);
                    string_x(string, body);
                    body.extend([F32_LT, I32_NE]);
                    body.extend(IF);
                    op_i32_const(SynthWaveform::DampedHarmonic as i32, body);
                    op_local_get(string, body);
                    body.push(F32_CONVERT_I32);
                    op_f32_const(100.0, body);
                    body.push(F32_MUL);
                    op_f32_const(200.0, body);
                    op_f32_add(body);
                    for value in [900.0, 0.3, 2.0, 600.0, 0.6, 0.0] {
                        op_f32_const(value, body);
                    }
                    op_call(host.synth, body);
                    op_drop(body);
                    swing_address(string, body);
                    op_f32_const(1.0, body);
                    body.extend(F32_STORE);
                    body.push(END);
                },
            );
            body.push(END);
            op_i32_const(PREVIOUS_X, body);
            op_local_get(here, body);
            body.extend(F32_STORE);
            op_i32_const(SEEN, body);
            op_i32_const(1, body);
            body.extend(I32_STORE);
            body.push(END);
        },
    );
    // While any string swings the next frame steps again; a step that says
    // nothing leaves the world asleep.
    counted_loop(
        string,
        &mut step,
        |body| op_i32_const(STRINGS, body),
        |body| {
            op_local_get(loudest, body);
            swing_address(string, body);
            body.extend(F32_LOAD);
            body.push(F32_MAX);
            op_local_set(loudest, body);
        },
    );
    op_local_get(loudest, &mut step);
    op_f32_const(0.0, &mut step);
    step.push(F32_GT);
    step.extend(IF);
    op_i32_const(0, &mut step);
    op_call(host.next_wake, &mut step);
    step.push(END);
    b.add_func(
        &[],
        &[],
        &[(3, ValType::I32), (3, ValType::F32)],
        step,
        Some("world_step"),
    );

    // Local 0 is the output, which the viewport already places.
    let string = 1;
    let mut render = Vec::new();
    counted_loop(
        string,
        &mut render,
        |body| op_i32_const(STRINGS, body),
        |body| {
            emit_box(
                host.sdf_box,
                1080.0,
                body,
                |body| {
                    string_x(string, body);
                    op_call(host.viewport_x, body);
                    body.push(F32_SUB);
                    op_f32_const(1.0, body);
                    body.push(F32_SUB);
                },
                |body| {
                    swing_address(string, body);
                    body.extend(F32_LOAD);
                    op_f32_const(8.0, body);
                    body.push(F32_MUL);
                    op_f32_const(RESTING_WIDTH, body);
                    op_f32_add(body);
                },
            );
        },
    );
    b.add_func(
        &[ValType::I32],
        &[],
        &[(1, ValType::I32)],
        render,
        Some("world_render_output"),
    );
    b.finish()
}

/// A world from two bodies that may use one `i32` local, numbered 1.
fn module_of(
    step: impl FnOnce(&WorldImports, &mut Vec<u8>),
    render: impl FnOnce(&WorldImports, &mut Vec<u8>),
) -> Vec<u8> {
    let mut b = WasmBuilder::default();
    let host = world_imports(&mut b);
    b.add_memory(1, Some(1));
    let mut step_body = Vec::new();
    step(&host, &mut step_body);
    b.add_func(
        &[],
        &[],
        &[(2, ValType::I32)],
        step_body,
        Some("world_step"),
    );
    let mut render_body = Vec::new();
    render(&host, &mut render_body);
    b.add_func(
        &[ValType::I32],
        &[],
        &[(1, ValType::I32)],
        render_body,
        Some("world_render_output"),
    );
    b.finish()
}

fn play(host: &WorldImports, waveform: i32, numbers: [f32; 7], body: &mut Vec<u8>) {
    op_i32_const(waveform, body);
    for number in numbers {
        op_f32_const(number, body);
    }
    op_call(host.synth, body);
}

const SOUND: [f32; 7] = [440.0, 200.0, 0.2, 1.0, 100.0, 0.5, 0.0];

/// Draws a box as wide as what `value` pushes, so a test can read it.
fn show(host: &WorldImports, body: &mut Vec<u8>, value: impl FnOnce(&mut Vec<u8>)) {
    emit_box(host.sdf_box, 1.0, body, |b| op_f32_const(0.0, b), value);
}

fn permissive() -> WorldPolicy {
    WorldPolicy {
        pointer_withheld: false,
        allow_window_geometry: true,
        audio_enabled: true,
        allow_link_controls: true,
        ..WorldPolicy::default()
    }
}

fn factory(wasm: &[u8], modes: EventModes) -> WorldVmFactory {
    let config = ThemeSandboxConfig {
        max_fuel_per_frame: MAX_FRAME_FUEL,
        ..ThemeSandboxConfig::default()
    };
    let sandbox = ThemeSandboxFactory::new(wasm, config).unwrap();
    WorldVmFactory::new(&sandbox, modes).unwrap().unwrap()
}

/// A runner with `wasm` installed under the permissive policy, and how often
/// it woke its owner.
fn world(wasm: &[u8], modes: EventModes) -> (WorldVmRunner, Arc<AtomicUsize>) {
    let runner = WorldVmRunner::spawn().unwrap();
    let wakes = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&wakes);
    runner.set_waker(Some(Arc::new(move || {
        counted.fetch_add(1, Ordering::SeqCst);
    })));
    runner.set_policy(permissive());
    runner.install(Some(factory(wasm, modes)));
    (runner, wakes)
}

fn output(id: u32) -> WorldRenderRequest {
    WorldRenderRequest {
        viewport: RectF::new((id - 1) as f32 * 1920.0, 0.0, 1920.0, 1080.0),
        scale_factor: 1.0,
        protected: HostProtectedZones::default(),
    }
}

fn step(runner: &WorldVmRunner, now_ms: f64) {
    runner.advance(now_ms);
    runner.wait_idle();
}

fn draw(runner: &WorldVmRunner, id: u32) -> Arc<OutputSnapshot> {
    runner.request_output_render(id, output(id));
    runner.wait_idle();
    runner.latest_snapshot(id).unwrap()
}

/// Each box's left edge and width.
fn boxes(snapshot: &OutputSnapshot) -> Vec<(f32, f32)> {
    let bounds = |decoration: &EmittedDecoration| {
        let bounds = decoration.node.kind.local_bounds().unwrap();
        (bounds.x, bounds.width)
    };
    snapshot.decorations.iter().map(bounds).collect()
}

/// The numbers a module drew with [`show`].
fn shown(runner: &WorldVmRunner) -> Vec<f32> {
    let snapshot = draw(runner, LEFT);
    boxes(&snapshot).iter().map(|(_, width)| *width).collect()
}

fn window_at(x: f32, timestamp_ms: f64) -> WorldEvent {
    WorldEvent::WindowMoved {
        window_id: 9,
        rect: [x, 200.0, 800.0, 600.0],
        velocity: [0.0; 2],
        timestamp_ms,
    }
}

fn pointer_at(x: f32) -> WorldEvent {
    WorldEvent::PointerMoved {
        pos: [x, 5.0],
        vel: [1.0, 0.0],
        timestamp_ms: 1.0,
    }
}

fn button(number: u32) -> WorldEvent {
    WorldEvent::PointerButton {
        button: number,
        pressed: true,
        pos: [1.0, 2.0],
        timestamp_ms: 1.0,
    }
}

#[test]
fn one_pluck_at_the_displays_edge_sounds_once_and_swings_on_both() {
    world_hang_guard!("a pluck on two displays");
    let (runner, _) = world(&strings_module(), EventModes::HISTORY);
    runner.push_event(window_at(1900.0, 0.0));
    step(&runner, 0.0);
    assert!(runner.drain_audio_commands().is_empty());

    // Both displays present frames for 100 ms, at 60 and at 165 Hz, and the
    // window crosses the fourth string in between.
    let mut frames: Vec<(f64, u32)> = (1..=6)
        .map(|frame| (f64::from(frame) * 1000.0 / 60.0, LEFT))
        .chain((1..=16).map(|frame| (f64::from(frame) * 1000.0 / 165.0, RIGHT)))
        .collect();
    frames.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut voices = Vec::new();
    let mut crossed = false;
    for (now, id) in frames {
        if now > 40.0 && !crossed {
            crossed = true;
            runner.push_event(window_at(1940.0, now));
        }
        runner.advance(now);
        runner.request_output_render(id, output(id));
        runner.wait_idle();
        // Each display's frame drains, as either may be the one that finds it.
        voices.extend(runner.drain_audio_commands());
    }
    assert_eq!(voices.len(), 1, "{voices:?}");
    assert_eq!(voices[0].waveform, SynthWaveform::DampedHarmonic);
    assert_eq!(voices[0].frequency_hz, 500.0);

    let (left, right) = (draw(&runner, LEFT), draw(&runner, RIGHT));
    assert_eq!(left.step_seq, right.step_seq, "both show the same world");
    let edge = |snapshot: &OutputSnapshot, x: f32| {
        let found = boxes(snapshot).into_iter().find(|(left, _)| *left == x);
        found.expect("the string on the edge is drawn").1
    };
    let swing = edge(&left, 1919.0);
    assert!(swing > RESTING_WIDTH, "{swing}");
    assert_eq!(edge(&right, -1.0), swing);
    let swinging = |snapshot: &OutputSnapshot| {
        let at_rest = |(_, width): &(f32, f32)| *width == RESTING_WIDTH;
        boxes(snapshot).iter().filter(|b| !at_rest(b)).count()
    };
    assert_eq!((swinging(&left), swinging(&right)), (1, 1));
}

/// Drags the window over all strings and back within one 60 Hz frame.
fn sweep_there_and_back(modes: EventModes) -> Vec<f32> {
    let (runner, _) = world(&strings_module(), modes);
    runner.push_event(window_at(1400.0, 0.0));
    step(&runner, 0.0);
    for (ms, x) in [
        (2.0, 1700.0),
        (5.0, 2100.0),
        (8.0, 2440.0),
        (11.0, 2000.0),
        (16.0, 1400.0),
    ] {
        runner.push_event(window_at(x, ms));
    }
    step(&runner, 1000.0 / 60.0);
    assert_eq!(runner.call_counts().steps, 2);
    let voices = runner.drain_audio_commands();
    voices.iter().map(|voice| voice.frequency_hz).collect()
}

#[test]
fn history_hears_a_sweep_that_ends_where_it_began_and_state_does_not() {
    world_hang_guard!("a sweep within one frame");
    let there = [200.0, 300.0, 400.0, 500.0, 600.0, 700.0, 800.0];
    let there_and_back: Vec<f32> = there.into_iter().chain(there.into_iter().rev()).collect();
    assert_eq!(sweep_there_and_back(EventModes::HISTORY), there_and_back);
    assert_eq!(sweep_there_and_back(EventModes::default()), [0.0f32; 0]);
}

fn drained(queue: &mut WorldEventQueue) -> Vec<WorldEvent> {
    assert!(queue.len() <= MAX_QUEUED_EVENTS, "{}", queue.len());
    let mut batch = Vec::with_capacity(MAX_QUEUED_EVENTS);
    queue.drain_into(&mut batch);
    assert_eq!(batch.capacity(), MAX_QUEUED_EVENTS, "the batch never grows");
    batch
}

#[test]
fn state_streams_keep_the_newest_sample_of_each_window_among_discrete_events() {
    let mut queue = WorldEventQueue::new(EventModes {
        pointer_motion: EventDeliveryMode::History,
        ..EventModes::default()
    });
    let other = WorldEvent::WindowMoved {
        window_id: 10,
        rect: [1.0; 4],
        velocity: [0.0; 2],
        timestamp_ms: 0.0,
    };
    let layout = |scale| WorldEvent::DisplayLayoutChanged {
        output_id: 1,
        bounds: [0.0, 0.0, 1920.0, 1080.0],
        scale,
    };
    let control = |value| WorldEvent::ControlStateChanged {
        control_id: 3,
        value,
    };
    for event in [
        window_at(1.0, 0.0),
        other,
        pointer_at(1.0),
        layout(1.0),
        control(0.1),
        button(1),
        window_at(2.0, 1.0),
        pointer_at(2.0),
        layout(2.0),
        control(0.2),
    ] {
        assert!(queue.push(event));
    }
    assert_eq!(
        drained(&mut queue),
        [
            other,
            pointer_at(1.0),
            button(1),
            window_at(2.0, 1.0),
            pointer_at(2.0),
            layout(2.0),
            control(0.2),
        ]
    );
}

#[test]
fn a_full_history_thins_straight_movements_before_it_loses_anything() {
    let mut queue = WorldEventQueue::new(EventModes::HISTORY);
    // There, back and there again, with a press on the way: far more samples
    // than fit, but only two turning points.
    let place = |sample: i32| match sample {
        0..=400 => sample,
        401..=700 => 800 - sample,
        _ => sample - 600,
    };
    for sample in 0..1000 {
        if sample == 150 {
            queue.push(button(1));
        }
        queue.push(pointer_at(place(sample) as f32));
    }
    let batch = drained(&mut queue);
    assert!(
        !matches!(batch[0], WorldEvent::OverflowResync { .. }),
        "nothing was lost"
    );
    let places: Vec<f32> = batch
        .iter()
        .filter(|event| matches!(event, WorldEvent::PointerMoved { .. }))
        .map(|event| event.values()[0])
        .collect();
    assert_eq!((places[0], *places.last().unwrap()), (0.0, 399.0));
    let turns: Vec<f32> = places
        .windows(3)
        .filter(|w| (w[1] > w[0]) != (w[2] > w[1]))
        .map(|w| w[1])
        .collect();
    assert_eq!(turns, [400.0, 100.0]);
    // The press still lies between the samples around it.
    let press = batch.iter().position(|event| *event == button(1)).unwrap();
    assert_eq!(batch[press - 1], pointer_at(149.0));
    assert_eq!(batch[press + 1], pointer_at(150.0));
}

#[test]
fn a_history_of_turns_drops_its_oldest_samples_and_counts_them() {
    let mut queue = WorldEventQueue::new(EventModes::HISTORY);
    let opened = WorldEvent::WindowOpened {
        window_id: 10,
        rect: [1.0; 4],
        timestamp_ms: 0.0,
    };
    let closed = WorldEvent::WindowClosed {
        window_id: 11,
        timestamp_ms: 0.0,
    };
    let resting = WorldEvent::WindowMoved {
        window_id: 12,
        rect: [7.0; 4],
        velocity: [0.0; 2],
        timestamp_ms: 0.0,
    };
    for event in [opened, button(1), resting] {
        queue.push(event);
    }
    // Every sample turns back, so none lies on the way between two others.
    let turn = |sample: i32| window_at((sample % 2 * 100) as f32, f64::from(sample));
    for sample in 0..1000 {
        queue.push(turn(sample));
    }
    queue.push(closed);
    let batch = drained(&mut queue);
    assert_eq!(batch.len(), MAX_QUEUED_EVENTS);
    let kept = MAX_QUEUED_EVENTS as i32 - 5;
    assert_eq!(
        batch[..4],
        [
            WorldEvent::OverflowResync {
                dropped_count: (1000 - kept) as u32
            },
            opened,
            button(1),
            // The only sample of its window: no later one replaces it.
            resting,
        ]
    );
    let newest: Vec<WorldEvent> = (1000 - kept..1000).map(turn).chain([closed]).collect();
    assert_eq!(batch[4..], newest);
}

fn closed(window_id: u64) -> WorldEvent {
    WorldEvent::WindowClosed {
        window_id,
        timestamp_ms: 0.0,
    }
}

#[test]
fn discrete_events_outrank_samples_and_never_outgrow_the_queue() {
    for (discrete, dropped_count) in [(255, 0), (256, 2), (300, 46)] {
        let mut queue = WorldEventQueue::new(EventModes::HISTORY);
        for window in 0..discrete {
            queue.push(closed(window));
        }
        queue.push(pointer_at(1.0));
        assert_eq!(queue.len(), MAX_QUEUED_EVENTS);
        let batch = drained(&mut queue);
        assert_eq!(batch.len(), MAX_QUEUED_EVENTS);
        if dropped_count == 0 {
            assert_eq!((batch[0], batch[255]), (closed(0), pointer_at(1.0)));
        } else {
            assert_eq!(batch[0], WorldEvent::OverflowResync { dropped_count });
            let first_kept = u64::from(dropped_count) - 1;
            assert_eq!(batch[1], closed(first_kept));
            assert_eq!(batch[255], closed(discrete - 1));
        }
    }
}

#[test]
fn thinning_keeps_the_corner_of_a_path() {
    let mut queue = WorldEventQueue::new(EventModes::HISTORY);
    let at = |x: f32, y: f32| WorldEvent::PointerMoved {
        pos: [x, y],
        vel: [0.0; 2],
        timestamp_ms: 0.0,
    };
    // Right, then down: neither axis ever turns back.
    for sample in 0..=500 {
        queue.push(at(sample as f32, 0.0));
    }
    for sample in 1..=500 {
        queue.push(at(500.0, sample as f32));
    }
    let batch = drained(&mut queue);
    assert!(batch.contains(&at(500.0, 0.0)));
    assert_eq!(batch[0], at(0.0, 0.0), "nothing was lost");
    assert_eq!(*batch.last().unwrap(), at(500.0, 500.0));
}

#[test]
fn a_withheld_pointer_lets_go_of_the_buttons_the_module_saw_pressed() {
    let mut queue = WorldEventQueue::new(EventModes::HISTORY);
    let release = |number: u32, timestamp_ms| WorldEvent::PointerButton {
        button: number,
        pressed: false,
        pos: [0.0; 2],
        timestamp_ms,
    };
    assert!(!queue.push(release(1, 0.0)), "never pressed");
    queue.push(button(1));
    queue.push(button(2));
    queue.push(button(3));
    queue.push(release(3, 1.0));
    assert_eq!(drained(&mut queue).len(), 4);

    // Button 2 comes up and 4 goes down, but the module never hears either.
    queue.push(release(2, 2.0));
    queue.push(button(4));
    queue.withhold(WorldEvent::is_pointer_input);
    queue.release_buttons(7.0);
    queue.release_buttons(8.0);
    assert!(!queue.is_empty());
    for number in [1, 2, 4] {
        assert!(!queue.push(release(number, 9.0)));
    }
    // The owed releases have their places even in a queue that overflows.
    for window in 0..300 {
        queue.push(closed(window));
    }
    queue.push(button(1));
    let batch = drained(&mut queue);
    assert_eq!(batch.len(), MAX_QUEUED_EVENTS);
    assert_eq!(batch[1..3], [release(1, 7.0), release(2, 7.0)]);
    assert_eq!(batch[255], button(1));
    assert!(queue.push(release(1, 10.0)), "pressed anew");
    assert_eq!(drained(&mut queue), [release(1, 10.0)]);

    // More buttons than anyone holds: the module is told it missed some.
    for number in 0..40 {
        queue.push(button(number));
    }
    assert_eq!(drained(&mut queue).len(), MAX_HELD_BUTTONS);
    assert_eq!(
        drained(&mut queue),
        [WorldEvent::OverflowResync { dropped_count: 8 }]
    );
}

#[test]
fn events_with_numbers_that_are_not_finite_are_refused() {
    let mut queue = WorldEventQueue::new(EventModes::HISTORY);
    assert!(!queue.push(window_at(f32::NAN, 0.0)));
    assert!(!queue.push(window_at(0.0, f64::INFINITY)));
    assert!(queue.is_empty());
}

/// Holds the runner's thread inside its next call until released.
struct HeldCall {
    entered: mpsc::Receiver<()>,
    release: mpsc::Sender<()>,
}

impl HeldCall {
    fn new(runner: &WorldVmRunner) -> Self {
        let (entered_tx, entered) = mpsc::channel();
        let (release, release_rx) = mpsc::channel::<()>();
        let ends = Mutex::new(Some((entered_tx, release_rx)));
        runner.set_before_call(Some(Arc::new(move || {
            if let Some((entered, release)) = ends.lock().unwrap().take() {
                entered.send(()).unwrap();
                let _ = release.recv();
            }
        })));
        Self { entered, release }
    }
}

#[test]
fn a_flood_during_a_slow_step_blocks_nobody_and_the_module_learns_what_was_lost() {
    world_hang_guard!("a flood during a step");
    // Remembers the batch's size, its first kind and its first id.
    let wasm = module_of(
        |host, body| {
            for (address, read) in [(0, host.event_count), (4, host.event_kind)] {
                op_i32_const(address, body);
                if address == 4 {
                    op_i32_const(0, body);
                }
                op_call(read, body);
                body.extend(I32_STORE);
            }
            op_i32_const(8, body);
            op_i32_const(0, body);
            op_call(host.event_id, body);
            body.push(0xA7); // i32.wrap_i64
            body.extend(I32_STORE);
        },
        |host, body| {
            for address in [0, 4, 8] {
                show(host, body, |body| {
                    op_i32_const(address, body);
                    body.extend(I32_LOAD);
                    body.push(F32_CONVERT_I32);
                });
            }
        },
    );
    let (runner, _) = world(&wasm, EventModes::HISTORY);
    step(&runner, 0.0);
    draw(&runner, LEFT);

    let held = HeldCall::new(&runner);
    runner.push_event(window_at(0.0, 1.0));
    runner.advance(1.0);
    held.entered.recv().unwrap();
    // The module runs, and the drawing thread goes on without it: its newest
    // picture is there, and each new request replaces the one that waits.
    for sample in 0..1000 {
        assert!(runner.push_event(window_at((sample % 2) as f32, f64::from(sample))));
        runner.advance(2.0 + f64::from(sample));
        runner.request_output_render(LEFT, output(LEFT));
        assert_eq!(runner.latest_snapshot(LEFT).unwrap().step_seq, 1);
    }
    held.release.send(()).unwrap();
    runner.wait_idle();
    // The held step, then one for all the flood left, and one picture.
    assert_eq!(
        runner.call_counts(),
        WorldVmCalls {
            steps: 3,
            renders: 2
        }
    );
    let overflow = WorldEvent::OverflowResync { dropped_count: 745 };
    assert_eq!(shown(&runner), [256.0, overflow.kind_code() as f32, 745.0]);
}

#[test]
fn wake_state_stays_immediate_while_a_step_is_in_flight() {
    world_hang_guard!("wake state during a step");
    let (runner, _) = world(&module_of(|_, _| {}, |_, _| {}), EventModes::HISTORY);
    let held = HeldCall::new(&runner);
    runner.advance(1.0);
    held.entered.recv().unwrap();
    assert_eq!(
        runner.wake_state(1.0),
        WorldWakeState::Immediate,
        "a step in flight keeps the next vblank requested"
    );
    held.release.send(()).unwrap();
    runner.wait_idle();
    assert_eq!(
        runner.wake_state(1.0),
        WorldWakeState::Idle,
        "a settled module with no requested wake asks for no vblank"
    );
}

#[test]
fn only_a_step_may_play_and_only_a_picture_may_draw() {
    world_hang_guard!("host calls outside their export");
    // The picture tries to sound, wake the world and read events; the step
    // tries to draw.
    let wasm = module_of(
        |host, body| show(host, body, |body| op_f32_const(5.0, body)),
        |host, body| {
            play(host, 0, SOUND, body);
            op_local_set(1, body);
            op_i32_const(0, body);
            op_call(host.next_wake, body);
            show(host, body, |body| {
                op_i32_const(10, body);
                op_local_get(1, body);
                body.push(I32_ADD);
                op_call(host.event_count, body);
                body.push(I32_ADD);
                body.push(F32_CONVERT_I32);
            });
        },
    );
    let (runner, _) = world(&wasm, EventModes::HISTORY);
    runner.push_event(window_at(1.0, 0.0));
    step(&runner, 0.0);
    for id in [LEFT, RIGHT] {
        let snapshot = draw(&runner, id);
        let answer = SynthAnswer::NotStepping as i32;
        assert_eq!(boxes(&snapshot), [(0.0, (10 + answer) as f32)]);
    }
    assert!(runner.drain_audio_commands().is_empty());
    assert_eq!(runner.wake_state(0.0), WorldWakeState::Idle);
}

#[test]
fn voices_are_clamped_bounded_and_never_lost_once_accepted() {
    world_hang_guard!("voice bounds");
    // Every step asks for one voice beyond every range, two invalid ones and
    // then twenty good ones, and remembers the answers it got last.
    let wasm = module_of(
        |host, body| {
            let wild = [1e9, 1e9, 9.0, 1e9, -4.0, 7.0, -7.0];
            play(host, SynthWaveform::FilteredNoiseBurst as i32, wild, body);
            op_drop(body);
            for (address, waveform, numbers) in [
                (0, 5, SOUND),
                (4, 0, [f32::NAN, 1.0, 0.1, 0.0, 0.0, 0.0, 0.0]),
            ] {
                op_i32_const(address, body);
                play(host, waveform, numbers, body);
                body.extend(I32_STORE);
            }
            for _ in 0..20 {
                op_i32_const(8, body);
                play(host, 0, SOUND, body);
                body.extend(I32_STORE);
            }
        },
        |host, body| {
            for address in [0, 4, 8] {
                show(host, body, |body| {
                    op_i32_const(address, body);
                    body.extend(I32_LOAD);
                    op_i32_const(10, body);
                    body.push(I32_ADD);
                    body.push(F32_CONVERT_I32);
                });
            }
        },
    );
    let (runner, _) = world(&wasm, EventModes::HISTORY);
    let answers = |last: SynthAnswer| {
        let invalid = SynthAnswer::Invalid;
        [invalid, invalid, last].map(|answer| (10 + answer as i32) as f32)
    };
    step(&runner, 0.0);
    assert_eq!(shown(&runner), answers(SynthAnswer::StepFull));
    let voices = runner.drain_audio_commands();
    assert_eq!(voices.len(), MAX_SYNTH_VOICES_PER_STEP);
    assert_eq!(
        voices[0],
        EmittedSynthVoice {
            waveform: SynthWaveform::FilteredNoiseBurst,
            frequency_hz: 16_000.0,
            duration_ms: 3000.0,
            gain: 0.5,
            attack_ms: 3000.0,
            decay_ms: 0.0,
            brightness: 1.0,
            pan: -1.0,
            time_ms: 0.0,
        }
    );
    assert!(runner.drain_audio_commands().is_empty(), "each only once");

    // Nobody drains: the queue fills, and further voices are refused.
    for frame in 1..=5 {
        runner.push_event(button(0));
        step(&runner, f64::from(frame));
    }
    assert_eq!(shown(&runner), answers(SynthAnswer::QueueFull));
    let voices = runner.drain_audio_commands();
    assert_eq!(voices.len(), MAX_QUEUED_AUDIO_COMMANDS);
    assert_eq!((voices[0].time_ms, voices[63].time_ms), (1.0, 4.0));

    // Muting takes back what nobody heard yet, and the module is told.
    runner.push_event(button(0));
    step(&runner, 6.0);
    runner.set_policy(WorldPolicy {
        audio_enabled: false,
        ..permissive()
    });
    assert!(runner.drain_audio_commands().is_empty());
    runner.push_event(button(0));
    step(&runner, 7.0);
    assert!(runner.drain_audio_commands().is_empty());
    assert_eq!(shown(&runner), answers(SynthAnswer::Muted));
}

#[test]
fn a_world_come_to_rest_runs_nothing_until_the_next_event() {
    world_hang_guard!("a world at rest");
    let (runner, wakes) = world(&strings_module(), EventModes::HISTORY);
    assert_eq!(runner.wake_state(0.0), WorldWakeState::Immediate);
    runner.push_event(window_at(1900.0, 0.0));
    step(&runner, 0.0);
    assert_eq!(runner.wake_state(0.0), WorldWakeState::Idle);
    runner.push_event(window_at(1940.0, 10.0));
    assert_eq!(runner.wake_state(10.0), WorldWakeState::Immediate);

    // The string rings for 64 frames of 8 ms, each of which steps it.
    let mut now = 10.0;
    let mut frames = 0;
    while runner.wake_state(now) != WorldWakeState::Idle {
        step(&runner, now);
        draw(&runner, LEFT);
        now += 8.0;
        frames += 1;
        assert!(frames <= 65, "the string never comes to rest");
    }
    assert_eq!(frames, 65, "the pluck, then its 64 frames");
    let rested = draw(&runner, LEFT);
    assert!(boxes(&rested).iter().all(|(_, w)| *w == RESTING_WIDTH));

    // An hour of frames drawn for other reasons, on a display of its own.
    let calls = runner.call_counts();
    let woken = wakes.load(Ordering::SeqCst);
    for frame in 1..=10_000 {
        now += 360.0;
        runner.advance(now);
        runner.request_output_render(LEFT, output(LEFT));
        assert_eq!(runner.wake_state(now), WorldWakeState::Idle, "{frame}");
    }
    runner.wait_idle();
    assert_eq!(runner.call_counts(), calls);
    assert_eq!(wakes.load(Ordering::SeqCst), woken);

    runner.push_event(window_at(1900.0, now));
    step(&runner, now);
    assert_eq!(runner.drain_audio_commands().len(), 2);
    assert_eq!(runner.wake_state(now), WorldWakeState::Immediate);
}

#[test]
fn a_delayed_wake_steps_once_when_it_is_due() {
    world_hang_guard!("a delayed wake");
    let wasm = module_of(
        |host, body| {
            op_i32_const(500, body);
            op_call(host.next_wake, body);
        },
        |_, _| {},
    );
    let (runner, _) = world(&wasm, EventModes::HISTORY);
    step(&runner, 1000.0);
    assert_eq!(runner.wake_state(1000.0), WorldWakeState::AfterMs(500));
    assert_eq!(runner.wake_state(1200.5), WorldWakeState::AfterMs(300));
    assert_eq!(runner.wake_state(f64::NAN), WorldWakeState::Idle);
    step(&runner, 1499.0);
    assert_eq!(runner.call_counts().steps, 1);
    assert_eq!(runner.wake_state(1500.0), WorldWakeState::Immediate);
    step(&runner, 1500.0);
    // A second display reaches the same moment, and an earlier one.
    step(&runner, 1500.0);
    step(&runner, 1490.0);
    assert_eq!(runner.call_counts().steps, 2);

    // Under Reduce motion the world does not move by itself, but still
    // answers an event.
    runner.set_policy(WorldPolicy {
        accessibility: AccessibilityOverrides {
            reduce_motion: true,
            ..AccessibilityOverrides::default()
        },
        ..permissive()
    });
    assert_eq!(runner.wake_state(9000.0), WorldWakeState::Idle);
    step(&runner, 9000.0);
    assert_eq!(runner.call_counts().steps, 2);
    runner.push_event(button(1));
    step(&runner, 9000.0);
    assert_eq!(runner.call_counts().steps, 3);

    for (delay_ms, wake) in [
        (0, WorldWakeState::Immediate),
        (1, WorldWakeState::AfterMs(1)),
        (u32::MAX - 1, WorldWakeState::AfterMs(MAX_NEXT_WAKE_MS)),
        (u32::MAX, WorldWakeState::Idle),
    ] {
        assert_eq!(WorldWakeState::from_delay_ms(delay_ms), wake);
    }
}

const TRAP: u8 = 0x00;

/// Plays one voice per step and draws one box, until an event arrives or
/// output 3 is drawn, whichever `in_step` picks, and runs `failure` then.
fn failing_module(failure: &[u8], in_step: bool) -> Vec<u8> {
    module_of(
        |host, body| {
            play(host, 0, SOUND, body);
            op_drop(body);
            if in_step {
                op_call(host.event_count, body);
                body.extend(IF);
                body.extend(failure);
                body.push(END);
            }
        },
        |host, body| {
            show(host, body, |body| op_f32_const(5.0, body));
            if !in_step {
                op_local_get(0, body);
                op_i32_const(3, body);
                body.push(I32_EQ);
                body.extend(IF);
                body.extend(failure);
                body.push(END);
            }
        },
    )
}

#[test]
fn a_failure_in_either_export_ends_the_world_on_every_display() {
    world_hang_guard!("a world that fails");
    for (failure, reason) in [(&[TRAP][..], "trapped"), (&INFINITE_LOOP[..], "fuel")] {
        for in_step in [true, false] {
            let (runner, wakes) = world(&failing_module(failure, in_step), EventModes::HISTORY);
            step(&runner, 0.0);
            for id in [LEFT, RIGHT] {
                assert_eq!(boxes(&draw(&runner, id)).len(), 1);
            }
            assert!(!runner.is_quarantined());
            let woken = wakes.load(Ordering::SeqCst);

            // One voice still waits to be drained when the failure comes.
            if in_step {
                runner.push_event(button(1));
                runner.advance(1.0);
            } else {
                runner.request_output_render(3, output(3));
            }
            runner.wait_idle();
            let told = runner.quarantine_reason().unwrap();
            assert!(told.contains(reason), "{told}");
            assert_eq!(wakes.load(Ordering::SeqCst), woken + 1);
            assert!(runner.drain_audio_commands().is_empty());

            // Nothing brings it back on any display.
            assert!(!runner.push_event(button(1)));
            runner.advance(2.0);
            for id in [LEFT, RIGHT, 3] {
                assert!(runner.latest_snapshot(id).is_none());
                runner.request_output_render(id, output(id));
            }
            runner.wait_idle();
            assert!(runner.latest_snapshot(LEFT).is_none());
            assert_eq!(runner.wake_state(9.0), WorldWakeState::Idle);
            assert_eq!(wakes.load(Ordering::SeqCst), woken + 1);
            assert!(runner.is_active());

            runner.install(None);
            assert!(!runner.is_active());
        }
    }
}

/// Draws how many events the last step received, the kinds they summed to
/// and the pointer it could see.
fn witness_module() -> Vec<u8> {
    module_of(
        |host, body| {
            op_i32_const(0, body);
            op_call(host.event_count, body);
            body.extend(I32_STORE);
            op_i32_const(4, body);
            op_i32_const(0, body);
            body.extend(I32_STORE);
            counted_loop(
                0,
                body,
                |body| op_call(host.event_count, body),
                |body| {
                    op_i32_const(4, body);
                    op_i32_const(4, body);
                    body.extend(I32_LOAD);
                    op_local_get(0, body);
                    op_call(host.event_kind, body);
                    body.push(I32_ADD);
                    body.extend(I32_STORE);
                },
            );
        },
        |host, body| {
            for address in [0, 4] {
                show(host, body, |body| {
                    op_i32_const(address, body);
                    body.extend(I32_LOAD);
                    body.push(F32_CONVERT_I32);
                });
            }
            // One more, as a box without any width is not drawn.
            show(host, body, |body| {
                op_call(host.pointer_x, body);
                op_f32_const(1.0, body);
                op_f32_add(body);
            });
        },
    )
}

fn private_events() -> [WorldEvent; 7] {
    [
        window_at(1.0, 0.0),
        WorldEvent::WindowOpened {
            window_id: 1,
            rect: [0.0; 4],
            timestamp_ms: 0.0,
        },
        WorldEvent::WindowClosed {
            window_id: 1,
            timestamp_ms: 0.0,
        },
        pointer_at(321.0),
        button(1),
        WorldEvent::ControlStateChanged {
            control_id: 1,
            value: 1.0,
        },
        WorldEvent::DisplayLayoutChanged {
            output_id: 1,
            bounds: [0.0; 4],
            scale: 1.0,
        },
    ]
}

#[test]
fn windows_and_the_pointer_reach_the_world_only_while_allowed() {
    world_hang_guard!("withheld events");
    let (runner, _) = world(&witness_module(), EventModes::HISTORY);
    let mut now = 0.0;
    let mut seen_under = |policy: WorldPolicy, withheld_late: bool| {
        // Withheld either as they come or while they already wait.
        runner.set_policy(if withheld_late { permissive() } else { policy });
        let taken = private_events().map(|event| runner.push_event(event));
        runner.set_policy(policy);
        now += 1.0;
        step(&runner, now);
        (taken, shown(&runner))
    };
    let (taken, seen) = seen_under(permissive(), false);
    assert_eq!(taken, [true; 7]);
    assert_eq!(seen, [7.0, 28.0, 322.0]);

    let no_windows = WorldPolicy {
        allow_window_geometry: false,
        ..permissive()
    };
    let no_pointer = WorldPolicy {
        pointer_withheld: true,
        ..permissive()
    };
    for late in [false, true] {
        let (taken, seen) = seen_under(no_windows, late);
        assert!(late || taken == [false, false, false, true, true, true, true]);
        assert_eq!(seen, [4.0, 4.0 + 5.0 + 6.0 + 7.0, 322.0]);
        let (taken, seen) = seen_under(no_pointer, late);
        // A control changing says nothing of the pointer: only linking controls withholds it.
        assert!(late || taken == [true, true, true, false, false, true, true]);
        // The button pressed under the policy before is released.
        assert_eq!(seen, [6.0, 1.0 + 2.0 + 3.0 + 6.0 + 7.0 + 5.0, 1.0]);
    }
    let neither = WorldPolicy::default();
    let (taken, seen) = seen_under(neither, false);
    assert_eq!(taken, [false, false, false, false, false, false, true]);
    assert_eq!(seen, [1.0, 7.0, 1.0]);
}

#[test]
fn the_exclusive_plane_and_high_contrast_stop_the_world_and_take_its_pictures() {
    world_hang_guard!("a suspended world");
    let locked = WorldPolicy {
        plane_policy: SandboxPlanePolicy::ExclusiveLock,
        ..permissive()
    };
    let high_contrast = WorldPolicy {
        accessibility: AccessibilityOverrides {
            high_contrast: true,
            ..AccessibilityOverrides::default()
        },
        ..permissive()
    };
    for policy in [locked, high_contrast] {
        let (runner, _) = world(&strings_module(), EventModes::HISTORY);
        runner.push_event(window_at(1900.0, 0.0));
        step(&runner, 0.0);
        runner.push_event(window_at(1940.0, 1.0));
        step(&runner, 1.0);
        draw(&runner, LEFT);
        let calls = runner.call_counts();

        runner.set_policy(policy);
        assert_eq!(runner.push_event(pointer_at(1.0)), policy != locked);
        runner.push_event(window_at(1900.0, 2.0));
        assert_eq!(runner.wake_state(2.0), WorldWakeState::Idle);
        step(&runner, 2.0);
        runner.request_output_render(LEFT, output(LEFT));
        runner.wait_idle();
        assert_eq!(runner.call_counts(), calls);
        assert!(runner.latest_snapshot(LEFT).is_none());
        assert!(runner.drain_audio_commands().is_empty());

        // Afterwards the world catches up on the windows that moved.
        runner.set_policy(permissive());
        assert_eq!(runner.wake_state(3.0), WorldWakeState::Immediate);
        step(&runner, 3.0);
        assert_eq!(runner.drain_audio_commands().len(), 1);
        assert_eq!(boxes(&draw(&runner, LEFT)).len(), 4);
    }
}

#[test]
fn a_call_running_into_a_new_policy_leaves_no_voice_and_no_picture() {
    world_hang_guard!("a policy changed during a call");
    let (runner, _) = world(&strings_module(), EventModes::HISTORY);
    runner.push_event(window_at(1900.0, 0.0));
    step(&runner, 0.0);
    let locked = WorldPolicy {
        plane_policy: SandboxPlanePolicy::ExclusiveLock,
        ..permissive()
    };
    let held = HeldCall::new(&runner);
    runner.push_event(window_at(1940.0, 1.0));
    runner.advance(1.0);
    held.entered.recv().unwrap();
    runner.set_policy(locked);
    held.release.send(()).unwrap();
    runner.wait_idle();
    assert!(runner.drain_audio_commands().is_empty());

    runner.set_policy(permissive());
    let held = HeldCall::new(&runner);
    runner.request_output_render(LEFT, output(LEFT));
    held.entered.recv().unwrap();
    runner.set_policy(locked);
    runner.set_policy(permissive());
    held.release.send(()).unwrap();
    runner.wait_idle();
    assert!(runner.latest_snapshot(LEFT).is_none());

    // A world installed anew owes nothing to the call it replaced.
    let held = HeldCall::new(&runner);
    runner.request_output_render(LEFT, output(LEFT));
    held.entered.recv().unwrap();
    runner.install(Some(factory(&strings_module(), EventModes::HISTORY)));
    held.release.send(()).unwrap();
    runner.wait_idle();
    assert!(runner.latest_snapshot(LEFT).is_none());
    assert_eq!(runner.call_counts(), WorldVmCalls::default());
}

#[test]
fn sound_turned_off_and_on_during_a_step_keeps_that_steps_voices_out() {
    world_hang_guard!("a mute during a step");
    let (runner, _) = world(&strings_module(), EventModes::HISTORY);
    runner.push_event(window_at(1900.0, 0.0));
    step(&runner, 0.0);
    let held = HeldCall::new(&runner);
    runner.push_event(window_at(1940.0, 1.0));
    runner.advance(1.0);
    held.entered.recv().unwrap();
    runner.set_policy(WorldPolicy {
        audio_enabled: false,
        ..permissive()
    });
    runner.set_policy(permissive());
    held.release.send(()).unwrap();
    runner.wait_idle();
    assert!(runner.drain_audio_commands().is_empty());

    // A policy that never turned sound off takes none away.
    let held = HeldCall::new(&runner);
    runner.push_event(window_at(1900.0, 2.0));
    runner.advance(2.0);
    held.entered.recv().unwrap();
    runner.set_policy(WorldPolicy {
        pointer_withheld: true,
        ..permissive()
    });
    held.release.send(()).unwrap();
    runner.wait_idle();
    assert_eq!(runner.drain_audio_commands().len(), 1);
}

#[test]
fn a_button_held_into_a_lock_is_released_by_the_first_step_after_it() {
    world_hang_guard!("a button held into a lock");
    let (runner, _) = world(&witness_module(), EventModes::HISTORY);
    let release = WorldEvent::PointerButton {
        button: 1,
        pressed: false,
        pos: [5.0; 2],
        timestamp_ms: 3.0,
    };
    runner.push_event(button(1));
    step(&runner, 1.0);
    runner.set_policy(WorldPolicy {
        plane_policy: SandboxPlanePolicy::ExclusiveLock,
        ..permissive()
    });
    assert!(!runner.push_event(release));
    assert_eq!(runner.wake_state(4.0), WorldWakeState::Idle);
    runner.set_policy(permissive());
    assert!(!runner.push_event(release), "it was let go already");
    assert_eq!(runner.wake_state(5.0), WorldWakeState::Immediate);
    step(&runner, 5.0);
    assert_eq!(shown(&runner), [1.0, 5.0, 1.0]);
    assert_eq!(runner.wake_state(6.0), WorldWakeState::Idle);
}

#[test]
fn every_picture_of_a_step_sees_the_pointer_that_step_saw() {
    world_hang_guard!("one pointer per step");
    let (runner, _) = world(&witness_module(), EventModes::HISTORY);
    runner.push_event(pointer_at(10.0));
    step(&runner, 0.0);
    assert_eq!(shown(&runner)[2], 11.0);
    runner.push_event(pointer_at(20.0));
    let right = draw(&runner, RIGHT);
    assert_eq!(boxes(&right)[2].1, 11.0);
    step(&runner, 1.0);
    assert_eq!(shown(&runner)[2], 21.0);
}

/// Draws a 100 px box in the corner, once behind everything and once before.
fn layered_module() -> Vec<u8> {
    module_of(
        |_, _| {},
        |host, body| {
            for layer in [
                DecorationLayer::Background,
                DecorationLayer::AmbientForeground,
            ] {
                op_i64_const(0, body);
                for value in [0.0, 0.0, 100.0, 100.0, 0.0, 1.0, 1.0, 1.0, 1.0] {
                    op_f32_const(value, body);
                }
                op_i32_const(layer as i32, body);
                op_call(host.sdf_box, body);
                op_drop(body);
            }
        },
    )
}

fn layers(snapshot: &OutputSnapshot) -> Vec<DecorationLayer> {
    let decorations = snapshot.decorations.iter();
    decorations.map(|decoration| decoration.layer).collect()
}

/// The left output with a dialog at `x`.
fn output_with_dialog(x: f32) -> WorldRenderRequest {
    let mut request = output(LEFT);
    let bounds = RectF::new(x, 50.0, 400.0, 300.0);
    request
        .protected
        .push(ProtectedZoneKind::HostDialog, bounds);
    request
}

#[test]
fn a_dialog_strips_the_worlds_foreground_over_it() {
    world_hang_guard!("a dialog over the world");
    use DecorationLayer::{AmbientForeground, Background};
    let (runner, _) = world(&layered_module(), EventModes::HISTORY);
    step(&runner, 0.0);
    assert_eq!(
        layers(&draw(&runner, LEFT)),
        [Background, AmbientForeground]
    );
    for (x, kept) in [
        (50.0, vec![Background]),
        (600.0, vec![Background, AmbientForeground]),
    ] {
        runner.request_output_render(LEFT, output_with_dialog(x));
        runner.wait_idle();
        let snapshot = runner.latest_snapshot(LEFT).unwrap();
        assert_eq!(layers(&snapshot), kept);
        assert_eq!(
            snapshot.stats.stripped_spoof_overlap,
            2 - snapshot.decorations.len()
        );
    }
}

#[test]
fn the_newest_request_wins_over_one_waiting_or_under_way() {
    world_hang_guard!("a request there and back");
    let (runner, _) = world(&layered_module(), EventModes::HISTORY);
    step(&runner, 0.0);
    let [first, second] = [50.0, 600.0].map(output_with_dialog);
    runner.request_output_render(LEFT, first.clone());
    runner.wait_idle();
    let shows_first = || {
        let snapshot = runner.latest_snapshot(LEFT).unwrap();
        assert!(snapshot.request.draws_like(&first));
    };

    // The second is under way while the first is still the finished one.
    let held = HeldCall::new(&runner);
    runner.request_output_render(LEFT, second.clone());
    held.entered.recv().unwrap();
    runner.request_output_render(LEFT, first.clone());
    held.release.send(()).unwrap();
    runner.wait_idle();
    shows_first();
    assert_eq!(runner.call_counts().renders, 3);

    // The second waits behind another output: it is never drawn at all.
    let held = HeldCall::new(&runner);
    runner.request_output_render(RIGHT, output(RIGHT));
    held.entered.recv().unwrap();
    runner.request_output_render(LEFT, second);
    runner.request_output_render(LEFT, first.clone());
    held.release.send(()).unwrap();
    runner.wait_idle();
    shows_first();
    assert_eq!(runner.call_counts().renders, 4);
}

#[test]
fn stricter_accessibility_takes_the_pictures_drawn_before_it() {
    world_hang_guard!("stricter accessibility");
    let reduce_motion = AccessibilityOverrides {
        reduce_motion: true,
        ..AccessibilityOverrides::default()
    };
    let effects_off = AccessibilityOverrides {
        screen_effects_off: true,
        ..AccessibilityOverrides::default()
    };
    for accessibility in [reduce_motion, effects_off] {
        let (runner, _) = world(&layered_module(), EventModes::HISTORY);
        step(&runner, 0.0);
        assert_eq!(layers(&draw(&runner, LEFT)).len(), 2);
        runner.set_policy(WorldPolicy {
            accessibility,
            ..permissive()
        });
        assert!(runner.latest_snapshot(LEFT).is_none());
        assert_eq!(layers(&draw(&runner, LEFT)), [DecorationLayer::Background]);
        // Turning it off again forbids nothing that was drawn.
        runner.set_policy(permissive());
        assert!(runner.latest_snapshot(LEFT).is_some());
        assert_eq!(layers(&draw(&runner, LEFT)).len(), 2);
    }
}

#[test]
fn a_scale_that_is_not_positive_counts_as_one() {
    world_hang_guard!("odd scales");
    let (runner, _) = world(&layered_module(), EventModes::HISTORY);
    step(&runner, 0.0);
    for scale_factor in [0.0, -2.0, f32::NAN, f32::INFINITY] {
        let request = WorldRenderRequest {
            scale_factor,
            ..output(LEFT)
        };
        runner.request_output_render(LEFT, request);
        runner.wait_idle();
        let snapshot = runner.latest_snapshot(LEFT).unwrap();
        assert_eq!(snapshot.request.scale_factor, 1.0);
    }
    assert_eq!(runner.call_counts().renders, 1);
}

#[test]
fn a_module_without_world_exports_stays_with_the_per_output_runner() {
    let config = ThemeSandboxConfig::default();
    let of = |exports: &[(&str, &[ValType])]| {
        let mut b = WasmBuilder::default();
        for (name, params) in exports {
            b.add_func(params, &[], &[], vec![], Some(name));
        }
        let sandbox = ThemeSandboxFactory::new(&b.finish(), config.clone()).unwrap();
        WorldVmFactory::new(&sandbox, EventModes::default()).map(|world| world.is_some())
    };
    let render = ("world_render_output", &[ValType::I32][..]);
    assert!(!of(&[("tick", &[])]).unwrap());
    assert!(of(&[("world_step", &[]), render]).unwrap());
    assert!(of(&[("tick", &[]), ("world_step", &[]), render]).unwrap());
    assert!(of(&[("world_step", &[])]).is_err());
    assert!(of(&[render]).is_err());
    assert!(of(&[("world_step", &[ValType::I32]), render]).is_err());

    // The world's imports are no part of what a per-output module gets.
    let wasm = module_of(|_, _| {}, |_, _| {});
    let sandbox = ThemeSandboxFactory::new(&wasm, config).unwrap();
    assert!(sandbox.instantiate().is_err());
}

#[test]
fn clearing_screen_effects_off_wakes_an_idle_world_unless_reduce_motion_holds_it() {
    world_hang_guard!("effects off resume");
    let mut b = WasmBuilder::default();
    let effects_off = b.import_func(
        HOST_MODULE_NAME,
        "host_screen_effects_off",
        &[],
        &[ValType::I32],
    );
    let next_wake = b.import_func(
        HOST_MODULE_NAME,
        "host_set_next_wake_ms",
        &[ValType::I32],
        &[],
    );
    let mut step_body = Vec::new();
    // set_next_wake_ms(if host_screen_effects_off() != 0 { u32::MAX } else { 0 })
    op_i32_const(-1, &mut step_body);
    op_i32_const(0, &mut step_body);
    op_call(effects_off, &mut step_body);
    step_body.push(SELECT);
    op_call(next_wake, &mut step_body);
    b.add_func(&[], &[], &[], step_body, Some("world_step"));
    b.add_func(
        &[ValType::I32],
        &[],
        &[],
        vec![],
        Some("world_render_output"),
    );

    let (runner, _) = world(&b.finish(), EventModes::HISTORY);
    step(&runner, 0.0);
    assert_eq!(runner.call_counts().steps, 1);
    assert_eq!(runner.wake_state(0.0), WorldWakeState::Immediate);

    // Turning screen_effects_off on lets the module idle itself with zero further wakeups.
    runner.set_policy(WorldPolicy {
        accessibility: AccessibilityOverrides {
            screen_effects_off: true,
            ..AccessibilityOverrides::default()
        },
        ..permissive()
    });
    step(&runner, 16.0);
    assert_eq!(runner.call_counts().steps, 2);
    assert_eq!(runner.wake_state(16.0), WorldWakeState::Idle);
    step(&runner, 100.0);
    assert_eq!(runner.call_counts().steps, 2);

    // Turning screen_effects_off back off wakes one step with no event needed.
    runner.set_policy(permissive());
    assert_eq!(runner.wake_state(116.0), WorldWakeState::Immediate);
    step(&runner, 116.0);
    assert_eq!(runner.call_counts().steps, 3);
    assert_eq!(runner.wake_state(116.0), WorldWakeState::Immediate);

    // When both reduce_motion and screen_effects_off are on, clearing screen_effects_off
    // alone stays Idle under reduce_motion, and clearing reduce_motion wakes immediately.
    runner.set_policy(WorldPolicy {
        accessibility: AccessibilityOverrides {
            screen_effects_off: true,
            ..AccessibilityOverrides::default()
        },
        ..permissive()
    });
    step(&runner, 132.0);
    assert_eq!(runner.wake_state(132.0), WorldWakeState::Idle);
    runner.set_policy(WorldPolicy {
        accessibility: AccessibilityOverrides {
            reduce_motion: true,
            screen_effects_off: true,
            ..AccessibilityOverrides::default()
        },
        ..permissive()
    });
    runner.set_policy(WorldPolicy {
        accessibility: AccessibilityOverrides {
            reduce_motion: true,
            ..AccessibilityOverrides::default()
        },
        ..permissive()
    });
    assert_eq!(runner.wake_state(148.0), WorldWakeState::Idle);
    step(&runner, 148.0);
    assert_eq!(runner.call_counts().steps, 4);

    runner.set_policy(permissive());
    assert_eq!(runner.wake_state(164.0), WorldWakeState::Immediate);
    step(&runner, 164.0);
    assert_eq!(runner.call_counts().steps, 5);
    assert_eq!(runner.wake_state(164.0), WorldWakeState::Immediate);
}
