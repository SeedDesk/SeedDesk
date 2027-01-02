//! One module instance whose world every display shows.
//!
//! [`super::ThemeModuleRunner`] starts an instance per output, so each has
//! its own state and would sound its own copy of every event. A world module
//! instead runs once, on this runner's thread, and splits its work in two:
//!
//! - `world_step: () -> ()` runs once per batch of events or wake-up. It
//!   alone reads events, may play sound and says when it wants to run next.
//! - `world_render_output: (output_id: i32) -> ()` draws one output from the
//!   state the last step left. Its clock is that step's, so drawing the same
//!   output of the same step again gives the same picture, and is skipped.
//!
//! The host's event loop never waits for the module. It pushes events
//! ([`WorldVmRunner::push_event`]), tells the time ([`WorldVmRunner::advance`]),
//! asks for pictures ([`WorldVmRunner::request_output_render`]), takes the
//! newest ones ([`WorldVmRunner::latest_snapshot`]) and drains the voices
//! ([`WorldVmRunner::drain_audio_commands`]). The runner's waker tells it
//! whenever one of these has something new; [`WorldVmRunner::wake_state`]
//! then says whether any timer is needed. A world at rest needs none, and
//! nothing runs until the next event.
//!
//! A trap or fuel exhaustion in either export ends the world on every
//! output: instance, events, pictures, data textures and waiting voices all
//! go at once.
//!
//! A world may also export `eval_window_lattice` ([`super::lattice`]), which
//! the host calls synchronously through [`WorldVmRunner::eval_window_lattice`]
//! to bend one window, and may write float data for its materials
//! ([`super::data_textures`]) from either export.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;

use anyhow::Context;
use seeddesk_scene::RectF;

use crate::pipeline_builder::PipelineWaker;
use crate::theme_bundle::PreparedBundleAsset;

use super::data_textures::{
    commit_data_textures, DataTextureSlots, DynamicTextureData, PendingDataTextures,
};
use super::events::{EventModes, WorldEvent, WorldEventQueue, MAX_QUEUED_EVENTS};
use super::host_api::{
    self, AnonymizedWindowRect, EmittedDecoration, SandboxHostState, WorldStepCall,
    MAX_SANDBOX_WINDOWS,
};
use super::lattice::{
    read_window_lattice, EvaluatedWindowLattice, WindowLatticeMode, WindowLatticeOutcome,
    WindowLatticeRequest, MAX_WINDOW_LATTICE_FUEL, WINDOW_LATTICE_EXPORT,
};
use super::synth::{EmittedSynthVoice, StepVoices, MAX_QUEUED_AUDIO_COMMANDS};
use super::vector_paths::{vector_paths, EmittedVectorPath};
use super::{
    sanitize_decorations, stop_reason, HostProtectedZones, SandboxFrameInput, SandboxPlanePolicy,
    SanitizeStats, ThemeSandboxFactory,
};

pub const WORLD_VM_THREAD_NAME: &str = "seeddesk-world-module";

const STEP_EXPORT: &str = "world_step";
const RENDER_EXPORT: &str = "world_render_output";

/// The longest a world may sleep without being idle.
pub const MAX_NEXT_WAKE_MS: u32 = 60_000;

/// When a world wants its next step, unless an event comes first.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WorldWakeState {
    /// With the next frame of any display.
    Immediate,
    AfterMs(u32),
    /// Not until something happens: the host needs no timer.
    #[default]
    Idle,
}

impl WorldWakeState {
    /// Reads the argument of `host_set_next_wake_ms`.
    pub fn from_delay_ms(delay_ms: u32) -> Self {
        match delay_ms {
            0 => Self::Immediate,
            u32::MAX => Self::Idle,
            delay_ms => Self::AfterMs(delay_ms.min(MAX_NEXT_WAKE_MS)),
        }
    }
}

/// Declarative accessibility conditions under which a world module pauses
/// completely (suspending stepping, clearing cached snapshots and pending
/// audio, and resuming cleanly when the condition clears).
///
/// By default only High contrast pauses a world (`THEMING.md`, "What stops a
/// theme's own program"): neither `screen_effects_off` nor `reduce_motion`
/// stops module execution unless explicitly opted into.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorldActivationPolicy {
    pub pause_when_screen_effects_off: bool,
    pub pause_when_reduce_motion: bool,
    pub pause_when_high_contrast: bool,
}

impl Default for WorldActivationPolicy {
    fn default() -> Self {
        Self {
            pause_when_screen_effects_off: false,
            pause_when_reduce_motion: false,
            pause_when_high_contrast: true,
        }
    }
}

impl WorldActivationPolicy {
    /// Returns `true` when `accessibility` matches any enabled pause condition.
    #[must_use]
    pub const fn pauses(&self, accessibility: crate::AccessibilityOverrides) -> bool {
        (self.pause_when_high_contrast && accessibility.high_contrast)
            || (self.pause_when_screen_effects_off && accessibility.screen_effects_off)
            || (self.pause_when_reduce_motion && accessibility.reduce_motion)
    }

    #[must_use]
    pub(crate) const fn stricter(self, other: Self) -> Self {
        Self {
            pause_when_screen_effects_off: self.pause_when_screen_effects_off
                || other.pause_when_screen_effects_off,
            pause_when_reduce_motion: self.pause_when_reduce_motion
                || other.pause_when_reduce_motion,
            pause_when_high_contrast: self.pause_when_high_contrast
                || other.pause_when_high_contrast,
        }
    }
}

/// What the session currently lets the world see and do. The default shows
/// it neither windows nor the pointer and lets it play nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorldPolicy {
    pub accessibility: crate::AccessibilityOverrides,
    pub plane_policy: SandboxPlanePolicy,
    /// The person is giving private input on some display, or the theme may
    /// not read the pointer. Controls are withheld with it.
    pub pointer_withheld: bool,
    pub allow_window_geometry: bool,
    /// Whether a host card (e.g. an approval or question card) is shown;
    /// hides window geometry and pointer input from the world module.
    pub host_card_shown: bool,
    /// Whether theme sound is on and not muted.
    pub audio_enabled: bool,
    /// Declarative accessibility pause conditions for this world.
    pub activation: WorldActivationPolicy,
    /// Whether the session lets the world bend windows with
    /// `eval_window_lattice`. Off by default.
    pub allow_window_deform: bool,
    /// Whether the world is told the bar's controls changing
    /// ([`WorldEvent::ControlStateChanged`]): its theme is granted linking
    /// controls and nothing private shows. Off by default.
    pub allow_link_controls: bool,
}

impl Default for WorldPolicy {
    fn default() -> Self {
        Self {
            accessibility: crate::AccessibilityOverrides::default(),
            plane_policy: SandboxPlanePolicy::Normal,
            pointer_withheld: true,
            allow_window_geometry: false,
            host_card_shown: false,
            audio_enabled: false,
            activation: WorldActivationPolicy::default(),
            allow_window_deform: false,
            allow_link_controls: false,
        }
    }
}

impl WorldPolicy {
    /// True when an enabled opt-in [`WorldActivationPolicy`] condition holds
    /// (separate from the unbreakable exclusive-plane and High contrast
    /// lockdowns).
    fn opt_in_paused(&self, factory_activation: WorldActivationPolicy) -> bool {
        let effective = self.activation.stricter(factory_activation);
        (effective.pause_when_screen_effects_off && self.accessibility.screen_effects_off)
            || (effective.pause_when_reduce_motion && self.accessibility.reduce_motion)
    }

