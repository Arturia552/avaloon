//! Zero-GC 60fps local physics, Verlet tail kinematics, UI terrain solver, avoidance potential
//! field, and multi-agent Swarm Wisps simulation for the Avaloon symbiotic pet.

use std::f64::consts::TAU;

/// Number of Verlet chain nodes representing the pet's tail.
pub const TAIL_SEGMENTS: usize = 12;
/// Fixed ring-buffer capacity for fading warm-paper ink pawprints.
pub const MAX_PAWPRINTS: usize = 18;
/// Maximum concurrent board-post light packets traveling between wisps.
pub const MAX_PACKETS: usize = 12;
/// Maximum tracked Swarm Wisps per simulation instance.
pub const MAX_WISPS: usize = 24;
/// Maximum tracked terrain landmarks.
pub const MAX_LANDMARKS: usize = 32;
/// Maximum tracked avoidance rectangles.
pub const MAX_AVOID_ZONES: usize = 16;

const DEFAULT_SEED: u64 = 0xA7A1_02C4_5EED_CAFE;
const DEFAULT_VIEWPORT_W: f64 = 1180.0;
const DEFAULT_VIEWPORT_H: f64 = 780.0;
const PET_HALF_W: f64 = 24.0;
const PET_HEIGHT: f64 = 44.0;
const EDGE_MARGIN_X: f64 = 26.0;
const GRAVITY: f64 = 980.0;
const MAX_JUMP_VY: f64 = 620.0;
// Safe single-jump vertical reach below the theoretical apex (620^2 / (2 * 980) ≈ 196px).
const MAX_JUMP_REACH_Y: f64 = 175.0;
const TARGET_TIMEOUT_MS: f64 = 4000.0;
const MAX_TARGET_HOP_ATTEMPTS: u8 = 2;
const MAX_STEP_MS: f64 = 50.0;
const TAIL_SEG_LEN: f64 = 2.7;
const TAIL_RELAX_ITERS: usize = 6;
const MAX_TAIL_BEND_RAD: f64 = 0.62;
const ACCEL_SMOOTH: f64 = 12.0;
const MAX_ACCEL: f64 = 2400.0;
const LANDING_MIN_VY: f64 = 60.0;
const LANDING_MAX_VY_SPAN: f64 = 480.0;
const LANDING_DECAY_RATE: f64 = 9.5;
const PAWPRINT_STEP_PX: f64 = 28.0;
const PAWPRINT_LIFE_MS: f64 = 4200.0;
const PACKET_LIFE_MS: f64 = 900.0;
const TOY_DEFAULT_TTL_MS: f64 = 18_000.0;
const TOY_MIN_TTL_MS: f64 = 50.0;
const TOY_MAX_TTL_MS: f64 = 45_000.0;
const LASER_RADIUS: f64 = 5.5;
const ORB_RADIUS: f64 = 11.0;
const ORB_GRAVITY: f64 = 760.0;
const ORB_BOUNCE: f64 = 0.72;
const ORB_FLOOR_FRICTION: f64 = 0.965;
const ORB_BAT_COOLDOWN_MS: f64 = 420.0;
const ORB_DRAG_HOLD_MS: f64 = 220.0;
const ORB_DRAG_COOLDOWN_MS: f64 = 380.0;
const LASER_POUNCE_COOLDOWN_MS: f64 = 750.0;

/// User-selected distraction focus posture for the pet.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum FocusMode {
    /// Free roaming with smart typing/Diff avoidance.
    #[default]
    Active,
    /// Edge-anchored watch mode without crossing the central reading canvas.
    Edge,
    /// Completely tucked away for zero distraction.
    Hidden,
}

/// Task workspace tier mapped to Swarm Wisp ring colors.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum WorkspaceKind {
    /// Read-only research/audit worker.
    Readonly,
    /// Direct main-workspace worker.
    Direct,
    /// Isolated Git worktree worker.
    #[default]
    Worktree,
}

/// Lifecycle state of an individual Swarm Wisp.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum WispState {
    /// Actively executing task orbiting the pet's aurora core.
    #[default]
    Running,
    /// Parked in `board_sleep`, curled near the pet.
    Sleeping,
    /// Completed and converging back into the star core.
    Done,
    /// Encountered a failure or watchdog alert.
    Error,
}

/// Physical animation pose emitted in each frame snapshot.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Pose {
    /// Seated or standing calmly.
    #[default]
    Idle,
    /// Relaxed stroll along a floor or landmark edge.
    Walk,
    /// Brisk trot when chasing pointer, fleeing avoid zone, or reacting.
    Run,
    /// Upward ballistic leap.
    Hop,
    /// Downward ballistic descent.
    Fall,
    /// Perched cleanly atop a UI landmark or external window edge.
    Perch,
    /// Curled up napping.
    Nap,
    /// Long cat stretch.
    Stretch,
    /// Arched back and bristled fur on repeated failures or watchdog alert.
    Bristle,
    /// Joyful hop/float on candidate merge or delivery.
    Celebrate,
    /// Held aloft by the user's pointer drag.
    Dragged,
    /// Peeking from a viewport or monitor edge.
    Peek,
    /// Morphed into floating aurora star-orb form.
    Orb,
}

/// Emotional state modulating ears, tail wave, autonomy bias, and aura.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Mood {
    /// Neutral warm serenity.
    #[default]
    Calm,
    /// Ears perked, attentive to cursor or fresh events.
    Curious,
    /// High-energy playful roaming.
    Playful,
    /// Steady focused presence while tasks execute.
    Focused,
    /// Drowsy or resting offline/late night.
    Sleepy,
    /// Uplifted after task delivery or gift return.
    Proud,
    /// Heightened attention on watchdog warning.
    Alert,
    /// Mildly ruffled after repeated verification failures.
    Grumpy,
    /// Warm purring state after petting or feeding.
    Affectionate,
}

impl Mood {
    /// Parses a loosely-typed string (e.g. from AI output) into a [`Mood`].
    #[must_use]
    pub fn from_loose_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "calm" | "neutral" | "relaxed" => Some(Self::Calm),
            "curious" | "interested" => Some(Self::Curious),
            "playful" | "mischievous" => Some(Self::Playful),
            "focused" | "working" | "thinking" => Some(Self::Focused),
            "sleepy" | "tired" | "nap" | "resting" => Some(Self::Sleepy),
            "proud" | "excited" | "celebrating" => Some(Self::Proud),
            "alert" | "startled" | "concerned" | "warning" | "alarmed" => Some(Self::Alert),
            "grumpy" | "frustrated" | "annoyed" => Some(Self::Grumpy),
            "affectionate" | "happy" | "purr" | "purring" | "warm" | "loved" => {
                Some(Self::Affectionate)
            }
            _ => None,
        }
    }
}

impl Pose {
    /// Parses a loosely-typed string (e.g. from AI intent) into a [`Pose`].
    #[must_use]
    pub fn from_loose_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "idle" | "sit" | "tilt_head" => Some(Self::Idle),
            "walk" | "stroll" | "wander" => Some(Self::Walk),
            "run" | "dash" => Some(Self::Run),
            "hop" | "jump" | "paw_mischief" => Some(Self::Hop),
            "fall" => Some(Self::Fall),
            "perch" | "observe" => Some(Self::Perch),
            "nap" | "sleep" | "rest" => Some(Self::Nap),
            "stretch" => Some(Self::Stretch),
            "bristle" | "startle" | "alert" => Some(Self::Bristle),
            "celebrate" | "dance" => Some(Self::Celebrate),
            "dragged" => Some(Self::Dragged),
            "peek" => Some(Self::Peek),
            "orb" | "orb_hover" | "orb_glow" | "morph" | "float" => Some(Self::Orb),
            _ => None,
        }
    }
}

/// GPU shader aura preset driven by current mood and engineering activity.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AuraKind {
    /// No special weather overlay beyond subtle idle core.
    #[default]
    None,
    /// Soft teal-mint focus ribbons.
    Focus,
    /// Radiant aurora delivery ripple.
    Celebrate,
    /// Compact grumpy cloud/spark aura on failures.
    Storm,
    /// Calm late-night or resting halo.
    Night,
    /// Warm amber-crimson watchdog alert pulse.
    Alert,
}

/// Interactive zero-token play toy active on the stage.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ToyKind {
    /// Aurora laser dot chased and pounced on by the pet.
    #[default]
    Laser,
    /// Star-core yarn orb with 2D gravity, elastic bounces, and paw bats.
    Orb,
}

impl ToyKind {
    /// Parses a loosely-typed string into a [`ToyKind`].
    #[must_use]
    pub fn from_loose_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "laser" | "dot" | "pointer" => Some(Self::Laser),
            "orb" | "ball" | "yarn" => Some(Self::Orb),
            _ => None,
        }
    }
}

/// Simulation viewport and environment configuration.
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub struct SimConfig {
    /// Playable viewport width in logical points.
    pub viewport_width: f64,
    /// Playable viewport height in logical points.
    pub viewport_height: f64,
    /// Active focus posture.
    pub focus_mode: FocusMode,
    /// Whether OS reduced-motion accessibility is enabled.
    pub reduce_motion: bool,
    /// Whether running inside a touch/mobile shell.
    pub is_mobile: bool,
    /// Top safe-area inset in logical points.
    pub safe_top: f64,
    /// Bottom safe-area inset in logical points.
    pub safe_bottom: f64,
    /// Active soft keyboard height in logical points.
    pub keyboard_height: f64,
}

impl Default for SimConfig {
    fn default() -> Self {
        Self {
            viewport_width: DEFAULT_VIEWPORT_W,
            viewport_height: DEFAULT_VIEWPORT_H,
            focus_mode: FocusMode::Active,
            reduce_motion: false,
            is_mobile: false,
            safe_top: 0.0,
            safe_bottom: 0.0,
            keyboard_height: 0.0,
        }
    }
}

/// Perchable UI control or external window top-edge landmark.
#[derive(Debug, Clone, Default, PartialEq)]
#[non_exhaustive]
pub struct Landmark {
    /// Stable landmark identifier (e.g. `"composer"`, `"candidate-card"`, `"external-window"`).
    pub id: String,
    /// Semantic landmark category.
    pub kind: String,
    /// Left coordinate in stage points.
    pub x: f64,
    /// Top coordinate in stage points (the perchable ledge).
    pub y: f64,
    /// Rectangle width in points.
    pub width: f64,
    /// Rectangle height in points.
    pub height: f64,
}

/// Soft repulsive zone protecting active typing, Diff reading, or modals.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
#[non_exhaustive]
pub struct AvoidZone {
    /// Left coordinate in stage points.
    pub x: f64,
    /// Top coordinate in stage points.
    pub y: f64,
    /// Rectangle width in points.
    pub width: f64,
    /// Rectangle height in points.
    pub height: f64,
    /// Relative repulsion weight (`> 0`).
    pub priority: f64,
}

/// Input descriptor for a running or sleeping subagent Swarm Wisp.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct WispInput {
    /// Stable task identifier.
    pub id: String,
    /// Task workspace tier.
    pub workspace: WorkspaceKind,
    /// Current wisp lifecycle state.
    pub state: WispState,
}

/// Imperative interaction or engineering signal fed into the simulation.
#[derive(Debug, Clone, Default, PartialEq)]
#[non_exhaustive]
pub struct SignalEvent {
    /// Signal discriminant (`"pet"`, `"poke"`, `"drag_start"`, `"drag_move"`, `"toss"`, `"feed"`,
    /// `"board_pulse"`, `"watchdog"`, `"verify_fail"`, `"delivery"`, `"forage_start"`,
    /// `"forage_return"`, `"ai_intent"`, `"jump_to"`, `"rest_offline"`, `"toy_start"`,
    /// `"toy_move"`, `"toy_toss"`, `"toy_stop"`).
    pub kind: String,
    /// Optional loose mood name override.
    pub mood: Option<String>,
    /// Optional target morph blend (`0.0..=1.0`).
    pub morph: Option<f64>,
    /// Optional loose pose override.
    pub pose: Option<String>,
    /// Optional target X coordinate.
    pub target_x: Option<f64>,
    /// Optional target Y coordinate.
    pub target_y: Option<f64>,
    /// Optional horizontal impulse velocity in px/s.
    pub impulse_x: Option<f64>,
    /// Optional vertical impulse velocity in px/s.
    pub impulse_y: Option<f64>,
    /// Optional hold duration in milliseconds.
    pub hold: Option<f64>,
}

/// 2D point in stage coordinates.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Point2D {
    /// Horizontal coordinate in points.
    pub x: f64,
    /// Vertical coordinate in points.
    pub y: f64,
}

/// Render frame data for a single Swarm Wisp.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct WispFrame {
    /// Stable task identifier.
    pub id: String,
    /// Task workspace tier.
    pub workspace: WorkspaceKind,
    /// Current wisp lifecycle state.
    pub state: WispState,
    /// Horizontal coordinate in points.
    pub x: f64,
    /// Vertical coordinate in points.
    pub y: f64,
    /// Normalized orbital phase (`0.0..TAU`).
    pub phase: f64,
    /// Whether curled up in sleep posture.
    pub sleeping: bool,
}

