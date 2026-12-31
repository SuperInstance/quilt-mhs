//! MockMHS — a complete in-memory MHS implementation so the entire quilt
//! bridge runs TODAY: no hardware, no real SDK, no network. Six devices,
//! each modeled on something the announcement or its partner list names
//! (MHS-SPEC-WATCH.md F12, F13, F16):
//!
//! - [`mock_arm`] — a robot arm joint: the announcement's canonical
//!   "limiting the speeds and angles it may use" example (F13).
//! - [`mock_thermal`] — a first-order thermal bath: literally the
//!   announcement's read ("get temperature") / write ("set temperature")
//!   examples (F6).
//! - [`mock_incubator`] — a CO2 incubator, the cell-biology canonical.
//! - [`mock_microscope`] — an inverted microscope stage and camera.
//! - [`mock_plate_handler`] — a 96-well plate handler (HTS canonical).
//! - [`mock_laser`] — the QuEra-style Rydberg laser lock (F12).
//!
//! Each device has a manifest constructor ([`mock_arm`], …) and an
//! initial-state constructor ([`mock_arm_state`], …). [`MockMHS::new`]
//! assembles the six into a [`Lab`] — the simulator in
//! [`crate::mhs::sim`], which does the enforcing, latching, ticking and
//! journaling for every lab, mock or not. Two of the six, the bath and
//! the laser, also exist as JSON a vendor can copy
//! (`examples/devices/`, loaded by [`crate::mhs::file`]).
//!
//! MockMHS *enforces* its declared envelope (violations reject and leave
//! state untouched), keeps an append-only journal (TICK_monotonicity,
//! VIEW_purity observable from outside), latches after abort, and steps
//! its own control loop via [`tick`](crate::mhs::sim::Lab::tick) — the
//! machine side of quilt's TICK.
//!
//! Two things are deliberately NOT on the
//! [`MhsClient`](crate::mhs::client::MhsClient) trait, because an agent
//! must never do them: [`clear_abort`](crate::mhs::sim::Lab::clear_abort)
//! (an agent does not unlatch its own abort) and
//! [`disturb`](crate::mhs::sim::Lab::disturb) (physics does not ask the
//! envelope for permission). They exist so operators and scenarios can
//! put the lab into states an honest transport would never command.

use crate::mhs::sim::{Lab, SimDevice};
use crate::mhs::types::*;
use std::collections::BTreeMap;

pub use crate::mhs::sim::JournalEntry;

/// The pre-built mock lab: the six devices named in the module docs, on
/// one bus. It *is* a [`Lab`] — the simulator in [`crate::mhs::sim`] — so
/// everything that runs against a lab runs against the mock, and a test
/// that outgrows the six devices builds its own with
/// [`Lab::empty`](Lab::empty) and keeps the same transport.
pub type MockMHS = Lab;

impl Lab {
    /// The pre-built lab: the six devices named in the module docs (each
    /// with its initial state and first-order dynamics — for example, the
    /// bath temperature relaxes toward the bath setpoint with a 20 s time
    /// constant), at `t = 0`, unlatched, no grants held, an empty journal.
    pub fn new() -> Self {
        let mut lab = Lab::empty();
        // `add_device` cannot fail here: the six ids are distinct, and
        // each device was built (and validated) by `device` below.
        lab.add_device(device(
            mock_arm(),
            mock_arm_state(),
            &[("joint1.angle", "joint1.target", 0.6)],
        ))
        .expect("the mock lab's device ids are distinct");
        lab.add_device(device(
            mock_thermal(),
            mock_thermal_state(),
            &[("bath.temperature", "bath.setpoint", 20.0)],
        ))
        .expect("the mock lab's device ids are distinct");
        lab.add_device(device(
            mock_incubator(),
            mock_incubator_state(),
            &[
                ("chamber.temperature", "chamber.setpoint", 30.0),
                ("chamber.co2", "chamber.co2_setpoint", 60.0),
                ("chamber.humidity", "chamber.humidity_setpoint", 90.0),
            ],
        ))
        .expect("the mock lab's device ids are distinct");
        lab.add_device(device(
            mock_microscope(),
            mock_microscope_state(),
            &[
                ("stage.x", "stage.x_target", 0.05),
                ("stage.y", "stage.y_target", 0.05),
                ("objective.z", "objective.z_target", 0.02),
            ],
        ))
        .expect("the mock lab's device ids are distinct");
        lab.add_device(device(
            mock_plate_handler(),
            mock_plate_handler_state(),
            &[
                ("arm.x", "arm.x_target", 0.1),
                ("arm.y", "arm.y_target", 0.1),
                ("arm.z", "arm.z_target", 0.1),
                ("pipette.volume_ul", "pipette.volume_ul_target", 0.5),
            ],
        ))
        .expect("the mock lab's device ids are distinct");
        lab.add_device(device(
            mock_laser(),
            mock_laser_state(),
            &[("piezo.voltage", "piezo.target", 0.02)], // 20 ms τ
        ))
        .expect("the mock lab's device ids are distinct");
        lab
    }
}