    /// No module code runs on the exclusive plane, under High contrast (always
    /// unbreakable), or when an enabled [`WorldActivationPolicy`] condition holds.
    fn suspends_with(&self, factory_activation: WorldActivationPolicy) -> bool {
        self.plane_policy == SandboxPlanePolicy::ExclusiveLock
            || self.accessibility.high_contrast
            || self
                .activation
                .stricter(factory_activation)
                .pauses(self.accessibility)
    }

    fn exposes_window_geometry(&self, factory_activation: WorldActivationPolicy) -> bool {
        self.allow_window_geometry
            && !self.host_card_shown
            && !self.suspends_with(factory_activation)
    }

    fn withholds_with(
        &self,
        event: &WorldEvent,
        factory_activation: WorldActivationPolicy,
    ) -> bool {
        (event.is_pointer_input() && self.withholds_pointer_with(factory_activation))
            || (event.is_control_input() && self.withholds_controls_with(factory_activation))
            || (event.is_window_geometry() && (!self.allow_window_geometry || self.host_card_shown))
    }

    /// Controls are told only while the session allows linking them, and never
    /// on the exclusive plane, while a host card shows or while the world is
    /// paused.
    fn withholds_controls_with(&self, factory_activation: WorldActivationPolicy) -> bool {
        !self.allow_link_controls
            || self.host_card_shown
            || self.plane_policy == SandboxPlanePolicy::ExclusiveLock
            || self.opt_in_paused(factory_activation)
    }

    fn withholds_pointer_with(&self, factory_activation: WorldActivationPolicy) -> bool {
        self.pointer_withheld
            || self.host_card_shown
            || self.plane_policy == SandboxPlanePolicy::ExclusiveLock
            || self.opt_in_paused(factory_activation)
    }

    fn plays_audio(&self, factory_activation: WorldActivationPolicy) -> bool {
        self.audio_enabled && !self.suspends_with(factory_activation)
    }

    /// Windows bend only where built-in bends would
    /// ([`crate::effects::gate`]): never under High contrast, Reduce motion
    /// or with screen effects off, nor while the world is paused, a host card
    /// shows or the session forbids it. A window the person drags or resizes
    /// tells how the pointer moves, so it bends only while the world may read
    /// the pointer.
    fn bends_window(
        &self,
        mode: WindowLatticeMode,
        factory_activation: WorldActivationPolicy,
    ) -> bool {
        let a = self.accessibility;
        self.allow_window_deform
            && !self.host_card_shown
            && !(a.high_contrast || a.reduce_motion || a.screen_effects_off)
            && !self.suspends_with(factory_activation)
            && !(mode.is_live() && self.withholds_pointer_with(factory_activation))
    }
}

/// One output to draw.
#[derive(Clone, Debug)]
pub struct WorldRenderRequest {
    /// The output's place in the session's logical coordinates, as
    /// [`WorldEvent::DisplayLayoutChanged`] gives it. Decorations are placed
    /// from its top left corner.
    pub viewport: RectF,
    pub scale_factor: f32,
    /// In the output's own coordinates, like its decorations.
    pub protected: HostProtectedZones,
}

impl WorldRenderRequest {
    pub(crate) fn draws_like(&self, other: &Self) -> bool {
        self.viewport == other.viewport
            && self.scale_factor == other.scale_factor
            && self.protected.zones == other.protected.zones
            && self.protected.chrome_slots == other.protected.chrome_slots
    }
}

/// One output's finished picture of the world. The caller checks its
/// decorations against the zones of the frame it draws them in, which may be
/// newer than the request's.
#[derive(Clone, Debug)]
pub struct OutputSnapshot {
    pub request: WorldRenderRequest,
    /// Which step's world it shows, counted from 1, and that step's time.
    pub step_seq: u64,
    pub time_ms: f64,
    pub decorations: Vec<EmittedDecoration>,
    pub stats: SanitizeStats,
    pub fuel_used: u64,
    /// The world's data textures once this picture was drawn, including what
    /// its own call wrote.
    pub data_textures: DataTextureSlots,
}

impl OutputSnapshot {
    /// The vector paths among [`Self::decorations`], which carry them as
    /// ordinary [`seeddesk_scene::NodeKind::VectorPath`] nodes after the same
    /// checks as every other decoration.
    #[must_use]
    pub fn vector_paths(&self) -> Vec<EmittedVectorPath<'_>> {
        vector_paths(&self.decorations)
    }
}

/// How often module code ran since the world was installed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WorldVmCalls {
    pub steps: u64,
    pub renders: u64,
}

/// A validated world module, ready for [`WorldVmRunner::install`].
#[derive(Clone, Debug)]
pub struct WorldVmFactory {
    sandbox: ThemeSandboxFactory,
    modes: EventModes,
    text_assets: Arc<[Arc<str>]>,
    activation: WorldActivationPolicy,
    bends_windows: bool,
}

/// `eval_window_lattice(window_id_hash, mode, progress, width, height, cols,
/// rows) -> ptr`.
type LatticeParams = (i32, i32, f32, f32, f32, i32, i32);

impl WorldVmFactory {
    /// The world in `sandbox`'s module, or none if it exports no part of one
    /// and so belongs to [`super::ThemeModuleRunner`]. Half a world, or one
    /// with the wrong signature, is an error.
    pub fn new(sandbox: &ThemeSandboxFactory, modes: EventModes) -> anyhow::Result<Option<Self>> {
        let step = sandbox.module.get_export(STEP_EXPORT);
        let render = sandbox.module.get_export(RENDER_EXPORT);
        if step.is_none() && render.is_none() {
            return Ok(None);
        }
        for (name, export, params) in [
            (STEP_EXPORT, step, &[][..]),
            (RENDER_EXPORT, render, &[wasmi::ValType::I32][..]),
        ] {
            let fits = matches!(
                &export,
                Some(wasmi::ExternType::Func(ty)) if ty.params() == params && ty.results().is_empty()
            );
            if !fits {
                anyhow::bail!(
                    "a world module must export `{STEP_EXPORT}: () -> ()` and `{RENDER_EXPORT}: (i32) -> ()`; `{name}` is missing or different"
                );
            }
        }
        let bends_windows = match sandbox.module.get_export(WINDOW_LATTICE_EXPORT) {
            None => false,
            Some(wasmi::ExternType::Func(ty))
                if ty.params()
                    == [
                        wasmi::ValType::I32,
                        wasmi::ValType::I32,
                        wasmi::ValType::F32,
                        wasmi::ValType::F32,
                        wasmi::ValType::F32,
                        wasmi::ValType::I32,
                        wasmi::ValType::I32,
                    ]
                    && ty.results() == [wasmi::ValType::I32] =>
            {
                true
            }
            Some(_) => anyhow::bail!(
                "a world module's `{WINDOW_LATTICE_EXPORT}` must be `(i32, i32, f32, f32, f32, i32, i32) -> i32`"
            ),
        };
        Ok(Some(Self {
            sandbox: sandbox.clone(),
            modes,
            text_assets: Arc::from([]),
            activation: WorldActivationPolicy::default(),
            bends_windows,
        }))
    }

    /// Whether the module exports `eval_window_lattice` and may be asked to bend a window.
    #[must_use]
    pub const fn bends_windows(&self) -> bool {
        self.bends_windows
    }

    /// The same module, never asked to bend a window: its theme does not declare that it bends
    /// windows, or is not granted it, whatever the module exports.
    #[must_use]
    pub const fn without_window_bends(mut self) -> Self {
        self.bends_windows = false;
        self
    }