/// Render frame data for a glowing board-post light packet.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PacketFrame {
    /// Horizontal coordinate in points.
    pub x: f64,
    /// Vertical coordinate in points.
    pub y: f64,
    /// Opacity (`0.0..=1.0`).
    pub alpha: f64,
}

/// Render frame data for a fading warm-paper ink pawprint.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PawprintFrame {
    /// Horizontal coordinate in points.
    pub x: f64,
    /// Vertical coordinate in points.
    pub y: f64,
    /// Footprint orientation in radians.
    pub angle: f64,
    /// Remaining opacity (`0.0..=1.0`).
    pub alpha: f64,
}

/// Render frame data for an active interactive toy (`laser` or `orb`).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
#[non_exhaustive]
pub struct ToyFrame {
    /// Toy category (`laser` or `orb`).
    pub kind: ToyKind,
    /// Horizontal center coordinate in stage points.
    pub x: f64,
    /// Vertical center coordinate in stage points.
    pub y: f64,
    /// Horizontal velocity in points/sec.
    pub vx: f64,
    /// Vertical velocity in points/sec.
    pub vy: f64,
    /// Visual and collision radius in stage points.
    pub radius: f64,
    /// Remaining active lifetime in milliseconds before auto-convergence.
    pub ttl_ms: f64,
}

/// Complete compact frame snapshot emitted by [`PetSimulationEngine::step`].
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct FrameSnapshot {
    /// Cat foot-center X coordinate in stage points.
    pub x: f64,
    /// Cat foot-baseline Y coordinate in stage points.
    pub y: f64,
    /// Horizontal velocity in points/sec.
    pub vx: f64,
    /// Vertical velocity in points/sec.
    pub vy: f64,
    /// Horizontal acceleration in points/sec^2.
    pub ax: f64,
    /// Vertical acceleration in points/sec^2.
    pub ay: f64,
    /// Whether the pet is currently grounded on the floor or perched on a landmark.
    pub grounded: bool,
    /// Normalized landing impact impulse (`0.0..=1.0`) injected on touchdown.
    pub landing_impact: f64,
    /// Independent tail-tip curl drive (`-1.0..=1.0`) from mood, pose, and micro-motion.
    pub tail_tip_curl: f64,
    /// Facing sign (`-1.0` left, `1.0` right).
    pub facing: f64,
    /// Current animation pose.
    pub pose: Pose,
    /// Current mood.
    pub mood: Mood,
    /// Continuous cat (`0.0`) to aurora star-orb (`1.0`) morph factor.
    pub morph: f64,
    /// Left ear tilt offset in radians.
    pub ear_angle_l: f64,
    /// Right ear tilt offset in radians.
    pub ear_angle_r: f64,
    /// Normalized pupil X look offset (`-1.0..=1.0`).
    pub eye_offset_x: f64,
    /// Normalized pupil Y look offset (`-1.0..=1.0`).
    pub eye_offset_y: f64,
    /// Verlet tail control points in stage coordinates.
    pub tail_points: Vec<Point2D>,
    /// Active Swarm Wisps orbiting or resting beside the pet.
    pub wisps: Vec<WispFrame>,
    /// Active board-post light packets in flight.
    pub packets: Vec<PacketFrame>,
    /// Active fading ink pawprints.
    pub pawprints: Vec<PawprintFrame>,
    /// GPU shader aura intensity (`0.0..=1.0`).
    pub aura_intensity: f64,
    /// Active GPU shader aura preset.
    pub aura_kind: AuraKind,
    /// Landmark ID the pet is currently perched upon, if any.
    pub perched_id: Option<String>,
    /// Active interactive play toy snapshot, if any.
    pub toy: Option<ToyFrame>,
}

#[derive(Debug, Clone, Copy, Default)]
struct TailNode {
    x: f64,
    y: f64,
    prev_x: f64,
    prev_y: f64,
}

#[derive(Debug, Clone, Copy, Default)]
struct PawprintSlot {
    x: f64,
    y: f64,
    angle: f64,
    remaining_ms: f64,
}

#[derive(Debug, Clone)]
struct WispAgent {
    id: String,
    workspace: WorkspaceKind,
    state: WispState,
    x: f64,
    y: f64,
    phase: f64,
    orbit_rx: f64,
    orbit_ry: f64,
    speed: f64,
    merge_progress: f64,
}

#[derive(Debug, Clone, Copy)]
struct BoardPacket {
    start_x: f64,
    start_y: f64,
    ctrl_x: f64,
    ctrl_y: f64,
    end_x: f64,
    end_y: f64,
    age_ms: f64,
    life_ms: f64,
}

#[derive(Debug, Clone)]
struct MoveTarget {
    x: f64,
    y: f64,
    landmark_id: Option<String>,
    arrive_pose: Pose,
    age_ms: f64,
    hop_attempts: u8,
    drop_from: Option<String>,
}