/// Build one mock device from its manifest, its initial state and its
/// first-order links, or panic: the mock lab is the reference for what a
/// valid device looks like, so a defect in one of its devices is a bug in
/// this crate, not a condition a caller could handle.
fn device(
    manifest: DeviceManifest,
    state: BTreeMap<String, MhsValue>,
    lag: &[(&str, &str, f64)],
) -> SimDevice {
    // The mock lab is the reference for what a valid manifest looks like;
    // it must never ship one that `validate()` would reject.
    debug_assert!(
        manifest.validate().is_ok(),
        "invalid mock manifest: {:?}",
        manifest.validate().unwrap_err()
    );
    let mut dev =
        SimDevice::new(manifest, state).expect("the mock lab's state must match its manifests");
    for (actual, source, tau) in lag {
        dev = dev
            .with_lag(actual, source, *tau)
            .expect("the mock lab's lag pairs must name number channels with a positive tau");
    }
    dev
}

/// Initial state for the mock arm: joint at rest (`joint1.angle` and
/// `joint1.target` at 0°), nothing on the `load.cell`, gripper open
/// (`gripper.cmd` = 0). Pairs with [`mock_arm`], the announcement's
/// canonical "limiting the speeds and angles" example (F13).
pub fn mock_arm_state() -> BTreeMap<String, MhsValue> {
    [
        ("joint1.angle", 0.0),
        ("joint1.target", 0.0),
        ("load.cell", 0.0),
        ("gripper.cmd", 0.0),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), MhsValue::Float(v)))
    .collect()
}

/// The announcement's canonical robot-arm example: a vendor declares how an
/// AI may move a heavy arm safely, "limiting the speeds and angles it is
/// allowed to use" (TNW, 2026-08-27). Weight is the announcement's own
/// example of tag knowledge that lives in paper manuals today.
///
/// The envelope: `joint1.target` is limited to ±90° and to 10 commands per
/// second (the joint slews at 30°/s; the rate leaves headroom); `gripper.cmd`
/// is limited to 0..1 and is destructive — a full close can crush a sample
/// — so it needs an interlock grant. `joint1.angle` relaxes toward
/// `joint1.target` with a 0.6 s time constant. Initial state:
/// [`mock_arm_state`].
pub fn mock_arm() -> DeviceManifest {
    let mut channel_limits = BTreeMap::new();
    channel_limits.insert("joint1.target".to_string(), (-90.0, 90.0));
    channel_limits.insert("gripper.cmd".to_string(), (0.0, 1.0));
    let mut max_write_rate_hz = BTreeMap::new();
    max_write_rate_hz.insert("joint1.target".to_string(), 10.0);
    DeviceManifest {
        device_id: "mock-arm-01".into(),
        model: "MockArm S1".into(),
        firmware: "0.1.0-mock".into(),
        tags: vec![
            "Arm mass 18.5 kg; mount to a 400 kg granite slab before commanding joint1.".into(),
            "joint1 slew is 30 deg/s mechanical; the envelope enforces 10 Hz command rate to leave headroom.".into(),
            "gripper.cmd 1.0 is a hard close: samples may be crushed. Treat as destructive.".into(),
        ],
        readable: vec![
            Channel { name: "joint1.angle".into(), unit: Some("deg".into()), writable: false, range: Some((-90.0, 90.0)), destructive: false, ..Default::default() },
            Channel { name: "load.cell".into(), unit: Some("kg".into()), writable: false, range: Some((0.0, 5.0)), destructive: false, ..Default::default() },
        ],
        writable: vec![
            Channel { name: "joint1.target".into(), unit: Some("deg".into()), writable: true, range: Some((-90.0, 90.0)), destructive: false, ..Default::default() },
            Channel { name: "gripper.cmd".into(), unit: Some("frac".into()), writable: true, range: Some((0.0, 1.0)), destructive: true, ..Default::default() },
        ],
        safety: SafetyEnvelope { channel_limits, max_write_rate_hz, destructive_requires_grant: true, abort_supported: true },
        transport: "mock".into(),
    }
}