    /// The sandbox configuration (fuel, memory, allowed layers, materials, resources) governing
    /// this world module.
    #[must_use]
    pub fn config(&self) -> &super::ThemeSandboxConfig {
        self.sandbox.config()
    }

    /// Proves the world module instantiates cleanly under one frame's fuel and drops the probe
    /// instance without retaining linear memory.
    pub fn probe_instantiate(&self) -> anyhow::Result<()> {
        drop(self.instantiate()?);
        Ok(())
    }

    /// Registers verified read-only UTF-8 text assets exposed by index via
    /// `host_text_asset_len` and `host_read_text_asset`.
    pub fn with_text_assets(mut self, assets: Vec<Arc<str>>) -> anyhow::Result<Self> {
        validate_text_assets(&assets)?;
        self.text_assets = Arc::from(assets);
        Ok(self)
    }

    /// Registers every [`BundleAssetKind::Text`] entry from `assets` (matching
    /// [`PreparedBundleAsset::text`]) in declaration order.
    pub fn with_prepared_text_assets(self, assets: &[PreparedBundleAsset]) -> anyhow::Result<Self> {
        let mut texts = Vec::new();
        for asset in assets {
            if asset.kind == seeddesk_appearance::appearance::theme::BundleAssetKind::Text {
                let text = asset.text.as_deref().with_context(|| {
                    format!(
                        "prepared text bundle asset {:?} is missing validated UTF-8 text",
                        asset.id
                    )
                })?;
                texts.push(Arc::<str>::from(text));
            }
        }
        self.with_text_assets(texts)
    }

    #[must_use]
    pub fn text_assets(&self) -> &[Arc<str>] {
        &self.text_assets
    }

    /// Attaches a declarative [`WorldActivationPolicy`] for this world module.
    #[must_use]
    pub fn with_activation_policy(mut self, activation: WorldActivationPolicy) -> Self {
        self.activation = activation;
        self
    }

    #[must_use]
    pub const fn activation_policy(&self) -> WorldActivationPolicy {
        self.activation
    }

    fn instantiate(&self) -> anyhow::Result<WorldVm> {
        let (mut store, mut linker) = self.sandbox.prepare_store()?;
        host_api::register_world_host_functions(&mut linker)?;
        let instance = linker
            .instantiate_and_start(&mut store, &self.sandbox.module)
            .context("the theme module cannot be instantiated")?;
        let step_fn = instance
            .get_typed_func(&store, STEP_EXPORT)
            .context("the theme module exports no usable `world_step`")?;
        let render_fn = instance
            .get_typed_func(&store, RENDER_EXPORT)
            .context("the theme module exports no usable `world_render_output`")?;
        let lattice_fn = if self.bends_windows {
            Some(
                instance
                    .get_typed_func(&store, WINDOW_LATTICE_EXPORT)
                    .context("the theme module exports no usable `eval_window_lattice`")?,
            )
        } else {
            None
        };
        let memory = instance.get_memory(&store, "memory");
        Ok(WorldVm {
            store,
            step_fn,
            render_fn,
            lattice_fn,
            memory,
        })
    }
}

/// The running instance. Only the runner's thread calls it, except
/// [`WorldVmRunner::eval_window_lattice`], which borrows it while the
/// thread leaves it alone.
struct WorldVm {
    store: wasmi::Store<SandboxHostState>,
    step_fn: wasmi::TypedFunc<(), ()>,
    render_fn: wasmi::TypedFunc<i32, ()>,
    lattice_fn: Option<wasmi::TypedFunc<LatticeParams, i32>>,
    memory: Option<wasmi::Memory>,
}

/// One call into the instance, with everything it needs from the runner.
enum Call {
    Step {
        input: SandboxFrameInput,
        call: WorldStepCall,
        window_rects: Arc<[AnonymizedWindowRect]>,
        window_geometry_allowed: bool,
        text_assets: Arc<[Arc<str>]>,
    },
    Render {
        output_id: u32,
        input: SandboxFrameInput,
        request: WorldRenderRequest,
        window_rects: Arc<[AnonymizedWindowRect]>,
        window_geometry_allowed: bool,
        text_assets: Arc<[Arc<str>]>,
    },
}

enum Answer {
    Stepped {
        call: WorldStepCall,
        textures: PendingDataTextures,
        fuel_used: u64,
    },
    Rendered {
        output_id: u32,
        snapshot: OutputSnapshot,
        textures: PendingDataTextures,
    },
}

impl WorldVm {
    /// Runs `call` on one frame's fuel, or says why the module stopped.
    fn run(&mut self, factory: &ThemeSandboxFactory, call: Call) -> Result<Answer, String> {
        let config = &factory.config;
        let budget = config.max_fuel_per_frame;
        self.store
            .set_fuel(budget)
            .map_err(|error| format!("failed to meter sandbox fuel: {error}"))?;
        match call {
            Call::Step {
                input,
                call,
                window_rects,
                window_geometry_allowed,
                text_assets,
            } => {
                self.store.data_mut().begin_world_step(
                    input,
                    call,
                    window_rects,
                    window_geometry_allowed,
                    text_assets,
                );
                let ran = self.step_fn.call(&mut self.store, ());
                let call = self.store.data_mut().finish_world_step();
                let textures = self.store.data_mut().take_data_textures();
                ran.map_err(|error| stop_reason(&error, budget))?;
                Ok(Answer::Stepped {
                    call,
                    textures,
                    fuel_used: budget.saturating_sub(self.store.get_fuel().unwrap_or(0)),
                })
            }
            Call::Render {
                output_id,
                input,
                request,
                window_rects,
                window_geometry_allowed,
                text_assets,
            } => {
                let origin = [request.viewport.x, request.viewport.y];
                self.store.data_mut().begin_world_render(
                    input.clone(),
                    origin,
                    window_rects,
                    window_geometry_allowed,
                    text_assets,
                    request.protected.chrome_slots.clone(),
                );
                let ran = self.render_fn.call(&mut self.store, output_id as i32);
                let emitted = self.store.data_mut().finish_world_render();
                let textures = self.store.data_mut().take_data_textures();
                ran.map_err(|error| stop_reason(&error, budget))?;
                let fuel_left = self.store.get_fuel().unwrap_or(0);
                let (decorations, stats) = sanitize_decorations(
                    emitted,
                    &config.allowed_layers,
                    &request.protected,
                    input.accessibility,
                    input.plane_policy,
                    input.viewport_size,
                );
                Ok(Answer::Rendered {
                    output_id,
                    snapshot: OutputSnapshot {
                        request,
                        step_seq: input.frame_seq,
                        time_ms: input.time_ms,
                        decorations,
                        stats,
                        fuel_used: budget.saturating_sub(fuel_left),
                        data_textures: DataTextureSlots::default(),
                    },
                    textures,
                })
            }
        }
    }

