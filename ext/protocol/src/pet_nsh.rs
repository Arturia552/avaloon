//! Macro generating the `nsh_core` native class bindings for [`crate::pet::PetSimulationEngine`].
//!
//! Invoked by both `workbench-native` (Windows desktop) and `workbench-mobile-native` (Android)
//! so both platforms share one zero-GC pure-Rust 60fps simulation engine.

/// Generates the `PetSimulationEngine` NSH native class and its `JsObject`/`PropEnum` DTOs.
#[macro_export]
macro_rules! define_nsh_pet_engine {
    ($registry:path) => {
        use ::nsh_core::prelude::{JsObject, PropEnum, class};
        use $crate::pet as pet_sim;

        /// Pet focus distraction posture (`"active"`, `"edge"`, or `"hidden"`).
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PropEnum)]
        pub enum PetFocusMode {
            /// Free roaming with smart typing/Diff avoidance.
            #[default]
            Active,
            /// Edge-anchored watch mode without crossing the central reading canvas.
            Edge,
            /// Completely tucked away for zero distraction.
            Hidden,
        }

        impl From<PetFocusMode> for pet_sim::FocusMode {
            fn from(mode: PetFocusMode) -> Self {
                match mode {
                    PetFocusMode::Active => Self::Active,
                    PetFocusMode::Edge => Self::Edge,
                    PetFocusMode::Hidden => Self::Hidden,
                }
            }
        }

        /// Task workspace tier mapped to Swarm Wisp ring colors.
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PropEnum)]
        pub enum PetWorkspaceKind {
            /// Read-only task worker.
            Readonly,
            /// Direct main-workspace worker.
            Direct,
            /// Isolated Git worktree worker.
            #[default]
            Worktree,
        }

        impl From<PetWorkspaceKind> for pet_sim::WorkspaceKind {
            fn from(kind: PetWorkspaceKind) -> Self {
                match kind {
                    PetWorkspaceKind::Readonly => Self::Readonly,
                    PetWorkspaceKind::Direct => Self::Direct,
                    PetWorkspaceKind::Worktree => Self::Worktree,
                }
            }
        }

        impl From<pet_sim::WorkspaceKind> for PetWorkspaceKind {
            fn from(kind: pet_sim::WorkspaceKind) -> Self {
                match kind {
                    pet_sim::WorkspaceKind::Readonly => Self::Readonly,
                    pet_sim::WorkspaceKind::Direct => Self::Direct,
                    pet_sim::WorkspaceKind::Worktree => Self::Worktree,
                }
            }
        }

        /// Lifecycle state of an individual Swarm Wisp.
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PropEnum)]
        pub enum PetWispState {
            /// Actively running task.
            #[default]
            Running,
            /// Parked in `board_sleep`.
            Sleeping,
            /// Completed and converging back to core.
            Done,
            /// Task error or watchdog alert.
            Error,
        }

        impl From<PetWispState> for pet_sim::WispState {
            fn from(state: PetWispState) -> Self {
                match state {
                    PetWispState::Running => Self::Running,
                    PetWispState::Sleeping => Self::Sleeping,
                    PetWispState::Done => Self::Done,
                    PetWispState::Error => Self::Error,
                }
            }
        }

        impl From<pet_sim::WispState> for PetWispState {
            fn from(state: pet_sim::WispState) -> Self {
                match state {
                    pet_sim::WispState::Running => Self::Running,
                    pet_sim::WispState::Sleeping => Self::Sleeping,
                    pet_sim::WispState::Done => Self::Done,
                    pet_sim::WispState::Error => Self::Error,
                }
            }
        }

        /// Animation pose emitted in each [`PetFrameSnapshot`].
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PropEnum)]
        pub enum PetPose {
            /// Seated or standing calmly.
            #[default]
            Idle,
            /// Relaxed stroll.
            Walk,
            /// Brisk trot.
            Run,
            /// Upward hop.
            Hop,
            /// Downward fall.
            Fall,
            /// Perched atop a UI landmark or external window edge.
            Perch,
            /// Curled up napping.
            Nap,
            /// Stretching posture.
            Stretch,
            /// Bristled fur on failures or watchdog alerts.
            Bristle,
            /// Celebratory jump/float on delivery.
            Celebrate,
            /// Held by user drag.
            Dragged,
            /// Peeking from viewport edge.
            Peek,
            /// Floating aurora star-orb form.
            Orb,
        }

        impl From<pet_sim::Pose> for PetPose {
            fn from(pose: pet_sim::Pose) -> Self {
                match pose {
                    pet_sim::Pose::Idle => Self::Idle,
                    pet_sim::Pose::Walk => Self::Walk,
                    pet_sim::Pose::Run => Self::Run,
                    pet_sim::Pose::Hop => Self::Hop,
                    pet_sim::Pose::Fall => Self::Fall,
                    pet_sim::Pose::Perch => Self::Perch,
                    pet_sim::Pose::Nap => Self::Nap,
                    pet_sim::Pose::Stretch => Self::Stretch,
                    pet_sim::Pose::Bristle => Self::Bristle,
                    pet_sim::Pose::Celebrate => Self::Celebrate,
                    pet_sim::Pose::Dragged => Self::Dragged,
                    pet_sim::Pose::Peek => Self::Peek,
                    pet_sim::Pose::Orb => Self::Orb,
                }
            }
        }

        /// Emotional state emitted in each [`PetFrameSnapshot`].
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PropEnum)]
        pub enum PetMood {
            /// Neutral serenity.
            #[default]
            Calm,
            /// Attentive curiosity.
            Curious,
            /// Energetic playfulness.
            Playful,
            /// Steady focus.
            Focused,
            /// Sleepy resting state.
            Sleepy,
            /// Proud celebration.
            Proud,
            /// Watchdog alert state.
            Alert,
            /// Mildly ruffled state.
            Grumpy,
            /// Warm purring state.
            Affectionate,
        }

        impl From<pet_sim::Mood> for PetMood {
            fn from(mood: pet_sim::Mood) -> Self {
                match mood {
                    pet_sim::Mood::Calm => Self::Calm,
                    pet_sim::Mood::Curious => Self::Curious,
                    pet_sim::Mood::Playful => Self::Playful,
                    pet_sim::Mood::Focused => Self::Focused,
                    pet_sim::Mood::Sleepy => Self::Sleepy,
                    pet_sim::Mood::Proud => Self::Proud,
                    pet_sim::Mood::Alert => Self::Alert,
                    pet_sim::Mood::Grumpy => Self::Grumpy,
                    pet_sim::Mood::Affectionate => Self::Affectionate,
                }
            }
        }

        /// GPU shader aura preset emitted in each [`PetFrameSnapshot`].
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PropEnum)]
        pub enum PetAuraKind {
            /// Minimal ambient glow.
            #[default]
            None,
            /// Soft focus aurora ribbons.
            Focus,
            /// Radiant delivery ripple.
            Celebrate,
            /// Frustrated storm cloud/spark.
            Storm,
            /// Night/resting calm halo.
            Night,
            /// Watchdog alert pulse.
            Alert,
        }

        impl From<pet_sim::AuraKind> for PetAuraKind {
            fn from(kind: pet_sim::AuraKind) -> Self {
                match kind {
                    pet_sim::AuraKind::None => Self::None,
                    pet_sim::AuraKind::Focus => Self::Focus,
                    pet_sim::AuraKind::Celebrate => Self::Celebrate,
                    pet_sim::AuraKind::Storm => Self::Storm,
                    pet_sim::AuraKind::Night => Self::Night,
                    pet_sim::AuraKind::Alert => Self::Alert,
                }
            }
        }

        /// Interactive play toy kind (`"laser"` or `"orb"`).
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PropEnum)]
        pub enum PetToyKind {
            /// Aurora laser dot chased by the pet.
            #[default]
            Laser,
            /// Star-core yarn orb with 2D gravity and elastic bounces.
            Orb,
        }

        impl From<PetToyKind> for pet_sim::ToyKind {
            fn from(kind: PetToyKind) -> Self {
                match kind {
                    PetToyKind::Laser => Self::Laser,
                    PetToyKind::Orb => Self::Orb,
                }
            }
        }

        impl From<pet_sim::ToyKind> for PetToyKind {
            fn from(kind: pet_sim::ToyKind) -> Self {
                match kind {
                    pet_sim::ToyKind::Laser => Self::Laser,
                    pet_sim::ToyKind::Orb => Self::Orb,
                }
            }
        }

        /// Viewport and behavior options passed to [`PetSimulationEngine::configure`].
        #[derive(Debug, Clone, Copy, Default, PartialEq, JsObject)]
        #[non_exhaustive]
        pub struct PetSimConfigInput {
            /// Viewport width in logical points.
            pub viewport_width: f64,
            /// Viewport height in logical points.
            pub viewport_height: f64,
            /// Active focus posture.
            #[prop(default)]
            pub focus_mode: PetFocusMode,
            /// Whether reduced motion is active.
            #[prop(default)]
            pub reduce_motion: bool,
            /// Whether running in a mobile touch shell.
            #[prop(default)]
            pub is_mobile: bool,
            /// Optional top safe-area inset in points.
            #[prop(skip_none)]
            pub safe_top: Option<f64>,
            /// Optional bottom safe-area inset in points.
            #[prop(skip_none)]
            pub safe_bottom: Option<f64>,
            /// Optional soft keyboard height in points.
            #[prop(skip_none)]
            pub keyboard_height: Option<f64>,
        }

        impl From<PetSimConfigInput> for pet_sim::SimConfig {
            fn from(input: PetSimConfigInput) -> Self {
                let mut out = Self::default();
                out.viewport_width = input.viewport_width;
                out.viewport_height = input.viewport_height;
                out.focus_mode = input.focus_mode.into();
                out.reduce_motion = input.reduce_motion;
                out.is_mobile = input.is_mobile;
                out.safe_top = input.safe_top.unwrap_or(0.0);
                out.safe_bottom = input.safe_bottom.unwrap_or(0.0);
                out.keyboard_height = input.keyboard_height.unwrap_or(0.0);
                out
            }
        }

        /// Perchable UI control or external window top-edge rectangle.
        #[derive(Debug, Clone, Default, PartialEq, JsObject)]
        #[non_exhaustive]
        pub struct PetLandmarkInput {
            /// Stable landmark identifier.
            pub id: String,
            /// Semantic landmark kind.
            pub kind: String,
            /// Left coordinate in points.
            pub x: f64,
            /// Top coordinate in points.
            pub y: f64,
            /// Width in points.
            pub width: f64,
            /// Height in points.
            pub height: f64,
        }

        impl From<PetLandmarkInput> for pet_sim::Landmark {
            fn from(input: PetLandmarkInput) -> Self {
                let mut out = Self::default();
                out.id = input.id;
                out.kind = input.kind;
                out.x = input.x;
                out.y = input.y;
                out.width = input.width;
                out.height = input.height;
                out
            }
        }

        /// Soft avoidance zone protecting active text editing or Diff reading.
        #[derive(Debug, Clone, Copy, Default, PartialEq, JsObject)]
        #[non_exhaustive]
        pub struct PetAvoidZoneInput {
            /// Left coordinate in points.
            pub x: f64,
            /// Top coordinate in points.
            pub y: f64,
            /// Width in points.
            pub width: f64,
            /// Height in points.
            pub height: f64,
            /// Repulsion priority weight.
            #[prop(default)]
            pub priority: f64,
        }

        impl From<PetAvoidZoneInput> for pet_sim::AvoidZone {
            fn from(input: PetAvoidZoneInput) -> Self {
                let mut out = Self::default();
                out.x = input.x;
                out.y = input.y;
                out.width = input.width;
                out.height = input.height;
                out.priority = if input.priority > 0.0 { input.priority } else { 1.0 };
                out
            }
        }

        /// Active subagent Swarm Wisp descriptor passed to [`PetSimulationEngine::set_swarm`].
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct PetWispInput {
            /// Stable task identifier.
            pub id: String,
            /// Workspace tier.
            #[prop(default)]
            pub workspace: PetWorkspaceKind,
            /// Wisp lifecycle state.
            #[prop(default)]
            pub state: PetWispState,
        }

        impl From<PetWispInput> for pet_sim::WispInput {
            fn from(input: PetWispInput) -> Self {
                let mut out = Self::default();
                out.id = input.id;
                out.workspace = input.workspace.into();
                out.state = input.state.into();
                out
            }
        }

        /// Interaction, gesture, or AI intent signal passed to [`PetSimulationEngine::apply_signal`].
        #[derive(Debug, Clone, Default, PartialEq, JsObject)]
        #[non_exhaustive]
        pub struct PetSignalInput {
            /// Signal kind string.
            pub kind: String,
            /// Optional loose mood override.
            #[prop(skip_none)]
            pub mood: Option<String>,
            /// Optional target morph blend (`0.0..=1.0`).
            #[prop(skip_none)]
            pub morph: Option<f64>,
            /// Optional loose pose override.
            #[prop(skip_none)]
            pub pose: Option<String>,
            /// Optional target X coordinate.
            #[prop(skip_none)]
            pub target_x: Option<f64>,
            /// Optional target Y coordinate.
            #[prop(skip_none)]
            pub target_y: Option<f64>,
            /// Optional horizontal impulse velocity in points/sec.
            #[prop(skip_none)]
            pub impulse_x: Option<f64>,
            /// Optional vertical impulse velocity in points/sec.
            #[prop(skip_none)]
            pub impulse_y: Option<f64>,
            /// Optional hold duration in milliseconds.
            #[prop(skip_none)]
            pub hold: Option<f64>,
        }

        impl From<PetSignalInput> for pet_sim::SignalEvent {
            fn from(input: PetSignalInput) -> Self {
                let mut out = Self::default();
                out.kind = input.kind;
                out.mood = input.mood;
                out.morph = input.morph;
                out.pose = input.pose;
                out.target_x = input.target_x;
                out.target_y = input.target_y;
                out.impulse_x = input.impulse_x;
                out.impulse_y = input.impulse_y;
                out.hold = input.hold;
                out
            }
        }

        /// 2D point in stage coordinates.
        #[derive(Debug, Clone, Copy, Default, PartialEq, JsObject)]
        #[non_exhaustive]
        pub struct PetPoint2D {
            /// Horizontal coordinate.
            pub x: f64,
            /// Vertical coordinate.
            pub y: f64,
        }

        /// Rendered state of one Swarm Wisp.
        #[derive(Debug, Clone, Default, PartialEq, JsObject)]
        #[non_exhaustive]
        pub struct PetWispFrame {
            /// Stable task identifier.
            pub id: String,
            /// Workspace tier.
            pub workspace: PetWorkspaceKind,
            /// Wisp lifecycle state.
            pub state: PetWispState,
            /// Horizontal coordinate.
            pub x: f64,
            /// Vertical coordinate.
            pub y: f64,
            /// Orbital phase in radians.
            pub phase: f64,
            /// Whether curled in sleep state.
            pub sleeping: bool,
        }

        /// Rendered state of one board-post light packet.
        #[derive(Debug, Clone, Copy, Default, PartialEq, JsObject)]
        #[non_exhaustive]
        pub struct PetPacketFrame {
            /// Horizontal coordinate.
            pub x: f64,
            /// Vertical coordinate.
            pub y: f64,
            /// Opacity (`0.0..=1.0`).
            pub alpha: f64,
        }

        /// Rendered state of one fading warm-paper ink pawprint.
        #[derive(Debug, Clone, Copy, Default, PartialEq, JsObject)]
        #[non_exhaustive]
        pub struct PetPawprintFrame {
            /// Horizontal coordinate.
            pub x: f64,
            /// Vertical coordinate.
            pub y: f64,
            /// Orientation angle in radians.
            pub angle: f64,
            /// Remaining opacity (`0.0..=1.0`).
            pub alpha: f64,
        }

        /// Rendered state of an active interactive play toy (`laser` or `orb`).
        #[derive(Debug, Clone, Copy, Default, PartialEq, JsObject)]
        #[non_exhaustive]
        pub struct PetToyFrame {
            /// Toy category (`"laser"` or `"orb"`).
            pub kind: PetToyKind,
            /// Horizontal center coordinate.
            pub x: f64,
            /// Vertical center coordinate.
            pub y: f64,
            /// Horizontal velocity in points/sec.
            pub vx: f64,
            /// Vertical velocity in points/sec.
            pub vy: f64,
            /// Visual and collision radius in points.
            pub radius: f64,
            /// Remaining active lifetime in milliseconds.
            pub ttl_ms: f64,
        }

        impl From<pet_sim::ToyFrame> for PetToyFrame {
            fn from(toy: pet_sim::ToyFrame) -> Self {
                Self {
                    kind: toy.kind.into(),
                    x: toy.x,
                    y: toy.y,
                    vx: toy.vx,
                    vy: toy.vy,
                    radius: toy.radius,
                    ttl_ms: toy.ttl_ms,
                }
            }
        }

        /// Compact frame snapshot returned by [`PetSimulationEngine::step`].
        #[derive(Debug, Clone, Default, PartialEq, JsObject)]
        #[non_exhaustive]
        pub struct PetFrameSnapshot {
            /// Cat foot-center X coordinate.
            pub x: f64,
            /// Cat foot-baseline Y coordinate.
            pub y: f64,
            /// Horizontal velocity.
            pub vx: f64,
            /// Vertical velocity.
            pub vy: f64,
            /// Horizontal acceleration in points/sec^2.
            #[prop(default)]
            pub ax: f64,
            /// Vertical acceleration in points/sec^2.
            #[prop(default)]
            pub ay: f64,
            /// Whether the pet is currently grounded on the floor or perched on a landmark.
            #[prop(default)]
            pub grounded: bool,
            /// Normalized landing impact impulse (`0.0..=1.0`) injected on touchdown.
            #[prop(default)]
            pub landing_impact: f64,
            /// Independent tail-tip curl drive (`-1.0..=1.0`) from mood, pose, and micro-motion.
            #[prop(default)]
            pub tail_tip_curl: f64,
            /// Facing direction (`-1.0` left, `1.0` right).
            pub facing: f64,
            /// Current animation pose.
            pub pose: PetPose,
            /// Current mood.
            pub mood: PetMood,
            /// Continuous cat-to-orb morph blend (`0.0..=1.0`).
            pub morph: f64,
            /// Left ear tilt offset in radians.
            pub ear_angle_l: f64,
            /// Right ear tilt offset in radians.
            pub ear_angle_r: f64,
            /// Normalized pupil horizontal offset.
            pub eye_offset_x: f64,
            /// Normalized pupil vertical offset.
            pub eye_offset_y: f64,
            /// Verlet tail control points in stage coordinates.
            pub tail_points: Vec<PetPoint2D>,
            /// Active Swarm Wisps.
            pub wisps: Vec<PetWispFrame>,
            /// Active board-post light packets.
            pub packets: Vec<PetPacketFrame>,
            /// Active fading ink pawprints.
            pub pawprints: Vec<PetPawprintFrame>,
            /// GPU shader aura intensity (`0.0..=1.0`).
            pub aura_intensity: f64,
            /// Active GPU shader aura preset.
            pub aura_kind: PetAuraKind,
            /// Perched landmark ID, if currently standing on a ledge.
            #[prop(skip_none)]
            pub perched_id: Option<String>,
            /// Active interactive play toy snapshot, if any.
            #[prop(skip_none)]
            pub toy: Option<PetToyFrame>,
        }

        impl From<pet_sim::FrameSnapshot> for PetFrameSnapshot {
            fn from(frame: pet_sim::FrameSnapshot) -> Self {
                Self {
                    x: frame.x,
                    y: frame.y,
                    vx: frame.vx,
                    vy: frame.vy,
                    ax: frame.ax,
                    ay: frame.ay,
                    grounded: frame.grounded,
                    landing_impact: frame.landing_impact,
                    tail_tip_curl: frame.tail_tip_curl,
                    facing: frame.facing,
                    pose: frame.pose.into(),
                    mood: frame.mood.into(),
                    morph: frame.morph,
                    ear_angle_l: frame.ear_angle_l,
                    ear_angle_r: frame.ear_angle_r,
                    eye_offset_x: frame.eye_offset_x,
                    eye_offset_y: frame.eye_offset_y,
                    tail_points: frame
                        .tail_points
                        .into_iter()
                        .map(|p| PetPoint2D { x: p.x, y: p.y })
                        .collect(),
                    wisps: frame
                        .wisps
                        .into_iter()
                        .map(|w| PetWispFrame {
                            id: w.id,
                            workspace: w.workspace.into(),
                            state: w.state.into(),
                            x: w.x,
                            y: w.y,
                            phase: w.phase,
                            sleeping: w.sleeping,
                        })
                        .collect(),
                    packets: frame
                        .packets
                        .into_iter()
                        .map(|p| PetPacketFrame {
                            x: p.x,
                            y: p.y,
                            alpha: p.alpha,
                        })
                        .collect(),
                    pawprints: frame
                        .pawprints
                        .into_iter()
                        .map(|p| PetPawprintFrame {
                            x: p.x,
                            y: p.y,
                            angle: p.angle,
                            alpha: p.alpha,
                        })
                        .collect(),
                    aura_intensity: frame.aura_intensity,
                    aura_kind: frame.aura_kind.into(),
                    perched_id: frame.perched_id,
                    toy: frame.toy.map(PetToyFrame::from),
                }
            }
        }

        /// Stateful 60fps local pet physics and swarm engine backed by `workbench_protocol::pet`.
        #[class]
        pub struct PetSimulationEngine {
            engine: pet_sim::PetSimulationEngine,
        }

        #[class]
        impl PetSimulationEngine {
            /// Creates a new pet simulation engine with an optional deterministic seed.
            pub fn new(seed: Option<u64>) -> Self {
                Self {
                    engine: pet_sim::PetSimulationEngine::new(seed),
                }
            }

            /// Updates viewport dimensions, safe-area insets, keyboard height, focus posture, and motion flags.
            pub fn configure(&mut self, opts: PetSimConfigInput) {
                self.engine.configure(opts.into());
            }

            /// Replaces the active list of perchable UI or external-window landmarks.
            pub fn set_landmarks(&mut self, rects: Vec<PetLandmarkInput>) {
                self.engine
                    .set_landmarks(rects.into_iter().map(Into::into).collect());
            }

            /// Replaces the active list of soft typing/Diff/modal avoidance zones.
            pub fn set_avoid_zones(&mut self, rects: Vec<PetAvoidZoneInput>) {
                self.engine
                    .set_avoid_zones(rects.into_iter().map(Into::into).collect());
            }

            /// Updates observed pointer coordinates in stage space.
            pub fn set_pointer(&mut self, x: f64, y: f64, active: bool) {
                self.engine.set_pointer(x, y, active);
            }

            /// Synchronizes active subagent Swarm Wisps while preserving orbital continuity by task ID.
            pub fn set_swarm(&mut self, wisps: Vec<PetWispInput>) {
                self.engine
                    .set_swarm(wisps.into_iter().map(Into::into).collect());
            }

            /// Applies an interaction, gesture, engineering event, or structured AI director signal.
            pub fn apply_signal(&mut self, event: PetSignalInput) {
                self.engine.apply_signal(event.into());
            }

            /// Advances the simulation by `dt_ms` milliseconds and returns a compact frame snapshot.
            pub fn step(&mut self, dt_ms: f64) -> PetFrameSnapshot {
                PetFrameSnapshot::from(self.engine.step(dt_ms))
            }
        }
    };
}