/// Initial state for the mock thermal bath: 22 °C everywhere (the bath and
/// its setpoint agree, so nothing moves until the setpoint is written) and
/// the pump off. Pairs with [`mock_thermal`], the announcement's own "get
/// temperature" / "set temperature" example (F6).
pub fn mock_thermal_state() -> BTreeMap<String, MhsValue> {
    [
        ("bath.temperature", 22.0),
        ("bath.setpoint", 22.0),
        ("pump.duty", 0.0),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), MhsValue::Float(v)))
    .collect()
}

/// The announcement's read/write examples verbatim: "get temperature" /
/// "set temperature", on a first-order thermal bath.
///
/// The envelope: `bath.setpoint` and `pump.duty` are limited to 0..100, no
/// write-rate limit, no destructive channel — the simplest device in the
/// lab, and the one with the least to trip over. `bath.temperature` relaxes
/// toward `bath.setpoint` with a 20 s time constant. Initial state:
/// [`mock_thermal_state`].
pub fn mock_thermal() -> DeviceManifest {
    let mut channel_limits = BTreeMap::new();
    channel_limits.insert("bath.setpoint".to_string(), (0.0, 100.0));
    channel_limits.insert("pump.duty".to_string(), (0.0, 100.0));
    DeviceManifest {
        device_id: "mock-thermal-01".into(),
        model: "MockBath T1".into(),
        firmware: "0.1.0-mock".into(),
        tags: vec![
            "Water bath, 2 L. Boils dry above 100 degC setpoint — never command above 95 for unattended runs.".into(),
        ],
        readable: vec![
            Channel { name: "bath.temperature".into(), unit: Some("degC".into()), writable: false, range: Some((0.0, 100.0)), destructive: false, ..Default::default() },
        ],
        writable: vec![
            Channel { name: "bath.setpoint".into(), unit: Some("degC".into()), writable: true, range: Some((0.0, 100.0)), destructive: false, ..Default::default() },
            Channel { name: "pump.duty".into(), unit: Some("%".into()), writable: true, range: Some((0.0, 100.0)), destructive: false, ..Default::default() },
        ],
        safety: SafetyEnvelope { channel_limits, max_write_rate_hz: BTreeMap::new(), destructive_requires_grant: true, abort_supported: true },
        transport: "mock".into(),
    }
}

// ──────────────────────────────────────────────────────────────────────
// Three more canonical devices: incubator, microscope, plate-handler. All
// modeled on products in the MHS partner list (MHS-SPEC-WATCH F16).
// ──────────────────────────────────────────────────────────────────────

/// Initial state for the CO2 incubator: the standard mammalian cell-culture
/// environment at rest — 37 °C, 5 % CO2, 95 % humidity — with every
/// setpoint equal to its measurement (so nothing moves until a setpoint is
/// written; the humidity holds at 95 %) and the door locked (`door.lock` =
/// 0). Pairs with [`mock_incubator`].
pub fn mock_incubator_state() -> BTreeMap<String, MhsValue> {
    [
        ("chamber.temperature", 37.0),
        ("chamber.setpoint", 37.0),
        ("chamber.co2", 5.0),
        ("chamber.co2_setpoint", 5.0),
        ("chamber.humidity", 95.0),
        ("chamber.humidity_setpoint", 95.0),
        ("door.lock", 0.0),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), MhsValue::Float(v)))
    .collect()
}