    /// Asks the module to bend one window, on at most
    /// [`MAX_WINDOW_LATTICE_FUEL`]. Returns `Ok((lattice, fuel_used))` (`None` when the module
    /// declines or answers something unusable) or `Err((reason, fuel_used))` when it stopped.
    fn eval_lattice(
        &mut self,
        factory: &ThemeSandboxFactory,
        input: SandboxFrameInput,
        text_assets: Arc<[Arc<str>]>,
        request: &WindowLatticeRequest,
    ) -> Result<(Option<EvaluatedWindowLattice>, u64), (String, u64)> {
        // Without exported memory no answer could be read: run nothing.
        let (Some(lattice_fn), Some(memory)) = (self.lattice_fn, self.memory) else {
            return Ok((None, 0));
        };
        let budget = factory
            .config
            .max_fuel_per_frame
            .min(MAX_WINDOW_LATTICE_FUEL);
        self.store
            .set_fuel(budget)
            .map_err(|error| (format!("failed to meter sandbox fuel: {error}"), 0))?;
        self.store
            .data_mut()
            .begin_window_lattice(input, text_assets, request.toward);
        let ran = lattice_fn.call(
            &mut self.store,
            (
                request.window_id_hash as i32,
                request.mode as i32,
                request.progress,
                request.width,
                request.height,
                request.cols as i32,
                request.rows as i32,
            ),
        );
        self.store.data_mut().finish_window_lattice();
        let fuel_used = budget.saturating_sub(self.store.get_fuel().unwrap_or(0));
        let ptr = ran.map_err(|error| (stop_reason(&error, budget), fuel_used))?;
        Ok((
            read_window_lattice(memory.data(&self.store), ptr, request, fuel_used),
            fuel_used,
        ))
    }
}

/// A call the runner took off its queue, to run with the lock released.
struct Job {
    factory: WorldVmFactory,
    /// None before the world's first call.
    vm: Option<WorldVm>,
    call: Call,
    policy_epoch: u64,
    asset_epoch: u64,
    mutes: u64,
}

impl Job {
    /// Frees the instance itself when the module stopped.
    fn run(self) -> Result<(WorldVm, Answer), String> {
        let mut vm = match self.vm {
            Some(vm) => vm,
            None => self
                .factory
                .instantiate()
                .map_err(|error| format!("the theme module cannot start: {error:#}"))?,
        };
        let answer = vm.run(&self.factory.sandbox, self.call)?;
        Ok((vm, answer))
    }
}

/// Work in the order it was asked for, so neither a busy world nor many
/// displays starve the other. Each entry waits at most once.
#[derive(Clone, Copy)]
enum Work {
    Step,
    Render(u32),
}

struct RunningWorld {
    factory: WorldVmFactory,
    /// The instance while the thread is not running it.
    vm: Option<WorldVm>,
    events: WorldEventQueue,
    /// Verified read-only UTF-8 text assets exposed by index.
    text_assets: Arc<[Arc<str>]>,
    /// Moves whenever `text_assets` changes via [`WorldVmRunner::set_text_assets`].
    asset_epoch: u64,
    /// The `asset_epoch` last delivered to a `world_step`.
    delivered_asset_epoch: Option<u64>,
    /// The anonymized window rects the newest step saw, cleared when hidden.
    step_window_rects: Arc<[AnonymizedWindowRect]>,
    /// The runner's `window_rects_epoch` last delivered to a step while exposed.
    delivered_window_epoch: Option<u64>,
    /// Whether the newest step observed a non-empty window rect list.
    saw_nonempty_windows: bool,
    /// The pointer position and velocity the newest step saw, zero once
    /// withheld. Every picture of that step sees the same.
    pointer: [[f32; 2]; 2],
    work: VecDeque<Work>,
    /// The time of the step that waits in `work`.
    step_at: Option<f64>,
    /// The time of the newest step begun.
    stepped_at: Option<f64>,
    /// The fuel the newest finished step burned.
    step_fuel_used: u64,
    wake: WorldWakeState,
    /// Set when `screen_effects_off` clears (`true -> false`) so a world that
    /// idled itself while screen effects were off gets one step to re-arm its
    /// wake schedule without waiting for an unrelated event.
    wake_for_effects_resume: bool,
    /// Each output's newest request not drawn yet.
    requests: BTreeMap<u32, WorldRenderRequest>,
    /// Each output's newest picture, and the `(policy_epoch, asset_epoch)` it was drawn under.
    snapshots: BTreeMap<u32, (u64, u64, Arc<OutputSnapshot>)>,
    audio: VecDeque<EmittedSynthVoice>,
    /// Moves whenever sound is off under a new policy; a step leaves its
    /// voices only if this stood still meanwhile.
    mutes: u64,
    /// The output the thread draws right now.
    rendering: Option<u32>,
    calls: WorldVmCalls,
    /// Every data texture slot, as the newest call that wrote it left it.
    data_textures: DataTextureSlots,
    /// The newest [`DynamicTextureData::revision`] handed out.
    data_texture_revision: u64,
    /// [`WorldVmRunner::eval_window_lattice`] holds the instance; the thread
    /// waits for it.
    bending: bool,
}

impl RunningWorld {
    fn new(factory: WorldVmFactory) -> Self {
        let text_assets = Arc::clone(&factory.text_assets);
        Self {
            events: WorldEventQueue::new(factory.modes),
            factory,
            vm: None,
            text_assets,
            asset_epoch: 0,
            delivered_asset_epoch: None,
            step_window_rects: Arc::from([]),
            delivered_window_epoch: None,
            saw_nonempty_windows: false,
            pointer: [[0.0; 2]; 2],
            work: VecDeque::new(),
            step_at: None,
            stepped_at: None,
            step_fuel_used: 0,
            wake: WorldWakeState::Idle,
            wake_for_effects_resume: false,
            requests: BTreeMap::new(),
            snapshots: BTreeMap::new(),
            audio: VecDeque::with_capacity(MAX_QUEUED_AUDIO_COMMANDS),
            mutes: 0,
            rendering: None,
            calls: WorldVmCalls::default(),
            data_textures: DataTextureSlots::default(),
            data_texture_revision: 0,
            bending: false,
        }
    }

    fn has_pending_window_rects(
        &self,
        policy: &WorldPolicy,
        window_rects: &[AnonymizedWindowRect],
        window_rects_epoch: u64,
    ) -> bool {
        let activation = self.factory.activation;
        if policy.exposes_window_geometry(activation) {
            match self.delivered_window_epoch {
                Some(seen) => seen != window_rects_epoch,
                None => !window_rects.is_empty() || self.saw_nonempty_windows,
            }
        } else {
            !policy.suspends_with(activation) && self.saw_nonempty_windows
        }
    }

    fn has_pending_text_assets(&self) -> bool {
        self.delivered_asset_epoch
            .is_some_and(|seen| seen != self.asset_epoch)
    }

    fn wake_state(
        &self,
        policy: &WorldPolicy,
        now_ms: f64,
        window_rects: &[AnonymizedWindowRect],
        window_rects_epoch: u64,
    ) -> WorldWakeState {
        if policy.suspends_with(self.factory.activation) || !now_ms.is_finite() {
            return WorldWakeState::Idle;
        }
        let Some(stepped_at) = self.stepped_at else {
            return WorldWakeState::Immediate;
        };
        if !self.events.is_empty()
            || self.has_pending_window_rects(policy, window_rects, window_rects_epoch)
            || self.has_pending_text_assets()
        {
            return WorldWakeState::Immediate;
        }
        // Under Reduce motion the world answers what happens to it but does
        // not move by itself. What it asked for counts again afterwards.
        if policy.accessibility.reduce_motion {
            return WorldWakeState::Idle;
        }
        if self.wake_for_effects_resume {
            return WorldWakeState::Immediate;
        }
        match self.wake {
            WorldWakeState::AfterMs(delay_ms) => {
                let left = stepped_at + f64::from(delay_ms) - now_ms;
                if left > 0.0 {
                    // Rounded up, so the timer never fires early.
                    WorldWakeState::AfterMs(left.ceil().min(f64::from(MAX_NEXT_WAKE_MS)) as u32)
                } else {
                    WorldWakeState::Immediate
                }
            }
            wake => wake,
        }
    }