impl MoveTarget {
    const fn new(x: f64, y: f64, landmark_id: Option<String>, arrive_pose: Pose) -> Self {
        Self {
            x,
            y,
            landmark_id,
            arrive_pose,
            age_ms: 0.0,
            hop_attempts: 0,
            drop_from: None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct ActiveToy {
    kind: ToyKind,
    x: f64,
    y: f64,
    vx: f64,
    vy: f64,
    target_x: f64,
    target_y: f64,
    radius: f64,
    ttl_ms: f64,
    max_ttl_ms: f64,
    action_cooldown_ms: f64,
    drag_hold_ms: f64,
}

/// Stateful 60fps local physics and autonomous behavior simulation engine.
#[derive(Debug, Clone)]
pub struct PetSimulationEngine {
    rng: u64,
    config: SimConfig,
    landmarks: Vec<Landmark>,
    avoid_zones: Vec<AvoidZone>,
    pointer_x: f64,
    pointer_y: f64,
    pointer_active: bool,
    x: f64,
    y: f64,
    vx: f64,
    vy: f64,
    prev_vx: f64,
    prev_vy: f64,
    ax: f64,
    ay: f64,
    was_grounded: bool,
    landing_impact: f64,
    landing_wave_ms: f64,
    tail_tip_curl: f64,
    tip_flick_cooldown_ms: f64,
    tip_flick_elapsed_ms: f64,
    tip_flick_duration_ms: f64,
    tip_flick_amp: f64,
    tip_flick_dir: f64,
    tail_root_off_x: f64,
    tail_root_off_y: f64,
    facing: f64,
    pose: Pose,
    mood: Mood,
    morph: f64,
    target_morph: f64,
    aura_kind: AuraKind,
    aura_intensity: f64,
    target_aura_intensity: f64,
    ear_angle_l: f64,
    ear_angle_r: f64,
    eye_offset_x: f64,
    eye_offset_y: f64,
    ear_twitch_ms: f64,
    perched_id: Option<String>,
    dragged: bool,
    drag_x: f64,
    drag_y: f64,
    target: Option<MoveTarget>,
    decision_cooldown_ms: f64,
    pose_lock_ms: f64,
    mood_decay_ms: f64,
    clock_ms: f64,
    walk_distance: f64,
    next_paw_left: bool,
    tail: [TailNode; TAIL_SEGMENTS],
    wisps: Vec<WispAgent>,
    packets: Vec<BoardPacket>,
    pawprints: [PawprintSlot; MAX_PAWPRINTS],
    pawprint_head: usize,
    toy: Option<ActiveToy>,
}

impl Default for PetSimulationEngine {
    fn default() -> Self {
        Self::new(None)
    }
}

impl PetSimulationEngine {
    /// Creates a new deterministic pet simulation engine with an optional RNG seed.
    #[must_use]
    pub fn new(seed: Option<u64>) -> Self {
        let config = SimConfig::default();
        let start_x = (config.viewport_width - 120.0).max(EDGE_MARGIN_X + PET_HALF_W);
        let start_y = floor_y_for(&config);
        let rng = seed.filter(|&s| s != 0).unwrap_or(DEFAULT_SEED);
        let mut engine = Self {
            rng,
            config,
            landmarks: Vec::new(),
            avoid_zones: Vec::new(),
            pointer_x: start_x,
            pointer_y: start_y - 40.0,
            pointer_active: false,
            x: start_x,
            y: start_y,
            vx: 0.0,
            vy: 0.0,
            prev_vx: 0.0,
            prev_vy: 0.0,
            ax: 0.0,
            ay: 0.0,
            was_grounded: true,
            landing_impact: 0.0,
            landing_wave_ms: 0.0,
            tail_tip_curl: 0.0,
            tip_flick_cooldown_ms: 1800.0,
            tip_flick_elapsed_ms: 0.0,
            tip_flick_duration_ms: 0.0,
            tip_flick_amp: 0.0,
            tip_flick_dir: 1.0,
            tail_root_off_x: 0.0,
            tail_root_off_y: 0.0,
            facing: -1.0,
            pose: Pose::Idle,
            mood: Mood::Calm,
            morph: 0.0,
            target_morph: 0.0,
            aura_kind: AuraKind::None,
            aura_intensity: 0.12,
            target_aura_intensity: 0.12,
            ear_angle_l: 0.0,
            ear_angle_r: 0.0,
            eye_offset_x: 0.0,
            eye_offset_y: 0.0,
            ear_twitch_ms: 0.0,
            perched_id: None,
            dragged: false,
            drag_x: start_x,
            drag_y: start_y,
            target: None,
            decision_cooldown_ms: 2400.0,
            pose_lock_ms: 0.0,
            mood_decay_ms: 0.0,
            clock_ms: 0.0,
            walk_distance: 0.0,
            next_paw_left: true,
            tail: [TailNode::default(); TAIL_SEGMENTS],
            wisps: Vec::new(),
            packets: Vec::new(),
            pawprints: [PawprintSlot::default(); MAX_PAWPRINTS],
            pawprint_head: 0,
            toy: None,
        };
        engine.reset_tail_at(start_x, start_y);
        engine
    }

    /// Updates viewport dimensions, safe-area insets, keyboard height, focus posture, and motion flags.
    pub fn configure(&mut self, opts: SimConfig) {
        let width = finite_or(opts.viewport_width, DEFAULT_VIEWPORT_W).clamp(220.0, 16_384.0);
        let height = finite_or(opts.viewport_height, DEFAULT_VIEWPORT_H).clamp(220.0, 16_384.0);
        let safe_top = finite_or(opts.safe_top, 0.0).clamp(0.0, height * 0.4);
        let safe_bottom = finite_or(opts.safe_bottom, 0.0).clamp(0.0, height * 0.4);
        let keyboard_height = finite_or(opts.keyboard_height, 0.0).clamp(0.0, height * 0.75);
        let prev_mode = self.config.focus_mode;
        self.config = SimConfig {
            viewport_width: width,
            viewport_height: height,
            focus_mode: opts.focus_mode,
            reduce_motion: opts.reduce_motion,
            is_mobile: opts.is_mobile,
            safe_top,
            safe_bottom,
            keyboard_height,
        };
        if self.config.focus_mode == FocusMode::Hidden {
            self.vx = 0.0;
            self.vy = 0.0;
            self.dragged = false;
            self.target = None;
            self.toy = None;
            self.clear_pawprints();
            self.reset_motion_derivatives();
        } else if prev_mode != self.config.focus_mode && self.config.focus_mode == FocusMode::Edge {
            self.toy = None;
            self.pick_edge_target();
        } else if self.config.focus_mode != FocusMode::Active || self.config.reduce_motion {
            self.toy = None;
        }
        self.clamp_to_bounds();
        self.clamp_toy_to_bounds();
    }

    /// Replaces the current list of perchable UI or external-window landmarks.
    pub fn set_landmarks(&mut self, rects: Vec<Landmark>) {
        self.landmarks.clear();
        for rect in rects.into_iter().take(MAX_LANDMARKS) {
            let w = finite_or(rect.width, 0.0);
            let h = finite_or(rect.height, 0.0);
            if w < 28.0 || h < 8.0 || rect.id.is_empty() {
                continue;
            }
            self.landmarks.push(Landmark {
                id: rect.id,
                kind: rect.kind,
                x: finite_or(rect.x, 0.0),
                y: finite_or(rect.y, 0.0),
                width: w,
                height: h,
            });
        }
        self.reconcile_perch();
        if let Some(ref target) = self.target
            && let Some(ref target_lm_id) = target.landmark_id
        {
            let still_valid = self
                .landmarks
                .iter()
                .find(|l| &l.id == target_lm_id)
                .is_some_and(|lm| self.is_landmark_perchable(lm));
            if !still_valid {
                self.target = None;
            }
        }
    }

    /// Replaces the current list of soft avoidance rectangles (composer typing, Diff reading, modals).
    pub fn set_avoid_zones(&mut self, rects: Vec<AvoidZone>) {
        self.avoid_zones.clear();
        for rect in rects.into_iter().take(MAX_AVOID_ZONES) {
            let w = finite_or(rect.width, 0.0);
            let h = finite_or(rect.height, 0.0);
            if w < 8.0 || h < 8.0 {
                continue;
            }
            self.avoid_zones.push(AvoidZone {
                x: finite_or(rect.x, 0.0),
                y: finite_or(rect.y, 0.0),
                width: w,
                height: h,
                priority: finite_or(rect.priority, 1.0).clamp(0.1, 10.0),
            });
        }
        if let Some(toy) = self.toy
            && self.toy_in_avoid_zone(toy.x, toy.y, toy.radius)
        {
            self.toy = None;
        }
    }

    /// Updates observed pointer coordinates without intercepting UI input.
    pub fn set_pointer(&mut self, x: f64, y: f64, active: bool) {
        let next_x = finite_or(x, self.pointer_x);
        let next_y = finite_or(y, self.pointer_y);
        let moved = (next_x - self.pointer_x).hypot(next_y - self.pointer_y) > 1.5;
        self.pointer_x = next_x;
        self.pointer_y = next_y;
        self.pointer_active = active;
        if active && moved {
            if let Some(toy) = self.toy
                && toy.kind == ToyKind::Laser
            {
                let (cx, cy) = self.clamp_toy_point(next_x, next_y, toy.radius);
                if self.toy_in_avoid_zone(cx, cy, toy.radius) {
                    self.toy = None;
                } else if let Some(ref mut active_toy) = self.toy {
                    active_toy.target_x = cx;
                    active_toy.target_y = cy;
                    active_toy.ttl_ms = active_toy.max_ttl_ms;
                }
            }
        }
    }

    /// Synchronizes active subagent Swarm Wisps while preserving smooth orbital continuity by task ID.
    pub fn set_swarm(&mut self, wisps: Vec<WispInput>) {
        let mut next = Vec::with_capacity(wisps.len().min(MAX_WISPS));
        let count = wisps.len().min(MAX_WISPS);
        for (idx, item) in wisps.into_iter().take(MAX_WISPS).enumerate() {
            if let Some(prev) = self.wisps.iter().find(|w| w.id == item.id) {
                let mut updated = prev.clone();
                updated.workspace = item.workspace;
                updated.state = item.state;
                if item.state != WispState::Done {
                    updated.merge_progress = 0.0;
                }
                next.push(updated);
            } else {
                let angle = (idx as f64) * TAU / (count.max(1) as f64);
                let ring_tier = (idx % 3) as f64;
                let orbit_rx = 34.0 + ring_tier * 13.0;
                let orbit_ry = 17.0 + ring_tier * 7.5;
                let speed = 1.35 + (idx % 4) as f64 * 0.22;
                let core_y = self.y - 20.0;
                next.push(WispAgent {
                    id: item.id,
                    workspace: item.workspace,
                    state: item.state,
                    x: self.x + angle.cos() * orbit_rx * 0.35,
                    y: core_y + angle.sin() * orbit_ry * 0.35,
                    phase: angle,
                    orbit_rx,
                    orbit_ry,
                    speed,
                    merge_progress: 0.0,
                });
            }
        }
        self.wisps = next;
        self.refresh_aura_from_state();
    }

    /// Applies an interaction, gesture, engineering event, or structured AI director signal.
    pub fn apply_signal(&mut self, event: SignalEvent) {
        let kind = event.kind.trim().to_ascii_lowercase();
        let hold = event.hold.map(|v| finite_or(v, 0.0).clamp(0.0, 20_000.0));
        match kind.as_str() {
            "pet" => self.on_pet(hold),
            "poke" => self.on_poke(hold),
            "drag_start" | "drag_move" => self.on_drag(&event),
            "toss" => self.on_toss(&event),
            "feed" => self.on_feed(hold),
            "board_pulse" => self.spawn_board_packets(),
            "watchdog" => self.on_watchdog(hold),
            "verify_fail" => self.on_verify_fail(hold),
            "delivery" => self.on_delivery(hold),
            "forage_start" => self.on_forage_start(),
            "forage_return" => self.on_forage_return(hold),
            "jump_to" => self.on_jump_to(&event),
            "rest_offline" => self.on_rest_offline(),
            "ai_intent" => self.on_ai_intent(&event, hold),
            "toy_start" => self.on_toy_start(&event),
            "toy_move" => self.on_toy_move(&event),
            "toy_toss" => self.on_toy_toss(&event),
            "toy_stop" => self.on_toy_stop(),
            _ => {
                if let Some(m) = event.mood.as_deref().and_then(Mood::from_loose_str) {
                    self.set_mood(m, hold.unwrap_or(6000.0));
                }
            }
        }
        if let Some(morph) = event.morph {
            self.target_morph = finite_or(morph, self.target_morph).clamp(0.0, 1.0);
        }
        self.refresh_aura_from_state();
    }

    /// Advances the simulation by `dt_ms` milliseconds and returns a compact frame snapshot.
    #[must_use]
    pub fn step(&mut self, dt_ms: f64) -> FrameSnapshot {
        let dt_ms = finite_or(dt_ms, 16.67).clamp(0.0, MAX_STEP_MS);
        let dt = dt_ms / 1000.0;
        self.clock_ms += dt_ms;

        if self.config.focus_mode == FocusMode::Hidden {
            self.reset_motion_derivatives();
            self.update_wisps(dt_ms, dt);
            return self.snapshot();
        }

        self.tick_timers(dt_ms);
        self.decay_landing_impact(dt_ms, dt);

        if self.config.reduce_motion {
            self.step_reduced_motion(dt_ms, dt);
        } else {
            self.step_kinematics(dt_ms, dt);
            self.update_motion_derivatives(dt);
        }

        self.update_ears_and_eyes(dt);
        self.update_morph_and_aura(dt);
        self.update_tail_tip_curl(dt_ms, dt);
        self.update_tail(dt);
        self.update_wisps(dt_ms, dt);
        self.update_packets(dt_ms);
        self.update_pawprints(dt_ms);

        self.snapshot()
    }

    fn on_pet(&mut self, hold: Option<f64>) {
        self.dragged = false;
        self.set_mood(Mood::Affectionate, hold.unwrap_or(7000.0));
        self.pose = if self.perched_id.is_some() { Pose::Perch } else { Pose::Idle };
        self.pose_lock_ms = hold.unwrap_or(1800.0);
        self.ear_twitch_ms = 500.0;
        if !self.config.reduce_motion {
            self.vy = -120.0;
        }
    }

    fn on_poke(&mut self, hold: Option<f64>) {
        self.dragged = false;
        self.set_mood(Mood::Curious, hold.unwrap_or(5000.0));
        self.ear_twitch_ms = 650.0;
        self.pose_lock_ms = hold.unwrap_or(900.0);
        if !self.config.reduce_motion {
            self.perched_id = None;
            self.vy = -210.0;
            self.vx += if self.next_unit() > 0.5 { 60.0 } else { -60.0 };
            self.pose = Pose::Hop;
        }
    }

    fn on_drag(&mut self, event: &SignalEvent) {
        self.dragged = true;
        self.perched_id = None;
        self.target = None;
        self.pose = Pose::Dragged;
        if let Some(tx) = event.target_x {
            self.drag_x = finite_or(tx, self.x);
        }
        if let Some(ty) = event.target_y {
            self.drag_y = finite_or(ty, self.y);
        }
        if self.config.reduce_motion {
            self.x = self.drag_x;
            self.y = self.drag_y;
            self.clamp_to_bounds();
        }
    }

    fn on_toss(&mut self, event: &SignalEvent) {
        self.dragged = false;
        self.perched_id = None;
        self.target = None;
        if self.config.reduce_motion {
            self.vx = 0.0;
            self.vy = 0.0;
            self.pose = Pose::Idle;
            self.clamp_to_bounds();
            return;
        }
        let ix = event.impulse_x.map_or(0.0, |v| finite_or(v, 0.0)).clamp(-900.0, 900.0);
        let iy = event.impulse_y.map_or(-140.0, |v| finite_or(v, -140.0)).clamp(-900.0, 600.0);
        self.vx = ix;
        self.vy = iy;
        if ix.abs() > 12.0 {
            self.facing = if ix >= 0.0 { 1.0 } else { -1.0 };
        }
        self.pose = if iy < 0.0 { Pose::Hop } else { Pose::Fall };
        self.set_mood(Mood::Playful, 4500.0);
    }

    fn on_feed(&mut self, hold: Option<f64>) {
        self.dragged = false;
        self.set_mood(Mood::Affectionate, hold.unwrap_or(8000.0));
        self.target_morph = 0.25;
        self.pose = Pose::Celebrate;
        self.pose_lock_ms = hold.unwrap_or(1600.0);
        self.ear_twitch_ms = 600.0;
        if !self.config.reduce_motion {
            self.vy = -170.0;
        }
        self.spawn_board_packets();
    }

    fn on_watchdog(&mut self, hold: Option<f64>) {
        self.set_mood(Mood::Alert, hold.unwrap_or(10_000.0));
        self.pose = Pose::Bristle;
        self.pose_lock_ms = hold.unwrap_or(2600.0);
        self.ear_twitch_ms = 900.0;
        self.target_morph = 0.0;
        if let Some(lm) = self.find_landmark_by_kind("inspector") {
            let min_x = EDGE_MARGIN_X + PET_HALF_W;
            let max_x = (self.config.viewport_width - EDGE_MARGIN_X - PET_HALF_W).max(min_x);
            if self.is_landmark_perchable(&lm) {
                let tx = (lm.x + lm.width * 0.5).clamp(min_x, max_x);
                self.target = Some(MoveTarget::new(tx, lm.y, Some(lm.id), Pose::Bristle));
            } else {
                let side_x = if lm.x > min_x + 28.0 {
                    lm.x - 18.0
                } else {
                    lm.x + lm.width * 0.5
                };
                self.target = Some(MoveTarget::new(
                    side_x.clamp(min_x, max_x),
                    self.floor_y(),
                    None,
                    Pose::Bristle,
                ));
            }
        }
    }

    fn on_verify_fail(&mut self, hold: Option<f64>) {
        self.set_mood(Mood::Grumpy, hold.unwrap_or(9000.0));
        self.pose = Pose::Bristle;
        self.pose_lock_ms = hold.unwrap_or(2200.0);
        self.target_morph = 0.0;
    }

    fn on_delivery(&mut self, hold: Option<f64>) {
        self.set_mood(Mood::Proud, hold.unwrap_or(10_000.0));
        self.pose = Pose::Celebrate;
        self.pose_lock_ms = hold.unwrap_or(3200.0);
        self.target_morph = 0.85;
        if !self.config.reduce_motion {
            self.perched_id = None;
            self.vy = -240.0;
        }
        for wisp in &mut self.wisps {
            wisp.state = WispState::Done;
        }
        self.spawn_board_packets();
    }

    fn on_forage_start(&mut self) {
        self.set_mood(Mood::Curious, 7000.0);
        let min_x = EDGE_MARGIN_X + PET_HALF_W;
        let max_x = (self.config.viewport_width - EDGE_MARGIN_X - PET_HALF_W).max(min_x);
        if let Some(lm) = self.find_landmark_by_kind("sidebar") {
            let tx = (lm.x + lm.width - 18.0).clamp(min_x, max_x);
            self.target = Some(MoveTarget::new(tx, self.floor_y(), None, Pose::Peek));
        } else {
            self.target = Some(MoveTarget::new(min_x, self.floor_y(), None, Pose::Peek));
        }
    }

    fn on_forage_return(&mut self, hold: Option<f64>) {
        self.set_mood(Mood::Proud, hold.unwrap_or(7500.0));
        self.pose = Pose::Celebrate;
        self.pose_lock_ms = hold.unwrap_or(1800.0);
        if let Some(lm) = self.find_landmark_by_kind("composer") {
            let min_x = EDGE_MARGIN_X + PET_HALF_W;
            let max_x = (self.config.viewport_width - EDGE_MARGIN_X - PET_HALF_W).max(min_x);
            let tx = (lm.x + lm.width * 0.82).clamp(min_x, max_x);
            if self.is_landmark_perchable(&lm) {
                self.target = Some(MoveTarget::new(tx, lm.y, Some(lm.id), Pose::Perch));
            } else {
                self.target = Some(MoveTarget::new(tx, self.floor_y(), None, Pose::Idle));
            }
        }
    }

    fn on_jump_to(&mut self, event: &SignalEvent) {
        self.dragged = false;
        self.perched_id = None;
        self.target = None;
        if let Some(tx) = event.target_x {
            self.x = finite_or(tx, self.x);
        }
        if let Some(ty) = event.target_y {
            self.y = finite_or(ty, self.y);
        }
        self.vx = 0.0;
        self.vy = 0.0;
        if let Some(pose) = event.pose.as_deref().and_then(Pose::from_loose_str) {
            self.pose = pose;
        }
        self.clamp_to_bounds();
        self.reset_motion_derivatives();
        self.reset_tail_at(self.x, self.y);
    }

    fn on_rest_offline(&mut self) {
        self.dragged = false;
        self.target = None;
        self.toy = None;
        self.vx = 0.0;
        self.vy = 0.0;
        self.set_mood(Mood::Sleepy, 30_000.0);
        self.pose = Pose::Nap;
        self.pose_lock_ms = 6000.0;
        self.target_morph = 0.0;
        self.reset_motion_derivatives();
    }

    fn on_toy_start(&mut self, event: &SignalEvent) {
        if self.config.focus_mode != FocusMode::Active || self.config.reduce_motion {
            self.toy = None;
            return;
        }
        let kind = event
            .pose
            .as_deref()
            .and_then(ToyKind::from_loose_str)
            .unwrap_or(ToyKind::Laser);
        let radius = match kind {
            ToyKind::Laser => LASER_RADIUS,
            ToyKind::Orb => ORB_RADIUS,
        };
        let ttl = event
            .hold
            .map_or(TOY_DEFAULT_TTL_MS, |v| {
                finite_or(v, TOY_DEFAULT_TTL_MS).clamp(TOY_MIN_TTL_MS, TOY_MAX_TTL_MS)
            });

        let (init_x, init_y) = if event.target_x.is_some() || event.target_y.is_some() {
            let rx = event.target_x.map_or(self.x + self.facing * 110.0, |v| finite_or(v, self.x));
            let ry = event.target_y.map_or(self.floor_y() - 36.0, |v| finite_or(v, self.floor_y() - 36.0));
            let (cx, cy) = self.clamp_toy_point(rx, ry, radius);
            if self.toy_in_avoid_zone(cx, cy, radius) {
                self.toy = None;
                return;
            }
            (cx, cy)
        } else {
            let Some(pos) = self.pick_safe_toy_spawn(kind, radius) else {
                self.toy = None;
                return;
            };
            pos
        };

        let (vx, vy) = match kind {
            ToyKind::Laser => (0.0, 0.0),
            ToyKind::Orb => {
                let default_vx = if init_x >= self.x { 150.0 } else { -150.0 };
                let vx = event
                    .impulse_x
                    .map_or(default_vx, |v| finite_or(v, default_vx))
                    .clamp(-950.0, 950.0);
                let vy = event
                    .impulse_y
                    .map_or(-220.0, |v| finite_or(v, -220.0))
                    .clamp(-950.0, 650.0);
                (vx, vy)
            }
        };

        self.target = None;
        self.pose_lock_ms = 0.0;
        self.target_morph = 0.0;
        self.ear_twitch_ms = 500.0;
        self.set_mood(Mood::Playful, ttl.min(12_000.0));
        self.toy = Some(ActiveToy {
            kind,
            x: init_x,
            y: init_y,
            vx,
            vy,
            target_x: init_x,
            target_y: init_y,
            radius,
            ttl_ms: ttl,
            max_ttl_ms: ttl,
            action_cooldown_ms: 180.0,
            drag_hold_ms: 0.0,
        });
    }

    fn on_toy_move(&mut self, event: &SignalEvent) {
        let Some(toy) = self.toy else {
            return;
        };
        if self.config.focus_mode != FocusMode::Active || self.config.reduce_motion {
            self.toy = None;
            return;
        }
        let raw_x = event.target_x.map_or(toy.target_x, |v| finite_or(v, toy.target_x));
        let raw_y = event.target_y.map_or(toy.target_y, |v| finite_or(v, toy.target_y));
        let (cx, cy) = self.clamp_toy_point(raw_x, raw_y, toy.radius);
        if self.toy_in_avoid_zone(cx, cy, toy.radius) {
            self.toy = None;
            return;
        }
        if let Some(ref mut active_toy) = self.toy {
            active_toy.target_x = cx;
            active_toy.target_y = cy;
            if active_toy.kind == ToyKind::Orb {
                active_toy.x = cx;
                active_toy.y = cy;
                active_toy.vx = 0.0;
                active_toy.vy = 0.0;
                active_toy.drag_hold_ms = ORB_DRAG_HOLD_MS;
                active_toy.action_cooldown_ms =
                    active_toy.action_cooldown_ms.max(ORB_DRAG_COOLDOWN_MS);
            }
            if let Some(hold) = event.hold {
                let next_ttl = finite_or(hold, active_toy.max_ttl_ms)
                    .clamp(TOY_MIN_TTL_MS, TOY_MAX_TTL_MS);
                active_toy.max_ttl_ms = next_ttl;
                active_toy.ttl_ms = next_ttl;
            } else {
                active_toy.ttl_ms = active_toy.max_ttl_ms;
            }
        }
    }

    fn on_toy_toss(&mut self, event: &SignalEvent) {
        let Some(toy) = self.toy else {
            return;
        };
        if self.config.focus_mode != FocusMode::Active || self.config.reduce_motion {
            self.toy = None;
            return;
        }
        let next_x = event.target_x.map_or(toy.x, |v| finite_or(v, toy.x));
        let next_y = event.target_y.map_or(toy.y, |v| finite_or(v, toy.y));
        let (cx, cy) = self.clamp_toy_point(next_x, next_y, toy.radius);
        if self.toy_in_avoid_zone(cx, cy, toy.radius) {
            self.toy = None;
            return;
        }
        let dir = if self.next_unit() > 0.5 { 1.0 } else { -1.0 };
        let default_ix = dir * (220.0 + self.next_unit() * 140.0);
        let default_iy = -(280.0 + self.next_unit() * 140.0);
        let ix = event
            .impulse_x
            .map_or(default_ix, |v| finite_or(v, default_ix))
            .clamp(-950.0, 950.0);
        let iy = event
            .impulse_y
            .map_or(default_iy, |v| finite_or(v, default_iy))
            .clamp(-950.0, 650.0);

        if let Some(ref mut active_toy) = self.toy {
            active_toy.x = cx;
            active_toy.y = cy;
            active_toy.target_x = cx;
            active_toy.target_y = cy;
            active_toy.vx = ix;
            active_toy.vy = iy;
            active_toy.ttl_ms = active_toy.max_ttl_ms;
            active_toy.action_cooldown_ms = 240.0;
            active_toy.drag_hold_ms = 0.0;
        }
        self.set_mood(Mood::Playful, 7000.0);
    }

    fn on_toy_stop(&mut self) {
        self.toy = None;
    }

    fn on_ai_intent(&mut self, event: &SignalEvent, hold: Option<f64>) {
        let duration = hold.unwrap_or(6500.0);
        if let Some(mood) = event.mood.as_deref().and_then(Mood::from_loose_str) {
            self.set_mood(mood, duration.max(6000.0));
        }
        if let Some(pose) = event.pose.as_deref().and_then(Pose::from_loose_str) {
            self.pose = pose;
            self.pose_lock_ms = duration.min(5000.0);
            if pose == Pose::Orb {
                self.target_morph = 0.92;
            }
        }
        if let (Some(tx), Some(ty)) = (event.target_x, event.target_y) {
            let min_x = EDGE_MARGIN_X + PET_HALF_W;
            let max_x = (self.config.viewport_width - EDGE_MARGIN_X - PET_HALF_W).max(min_x);
            let rx = finite_or(tx, self.x).clamp(min_x, max_x);
            let ry = finite_or(ty, self.floor_y()).clamp(self.min_y(), self.floor_y());
            let matched = self.landmarks.iter().find(|lm| {
                self.is_landmark_perchable(lm)
                    && rx >= lm.x + 12.0
                    && rx <= lm.x + lm.width - 12.0
                    && (lm.y - ry).abs() <= 14.0
            });
            if let Some(lm) = matched {
                self.target = Some(MoveTarget::new(rx, lm.y, Some(lm.id.clone()), self.pose));
            } else {
                self.target = Some(MoveTarget::new(rx, self.floor_y(), None, self.pose));
            }
        }
    }

    fn tick_timers(&mut self, dt_ms: f64) {
        self.ear_twitch_ms = (self.ear_twitch_ms - dt_ms).max(0.0);
        if self.pose_lock_ms > 0.0 {
            self.pose_lock_ms = (self.pose_lock_ms - dt_ms).max(0.0);
            if self.pose_lock_ms == 0.0 && matches!(self.pose, Pose::Celebrate | Pose::Stretch | Pose::Bristle) {
                self.pose = if self.perched_id.is_some() { Pose::Perch } else { Pose::Idle };
                if self.target_morph > 0.5 && self.mood != Mood::Proud {
                    self.target_morph = 0.0;
                }
            }
        }
        if self.mood_decay_ms > 0.0 {
            self.mood_decay_ms = (self.mood_decay_ms - dt_ms).max(0.0);
            if self.mood_decay_ms == 0.0 {
                self.mood = if self.has_running_wisps() { Mood::Focused } else { Mood::Calm };
                self.target_morph = 0.0;
                self.refresh_aura_from_state();
            }
        }
    }

    fn step_reduced_motion(&mut self, _dt_ms: f64, _dt: f64) {
        self.vx = 0.0;
        self.vy = 0.0;
        self.target = None;
        self.toy = None;
        if self.perched_id.is_none() {
            self.y = self.floor_y();
        }
        if !matches!(self.pose, Pose::Nap | Pose::Perch | Pose::Orb | Pose::Peek) {
            self.pose = if self.perched_id.is_some() { Pose::Perch } else { Pose::Idle };
        }
        self.clamp_to_bounds();
        self.reset_motion_derivatives();
    }

    fn step_kinematics(&mut self, dt_ms: f64, dt: f64) {
        if self.dragged {
            self.step_toy_physics(dt_ms, dt);
            let stiffness = 18.0;
            self.vx = (self.drag_x - self.x) * stiffness;
            self.vy = (self.drag_y - self.y) * stiffness;
            self.x += self.vx * dt;
            self.y += self.vy * dt;
            if self.vx.abs() > 8.0 {
                self.facing = if self.vx >= 0.0 { 1.0 } else { -1.0 };
            }
            self.pose = Pose::Dragged;
            self.clamp_to_bounds();
            return;
        }

        self.apply_avoidance_steering();
        self.step_toy_physics(dt_ms, dt);

        if self.toy.is_none() {
            self.decision_cooldown_ms -= dt_ms;
            if self.decision_cooldown_ms <= 0.0 && self.target.is_none() && self.pose_lock_ms <= 0.0 {
                self.pick_next_autonomy_goal();
            }
        }

        let prev_x = self.x;
        let prev_y = self.y;
        if self.toy.is_some() && self.target.is_none() {
            self.drive_toward_toy(dt);
        } else {
            self.drive_toward_target(dt_ms, dt);
        }

        if self.target_morph > 0.65 {
            let hover_y = (self.floor_y() - 56.0).max(self.min_y() + 20.0);
            self.vy += (hover_y - self.y) * 5.0 * dt;
            self.vy *= 0.88_f64.powf(dt * 60.0);
            self.vx *= 0.90_f64.powf(dt * 60.0);
            self.x += self.vx * dt;
            self.y += self.vy * dt;
            self.perched_id = None;
            self.pose = Pose::Orb;
            self.clamp_to_bounds();
            return;
        }

        let grounded = self.is_grounded();
        if !grounded {
            self.vy += GRAVITY * dt;
        } else {
            let damping = if self.target.is_some() || self.toy.is_some() { 0.92 } else { 0.80 };
            self.vx *= damping_pow(damping, dt);
            if self.target.is_none() && self.vx.abs() < 3.0 {
                self.vx = 0.0;
            }
        }

        self.x += self.vx * dt;
        self.y += self.vy * dt;

        self.resolve_surface_collisions(prev_y);
        self.clamp_to_bounds();
        self.update_locomotion_pose(prev_x);
    }

    fn apply_avoidance_steering(&mut self) {
        if self.config.focus_mode == FocusMode::Edge {
            let edge_band = 96.0;
            let in_center = self.x > edge_band && self.x < self.config.viewport_width - edge_band;
            if in_center && self.target.is_none() {
                self.pick_edge_target();
            }
            return;
        }
        let body_y = self.y - PET_HEIGHT * 0.5;
        let mut push_x = 0.0;
        let mut inside = false;
        for zone in &self.avoid_zones {
            let pad = 16.0;
            if self.x >= zone.x - pad
                && self.x <= zone.x + zone.width + pad
                && body_y >= zone.y - pad
                && body_y <= zone.y + zone.height + pad
            {
                inside = true;
                let center_x = zone.x + zone.width * 0.5;
                let dir = if self.x < center_x { -1.0 } else { 1.0 };
                push_x += dir * zone.priority;
            }
        }
        if inside && self.target.is_none() {
            let escape_x = if push_x < 0.0 {
                EDGE_MARGIN_X + PET_HALF_W + 14.0
            } else {
                (self.config.viewport_width - EDGE_MARGIN_X - PET_HALF_W - 14.0)
                    .max(EDGE_MARGIN_X + PET_HALF_W)
            };
            self.perched_id = None;
            self.pose_lock_ms = 0.0;
            self.toy = None;
            self.target = Some(MoveTarget::new(escape_x, self.floor_y(), None, Pose::Idle));
        }
    }

    fn step_toy_physics(&mut self, dt_ms: f64, dt: f64) {
        let Some(mut toy) = self.toy else {
            return;
        };
        if self.config.focus_mode != FocusMode::Active || self.config.reduce_motion {
            self.toy = None;
            return;
        }
        toy.ttl_ms -= dt_ms;
        toy.action_cooldown_ms = (toy.action_cooldown_ms - dt_ms).max(0.0);
        let held_by_drag = toy.drag_hold_ms > 0.0;
        toy.drag_hold_ms = (toy.drag_hold_ms - dt_ms).max(0.0);
        if toy.ttl_ms <= 0.0 {
            self.toy = None;
            return;
        }

        let min_x = EDGE_MARGIN_X + toy.radius;
        let max_x = (self.config.viewport_width - EDGE_MARGIN_X - toy.radius).max(min_x);
        let min_y = self.config.safe_top + toy.radius + 10.0;
        let floor = self.floor_y();
        let max_y = (floor - toy.radius).max(min_y);

        match toy.kind {
            ToyKind::Laser => {
                let prev_x = toy.x;
                let prev_y = toy.y;
                toy.target_x = toy.target_x.clamp(min_x, max_x);
                toy.target_y = toy.target_y.clamp(min_y, max_y);
                let alpha = (18.0 * dt).min(1.0);
                toy.x += (toy.target_x - toy.x) * alpha;
                toy.y += (toy.target_y - toy.y) * alpha;
                if dt > 0.0001 {
                    toy.vx = (toy.x - prev_x) / dt;
                    toy.vy = (toy.y - prev_y) / dt;
                }
            }
            ToyKind::Orb => {
                if held_by_drag {
                    toy.vx = 0.0;
                    toy.vy = 0.0;
                } else {
                    let prev_y = toy.y;
                    toy.vy += ORB_GRAVITY * dt;
                    toy.vx *= damping_pow(0.994, dt);
                    toy.x += toy.vx * dt;
                    toy.y += toy.vy * dt;

                    if toy.x < min_x {
                        toy.x = min_x;
                        toy.vx = toy.vx.abs() * ORB_BOUNCE;
                    } else if toy.x > max_x {
                        toy.x = max_x;
                        toy.vx = -toy.vx.abs() * ORB_BOUNCE;
                    }
                    if toy.y < min_y {
                        toy.y = min_y;
                        toy.vy = toy.vy.abs() * ORB_BOUNCE;
                    }

                    if toy.vy >= 0.0 {
                        for lm in &self.landmarks {
                            if toy.x >= lm.x + 6.0
                                && toy.x <= lm.x + lm.width - 6.0
                                && prev_y + toy.radius <= lm.y + 8.0
                                && toy.y + toy.radius >= lm.y
                            {
                                toy.y = lm.y - toy.radius;
                                if toy.vy > 75.0 {
                                    toy.vy = -toy.vy * ORB_BOUNCE;
                                } else {
                                    toy.vy = 0.0;
                                    toy.vx *= damping_pow(ORB_FLOOR_FRICTION, dt);
                                }
                                break;
                            }
                        }
                    }

                    if toy.y >= max_y {
                        toy.y = max_y;
                        if toy.vy > 75.0 {
                            toy.vy = -toy.vy * ORB_BOUNCE;
                        } else {
                            toy.vy = 0.0;
                            toy.vx *= damping_pow(ORB_FLOOR_FRICTION, dt);
                            if toy.vx.abs() < 6.0 {
                                toy.vx = 0.0;
                            }
                        }
                    }
                }
            }
        }

        if self.toy_in_avoid_zone(toy.x, toy.y, toy.radius) {
            self.toy = None;
        } else {
            self.toy = Some(toy);
        }
    }

    fn drive_toward_toy(&mut self, dt: f64) {
        let Some(mut toy) = self.toy else {
            return;
        };
        let dx = toy.x - self.x;
        let dy = toy.y - (self.y - 18.0);
        let dist_x = dx.abs();
        let dist = dx.hypot(dy);
        if dist_x > 6.0 {
            self.facing = if dx >= 0.0 { 1.0 } else { -1.0 };
        }

        match toy.kind {
            ToyKind::Laser => {
                if dist_x > 26.0 {
                    let speed = 245.0_f64.min(dist_x * 5.2);
                    let desired_vx = dx.signum() * speed;
                    self.vx += (desired_vx - self.vx) * (12.0 * dt).min(1.0);
                    if dy < -36.0 && dist_x < 120.0 && self.is_grounded() && toy.action_cooldown_ms <= 0.0 {
                        self.perched_id = None;
                        self.vy = -300.0;
                        self.pose = Pose::Hop;
                        toy.action_cooldown_ms = LASER_POUNCE_COOLDOWN_MS;
                    }
                } else {
                    self.vx *= damping_pow(0.55, dt);
                    if self.vx.abs() < 4.0 {
                        self.vx = 0.0;
                    }
                    if dist < 44.0 && self.is_grounded() && toy.action_cooldown_ms <= 0.0 {
                        self.perched_id = None;
                        self.vy = -165.0;
                        self.pose = Pose::Hop;
                        self.ear_twitch_ms = 420.0;
                        self.set_mood(Mood::Playful, 4500.0);
                        toy.action_cooldown_ms = LASER_POUNCE_COOLDOWN_MS;
                    }
                }
            }
            ToyKind::Orb => {
                if dist_x > toy.radius + 14.0 {
                    let speed = 220.0_f64.min(dist_x * 4.5);
                    let desired_vx = dx.signum() * speed;
                    self.vx += (desired_vx - self.vx) * (10.5 * dt).min(1.0);
                }
                if dy < -34.0 && dist_x < 110.0 && self.is_grounded() && toy.action_cooldown_ms <= 0.0 {
                    self.perched_id = None;
                    self.vy = -340.0;
                    self.pose = Pose::Hop;
                }
                if dist <= toy.radius + 26.0 && toy.action_cooldown_ms <= 0.0 {
                    let near_left = toy.x < EDGE_MARGIN_X + 90.0;
                    let near_right = toy.x > self.config.viewport_width - EDGE_MARGIN_X - 90.0;
                    let dir = if near_left {
                        1.0
                    } else if near_right {
                        -1.0
                    } else if self.facing != 0.0 {
                        self.facing
                    } else {
                        1.0
                    };
                    toy.vx = dir * (260.0 + self.next_unit() * 220.0);
                    toy.vy = -(250.0 + self.next_unit() * 170.0);
                    toy.action_cooldown_ms = ORB_BAT_COOLDOWN_MS;
                    self.ear_twitch_ms = 450.0;
                    self.set_mood(Mood::Playful, 5500.0);
                    if self.is_grounded() {
                        self.perched_id = None;
                        self.vy = -140.0;
                        self.pose = Pose::Hop;
                    }
                }
            }
        }
        self.toy = Some(toy);
    }

    fn clamp_toy_point(&self, x: f64, y: f64, radius: f64) -> (f64, f64) {
        let min_x = EDGE_MARGIN_X + radius;
        let max_x = (self.config.viewport_width - EDGE_MARGIN_X - radius).max(min_x);
        let min_y = self.config.safe_top + radius + 10.0;
        let max_y = (self.floor_y() - radius).max(min_y);
        (x.clamp(min_x, max_x), y.clamp(min_y, max_y))
    }

    fn clamp_toy_to_bounds(&mut self) {
        let Some(toy) = self.toy else {
            return;
        };
        let (cx, cy) = self.clamp_toy_point(toy.x, toy.y, toy.radius);
        let (tx, ty) = self.clamp_toy_point(toy.target_x, toy.target_y, toy.radius);
        if self.toy_in_avoid_zone(cx, cy, toy.radius) {
            self.toy = None;
        } else if let Some(ref mut active_toy) = self.toy {
            active_toy.x = cx;
            active_toy.y = cy;
            active_toy.target_x = tx;
            active_toy.target_y = ty;
        }
    }

    fn toy_in_avoid_zone(&self, x: f64, y: f64, radius: f64) -> bool {
        let pad = radius + 4.0;
        self.avoid_zones.iter().any(|z| {
            x >= z.x - pad
                && x <= z.x + z.width + pad
                && y >= z.y - pad
                && y <= z.y + z.height + pad
        })
    }

    fn pick_safe_toy_spawn(&self, kind: ToyKind, radius: f64) -> Option<(f64, f64)> {
        let floor = self.floor_y();
        let base_y = match kind {
            ToyKind::Laser => floor - 28.0,
            ToyKind::Orb => self.y - 76.0,
        };
        let candidates = [
            if kind == ToyKind::Laser && self.pointer_active {
                Some((self.pointer_x, self.pointer_y))
            } else {
                None
            },
            Some((self.x + self.facing * 116.0, base_y)),
            Some((self.x - self.facing * 116.0, base_y)),
            Some((EDGE_MARGIN_X + 72.0, floor - 32.0)),
            Some((self.config.viewport_width - EDGE_MARGIN_X - 72.0, floor - 32.0)),
        ];
        for cand in candidates.into_iter().flatten() {
            let (cx, cy) = self.clamp_toy_point(cand.0, cand.1, radius);
            if !self.toy_in_avoid_zone(cx, cy, radius) {
                return Some((cx, cy));
            }
        }
        None
    }

    fn is_landmark_perchable(&self, lm: &Landmark) -> bool {
        let min_perch_y = self.min_y() + 4.0;
        let max_perch_y = self.floor_y() + 2.0;
        lm.width >= 36.0
            && lm.y >= min_perch_y
            && lm.y <= max_perch_y
            && (self.y - lm.y) <= MAX_JUMP_REACH_Y
    }

    fn pick_edge_target(&mut self) {
        let go_left = self.x < self.config.viewport_width * 0.5;
        let tx = if go_left {
            EDGE_MARGIN_X + PET_HALF_W + 8.0
        } else {
            (self.config.viewport_width - EDGE_MARGIN_X - PET_HALF_W - 8.0)
                .max(EDGE_MARGIN_X + PET_HALF_W)
        };
        self.target = Some(MoveTarget::new(tx, self.floor_y(), None, Pose::Peek));
        self.decision_cooldown_ms = 4200.0 + self.next_unit() * 3600.0;
    }

    fn pick_next_autonomy_goal(&mut self) {
        if self.config.focus_mode == FocusMode::Edge {
            self.pick_edge_target();
            return;
        }
        let roll = self.next_unit();
        if self.mood == Mood::Sleepy || roll < 0.16 {
            self.pose = Pose::Nap;
            self.pose_lock_ms = 3800.0 + self.next_unit() * 2600.0;
            self.decision_cooldown_ms = self.pose_lock_ms + 1200.0;
            return;
        }
        if roll < 0.28 {
            self.pose = Pose::Stretch;
            self.pose_lock_ms = 1400.0;
            self.decision_cooldown_ms = 2600.0 + self.next_unit() * 2000.0;
            return;
        }
        if !self.landmarks.is_empty() && roll < 0.68 {
            let perchable: Vec<usize> = self
                .landmarks
                .iter()
                .enumerate()
                .filter(|(_, lm)| {
                    self.is_landmark_perchable(lm)
                        && !self.point_in_avoid_zone(
                            lm.x + lm.width * 0.5,
                            lm.y - PET_HEIGHT * 0.5,
                        )
                })
                .map(|(idx, _)| idx)
                .collect();
            if !perchable.is_empty() {
                let pick = perchable[(self.next_u64() as usize) % perchable.len()];
                let lm = &self.landmarks[pick];
                let inset = (lm.width * 0.2).clamp(16.0, 48.0);
                let span = (lm.width - inset * 2.0).max(0.0);
                let lm_id = lm.id.clone();
                let lm_x = lm.x;
                let lm_y = lm.y;
                let tx = lm_x + inset + self.next_unit() * span;
                self.target = Some(MoveTarget::new(tx, lm_y, Some(lm_id), Pose::Perch));
                self.decision_cooldown_ms = 3400.0 + self.next_unit() * 3200.0;
                return;
            }
        }
        let min_x = EDGE_MARGIN_X + PET_HALF_W;
        let max_x = (self.config.viewport_width - EDGE_MARGIN_X - PET_HALF_W).max(min_x);
        let tx = min_x + self.next_unit() * (max_x - min_x);
        self.target = Some(MoveTarget::new(tx, self.floor_y(), None, Pose::Idle));
        self.decision_cooldown_ms = 2800.0 + self.next_unit() * 3400.0;
    }

    fn drive_toward_target(&mut self, dt_ms: f64, dt: f64) {
        let Some(mut goal) = self.target.take() else {
            return;
        };
        goal.age_ms += dt_ms;
        let dx = goal.x - self.x;
        let dy = goal.y - self.y;
        let dist_x = dx.abs();
        if dist_x < 2.0 && dy.abs() < 12.0 && self.is_grounded() && self.vy == 0.0 {
            self.x = goal.x;
            self.y = goal.y;
            self.vx = 0.0;
            self.perched_id = goal.landmark_id;
            self.pose = goal.arrive_pose;
            return;
        }
        if goal.age_ms > TARGET_TIMEOUT_MS {
            self.vx *= 0.25;
            if self.is_grounded() {
                self.pose = if self.perched_id.is_some() {
                    Pose::Perch
                } else {
                    Pose::Idle
                };
            }
            self.decision_cooldown_ms = 1800.0 + self.next_unit() * 1600.0;
            return;
        }
        let speed: f64 = if dist_x > 220.0 || matches!(self.mood, Mood::Playful | Mood::Alert) {
            168.0
        } else {
            92.0
        };
        let desired_vx = dx.signum() * speed.min(dist_x * 4.0);
        self.vx += (desired_vx - self.vx) * (9.0 * dt).min(1.0);
        if dist_x > 6.0 {
            self.facing = if desired_vx >= 0.0 { 1.0 } else { -1.0 };
        }
        // Hop upward when the goal ledge sits higher than our current elevation.
        if dy < -20.0 && self.is_grounded() && dist_x < 240.0 {
            if goal.hop_attempts >= MAX_TARGET_HOP_ATTEMPTS
                || -dy > MAX_JUMP_REACH_Y + 18.0
                || goal.y < self.min_y() + 2.0
            {
                self.vx = 0.0;
                self.pose = if self.perched_id.is_some() {
                    Pose::Perch
                } else {
                    Pose::Idle
                };
                self.decision_cooldown_ms = 2200.0 + self.next_unit() * 1800.0;
                return;
            }
            goal.hop_attempts = goal.hop_attempts.saturating_add(1);
            goal.drop_from = None;
            self.perched_id = None;
            let needed = (2.0 * GRAVITY * (-dy + 28.0)).sqrt().clamp(240.0, MAX_JUMP_VY);
            self.vy = -needed;
            self.pose = Pose::Hop;
        } else if dy >= 12.0 && self.perched_id.is_some() && dist_x < 90.0 && self.vy == 0.0 {
            // Fall through the departure ledge without catching it again on the next step.
            goal.drop_from = self.perched_id.take();
        }
        self.target = Some(goal);
    }

    fn resolve_surface_collisions(&mut self, prev_y: f64) {
        let floor = self.floor_y();
        if let Some(ref perched_id) = self.perched_id {
            if let Some(lm) = self.landmarks.iter().find(|l| &l.id == perched_id) {
                let left = lm.x + 10.0;
                let right = lm.x + lm.width - 10.0;
                if self.x >= left && self.x <= right && (self.y - lm.y).abs() <= 10.0 && self.vy >= 0.0 {
                    self.y = lm.y;
                    self.vy = 0.0;
                    return;
                }
            }
            self.perched_id = None;
        }

        if self.vy >= 0.0 {
            let mut landed: Option<(String, f64)> = None;
            let drop_from = self.target.as_ref().and_then(|goal| goal.drop_from.as_deref());
            for lm in &self.landmarks {
                if drop_from == Some(lm.id.as_str()) || lm.y > floor {
                    continue;
                }
                let left = lm.x + 12.0;
                let right = lm.x + lm.width - 12.0;
                if self.x >= left && self.x <= right && prev_y <= lm.y + 6.0 && self.y >= lm.y {
                    let is_closer = landed.as_ref().is_none_or(|(_, best_y)| lm.y < *best_y);
                    if is_closer {
                        landed = Some((lm.id.clone(), lm.y));
                    }
                }
            }
            if let Some((id, ledge_y)) = landed {
                let impact_vy = self.vy.max(self.prev_vy);
                self.y = ledge_y;
                self.vy = 0.0;
                self.perched_id = Some(id);
                self.register_landing_impact(impact_vy);
                if !self.was_grounded && impact_vy > LANDING_MIN_VY {
                    self.deposit_pawprint();
                }
                return;
            }
        }

        if self.y >= floor {
            let impact_vy = self.vy.max(self.prev_vy);
            if self.vy > 180.0 {
                self.deposit_pawprint();
            }
            self.y = floor;
            self.vy = 0.0;
            self.perched_id = None;
            self.register_landing_impact(impact_vy);
        }
    }

    fn update_locomotion_pose(&mut self, prev_x: f64) {
        let step_dx = (self.x - prev_x).abs();
        if self.was_grounded && self.is_grounded() && step_dx > 0.25 && self.morph < 0.45 {
            self.walk_distance += step_dx;
            if self.walk_distance >= PAWPRINT_STEP_PX {
                self.walk_distance = 0.0;
                self.deposit_pawprint();
            }
        }
        if self.pose_lock_ms > 0.0 {
            return;
        }
        if !self.is_grounded() {
            self.pose = if self.vy < 0.0 { Pose::Hop } else { Pose::Fall };
        } else if self.vx.abs() > 125.0 || (self.pose == Pose::Run && self.vx.abs() > 110.0) {
            self.pose = Pose::Run;
        } else if self.vx.abs() > 14.0 || (self.pose == Pose::Walk && self.vx.abs() > 8.0) {
            self.pose = Pose::Walk;
        } else if self.perched_id.is_some() {
            self.pose = Pose::Perch;
        } else if !matches!(self.pose, Pose::Nap | Pose::Peek) {
            self.pose = Pose::Idle;
        }
    }

    fn update_ears_and_eyes(&mut self, dt: f64) {
        let head_x = self.x + self.facing * 6.0;
        let head_y = self.y - 26.0;
        let (target_ex, target_ey) = if let Some(toy) = self.toy {
            let dx = toy.x - head_x;
            let dy = toy.y - head_y;
            let dist = (dx * dx + dy * dy).sqrt().max(1.0);
            let scale = (dist / 120.0).min(1.0);
            ((dx / dist) * scale, (dy / dist) * scale)
        } else if self.pointer_active {
            let dx = self.pointer_x - head_x;
            let dy = self.pointer_y - head_y;
            let dist = (dx * dx + dy * dy).sqrt().max(1.0);
            let scale = (dist / 160.0).min(1.0);
            ((dx / dist) * scale, (dy / dist) * scale)
        } else {
            (self.facing * 0.22, 0.0)
        };
        let smooth = (10.0 * dt).min(1.0);
        self.eye_offset_x += (target_ex - self.eye_offset_x) * smooth;
        self.eye_offset_y += (target_ey - self.eye_offset_y) * smooth;

        let base_tilt = match self.mood {
            Mood::Grumpy | Mood::Alert => -0.34,
            Mood::Sleepy => -0.18,
            Mood::Curious | Mood::Playful => 0.16,
            Mood::Affectionate | Mood::Proud => 0.1,
            _ => 0.0,
        };
        let twitch = if self.ear_twitch_ms > 0.0 && !self.config.reduce_motion {
            (self.clock_ms * 0.045).sin() * 0.22
        } else {
            0.0
        };
        let target_l = base_tilt + self.eye_offset_x * 0.14 + twitch;
        let target_r = base_tilt - self.eye_offset_x * 0.14 - twitch * 0.6;
        self.ear_angle_l += (target_l - self.ear_angle_l) * smooth;
        self.ear_angle_r += (target_r - self.ear_angle_r) * smooth;
    }

    fn update_morph_and_aura(&mut self, dt: f64) {
        let speed = if self.config.reduce_motion { 12.0 } else { 4.2 };
        self.morph += (self.target_morph - self.morph) * (speed * dt).min(1.0);
        self.aura_intensity += (self.target_aura_intensity - self.aura_intensity) * (3.5 * dt).min(1.0);
    }

    fn reset_motion_derivatives(&mut self) {
        self.prev_vx = self.vx;
        self.prev_vy = self.vy;
        self.ax = 0.0;
        self.ay = 0.0;
        self.landing_impact = 0.0;
        self.landing_wave_ms = 0.0;
        self.tip_flick_duration_ms = 0.0;
        self.tip_flick_elapsed_ms = 0.0;
        self.tip_flick_amp = 0.0;
        self.was_grounded = self.grounded_state();
    }

    fn decay_landing_impact(&mut self, dt_ms: f64, dt: f64) {
        if self.landing_impact > 0.0 {
            self.landing_wave_ms += dt_ms;
            self.landing_impact *= (-LANDING_DECAY_RATE * dt).exp();
            if self.landing_impact < 0.01 {
                self.landing_impact = 0.0;
                self.landing_wave_ms = 0.0;
            }
        }
    }

    fn register_landing_impact(&mut self, impact_vy: f64) {
        if self.config.reduce_motion || self.was_grounded || impact_vy <= LANDING_MIN_VY {
            return;
        }
        let next = ((impact_vy - LANDING_MIN_VY) / LANDING_MAX_VY_SPAN).clamp(0.18, 1.0);
        if next > self.landing_impact {
            self.landing_impact = next;
            self.landing_wave_ms = 0.0;
        }
    }

    fn update_motion_derivatives(&mut self, dt: f64) {
        if dt > 1.0e-4 {
            let raw_ax = finite_or((self.vx - self.prev_vx) / dt, 0.0).clamp(-MAX_ACCEL, MAX_ACCEL);
            let raw_ay = finite_or((self.vy - self.prev_vy) / dt, 0.0).clamp(-MAX_ACCEL, MAX_ACCEL);
            let alpha = (ACCEL_SMOOTH * dt).min(1.0);
            self.ax = finite_or(self.ax + (raw_ax - self.ax) * alpha, 0.0).clamp(-MAX_ACCEL, MAX_ACCEL);
            self.ay = finite_or(self.ay + (raw_ay - self.ay) * alpha, 0.0).clamp(-MAX_ACCEL, MAX_ACCEL);
            if self.ax.abs() < 1.0 && raw_ax.abs() < 1.0 {
                self.ax = 0.0;
            }
            if self.ay.abs() < 1.0 && raw_ay.abs() < 1.0 {
                self.ay = 0.0;
            }
        }
        self.prev_vx = self.vx;
        self.prev_vy = self.vy;
        self.was_grounded = self.grounded_state();
    }

    fn grounded_state(&self) -> bool {
        !self.dragged && self.pose != Pose::Orb && self.is_grounded()
    }

    fn update_tail_tip_curl(&mut self, dt_ms: f64, dt: f64) {
        let base_target = match (self.pose, self.mood) {
            (Pose::Nap, _) | (_, Mood::Sleepy) => -0.55,
            (Pose::Celebrate, _) | (_, Mood::Affectionate | Mood::Proud) => 0.65,
            (Pose::Bristle, _) | (_, Mood::Alert | Mood::Grumpy) => -0.25,
            (_, Mood::Playful | Mood::Curious) => 0.30,
            _ => 0.05,
        };

        let can_idle_flick = !self.config.reduce_motion
            && matches!(self.pose, Pose::Idle | Pose::Perch)
            && self.vx.abs() < 6.0
            && self.mood != Mood::Sleepy;

        let mut flick_offset = 0.0;
        if can_idle_flick {
            if self.tip_flick_duration_ms > 0.0 {
                self.tip_flick_elapsed_ms += dt_ms;
                let progress =
                    (self.tip_flick_elapsed_ms / self.tip_flick_duration_ms).clamp(0.0, 1.0);
                let envelope = (progress * std::f64::consts::PI).sin().powf(0.85);
                flick_offset = self.tip_flick_dir * self.tip_flick_amp * envelope;
                if self.tip_flick_elapsed_ms >= self.tip_flick_duration_ms {
                    self.tip_flick_duration_ms = 0.0;
                    self.tip_flick_elapsed_ms = 0.0;
                    self.tip_flick_amp = 0.0;
                    self.tip_flick_cooldown_ms = 1400.0 + self.next_unit() * 2800.0;
                }
            } else {
                self.tip_flick_cooldown_ms -= dt_ms;
                if self.tip_flick_cooldown_ms <= 0.0 {
                    self.tip_flick_duration_ms = 350.0 + self.next_unit() * 300.0;
                    self.tip_flick_elapsed_ms = 0.0;
                    self.tip_flick_amp = 0.25 + self.next_unit() * 0.30;
                    self.tip_flick_dir = if self.next_unit() < 0.75 { 1.0 } else { -0.65 };
                }
            }
        } else {
            self.tip_flick_duration_ms = 0.0;
            self.tip_flick_elapsed_ms = 0.0;
            self.tip_flick_amp = 0.0;
            if self.tip_flick_cooldown_ms < 600.0 {
                self.tip_flick_cooldown_ms = 900.0 + self.next_unit() * 1400.0;
            }
        }

        let target = (base_target + flick_offset).clamp(-1.0, 1.0);
        let rate = if self.config.reduce_motion { 12.0 } else { 8.5 };
        self.tail_tip_curl += (target - self.tail_tip_curl) * (rate * dt).min(1.0);
        self.tail_tip_curl = finite_or(self.tail_tip_curl, 0.0).clamp(-1.0, 1.0);
    }

    fn update_tail_root(&mut self, dt: f64) -> (f64, f64) {
        let (lx, ly) = tail_root_local(self.pose);
        let target_ox = self.facing * lx;
        let target_oy = ly;
        if self.config.reduce_motion || dt <= 1.0e-5 {
            self.tail_root_off_x = target_ox;
            self.tail_root_off_y = target_oy;
        } else {
            let alpha = (14.0 * dt).min(1.0);
            self.tail_root_off_x += (target_ox - self.tail_root_off_x) * alpha;
            self.tail_root_off_y += (target_oy - self.tail_root_off_y) * alpha;
        }
        (self.x + self.tail_root_off_x, self.y + self.tail_root_off_y)
    }

    fn update_tail(&mut self, dt: f64) {
        let (root_x, root_y) = self.update_tail_root(dt);
        self.tail[0] = TailNode {
            x: root_x,
            y: root_y,
            prev_x: root_x,
            prev_y: root_y,
        };
        if dt <= 1.0e-5 {
            return;
        }

        let reduced = self.config.reduce_motion;
        let (sway_freq, sway_amp) = if reduced {
            (0.0, 0.0)
        } else {
            match self.mood {
                Mood::Playful | Mood::Alert => (0.0056, 3.8),
                Mood::Grumpy => (0.0076, 4.5),
                Mood::Sleepy => (0.0014, 1.0),
                Mood::Affectionate | Mood::Proud => (0.0038, 3.2),
                _ => (0.0026, 2.3),
            }
        };

        let local_vx = self.vx * self.facing;
        let accel_scale = if self.pose == Pose::Dragged { 1.0 } else { 0.35 };
        let base_accel_x = if reduced {
            0.0
        } else {
            (-self.ax * 0.0022 * accel_scale).clamp(-6.5, 6.5)
        };
        let base_accel_y = if reduced {
            0.0
        } else {
            (-self.ay * 0.0014 * accel_scale).clamp(-4.5, 4.5)
        };
        let tip_scale = if self.pose == Pose::Nap { 0.35 } else { 1.0 };
        let horiz_wave = !matches!(self.pose, Pose::Run | Pose::Hop | Pose::Fall);
        let has_land_wave = self.landing_impact > 0.01 && !reduced;
        let reduced_damp = if reduced { damping_pow(0.65, dt) } else { 0.0 };

        for i in 1..TAIL_SEGMENTS {
            let frac = i as f64 / (TAIL_SEGMENTS - 1) as f64;
            let (rest_lx, rest_ly) = tail_rest_offset(self.pose, self.mood, frac, local_vx);
            let wave = if reduced {
                0.0
            } else {
                (self.clock_ms * sway_freq - frac * 1.9).sin() * sway_amp * frac
            };
            let (wx, wy) = if horiz_wave {
                (wave, wave * 0.25)
            } else {
                (0.0, wave)
            };

            let accel_w = frac * frac;
            let land_wave_y = if has_land_wave {
                let local_t = (self.landing_wave_ms * 0.001 - frac * 0.075).max(0.0);
                if local_t > 0.0 {
                    let env = (-local_t * 10.5).exp();
                    (local_t * 26.0).sin() * env * self.landing_impact * 4.5 * (0.35 + 0.65 * frac)
                } else {
                    0.0
                }
            } else {
                0.0
            };

            let (tip_x, tip_y) = if frac >= 0.65 {
                let tip_u = ((frac - 0.65) / 0.35).clamp(0.0, 1.0);
                let tip_w = tip_u * tip_u * self.tail_tip_curl * tip_scale;
                (self.facing * tip_w * 3.8, -tip_w * 4.4)
            } else {
                (0.0, 0.0)
            };

            let target_x = root_x + self.facing * rest_lx + wx + base_accel_x * accel_w + tip_x;
            let target_y = root_y + rest_ly + wy + base_accel_y * accel_w + land_wave_y + tip_y;

            let spring_i = if reduced {
                18.0
            } else {
                lerp(17.0, 5.5, frac * frac.sqrt().sqrt())
            };
            let pull = (spring_i * dt).min(0.55);
            let damp = if reduced {
                reduced_damp
            } else {
                damping_pow(lerp(0.76, 0.90, frac), dt)
            };

            let node = &mut self.tail[i];
            if !node.x.is_finite() || !node.y.is_finite() {
                node.x = target_x;
                node.y = target_y;
                node.prev_x = target_x;
                node.prev_y = target_y;
                continue;
            }
            let vel_x = ((node.x - node.prev_x) * damp).clamp(-14.0, 14.0);
            let vel_y = ((node.y - node.prev_y) * damp).clamp(-14.0, 14.0);
            node.prev_x = node.x;
            node.prev_y = node.y;
            node.x += vel_x + (target_x - node.x) * pull;
            node.y += vel_y + (target_y - node.y) * pull;
        }

        let (sin_soft, cos_soft) = MAX_TAIL_BEND_RAD.sin_cos();
        let (sin_hard, cos_hard) = (MAX_TAIL_BEND_RAD * 1.15).sin_cos();

        // Six relaxation passes enforce inextensible segment lengths and smooth per-joint bend limits.
        for _ in 0..TAIL_RELAX_ITERS {
            self.tail[0].x = root_x;
            self.tail[0].y = root_y;
            for i in 1..TAIL_SEGMENTS {
                let ax = self.tail[i - 1].x;
                let ay = self.tail[i - 1].y;
                let bx = self.tail[i].x;
                let by = self.tail[i].y;
                let mut dx = bx - ax;
                let mut dy = by - ay;
                let mut dist = (dx * dx + dy * dy).sqrt();
                if !dist.is_finite() || dist < 1.0e-5 {
                    dx = -self.facing * TAIL_SEG_LEN;
                    dy = -0.35 * TAIL_SEG_LEN;
                    dist = (dx * dx + dy * dy).sqrt();
                }
                let diff = (dist - TAIL_SEG_LEN) / dist;
                if i == 1 {
                    self.tail[i].x = ax + dx * (1.0 - diff);
                    self.tail[i].y = ay + dy * (1.0 - diff);
                } else {
                    let frac = i as f64 / (TAIL_SEGMENTS - 1) as f64;
                    let w_a = lerp(0.22, 0.38, frac);
                    let w_b = 1.0 - w_a;
                    self.tail[i - 1].x += dx * diff * w_a;
                    self.tail[i - 1].y += dy * diff * w_a;
                    self.tail[i].x -= dx * diff * w_b;
                    self.tail[i].y -= dy * diff * w_b;
                }
            }
            for i in 2..TAIL_SEGMENTS {
                let p0x = self.tail[i - 2].x;
                let p0y = self.tail[i - 2].y;
                let p1x = self.tail[i - 1].x;
                let p1y = self.tail[i - 1].y;
                let curr_dx = self.tail[i].x - p1x;
                let curr_dy = self.tail[i].y - p1y;
                let (clamped_dx, clamped_dy) = clamp_segment_bend(
                    p1x - p0x,
                    p1y - p0y,
                    curr_dx,
                    curr_dy,
                    cos_soft,
                    sin_soft,
                );
                self.tail[i].x = p1x + lerp(curr_dx, clamped_dx, 0.65);
                self.tail[i].y = p1y + lerp(curr_dy, clamped_dy, 0.65);
            }
        }

        // Final forward hard pass guarantees exact segment length and eliminates residual NaN or kinks.
        self.tail[0].x = root_x;
        self.tail[0].y = root_y;
        for i in 1..TAIL_SEGMENTS {
            let p1x = self.tail[i - 1].x;
            let p1y = self.tail[i - 1].y;
            let mut dx = self.tail[i].x - p1x;
            let mut dy = self.tail[i].y - p1y;
            if i >= 2 {
                let prev_dx = p1x - self.tail[i - 2].x;
                let prev_dy = p1y - self.tail[i - 2].y;
                (dx, dy) = clamp_segment_bend(prev_dx, prev_dy, dx, dy, cos_hard, sin_hard);
            }
            let (ox, oy) = project_tail_offset(dx, dy, self.facing);
            let nx = p1x + ox;
            let ny = p1y + oy;
            self.tail[i].x = nx;
            self.tail[i].y = ny;
            if !self.tail[i].prev_x.is_finite() || !self.tail[i].prev_y.is_finite() {
                self.tail[i].prev_x = nx;
                self.tail[i].prev_y = ny;
            }
        }
    }

    fn update_wisps(&mut self, dt_ms: f64, dt: f64) {
        let core_x = self.x;
        let core_y = self.y - 22.0;
        let floor = self.floor_y();
        let reduced = self.config.reduce_motion;
        let mut idx = 0usize;
        while idx < self.wisps.len() {
            let total_wisps = self.wisps.len();
            let wisp = &mut self.wisps[idx];
            let speed_scale = if reduced {
                0.25
            } else {
                match wisp.state {
                    WispState::Running => 1.0,
                    WispState::Sleeping => 0.2,
                    WispState::Error => 1.9,
                    WispState::Done => 2.2,
                }
            };
            wisp.phase = (wisp.phase + wisp.speed * speed_scale * dt) % TAU;
            let (tx, ty) = match wisp.state {
                WispState::Sleeping => {
                    let slot = (idx as f64) - (total_wisps.saturating_sub(1) as f64) * 0.5;
                    (
                        core_x + slot * 16.0 - self.facing * 24.0,
                        (self.y - 6.0).min(floor - 4.0) + (wisp.phase).sin() * 1.6,
                    )
                }
                WispState::Done => {
                    wisp.merge_progress = (wisp.merge_progress + dt_ms / 850.0).min(1.0);
                    let shrink = 1.0 - wisp.merge_progress;
                    (
                        core_x + wisp.phase.cos() * wisp.orbit_rx * shrink,
                        core_y + wisp.phase.sin() * wisp.orbit_ry * shrink,
                    )
                }
                WispState::Running | WispState::Error => {
                    let jitter = if wisp.state == WispState::Error && !reduced {
                        (self.clock_ms * 0.03 + idx as f64).sin() * 3.5
                    } else {
                        0.0
                    };
                    (
                        core_x + wisp.phase.cos() * wisp.orbit_rx + jitter,
                        core_y + wisp.phase.sin() * wisp.orbit_ry - 8.0,
                    )
                }
            };
            let pull = (7.5 * dt).min(1.0);
            wisp.x += (tx - wisp.x) * pull;
            wisp.y += (ty - wisp.y) * pull;
            if wisp.state == WispState::Done && wisp.merge_progress >= 1.0 {
                self.wisps.swap_remove(idx);
            } else {
                idx += 1;
            }
        }
    }

    fn spawn_board_packets(&mut self) {
        if self.config.reduce_motion {
            return;
        }
        let core_x = self.x;
        let core_y = self.y - 22.0;
        let count = if self.wisps.len() >= 2 { 2 } else { 1 };
        for n in 0..count {
            if self.packets.len() >= MAX_PACKETS {
                self.packets.remove(0);
            }
            let (sx, sy, ex, ey) = if self.wisps.len() >= 2 {
                let a = (self.next_u64() as usize) % self.wisps.len();
                let b = (a + 1 + n) % self.wisps.len();
                (self.wisps[a].x, self.wisps[a].y, self.wisps[b].x, self.wisps[b].y)
            } else if let Some(w) = self.wisps.first() {
                (core_x, core_y, w.x, w.y)
            } else {
                let angle = self.next_unit() * TAU;
                (core_x, core_y, core_x + angle.cos() * 44.0, core_y + angle.sin() * 26.0)
            };
            let ctrl_x = (sx + ex) * 0.5 + (self.next_unit() - 0.5) * 28.0;
            let ctrl_y = sy.min(ey) - 22.0 - self.next_unit() * 18.0;
            self.packets.push(BoardPacket {
                start_x: sx,
                start_y: sy,
                ctrl_x,
                ctrl_y,
                end_x: ex,
                end_y: ey,
                age_ms: 0.0,
                life_ms: PACKET_LIFE_MS,
            });
        }
    }

    fn update_packets(&mut self, dt_ms: f64) {
        let mut idx = 0usize;
        while idx < self.packets.len() {
            self.packets[idx].age_ms += dt_ms;
            if self.packets[idx].age_ms >= self.packets[idx].life_ms {
                self.packets.swap_remove(idx);
            } else {
                idx += 1;
            }
        }
    }

    fn deposit_pawprint(&mut self) {
        if self.config.reduce_motion || self.config.focus_mode == FocusMode::Hidden {
            return;
        }
        let left = self.next_paw_left;
        let lateral = if left { -2.4 } else { 2.4 };
        self.next_paw_left = !left;
        let tilt = if left { -0.14 } else { 0.14 };
        let angle = if self.facing >= 0.0 {
            tilt
        } else {
            std::f64::consts::PI - tilt
        };
        self.pawprints[self.pawprint_head] = PawprintSlot {
            x: self.x,
            y: self.y + lateral * 0.65,
            angle,
            remaining_ms: PAWPRINT_LIFE_MS,
        };
        self.pawprint_head = (self.pawprint_head + 1) % MAX_PAWPRINTS;
    }

    fn update_pawprints(&mut self, dt_ms: f64) {
        for slot in &mut self.pawprints {
            if slot.remaining_ms > 0.0 {
                slot.remaining_ms = (slot.remaining_ms - dt_ms).max(0.0);
            }
        }
    }

    fn clear_pawprints(&mut self) {
        for slot in &mut self.pawprints {
            slot.remaining_ms = 0.0;
        }
    }

    fn reconcile_perch(&mut self) {
        let Some(ref perched_id) = self.perched_id else {
            return;
        };
        if let Some(lm) = self.landmarks.iter().find(|l| &l.id == perched_id) {
            let left = lm.x + 12.0;
            let right = lm.x + lm.width - 12.0;
            if right >= left {
                self.x = self.x.clamp(left, right);
                self.y = lm.y;
                return;
            }
        }
        self.perched_id = None;
    }

    fn refresh_aura_from_state(&mut self) {
        let (kind, intensity) = if self.mood == Mood::Alert {
            (AuraKind::Alert, 0.92)
        } else if self.mood == Mood::Grumpy || self.wisps.iter().any(|w| w.state == WispState::Error) {
            (AuraKind::Storm, 0.82)
        } else if self.mood == Mood::Proud || self.pose == Pose::Celebrate {
            (AuraKind::Celebrate, 0.95)
        } else if self.mood == Mood::Sleepy || self.pose == Pose::Nap {
            (AuraKind::Night, 0.42)
        } else if self.has_running_wisps() || self.mood == Mood::Focused || self.target_morph > 0.3 {
            (AuraKind::Focus, 0.68)
        } else {
            (AuraKind::None, 0.14)
        };
        self.aura_kind = kind;
        self.target_aura_intensity = intensity;
    }

    fn set_mood(&mut self, mood: Mood, decay_ms: f64) {
        self.mood = mood;
        self.mood_decay_ms = decay_ms.max(1000.0);
        self.refresh_aura_from_state();
    }

    fn has_running_wisps(&self) -> bool {
        self.wisps.iter().any(|w| w.state == WispState::Running)
    }

    fn find_landmark_by_kind(&self, kind: &str) -> Option<Landmark> {
        self.landmarks
            .iter()
            .find(|lm| lm.kind.eq_ignore_ascii_case(kind) || lm.id.eq_ignore_ascii_case(kind))
            .cloned()
    }

    fn point_in_avoid_zone(&self, x: f64, y: f64) -> bool {
        self.avoid_zones.iter().any(|z| {
            x >= z.x && x <= z.x + z.width && y >= z.y && y <= z.y + z.height
        })
    }

    fn is_grounded(&self) -> bool {
        self.perched_id.is_some() || (self.vy == 0.0 && (self.y - self.floor_y()).abs() <= 1.0)
    }

    fn floor_y(&self) -> f64 {
        floor_y_for(&self.config)
    }

    fn min_y(&self) -> f64 {
        self.config.safe_top + PET_HEIGHT + 8.0
    }

    fn clamp_to_bounds(&mut self) {
        let min_x = EDGE_MARGIN_X + PET_HALF_W;
        let max_x = (self.config.viewport_width - EDGE_MARGIN_X - PET_HALF_W).max(min_x);
        let min_y = self.min_y();
        let max_y = self.floor_y().max(min_y);
        if self.x < min_x {
            self.x = min_x;
            self.vx = self.vx.abs() * 0.4;
            self.facing = 1.0;
        } else if self.x > max_x {
            self.x = max_x;
            self.vx = -self.vx.abs() * 0.4;
            self.facing = -1.0;
        }
        self.y = self.y.clamp(min_y, max_y);
    }

    fn reset_tail_at(&mut self, x: f64, y: f64) {
        let (lx, ly) = tail_root_local(self.pose);
        self.tail_root_off_x = self.facing * lx;
        self.tail_root_off_y = ly;
        let root_x = x + self.tail_root_off_x;
        let root_y = y + self.tail_root_off_y;
        self.tail[0] = TailNode {
            x: root_x,
            y: root_y,
            prev_x: root_x,
            prev_y: root_y,
        };
        for i in 1..TAIL_SEGMENTS {
            let frac = i as f64 / (TAIL_SEGMENTS - 1) as f64;
            let (rest_x, rest_y) = tail_rest_offset(self.pose, self.mood, frac, 0.0);
            let p1x = self.tail[i - 1].x;
            let p1y = self.tail[i - 1].y;
            let (ox, oy) = project_tail_offset(
                root_x + self.facing * rest_x - p1x,
                root_y + rest_y - p1y,
                self.facing,
            );
            let nx = p1x + ox;
            let ny = p1y + oy;
            self.tail[i] = TailNode {
                x: nx,
                y: ny,
                prev_x: nx,
                prev_y: ny,
            };
        }
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.rng;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.rng = x;
        x
    }

    fn next_unit(&mut self) -> f64 {
        ((self.next_u64() >> 11) as f64) / ((1u64 << 53) as f64)
    }

    fn snapshot(&self) -> FrameSnapshot {
        let tail_points = self
            .tail
            .iter()
            .map(|n| Point2D { x: n.x, y: n.y })
            .collect();
        let wisps = self
            .wisps
            .iter()
            .map(|w| WispFrame {
                id: w.id.clone(),
                workspace: w.workspace,
                state: w.state,
                x: w.x,
                y: w.y,
                phase: w.phase,
                sleeping: w.state == WispState::Sleeping,
            })
            .collect();
        let packets = self
            .packets
            .iter()
            .map(|p| {
                let t = (p.age_ms / p.life_ms).clamp(0.0, 1.0);
                let inv = 1.0 - t;
                let x = inv * inv * p.start_x + 2.0 * inv * t * p.ctrl_x + t * t * p.end_x;
                let y = inv * inv * p.start_y + 2.0 * inv * t * p.ctrl_y + t * t * p.end_y;
                let alpha = (t * std::f64::consts::PI).sin().clamp(0.0, 1.0);
                PacketFrame { x, y, alpha }
            })
            .collect();
        let pawprints = self
            .pawprints
            .iter()
            .filter(|p| p.remaining_ms > 0.0)
            .map(|p| PawprintFrame {
                x: p.x,
                y: p.y,
                angle: p.angle,
                alpha: (p.remaining_ms / PAWPRINT_LIFE_MS).clamp(0.0, 1.0) * 0.28,
            })
            .collect();
        FrameSnapshot {
            x: self.x,
            y: self.y,
            vx: self.vx,
            vy: self.vy,
            ax: self.ax,
            ay: self.ay,
            grounded: self.grounded_state(),
            landing_impact: self.landing_impact,
            tail_tip_curl: self.tail_tip_curl,
            facing: self.facing,
            pose: self.pose,
            mood: self.mood,
            morph: self.morph,
            ear_angle_l: self.ear_angle_l,
            ear_angle_r: self.ear_angle_r,
            eye_offset_x: self.eye_offset_x,
            eye_offset_y: self.eye_offset_y,
            tail_points,
            wisps,
            packets,
            pawprints,
            aura_intensity: self.aura_intensity,
            aura_kind: self.aura_kind,
            perched_id: self.perched_id.clone(),
            toy: self.toy.map(|t| ToyFrame {
                kind: t.kind,
                x: t.x,
                y: t.y,
                vx: t.vx,
                vy: t.vy,
                radius: t.radius,
                ttl_ms: t.ttl_ms.max(0.0),
            }),
        }
    }
}

fn floor_y_for(config: &SimConfig) -> f64 {
    let bottom_pad = if config.is_mobile { 12.0 } else { 10.0 };
    (config.viewport_height - config.safe_bottom - config.keyboard_height - bottom_pad)
        .max(config.safe_top + PET_HEIGHT + 8.0)
}

fn finite_or(value: f64, fallback: f64) -> f64 {
    if value.is_finite() { value } else { fallback }
}

fn tail_root_local(pose: Pose) -> (f64, f64) {
    match pose {
        Pose::Idle | Pose::Perch => (-8.5, -8.5),
        Pose::Walk => (-11.0, -18.0),
        Pose::Run => (-12.8, -18.4),
        Pose::Hop => (-11.0, -15.4),
        Pose::Fall => (-11.0, -20.5),
        Pose::Stretch => (-10.8, -22.8),
        Pose::Nap => (-9.5, -6.5),
        Pose::Bristle => (-10.8, -21.5),
        Pose::Celebrate => (-8.5, -10.5),
        Pose::Dragged => (-4.2, -9.5),
        Pose::Peek => (-10.5, -12.8),
        Pose::Orb => (-7.5, -16.0),
    }
}

fn tail_rest_offset(pose: Pose, mood: Mood, frac: f64, vx: f64) -> (f64, f64) {
    let pi = std::f64::consts::PI;
    match pose {
        Pose::Walk => {
            // Sweeping feline S-arc sized to match the 28px Verlet chain without accordion buckling.
            let lx = -18.5 * frac - 2.4 * (frac * pi).sin() + 4.8 * frac * frac * frac;
            let ly = -23.5 * frac - 2.0 * (frac * pi).sin();
            (lx, ly)
        }
        Pose::Run => {
            let lx = -27.5 * frac;
            let ly = -5.5 * frac + (frac * pi).sin() * 2.4;
            (lx, ly)
        }
        Pose::Nap => {
            let lx = -7.2 * (frac * pi).sin() + 22.0 * frac * frac;
            let ly = 3.8 * (frac * pi * 0.72).sin() + 1.8 * frac;
            (lx, ly)
        }
        Pose::Stretch => {
            let lx = -11.5 * frac + 4.4 * frac * frac;
            let ly = -26.2 * frac;
            (lx, ly)
        }
        Pose::Bristle => {
            let lx = -5.4 * (frac * pi).sin() - 3.6 * frac;
            let ly = -27.0 * frac;
            (lx, ly)
        }
        Pose::Hop => (-25.0 * frac, -8.5 * frac + 3.5 * (frac * pi).sin()),
        Pose::Fall => (-22.5 * frac, -16.5 * frac),
        Pose::Dragged => {
            let drag = (-vx * 0.018).clamp(-7.5, 7.5);
            (-5.0 * (frac * pi).sin() + drag * frac, 26.8 * frac)
        }
        Pose::Celebrate => (-12.5 * frac + 5.5 * frac * frac, -26.2 * frac),
        Pose::Peek => (-21.5 * frac, -17.5 * frac * frac),
        Pose::Idle | Pose::Perch | Pose::Orb => {
            if mood == Mood::Sleepy {
                let lx = -25.0 * frac + 2.5 * frac * frac;
                let ly = -10.8 * frac - 2.8 * (frac * pi).sin();
                (lx, ly)
            } else {
                let lx = -16.8 * frac - 3.4 * (frac * pi).sin() + 4.8 * frac * frac;
                let ly = -23.8 * frac - 1.8 * (frac * pi).sin();
                (lx, ly)
            }
        }
    }
}

fn damping_pow(base: f64, dt: f64) -> f64 {
    base.powf((dt * 60.0).clamp(0.0, 4.0))
}

fn lerp(a: f64, b: f64, t: f64) -> f64 {
    a + (b - a) * t
}

fn project_tail_offset(dx: f64, dy: f64, facing: f64) -> (f64, f64) {
    let mut dx = dx;
    let mut dy = dy;
    let mut dist = (dx * dx + dy * dy).sqrt();
    if !dist.is_finite() || dist < 1.0e-5 {
        dx = -facing;
        dy = -0.35;
        dist = (dx * dx + dy * dy).sqrt();
    }
    let scale = TAIL_SEG_LEN / dist;
    (dx * scale, dy * scale)
}

fn clamp_segment_bend(
    prev_dx: f64,
    prev_dy: f64,
    dx: f64,
    dy: f64,
    cos_max: f64,
    sin_max: f64,
) -> (f64, f64) {
    let prev_len = (prev_dx * prev_dx + prev_dy * prev_dy).sqrt();
    let curr_len = (dx * dx + dy * dy).sqrt();
    if !prev_len.is_finite() || !curr_len.is_finite() || prev_len < 1.0e-5 || curr_len < 1.0e-5 {
        return (dx, dy);
    }
    let dot = prev_dx * dx + prev_dy * dy;
    if dot >= prev_len * curr_len * cos_max {
        return (dx, dy);
    }
    let cross = prev_dx * dy - prev_dy * dx;
    let sin_a = if cross.is_sign_negative() { -sin_max } else { sin_max };
    let scale = curr_len / prev_len;
    let rx = (prev_dx * cos_max - prev_dy * sin_a) * scale;
    let ry = (prev_dx * sin_a + prev_dy * cos_max) * scale;
    (rx, ry)
}