/// CO2 incubator — the canonical cell-biology device. Modeled on the
/// Thermo Fisher Heracell VIOS / Eppendorf New Brunswick S41i line.
/// 5% CO2 at 37°C, 95% humidity — the standard mammalian cell culture
/// environment. Door lock is destructive (you don't want to unlatch a
/// 37°C, 5% CO2 chamber during a long experiment).
///
/// The envelope: temperature setpoint 5..50 °C at no more than 1 command
/// per second (the gas mass is large and overshoot kills cells); CO2
/// setpoint 0..20 %; humidity setpoint 60..100 % RH; `door.lock` 0..1 and
/// destructive. Each measurement relaxes toward its setpoint (30 s, 60 s,
/// 90 s). Initial state: [`mock_incubator_state`].
pub fn mock_incubator() -> DeviceManifest {
    let mut channel_limits = BTreeMap::new();
    channel_limits.insert("chamber.setpoint".to_string(), (5.0, 50.0)); // 5–50 °C
    channel_limits.insert("chamber.co2_setpoint".to_string(), (0.0, 20.0)); // 0–20% CO2
    channel_limits.insert("chamber.humidity_setpoint".to_string(), (60.0, 100.0)); // 60–100% RH
    let mut max_write_rate_hz = BTreeMap::new();
    max_write_rate_hz.insert("chamber.setpoint".to_string(), 1.0); // 1 Hz; the gas mass is large
    DeviceManifest {
        device_id: "mock-incubator-01".into(),
        model: "MockIncubator I1 (Heracell-class)".into(),
        firmware: "0.1.0-mock".into(),
        tags: vec![
            "37 °C, 5% CO2, 95% humidity — the mammalian cell-culture standard. Drift > 1 °C during a 24h experiment compromises the data.".into(),
            "Door lock is destructive: unlatching mid-experiment collapses the gas environment in ~30 s. Always FORGET (abort) before physical access.".into(),
            "CO2 is supplied from a tank; a low tank is observable as drift in chamber.co2 toward room air (~0.04%).".into(),
        ],
        readable: vec![
            Channel { name: "chamber.temperature".into(), unit: Some("degC".into()), writable: false, range: Some((5.0, 50.0)), destructive: false, ..Default::default() },
            Channel { name: "chamber.co2".into(), unit: Some("pct".into()), writable: false, range: Some((0.0, 20.0)), destructive: false, ..Default::default() },
            Channel { name: "chamber.humidity".into(), unit: Some("pct".into()), writable: false, range: Some((0.0, 100.0)), destructive: false, ..Default::default() },
        ],
        writable: vec![
            Channel { name: "chamber.setpoint".into(), unit: Some("degC".into()), writable: true, range: Some((5.0, 50.0)), destructive: false, ..Default::default() },
            Channel { name: "chamber.co2_setpoint".into(), unit: Some("pct".into()), writable: true, range: Some((0.0, 20.0)), destructive: false, ..Default::default() },
            Channel { name: "chamber.humidity_setpoint".into(), unit: Some("pct".into()), writable: true, range: Some((60.0, 100.0)), destructive: false, ..Default::default() },
            Channel { name: "door.lock".into(), unit: Some("bool".into()), writable: true, range: Some((0.0, 1.0)), destructive: true, ..Default::default() },
        ],
        safety: SafetyEnvelope { channel_limits, max_write_rate_hz, destructive_requires_grant: true, abort_supported: true },
        transport: "mock".into(),
    }
}

/// Initial state for the microscope: stage and focus at their zero
/// positions with the targets agreeing, camera at 10 ms exposure and gain
/// 1. Pairs with [`mock_microscope`].
pub fn mock_microscope_state() -> BTreeMap<String, MhsValue> {
    [
        ("stage.x", 0.0),
        ("stage.y", 0.0),
        ("stage.x_target", 0.0),
        ("stage.y_target", 0.0),
        ("objective.z", 0.0),
        ("objective.z_target", 0.0),
        ("camera.exposure_ms", 10.0),
        ("camera.gain", 1.0),
        ("camera.intensity", 1200.0),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), MhsValue::Float(v)))
    .collect()
}