    /// Whether a step at `now_ms` has anything to do. Without an event or a
    /// changed window snapshot, one moment is stepped only once, whichever
    /// display reaches it first.
    fn step_due(
        &self,
        policy: &WorldPolicy,
        now_ms: f64,
        window_rects: &[AnonymizedWindowRect],
        window_rects_epoch: u64,
    ) -> bool {
        let has_input = !self.events.is_empty()
            || self.has_pending_window_rects(policy, window_rects, window_rects_epoch)
            || self.has_pending_text_assets()
            || self.wake_for_effects_resume;
        self.wake_state(policy, now_ms, window_rects, window_rects_epoch)
            == WorldWakeState::Immediate
            && (has_input || self.stepped_at.is_none_or(|last| now_ms > last))
    }

    /// Whether `output_id`'s newest picture is the one `request` would give.
    fn is_drawn(&self, output_id: u32, request: &WorldRenderRequest, policy_epoch: u64) -> bool {
        self.step_at.is_none()
            && self
                .snapshots
                .get(&output_id)
                .is_some_and(|(snap_policy, snap_asset, drawn)| {
                    *snap_policy == policy_epoch
                        && *snap_asset == self.asset_epoch
                        && drawn.step_seq == self.calls.steps
                        && drawn.request.draws_like(request)
                })
    }

    fn input(&self, policy: &WorldPolicy) -> SandboxFrameInput {
        SandboxFrameInput {
            time_ms: self.stepped_at.unwrap_or(0.0),
            dt_ms: 0.0,
            frame_seq: self.calls.steps,
            pointer_pos: self.pointer[0],
            pointer_vel: self.pointer[1],
            viewport_size: [0.0; 2],
            scale_factor: 1.0,
            accessibility: policy.accessibility,
            plane_policy: policy.plane_policy,
        }
    }

    /// Takes the next call off the queue; `batch` becomes a step's events.
    fn next_call(
        &mut self,
        policy: &WorldPolicy,
        policy_epoch: u64,
        window_rects: &Arc<[AnonymizedWindowRect]>,
        window_rects_epoch: u64,
        batch: &mut Vec<WorldEvent>,
    ) -> Option<Call> {
        let activation = self.factory.activation;
        let window_geometry_allowed = policy.exposes_window_geometry(activation);
        match self.work.pop_front()? {
            Work::Step => {
                let now = self.step_at.take()?;
                // A step that ran since this one was asked for may have
                // taken its events, or come to rest.
                if !self.step_due(policy, now, window_rects, window_rects_epoch) {
                    return None;
                }
                let elapsed = self.stepped_at.map_or(0.0, |last| (now - last).max(0.0));
                self.stepped_at = Some(now);
                // The module reports its real wake only when this step finishes.
                // Until then a frame reading the runner must keep presenting, not
                // see the previous Idle state and stop the next vblank.
                self.wake = WorldWakeState::Immediate;
                self.calls.steps += 1;
                let mut events = std::mem::take(batch);
                self.events.drain_into(&mut events);
                let moved = events.iter().rev().find_map(|event| match *event {
                    WorldEvent::PointerMoved { pos, vel, .. } => Some([pos, vel]),
                    _ => None,
                });
                self.pointer = moved.unwrap_or(self.pointer);
                if window_geometry_allowed {
                    self.step_window_rects = Arc::clone(window_rects);
                    self.delivered_window_epoch = Some(window_rects_epoch);
                    self.saw_nonempty_windows = !self.step_window_rects.is_empty();
                } else {
                    self.step_window_rects = Arc::from([]);
                    self.delivered_window_epoch = None;
                    self.saw_nonempty_windows = false;
                }
                self.delivered_asset_epoch = Some(self.asset_epoch);
                self.wake_for_effects_resume = false;
                let input = SandboxFrameInput {
                    dt_ms: elapsed as f32,
                    ..self.input(policy)
                };
                let room = MAX_QUEUED_AUDIO_COMMANDS - self.audio.len();
                Some(Call::Step {
                    input,
                    call: WorldStepCall {
                        events,
                        voices: StepVoices::new(policy.plays_audio(activation).then_some(room)),
                        next_wake: WorldWakeState::Idle,
                    },
                    window_rects: Arc::clone(&self.step_window_rects),
                    window_geometry_allowed,
                    text_assets: Arc::clone(&self.text_assets),
                })
            }
            Work::Render(output_id) => {
                let request = self.requests.remove(&output_id)?;
                if self.is_drawn(output_id, &request, policy_epoch) {
                    return None;
                }
                self.calls.renders += 1;
                self.rendering = Some(output_id);
                let input = SandboxFrameInput {
                    viewport_size: [request.viewport.width, request.viewport.height],
                    scale_factor: request.scale_factor,
                    ..self.input(policy)
                };
                // Every picture of a step sees the exact same window snapshot
                // the newest step observed (empty before the first exposed step
                // or whenever window geometry is hidden).
                let render_windows = if window_geometry_allowed {
                    Arc::clone(&self.step_window_rects)
                } else {
                    Arc::from([])
                };
                Some(Call::Render {
                    output_id,
                    input,
                    request,
                    window_rects: render_windows,
                    window_geometry_allowed,
                    text_assets: Arc::clone(&self.text_assets),
                })
            }
        }
    }

    /// Takes away what `policy` no longer allows.
    ///
    /// A module never keeps a button down that it cannot see released: when
    /// the pointer is withheld, it is told to let go of every button it was
    /// told is down, in the next step it runs, at the origin and at the time
    /// of the step before. So that release follows from the withholding
    /// alone, and nothing the person does meanwhile shows in it. The real
    /// release never arrives, also not when it comes after the withholding.
    fn enforce(
        &mut self,
        before: &WorldPolicy,
        policy: &WorldPolicy,
        window_rects: &[AnonymizedWindowRect],
    ) {
        let activation = self.factory.activation;
        self.events
            .withhold(|event| policy.withholds_with(event, activation));
        if policy.withholds_pointer_with(activation) {
            self.pointer = [[0.0; 2]; 2];
            self.events.release_buttons(self.stepped_at.unwrap_or(0.0));
        }
        if !policy.plays_audio(activation) {
            self.audio.clear();
            self.mutes = self.mutes.wrapping_add(1);
        }
        let was_exposed = before.exposes_window_geometry(activation);
        let is_exposed = policy.exposes_window_geometry(activation);
        if !is_exposed {
            self.step_window_rects = Arc::from([]);
            if !window_rects.is_empty() || self.saw_nonempty_windows {
                self.delivered_window_epoch = None;
            }
            if was_exposed {
                self.snapshots.clear();
            }
        }
        // Pictures drawn before may hold what these settings forbid.
        let (was, is) = (before.accessibility, policy.accessibility);
        if (is.reduce_motion && !was.reduce_motion)
            || (is.screen_effects_off && !was.screen_effects_off)
        {
            self.snapshots.clear();
        }
        if was.screen_effects_off && !is.screen_effects_off {
            self.wake_for_effects_resume = true;
        } else if is.screen_effects_off {
            self.wake_for_effects_resume = false;
        }
        if policy.suspends_with(activation) {
            self.work.clear();
            self.step_at = None;
            self.requests.clear();
            self.snapshots.clear();
        }
    }
}

/// What the runner holds. A quarantined world keeps only its reason.
#[derive(Default)]
enum WorldState {
    #[default]
    None,
    Running(Box<RunningWorld>),
    Quarantined {
        reason: String,
    },
}

#[cfg(test)]
pub(crate) type TestHook = Arc<dyn Fn() + Send + Sync>;