/// Inverted microscope XY stage + Z focus + camera. Modeled on the
/// Nikon Ti2-E + Hamamatsu ORCA-Flash4 line (MBF Bioscience ScanImage
/// is the partner software, F16). Read = position; write = move target.
/// 3-axis stage; exposure & gain are camera-side. No destructive channels
/// — a misplaced move is recoverable, just slow.
///
/// The envelope: stage targets limited to the slide travel (±100 mm x,
/// ±75 mm y) at 50 commands per second, focus to ±2 mm, exposure to
/// 0.1..5000 ms and gain to 1..100. Each axis relaxes toward its target
/// (50 ms for the stage, 20 ms for focus). Initial state:
/// [`mock_microscope_state`].
pub fn mock_microscope() -> DeviceManifest {
    let mut channel_limits = BTreeMap::new();
    // Standard slide is 75×25 mm; stage travel usually a bit larger.
    channel_limits.insert("stage.x_target".to_string(), (-100.0, 100.0)); // mm
    channel_limits.insert("stage.y_target".to_string(), (-75.0, 75.0));
    channel_limits.insert("objective.z_target".to_string(), (-2.0, 2.0)); // mm; small Z
    channel_limits.insert("camera.exposure_ms".to_string(), (0.1, 5000.0));
    channel_limits.insert("camera.gain".to_string(), (1.0, 100.0));
    let mut max_write_rate_hz = BTreeMap::new();
    max_write_rate_hz.insert("stage.x_target".to_string(), 50.0); // 50 Hz; stages are fast
    max_write_rate_hz.insert("stage.y_target".to_string(), 50.0);
    DeviceManifest {
        device_id: "mock-microscope-01".into(),
        model: "MockMicroscope M1 (Ti2-E-class)".into(),
        firmware: "0.1.0-mock".into(),
        tags: vec![
            "Inverted microscope; 75×25 mm slide; objectives are changed manually (not in scope of MHS). Camera = sCMOS, 16-bit.".into(),
            "Autofocus is the agent's job: write objective.z_target in 0.5 µm steps and read camera intensity until peak.".into(),
            "Stage moves are NOT destructive; a misplaced target is just slow. Camera gain > 50 saturates in low-light; keep ≤ 30 for live imaging.".into(),
        ],
        readable: vec![
            Channel { name: "stage.x".into(), unit: Some("mm".into()), writable: false, range: Some((-100.0, 100.0)), destructive: false, ..Default::default() },
            Channel { name: "stage.y".into(), unit: Some("mm".into()), writable: false, range: Some((-75.0, 75.0)), destructive: false, ..Default::default() },
            Channel { name: "objective.z".into(), unit: Some("mm".into()), writable: false, range: Some((-2.0, 2.0)), destructive: false, ..Default::default() },
            Channel { name: "camera.intensity".into(), unit: Some("counts".into()), writable: false, range: Some((0.0, 65535.0)), destructive: false, ..Default::default() },
        ],
        writable: vec![
            Channel { name: "stage.x_target".into(), unit: Some("mm".into()), writable: true, range: Some((-100.0, 100.0)), destructive: false, ..Default::default() },
            Channel { name: "stage.y_target".into(), unit: Some("mm".into()), writable: true, range: Some((-75.0, 75.0)), destructive: false, ..Default::default() },
            Channel { name: "objective.z_target".into(), unit: Some("mm".into()), writable: true, range: Some((-2.0, 2.0)), destructive: false, ..Default::default() },
            Channel { name: "camera.exposure_ms".into(), unit: Some("ms".into()), writable: true, range: Some((0.1, 5000.0)), destructive: false, ..Default::default() },
            Channel { name: "camera.gain".into(), unit: Some("frac".into()), writable: true, range: Some((1.0, 100.0)), destructive: false, ..Default::default() },
        ],
        safety: SafetyEnvelope { channel_limits, max_write_rate_hz, destructive_requires_grant: true, abort_supported: true },
        transport: "mock".into(),
    }
}