struct RunnerState {
    /// Moves with every [`WorldVmRunner::install`]; a call started under an
    /// older one is discarded.
    generation: u64,
    world: WorldState,
    policy: WorldPolicy,
    /// Moves with every change of `policy`.
    policy_epoch: u64,
    /// Host-provided bounded anonymized open-window geometry snapshot.
    window_rects: Arc<[AnonymizedWindowRect]>,
    /// Moves whenever `window_rects` changes.
    window_rects_epoch: u64,
    waker: Option<PipelineWaker>,
    /// Called on the runner's thread, with no lock held, before each call.
    #[cfg(test)]
    before_call: Option<TestHook>,
    busy: bool,
    shutdown: bool,
}

impl Default for RunnerState {
    fn default() -> Self {
        Self {
            generation: 0,
            world: WorldState::default(),
            policy: WorldPolicy::default(),
            policy_epoch: 0,
            window_rects: Arc::from([]),
            window_rects_epoch: 0,
            waker: None,
            #[cfg(test)]
            before_call: None,
            busy: false,
            shutdown: false,
        }
    }
}

impl RunnerState {
    fn running(&self) -> Option<&RunningWorld> {
        match &self.world {
            WorldState::Running(world) => Some(world),
            WorldState::None | WorldState::Quarantined { .. } => None,
        }
    }

    fn running_mut(&mut self) -> Option<&mut RunningWorld> {
        match &mut self.world {
            WorldState::Running(world) => Some(world),
            WorldState::None | WorldState::Quarantined { .. } => None,
        }
    }

    fn runnable(&self) -> bool {
        self.running()
            .is_some_and(|world| !world.work.is_empty() && !world.bending)
    }

    fn bending(&self) -> bool {
        self.running().is_some_and(|world| world.bending)
    }

    fn next_job(&mut self, batch: &mut Vec<WorldEvent>) -> Option<Job> {
        let (policy, policy_epoch) = (self.policy, self.policy_epoch);
        let window_rects = Arc::clone(&self.window_rects);
        let window_rects_epoch = self.window_rects_epoch;
        let world = self.running_mut()?;
        let call = world.next_call(
            &policy,
            policy_epoch,
            &window_rects,
            window_rects_epoch,
            batch,
        )?;
        Some(Job {
            factory: world.factory.clone(),
            vm: world.vm.take(),
            call,
            policy_epoch,
            asset_epoch: world.asset_epoch,
            mutes: world.mutes,
        })
    }
}

struct Shared {
    state: Mutex<RunnerState>,
    work: Condvar,
    idle: Condvar,
}

impl Shared {
    /// Held only for bookkeeping, never while module code or a waker runs.
    fn lock(&self) -> MutexGuard<'_, RunnerState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

pub struct WorldVmRunner {
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for WorldVmRunner {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let state = self.shared.lock();
        formatter
            .debug_struct("WorldVmRunner")
            .field("active", &!matches!(state.world, WorldState::None))
            .field("calls", &state.running().map(|world| world.calls))
            .field(
                "quarantined",
                &matches!(state.world, WorldState::Quarantined { .. }),
            )
            .finish()
    }
}

impl WorldVmRunner {
    pub fn spawn() -> anyhow::Result<Self> {
        let shared = Arc::new(Shared {
            state: Mutex::new(RunnerState::default()),
            work: Condvar::new(),
            idle: Condvar::new(),
        });
        let worker_shared = Arc::clone(&shared);
        let worker = std::thread::Builder::new()
            .name(WORLD_VM_THREAD_NAME.to_owned())
            .spawn(move || run_worker(&worker_shared))
            .context("start the world module thread")?;
        Ok(Self {
            shared,
            worker: Some(worker),
        })
    }

    /// Makes `factory`'s world the one that runs, or none, dropping all of
    /// the one before. The policy stays.
    pub fn install(&self, factory: Option<WorldVmFactory>) {
        let installed = factory.map_or(WorldState::None, |factory| {
            WorldState::Running(Box::new(RunningWorld::new(factory)))
        });
        let mut state = self.shared.lock();
        state.generation = state.generation.wrapping_add(1);
        let replaced = std::mem::replace(&mut state.world, installed);
        // The world before is freed with the lock released.
        drop(state);
        drop(replaced);
    }

    /// Called on the runner's thread with no lock held after every step,
    /// finished picture and quarantine. The host then drains the voices,
    /// draws the newest pictures, asks for those the step outdated, and reads
    /// [`Self::wake_state`]. At rest these ask for nothing, so the wakes end.
    pub fn set_waker(&self, waker: Option<PipelineWaker>) {
        self.shared.lock().waker = waker;
    }

    #[cfg(test)]
    pub(crate) fn set_before_call(&self, hook: Option<TestHook>) {
        self.shared.lock().before_call = hook;
    }

    /// Applies from now on, to what already waits as well: events and voices
    /// it withholds are gone, and a call running meanwhile leaves neither
    /// voices nor a picture it no longer allows. Read [`Self::wake_state`]
    /// afterwards: withholding the pointer may owe the world a step that
    /// releases its buttons.
    pub fn set_policy(&self, policy: WorldPolicy) {
        let mut state = self.shared.lock();
        if state.policy == policy {
            return;
        }
        let before = std::mem::replace(&mut state.policy, policy);
        state.policy_epoch = state.policy_epoch.wrapping_add(1);
        let window_rects = Arc::clone(&state.window_rects);
        if let Some(world) = state.running_mut() {
            world.enforce(&before, &policy, &window_rects);
        }
    }

    /// Replaces the bounded anonymized open-window geometry snapshot, ignoring
    /// entries with non-finite coordinates or negative dimensions and capping
    /// at [`MAX_SANDBOX_WINDOWS`] while keeping `focused: true` windows ahead
    /// of unfocused ones.
    ///
    /// Returns `true` when the bounded snapshot changed and the current policy
    /// exposes window geometry, signalling that the next [`Self::advance`]
    /// will step the world even while `Idle`.
    pub fn set_window_rects(&self, rects: &[AnonymizedWindowRect]) -> bool {
        let sanitized = sanitize_window_rects(rects);
        let mut state = self.shared.lock();
        if state.window_rects.as_ref() == sanitized.as_slice() {
            return false;
        }
        state.window_rects = Arc::from(sanitized);
        state.window_rects_epoch = state.window_rects_epoch.wrapping_add(1);
        let policy = state.policy;
        state
            .running()
            .is_some_and(|world| policy.exposes_window_geometry(world.factory.activation))
    }

    /// Replaces the verified read-only UTF-8 text assets exposed to the running
    /// world via `host_text_asset_len` and `host_read_text_asset`. Advances
    /// the asset epoch, invalidates in-flight and cached snapshots, and marks
    /// the world ready to step on the next [`Self::advance`] even while `Idle`.
    pub fn set_text_assets(&self, assets: Vec<Arc<str>>) -> anyhow::Result<()> {
        validate_text_assets(&assets)?;
        let mut state = self.shared.lock();
        if let Some(world) = state.running_mut() {
            if world.text_assets.as_ref() != assets.as_slice() {
                world.text_assets = Arc::from(assets);
                world.asset_epoch = world.asset_epoch.wrapping_add(1);
                world.snapshots.clear();
            }
        }
        Ok(())
    }

    /// Queues `event` for the next step. Never waits. Answers whether the
    /// queue took it: not without a running world, when the policy withholds
    /// it, when a number in it is not finite, or when it releases a button
    /// the world was never told is down.
    pub fn push_event(&self, event: WorldEvent) -> bool {
        let mut state = self.shared.lock();
        let policy = state.policy;
        let Some(world) = state.running_mut() else {
            return false;
        };
        if policy.withholds_with(&event, world.factory.activation) {
            return false;
        }
        world.events.push(event)
    }