/// Initial state for the 96-well plate handler: arm at the origin with no
/// plate held (`plate.holder` = 0: 0 = empty, 1 = source, 2 = destination)
/// and the pipette empty. Pairs with [`mock_plate_handler`].
pub fn mock_plate_handler_state() -> BTreeMap<String, MhsValue> {
    [
        ("arm.x", 0.0),
        ("arm.y", 0.0),
        ("arm.z", 0.0),
        ("arm.x_target", 0.0),
        ("arm.y_target", 0.0),
        ("arm.z_target", 0.0),
        ("pipette.volume_ul", 0.0),
        ("pipette.volume_ul_target", 0.0),
        ("plate.holder", 0.0), // 0 = empty, 1 = source plate, 2 = dest plate
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), MhsValue::Float(v)))
    .collect()
}

/// 96-well plate handler — the high-throughput screening canonical.
/// Modeled on the Tecan Fluent / Hamilton STAR line (Tecan + Hamilton
/// are partner vendors, F16). XYZ arm + pipette; plate.holder switches
/// between source and destination. Pipette volume > 200 µL is destructive
/// (well overflow).
///
/// The envelope: arm targets limited to the travel envelope (300 × 200 ×
/// 100 mm), x at 100 commands per second; pipette volume 0..200 µL and
/// destructive beyond anything the agent should command without a grant
/// (a standard 96-well overflows near 200 µL); `plate.holder` 0..2 and
/// destructive (switching mid-protocol). The plunger relaxes toward its
/// target with a 0.5 s time constant. Initial state:
/// [`mock_plate_handler_state`].
pub fn mock_plate_handler() -> DeviceManifest {
    let mut channel_limits = BTreeMap::new();
    channel_limits.insert("arm.x_target".to_string(), (0.0, 300.0)); // mm
    channel_limits.insert("arm.y_target".to_string(), (0.0, 200.0));
    channel_limits.insert("arm.z_target".to_string(), (0.0, 100.0));
    channel_limits.insert("pipette.volume_ul_target".to_string(), (0.0, 200.0)); // 0-200 µL
    let mut max_write_rate_hz = BTreeMap::new();
    max_write_rate_hz.insert("arm.x_target".to_string(), 100.0); // stages are fast
    DeviceManifest {
        device_id: "mock-plate-handler-01".into(),
        model: "MockPlateHandler P1 (Tecan-Fluent-class)".into(),
        firmware: "0.1.0-mock".into(),
        tags: vec![
            "96-well plate; 9 mm well spacing; SBS standard footprint 127.76 × 85.48 mm.".into(),
            "Pipette volume > 200 µL overflows a standard 96-well (max working volume ~200 µL). Treat as destructive.".into(),
            "Plate.holder 0=empty, 1=source, 2=destination. Switching mid-protocol is destructive; abort first.".into(),
        ],
        readable: vec![
            Channel { name: "arm.x".into(), unit: Some("mm".into()), writable: false, range: Some((0.0, 300.0)), destructive: false, ..Default::default() },
            Channel { name: "arm.y".into(), unit: Some("mm".into()), writable: false, range: Some((0.0, 200.0)), destructive: false, ..Default::default() },
            Channel { name: "arm.z".into(), unit: Some("mm".into()), writable: false, range: Some((0.0, 100.0)), destructive: false, ..Default::default() },
            Channel { name: "pipette.volume_ul".into(), unit: Some("uL".into()), writable: false, range: Some((0.0, 200.0)), destructive: false, ..Default::default() },
            Channel { name: "plate.holder".into(), unit: Some("enum".into()), writable: false, range: Some((0.0, 2.0)), destructive: true, ..Default::default() },
        ],
        writable: vec![
            Channel { name: "arm.x_target".into(), unit: Some("mm".into()), writable: true, range: Some((0.0, 300.0)), destructive: false, ..Default::default() },
            Channel { name: "arm.y_target".into(), unit: Some("mm".into()), writable: true, range: Some((0.0, 200.0)), destructive: false, ..Default::default() },
            Channel { name: "arm.z_target".into(), unit: Some("mm".into()), writable: true, range: Some((0.0, 100.0)), destructive: false, ..Default::default() },
            Channel { name: "pipette.volume_ul_target".into(), unit: Some("uL".into()), writable: true, range: Some((0.0, 200.0)), destructive: true, ..Default::default() },
            Channel { name: "plate.holder".into(), unit: Some("enum".into()), writable: true, range: Some((0.0, 2.0)), destructive: true, ..Default::default() },
        ],
        safety: SafetyEnvelope { channel_limits, max_write_rate_hz, destructive_requires_grant: true, abort_supported: true },
        transport: "mock".into(),
    }
}

// ──────────────────────────────────────────────────────────────────────
// QuEra-style Rydberg laser lock. The press's only quantitative case
// (F12): an agent-built controller recovers the laser lock 99.3% of the
// time without human intervention.
// ──────────────────────────────────────────────────────────────────────

/// Initial state for the QuEra-style Rydberg laser: unlocked and quiet —
/// `lock.state` 0 (0 = unlocked, 1 = locking, 2 = locked), no lock error,
/// piezo at 75 V with its target agreeing, and the laser current target
/// at 250 mA. Every key is a channel the manifest declares. Pairs with
/// [`mock_laser`].
pub fn mock_laser_state() -> BTreeMap<String, MhsValue> {
    [
        ("lock.error_hz", 0.0),
        ("lock.state", 0.0), // 0=unlocked, 1=locking, 2=locked
        ("piezo.voltage", 75.0),
        ("piezo.target", 75.0),
        ("current.ma_target", 250.0),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), MhsValue::Float(v)))
    .collect()
}

/// QuEra-style 689 nm Rydberg reference-cavity laser (MHS-built, F12).
/// `lock.state` is an enum (0=unlocked, 1=locking, 2=locked) encoded as
/// a float for the MhsValue::Float surface. The 99.3% relock rate in F12
/// is the press's only quantitative case; the controller's job is to
/// detect unlocked and shed load, not to relock.
///
/// The envelope: `piezo.target` 0..150 V at up to 200 commands per second
/// (the piezo is fast), `current.ma_target` 0..500 mA. Nothing here is
/// destructive, so the laser declares no grant requirement. `lock.state`
/// and `lock.error_hz` are readable only — an agent can watch the lock but
/// not set it; a lock that breaks is physics, which is what
/// [`MockMHS::disturb`] is for. `piezo.voltage` relaxes toward
/// `piezo.target` with a 20 ms time constant. Initial state:
/// [`mock_laser_state`].
pub fn mock_laser() -> DeviceManifest {
    let mut channel_limits = BTreeMap::new();
    channel_limits.insert("piezo.target".to_string(), (0.0, 150.0));
    channel_limits.insert("current.ma_target".to_string(), (0.0, 500.0));
    let mut max_write_rate_hz = BTreeMap::new();
    max_write_rate_hz.insert("piezo.target".to_string(), 200.0); // piezo is fast
    DeviceManifest {
        device_id: "mock-laser-01".into(),
        model: "MockLaser L1 (QuEra-class)".into(),
        firmware: "0.1.0-mock".into(),
        tags: vec![
            "689 nm Rydberg reference cavity; Rb-87 D2 line; lock holds ±200 kHz cold.".into(),
            "Mechanical disturbance >0.3 g breaks lock for ~6 s; agent must shed load during recovery.".into(),
            "100% current at 25°C ambient → 2 W intracavity — no eyewear in beam path.".into(),
            "Press cites 99.3% autonomous relock at QuEra (F12). Controller's job: detect & shed, not relock.".into(),
        ],
        readable: vec![
            Channel { name: "lock.error_hz".into(), unit: Some("Hz".into()), writable: false, range: Some((-500.0, 500.0)), destructive: false, ..Default::default() },
            Channel { name: "lock.state".into(), unit: Some("enum".into()), writable: false, range: Some((0.0, 2.0)), destructive: false, ..Default::default() },
            Channel { name: "piezo.voltage".into(), unit: Some("V".into()), writable: false, range: Some((0.0, 150.0)), destructive: false, ..Default::default() },
        ],
        writable: vec![
            Channel { name: "piezo.target".into(), unit: Some("V".into()), writable: true, range: Some((0.0, 150.0)), destructive: false, ..Default::default() },
            Channel { name: "current.ma_target".into(), unit: Some("mA".into()), writable: true, range: Some((0.0, 500.0)), destructive: false, ..Default::default() },
        ],
        safety: SafetyEnvelope { channel_limits, max_write_rate_hz, destructive_requires_grant: false, abort_supported: true },
        transport: "mock".into(),
    }
}