    /// Tells the world that `now_ms` was reached, on the clock its events
    /// use, and steps it if events wait or its wake-up is due. Never waits,
    /// and a world at rest runs nothing. An earlier time than one already
    /// told, as from a second display, counts as that one.
    pub fn advance(&self, now_ms: f64) {
        if !now_ms.is_finite() {
            return;
        }
        let mut state = self.shared.lock();
        let policy = state.policy;
        let window_rects = Arc::clone(&state.window_rects);
        let window_rects_epoch = state.window_rects_epoch;
        let Some(world) = state.running_mut() else {
            return;
        };
        let now_ms = [world.stepped_at, world.step_at]
            .into_iter()
            .flatten()
            .fold(now_ms, f64::max);
        if !world.step_due(&policy, now_ms, &window_rects, window_rects_epoch) {
            return;
        }
        if world.step_at.replace(now_ms).is_none() {
            world.work.push_back(Work::Step);
        }
        self.shared.work.notify_one();
    }

    /// When the world next wants [`Self::advance`], seen from `now_ms`.
    pub fn wake_state(&self, now_ms: f64) -> WorldWakeState {
        let state = self.shared.lock();
        state.running().map_or(WorldWakeState::Idle, |world| {
            world.wake_state(
                &state.policy,
                now_ms,
                &state.window_rects,
                state.window_rects_epoch,
            )
        })
    }

    /// Asks for a picture of `output_id`, replacing a request the module has
    /// not reached yet. Never waits, and does nothing when the newest picture
    /// is already the one asked for. A scale that is not positive counts as 1.
    pub fn request_output_render(&self, output_id: u32, mut request: WorldRenderRequest) {
        if !request.viewport.is_valid() {
            return;
        }
        if !(request.scale_factor.is_finite() && request.scale_factor > 0.0) {
            request.scale_factor = 1.0;
        }
        let mut state = self.shared.lock();
        let policy = state.policy;
        let policy_epoch = state.policy_epoch;
        let Some(world) = state.running_mut() else {
            return;
        };
        if policy.suspends_with(world.factory.activation) {
            return;
        }
        // A picture waiting or under way would replace the finished one, so
        // this request has to follow it.
        let another_follows =
            world.rendering == Some(output_id) || world.requests.contains_key(&output_id);
        if !another_follows && world.is_drawn(output_id, &request, policy_epoch) {
            return;
        }
        if world.requests.insert(output_id, request).is_none() {
            world.work.push_back(Work::Render(output_id));
        }
        self.shared.work.notify_one();
    }

    /// The newest picture of `output_id`. Never waits for the module.
    pub fn latest_snapshot(&self, output_id: u32) -> Option<Arc<OutputSnapshot>> {
        let state = self.shared.lock();
        let (_, _, snapshot) = state.running()?.snapshots.get(&output_id)?;
        Some(Arc::clone(snapshot))
    }

    /// Every voice started since the last call, each handed out once.
    pub fn drain_audio_commands(&self) -> Vec<EmittedSynthVoice> {
        self.shared
            .lock()
            .running_mut()
            .map_or_else(Vec::new, |world| world.audio.drain(..).collect())
    }

    /// Whether an active, non-quarantined world is installed and exports `eval_window_lattice`.
    #[must_use]
    pub fn bends_windows(&self) -> bool {
        self.shared
            .lock()
            .running()
            .is_some_and(|world| world.factory.bends_windows)
    }

    /// Whether the running world is currently suspended by its effective [`WorldPolicy`]
    /// (`ExclusiveLock`, `high_contrast`, or an enabled opt-in [`WorldActivationPolicy`] pause).
    #[must_use]
    pub fn is_suspended(&self) -> bool {
        let state = self.shared.lock();
        state
            .running()
            .is_some_and(|world| state.policy.suspends_with(world.factory.activation))
    }

    pub fn call_counts(&self) -> WorldVmCalls {
        self.shared
            .lock()
            .running()
            .map_or_else(WorldVmCalls::default, |world| world.calls)
    }

    /// The fuel the newest finished `world_step` burned, 0 before the first.
    /// [`OutputSnapshot::fuel_used`] tells it of a picture.
    pub fn step_fuel_used(&self) -> u64 {
        self.shared
            .lock()
            .running()
            .map_or(0, |world| world.step_fuel_used)
    }

    /// Whether a world is installed, quarantined or not.
    pub fn is_active(&self) -> bool {
        !matches!(self.shared.lock().world, WorldState::None)
    }

    pub fn is_quarantined(&self) -> bool {
        self.quarantine_reason().is_some()
    }

    pub fn quarantine_reason(&self) -> Option<String> {
        match &self.shared.lock().world {
            WorldState::Quarantined { reason } => Some(reason.clone()),
            WorldState::None | WorldState::Running(_) => None,
        }
    }

    /// Asks the world to bend one window, running its `eval_window_lattice`
    /// on this thread, on at most [`MAX_WINDOW_LATTICE_FUEL`], with no lock
    /// held. Never waits for the module: while its thread is running the
    /// instance, or before the world's first step, returns
    /// [`WindowLatticeOutcome::Busy`] so callers may reuse the last evaluated
    /// lattice while policy still permits bending.
    ///
    /// Returns [`WindowLatticeOutcome::Declined`] (running nothing, `fuel_used: 0`)
    /// when the request is invalid, no world runs or it is quarantined, the
    /// module exports no `eval_window_lattice` or memory, or the policy keeps
    /// windows flat ([`WorldPolicy::allow_window_deform`] off, High contrast,
    /// Reduce motion, screen effects off, the exclusive plane, a pause, a host
    /// card showing, or a live drag or resize while the pointer is withheld) —
    /// even if the worker thread currently holds the instance. Returns
    /// [`WindowLatticeOutcome::Declined`] with the fuel burned when the module
    /// declines, its answer is unusable, or a trap/out-of-fuel ends the world.
    ///
    /// Neither the world's steps, its wake-up, its events nor its pictures
    /// change: the call is the module's to keep pure. The caller never asks
    /// about a window showing a protected surface.
    pub fn eval_window_lattice(&self, request: WindowLatticeRequest) -> WindowLatticeOutcome {
        let Some(request) = request.validated() else {
            return WindowLatticeOutcome::Declined { fuel_used: 0 };
        };
        let mut state = self.shared.lock();
        let policy = state.policy;
        let generation = state.generation;
        let Some(world) = state.running_mut() else {
            return WindowLatticeOutcome::Declined { fuel_used: 0 };
        };
        if !world.factory.bends_windows
            || !policy.bends_window(request.mode, world.factory.activation)
        {
            return WindowLatticeOutcome::Declined { fuel_used: 0 };
        }
        if world.bending {
            return WindowLatticeOutcome::Busy;
        }
        let Some(mut vm) = world.vm.take() else {
            return WindowLatticeOutcome::Busy;
        };
        world.bending = true;
        let factory = world.factory.clone();
        let input = world.input(&policy);
        let text_assets = Arc::clone(&world.text_assets);
        drop(state);

        let outcome = vm.eval_lattice(&factory.sandbox, input, text_assets, &request);

        let mut state = self.shared.lock();
        let stays = state.generation == generation;
        let policy = state.policy;
        let mut freed = None;
        let mut stopped = None;
        let answer = match state.running_mut().filter(|_| stays) {
            // Installed anew meanwhile: the instance belongs to a world that
            // is gone.
            None => {
                freed = Some(vm);
                let fuel_used = match outcome {
                    Ok((_, fuel)) | Err((_, fuel)) => fuel,
                };
                WindowLatticeOutcome::Declined { fuel_used }
            }
            Some(world) => {
                world.bending = false;
                match outcome {
                    Ok((lattice, fuel_used)) => {
                        world.vm = Some(vm);
                        match lattice
                            .filter(|_| policy.bends_window(request.mode, world.factory.activation))
                        {
                            Some(evaluated) => WindowLatticeOutcome::Evaluated(evaluated),
                            None => WindowLatticeOutcome::Declined { fuel_used },
                        }
                    }
                    Err((reason, fuel_used)) => {
                        freed = Some(vm);
                        stopped = Some(std::mem::replace(
                            &mut state.world,
                            WorldState::Quarantined { reason },
                        ));
                        WindowLatticeOutcome::Declined { fuel_used }
                    }
                }
            }
        };
        let waker = stopped.is_some().then(|| state.waker.clone()).flatten();
        // The thread waits only while this call holds the instance; wake it
        // when work waits, not on every frame's call.
        if state.runnable() {
            self.shared.work.notify_one();
        }
        self.shared.idle.notify_all();
        drop(state);
        drop(freed);
        drop(stopped);
        if let Some(waker) = waker {
            waker();
        }
        answer
    }

    /// The data texture in `slot`, as the newest call that wrote it left it.
    pub fn data_texture(&self, slot: u32) -> Option<Arc<DynamicTextureData>> {
        let state = self.shared.lock();
        state
            .running()?
            .data_textures
            .get(slot as usize)?
            .as_ref()
            .map(Arc::clone)
    }

    /// Every data texture slot of the running world; all empty without one.
    pub fn data_textures(&self) -> DataTextureSlots {
        self.shared
            .lock()
            .running()
            .map_or_else(DataTextureSlots::default, |world| {
                world.data_textures.clone()
            })
    }

    /// Blocks until nothing is queued or running; for tests and shutdown
    /// only, never call on the drawing thread.
    pub fn wait_idle(&self) {
        let mut state = self.shared.lock();
        while state.busy || state.runnable() || state.bending() {
            state = self
                .shared
                .idle
                .wait(state)
                .unwrap_or_else(|e| e.into_inner());
        }
    }
}

impl Drop for WorldVmRunner {
    fn drop(&mut self) {
        self.shared.lock().shutdown = true;
        self.shared.work.notify_all();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn sanitize_window_rects(rects: &[AnonymizedWindowRect]) -> Vec<AnonymizedWindowRect> {
    let valid: Vec<AnonymizedWindowRect> = rects
        .iter()
        .copied()
        .filter(AnonymizedWindowRect::is_valid)
        .collect();
    if valid.len() <= MAX_SANDBOX_WINDOWS {
        return valid;
    }
    let focused_total = valid
        .iter()
        .filter(|w| w.focused)
        .count()
        .min(MAX_SANDBOX_WINDOWS);
    let mut unfocused_budget = MAX_SANDBOX_WINDOWS - focused_total;
    let mut focused_budget = focused_total;
    let mut out = Vec::with_capacity(MAX_SANDBOX_WINDOWS);
    for win in valid {
        if win.focused {
            if focused_budget > 0 {
                focused_budget -= 1;
                out.push(win);
            }
        } else if unfocused_budget > 0 {
            unfocused_budget -= 1;
            out.push(win);
        }
    }
    out
}

fn validate_text_assets(assets: &[Arc<str>]) -> anyhow::Result<()> {
    let budgets = seeddesk_appearance::appearance::theme::bundle::AssetDecodeBudgets::DEFAULT;
    anyhow::ensure!(
        assets.len() <= seeddesk_appearance::appearance::theme::bundle::MAX_BUNDLE_ASSETS,
        "too many bundled text assets ({} > {})",
        assets.len(),
        seeddesk_appearance::appearance::theme::bundle::MAX_BUNDLE_ASSETS,
    );
    let mut total: u64 = 0;
    for (index, asset) in assets.iter().enumerate() {
        let len = asset.len() as u64;
        anyhow::ensure!(
            len <= budgets.max_text_bytes,
            "bundled text asset {index} exceeds {} bytes ({len})",
            budgets.max_text_bytes,
        );
        anyhow::ensure!(
            !asset.as_bytes().contains(&0),
            "bundled text asset {index} contains a NUL byte"
        );
        total = total.saturating_add(len);
        anyhow::ensure!(
            total <= budgets.max_bundle_text_bytes,
            "bundled text assets together exceed {} bytes",
            budgets.max_bundle_text_bytes,
        );
    }
    Ok(())
}

fn run_worker(shared: &Shared) {
    // One step's events, handed to the module and back.
    let mut batch = Vec::with_capacity(MAX_QUEUED_EVENTS);
    let mut state = shared.lock();
    loop {
        while !state.shutdown && !state.runnable() {
            state.busy = false;
            shared.idle.notify_all();
            state = shared.work.wait(state).unwrap_or_else(|e| e.into_inner());
        }
        // Set until the next wait, so `wait_idle` covers the waker too.
        state.busy = !state.shutdown;
        if state.shutdown {
            shared.idle.notify_all();
            return;
        }
        let generation = state.generation;
        let Some(job) = state.next_job(&mut batch) else {
            continue;
        };
        #[cfg(test)]
        let before_call = state.before_call.clone();
        drop(state);
        #[cfg(test)]
        if let Some(before_call) = before_call {
            before_call();
        }

        let (policy_epoch, asset_epoch, mutes) = (job.policy_epoch, job.asset_epoch, job.mutes);
        let outcome = job.run();

        state = shared.lock();
        let policy_stands = state.policy_epoch == policy_epoch;
        let stays = state.generation == generation;
        let Some(world) = state.running_mut().filter(|_| stays) else {
            // Installed anew meanwhile: the instance belongs to a world that
            // is gone, and is freed with the lock released.
            drop(state);
            drop(outcome);
            state = shared.lock();
            continue;
        };
        let stopped = match outcome {
            Ok((vm, answer)) => {
                world.vm = Some(vm);
                world.rendering = None;
                match answer {
                    Answer::Stepped {
                        call,
                        textures,
                        fuel_used,
                    } => {
                        world.step_fuel_used = fuel_used;
                        world.wake = call.next_wake;
                        batch = call.events;
                        if world.mutes == mutes {
                            world.audio.extend(call.voices.into_started());
                        }
                        commit_data_textures(
                            &mut world.data_textures,
                            &mut world.data_texture_revision,
                            textures,
                        );
                    }
                    Answer::Rendered {
                        output_id,
                        mut snapshot,
                        textures,
                    } => {
                        // A picture the world may no longer show leaves
                        // nothing behind, its data neither.
                        if policy_stands && world.asset_epoch == asset_epoch {
                            commit_data_textures(
                                &mut world.data_textures,
                                &mut world.data_texture_revision,
                                textures,
                            );
                            snapshot.data_textures = world.data_textures.clone();
                            world
                                .snapshots
                                .insert(output_id, (policy_epoch, asset_epoch, Arc::new(snapshot)));
                        }
                    }
                }
                None
            }
            Err(reason) => Some(std::mem::replace(
                &mut state.world,
                WorldState::Quarantined { reason },
            )),
        };
        let waker = state.waker.clone();
        drop(state);
        drop(stopped);
        if let Some(waker) = waker {
            waker();
        }
        state = shared.lock();
    }
}
