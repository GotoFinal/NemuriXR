// Tracking guard: keep the avatar lying as you fell asleep when the headset, a
// controller or a tracker slips, falls off or loses tracking overnight.
//
// When sleep mode starts NemuriXR waits a moment, plays a small sound, and
// records where every tracked device is for a minute: the slow movement of
// someone lying there, breathing. From then on each device is compared with
// its recording. One that stays too far from it (or turned too far, or
// untracked) for too long is given its recorded movement instead, played in a
// loop, while the others keep tracking. A fast movement of any device (you
// woke up, you are getting up) gives every device back at once; a device that
// then comes to rest away from its recording again is taken over again. A
// device that finds its way back into its range by itself is given back too.
//
// Only the game is shown the recording. Monado's compositor keeps following
// the real headset, so with the head played the picture stays where it is in
// the room (it does not stick to your face), and overlays keep the real head
// and hands, so a menu can still be pointed at.
//
// This module is the pure part: the steps of one sleep (`Guard`), fed with the
// devices' poses on every tick and answering with the poses to report in
// their place. The desktop engine reads the devices and overrides their poses
// through libmonado (`mnd_root_set_device_pose_override`, the NemuriXR Monado
// build's API 1.17).
//
// The limits (how far, how much turned) are per body part: head, hands, hips,
// legs. They can be measured instead of guessed: a calibration takes the pose
// you lie in, then watches how far you move while you shift around the way
// that should still count as lying there.
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::ops::RangeInclusive;

use serde::{Deserialize, Serialize};

use crate::config::{GuardLimit, GuardPosition, GuardRange, Lying, TrackerRole, TrackingGuardConfig};

/// Accepted delays between sleep mode starting and the sound, in seconds.
pub const START_DELAY_SECS: RangeInclusive<u32> = 0..=3600;
pub const DEFAULT_START_DELAY_SECS: u32 = 30;
/// Accepted delays between the sound and the recording, in seconds.
pub const SETTLE_SECS: RangeInclusive<u32> = 0..=60;
pub const DEFAULT_SETTLE_SECS: u32 = 5;
/// Accepted recording lengths, in seconds.
pub const RECORD_SECS: RangeInclusive<u32> = 10..=600;
pub const DEFAULT_RECORD_SECS: u32 = 60;
/// Accepted "away for this long" delays before a device is taken over, in seconds.
pub const HOLD_AFTER_SECS: RangeInclusive<u32> = 1..=600;
pub const DEFAULT_HOLD_AFTER_SECS: u32 = 10;
/// Accepted limits: how far from its recording a device may be (cm), and how
/// far turned (degrees).
pub const DISTANCE_CM: RangeInclusive<u32> = 1..=200;
pub const ANGLE_DEG: RangeInclusive<u32> = 1..=180;
/// Accepted speeds that count as "you are moving on purpose" (cm/s, degrees/s)
/// and how long a device has to keep one up (ms).
pub const RELEASE_SPEED_CM_S: RangeInclusive<u32> = 5..=500;
pub const DEFAULT_RELEASE_SPEED_CM_S: u32 = 50;
pub const RELEASE_TURN_DEG_S: RangeInclusive<u32> = 10..=720;
pub const DEFAULT_RELEASE_TURN_DEG_S: u32 = 120;
pub const RELEASE_AFTER_MS: RangeInclusive<u32> = 100..=3000;
pub const DEFAULT_RELEASE_AFTER_MS: u32 = 300;
/// Accepted volumes of the sounds, in percent.
pub const SOUND_VOLUME: RangeInclusive<u8> = 5..=100;
pub const DEFAULT_SOUND_VOLUME: u8 = 50;

/// Going from the device to its recording takes this long (seconds) ...
pub const BLEND_IN_SECS: f32 = 1.5;
/// ... and giving it back this long: you are moving, it should be yours fast.
pub const BLEND_OUT_SECS: f32 = 0.4;
/// A device that is played is given back once it has been within this share
/// of its limits for `RETURN_SECS`.
pub const RETURN_FRACTION: f32 = 0.8;
pub const RETURN_SECS: f64 = 2.0;
/// After a recording that caught no device, the next try (seconds, no sound).
pub const RETRY_SECS: f64 = 30.0;
/// Calibration: the pose you lie in is taken over this long (seconds), then
/// you move until you say stop.
pub const CALIBRATE_REFERENCE_SECS: f64 = 3.0;
/// What was measured in the last seconds before the stop isn't counted: that
/// is you reaching for the button.
pub const CALIBRATE_TRAIL_SECS: f64 = 4.0;
/// A calibration nobody stops ends by itself after this long (seconds), and
/// nothing of it is kept.
pub const CALIBRATE_MAX_SECS: f64 = 600.0;
/// A calibration made lying within this many degrees of a calibrated position
/// is that position again, further away it is a new one.
pub const SAME_POSITION_DEG: f32 = 30.0;
/// With a hip tracker, how you lie is told by the body this many times as
/// much as by the head: turning only the head doesn't make it another position.
pub const HIP_WEIGHT: f32 = 2.0;
/// Playspace offsets closer than this are the same: a recording whose
/// playspace stayed within them doesn't move it when played.
pub const SAME_STAGE_M: f32 = 0.001;
pub const SAME_STAGE_DEG: f32 = 0.05;
/// Monado hands back the offset set with only its rotation normalized. A
/// difference above this is someone else moving the playspace, however slowly.
const SET_STAGE_M: f32 = 1e-5;
const SET_STAGE_DEG: f32 = 1e-3;

/// Most calibrated positions kept, and the longest name.
pub const MAX_POSITIONS: usize = 16;
pub const MAX_POSITION_NAME: usize = 40;
/// The measured range is widened by this factor.
pub const CALIBRATE_MARGIN: f32 = 1.2;
/// A tracker with no role set is on the hips if it lies within this distance
/// (metres) of the headset, else on a leg.
pub const AUTO_HIPS_WITHIN_M: f32 = 0.95;

/// Where a device is: position in metres, orientation as a quaternion (x, y, z, w).
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub struct Pose {
    pub pos: [f32; 3],
    pub rot: [f32; 4],
}

impl Pose {
    pub const IDENTITY: Pose = Pose { pos: [0.0; 3], rot: [0.0, 0.0, 0.0, 1.0] };

    pub fn is_finite(&self) -> bool {
        self.pos.iter().chain(self.rot.iter()).all(|v| v.is_finite())
    }

    /// Distance to `other` in metres.
    pub fn distance(&self, other: &Pose) -> f32 {
        let d = [self.pos[0] - other.pos[0], self.pos[1] - other.pos[1], self.pos[2] - other.pos[2]];
        (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt()
    }

    /// Angle to `other` in degrees (0–180).
    pub fn angle_deg(&self, other: &Pose) -> f32 {
        // The rotation from one to the other, conj(a) * b. Its angle from the
        // sine and the cosine of the half angle: an arc cosine alone is off
        // by hundredths of a degree for orientations that are nearly the same.
        let (a, b) = (self.rot, other.rot);
        let v = [
            a[3] * b[0] - a[0] * b[3] - a[1] * b[2] + a[2] * b[1],
            a[3] * b[1] + a[0] * b[2] - a[1] * b[3] - a[2] * b[0],
            a[3] * b[2] - a[0] * b[1] + a[1] * b[0] - a[2] * b[3],
        ];
        let sin = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
        2.0 * sin.atan2(quat_dot(a, b).abs()).to_degrees()
    }

    /// `child` given relative to `self`, as a pose in the space `self` is in.
    pub fn then(&self, child: &Pose) -> Pose {
        let p = quat_rotate(self.rot, child.pos);
        Pose {
            pos: [self.pos[0] + p[0], self.pos[1] + p[1], self.pos[2] + p[2]],
            rot: quat_normalize(quat_mul(self.rot, child.rot)),
        }
    }

    pub fn inverse(&self) -> Pose {
        let rot = [-self.rot[0], -self.rot[1], -self.rot[2], self.rot[3]];
        let p = quat_rotate(rot, self.pos);
        Pose { pos: [-p[0], -p[1], -p[2]], rot }
    }

    /// The pose `t` of the way from `self` to `other` (0–1).
    pub fn lerp(&self, other: &Pose, t: f32) -> Pose {
        let t = t.clamp(0.0, 1.0);
        let pos = [
            self.pos[0] + (other.pos[0] - self.pos[0]) * t,
            self.pos[1] + (other.pos[1] - self.pos[1]) * t,
            self.pos[2] + (other.pos[2] - self.pos[2]) * t,
        ];
        Pose { pos, rot: slerp(self.rot, other.rot, t) }
    }
}

fn quat_dot(a: [f32; 4], b: [f32; 4]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3]
}

fn quat_mul(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [
        a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1],
        a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0],
        a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3],
        a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2],
    ]
}

fn quat_rotate(q: [f32; 4], v: [f32; 3]) -> [f32; 3] {
    let r = quat_mul(quat_mul(q, [v[0], v[1], v[2], 0.0]), [-q[0], -q[1], -q[2], q[3]]);
    [r[0], r[1], r[2]]
}

/// The turn around the up axis (+Y) that brings orientation `from` closest to `to`.
fn yaw_between(from: [f32; 4], to: [f32; 4]) -> [f32; 4] {
    let rel = quat_mul(to, [-from[0], -from[1], -from[2], from[3]]);
    quat_normalize([0.0, rel[1], 0.0, rel[3]])
}

fn quat_normalize(q: [f32; 4]) -> [f32; 4] {
    let n = quat_dot(q, q).sqrt();
    if n > 1e-6 && n.is_finite() {
        [q[0] / n, q[1] / n, q[2] / n, q[3] / n]
    } else {
        [0.0, 0.0, 0.0, 1.0]
    }
}

fn slerp(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    let mut dot = quat_dot(a, b);
    // The short way round.
    let b = if dot < 0.0 {
        dot = -dot;
        [-b[0], -b[1], -b[2], -b[3]]
    } else {
        b
    };
    let (wa, wb) = if dot > 0.9995 {
        // Nearly the same: a straight line is as good, and has no 0 / 0.
        (1.0 - t, t)
    } else {
        let theta = dot.min(1.0).acos();
        let s = theta.sin();
        (((1.0 - t) * theta).sin() / s, (t * theta).sin() / s)
    };
    quat_normalize([a[0] * wa + b[0] * wb, a[1] * wa + b[1] * wb, a[2] * wa + b[2] * wb, a[3] * wa + b[3] * wb])
}

/// World-down in a device's own frame, from its orientation: how it is tilted,
/// whichever way it faces. For the headset this tells lying on the back from
/// lying on a side. (The space the poses are in has +Y up.)
pub fn gravity_in(rot: [f32; 4]) -> [f32; 3] {
    // Rotate (0, -1, 0) by the inverse of the orientation.
    let (x, y, z, w) = (-rot[0], -rot[1], -rot[2], rot[3]);
    let v = [0.0, -1.0, 0.0f32];
    let t = [2.0 * (y * v[2] - z * v[1]), 2.0 * (z * v[0] - x * v[2]), 2.0 * (x * v[1] - y * v[0])];
    let g = [v[0] + w * t[0] + (y * t[2] - z * t[1]), v[1] + w * t[1] + (z * t[0] - x * t[2]), v[2] + w * t[2] + (x * t[1] - y * t[0])];
    let n = (g[0] * g[0] + g[1] * g[1] + g[2] * g[2]).sqrt();
    if n > 1e-6 && n.is_finite() {
        [g[0] / n, g[1] / n, g[2] / n]
    } else {
        [0.0, -1.0, 0.0]
    }
}

/// The angle between two tilts (degrees), `None` if one is no direction.
fn tilt_angle_deg(a: [f32; 3], b: [f32; 3]) -> Option<f32> {
    let len = |v: [f32; 3]| (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    let (la, lb) = (len(a), len(b));
    if !(la.is_finite() && lb.is_finite()) || la < 1e-6 || lb < 1e-6 {
        return None;
    }
    let dot = (a[0] * b[0] + a[1] * b[1] + a[2] * b[2]) / (la * lb);
    Some(dot.clamp(-1.0, 1.0).acos().to_degrees())
}

impl Lying {
    /// From where the headset and the hip tracker lie.
    pub fn of(head: Option<&Pose>, hip: Option<&Pose>) -> Self {
        Lying { head: head.map(|p| gravity_in(p.rot)), hip: hip.map(|p| gravity_in(p.rot)) }
    }

    /// Whether anything is known about it.
    pub fn is_known(&self) -> bool {
        self.angle_to(self).is_some()
    }

    /// How differently two ways of lying are (degrees): the angle between the
    /// tilts, of the head and of the hips where both have them (the hips
    /// counting `HIP_WEIGHT` times), else of the one they share. `None` if
    /// they share nothing.
    pub fn angle_to(&self, other: &Lying) -> Option<f32> {
        let head = self.head.zip(other.head).and_then(|(a, b)| tilt_angle_deg(a, b));
        let hip = self.hip.zip(other.hip).and_then(|(a, b)| tilt_angle_deg(a, b));
        match (head, hip) {
            (Some(head), Some(hip)) => Some((head + hip * HIP_WEIGHT) / (1.0 + HIP_WEIGHT)),
            (Some(a), None) | (None, Some(a)) => Some(a),
            (None, None) => None,
        }
    }

    /// What it is called. From the headset, the one device that is always
    /// worn the same way; a way of lying known only by the hips has no name.
    pub fn name(&self) -> &'static str {
        self.head.map(position_name).unwrap_or("Position")
    }
}

/// What a way of lying is called, from the headset's tilt.
pub fn position_name(gravity: [f32; 3]) -> &'static str {
    const REFS: [([f32; 3], &str); 5] = [
        ([0.0, -1.0, 0.0], "Sitting up"),
        ([0.0, 0.0, 1.0], "On my back"),
        ([0.0, 0.0, -1.0], "On my front"),
        ([-1.0, 0.0, 0.0], "On my left side"),
        ([1.0, 0.0, 0.0], "On my right side"),
    ];
    let dot = |v: [f32; 3]| gravity[0] * v[0] + gravity[1] * v[1] + gravity[2] * v[2];
    REFS.iter().max_by(|a, b| dot(a.0).total_cmp(&dot(b.0))).map(|r| r.1).unwrap_or("Position")
}

impl GuardPosition {
    pub fn range(&self, group: Group) -> GuardRange {
        match group {
            Group::Head => self.head,
            Group::Hands => self.hands,
            Group::Hips => self.hips,
            Group::Legs => self.legs,
        }
    }

    pub fn set_range(&mut self, group: Group, range: GuardRange) {
        match group {
            Group::Head => self.head = range,
            Group::Hands => self.hands = range,
            Group::Hips => self.hips = range,
            Group::Legs => self.legs = range,
        }
    }
}

/// Slow at both ends: a blend that starts and stops gently.
fn smoothstep(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// The mean of some poses (`None` for none). Orientations are averaged on the
/// side of the first one, which is right for poses that are close together.
struct Mean {
    pos: [f64; 3],
    rot: [f64; 4],
    first: [f32; 4],
    n: u32,
}

impl Mean {
    fn new() -> Self {
        Mean { pos: [0.0; 3], rot: [0.0; 4], first: [0.0, 0.0, 0.0, 1.0], n: 0 }
    }

    fn add(&mut self, p: &Pose) {
        if self.n == 0 {
            self.first = p.rot;
        }
        let sign = if quat_dot(self.first, p.rot) < 0.0 { -1.0 } else { 1.0 };
        for i in 0..3 {
            self.pos[i] += f64::from(p.pos[i]);
        }
        for i in 0..4 {
            self.rot[i] += f64::from(p.rot[i] * sign);
        }
        self.n += 1;
    }

    fn get(&self) -> Option<Pose> {
        if self.n == 0 {
            return None;
        }
        let n = f64::from(self.n);
        let pos = [(self.pos[0] / n) as f32, (self.pos[1] / n) as f32, (self.pos[2] / n) as f32];
        let rot = quat_normalize([self.rot[0] as f32, self.rot[1] as f32, self.rot[2] as f32, self.rot[3] as f32]);
        Some(Pose { pos, rot })
    }
}

/// The body part a device is on: each has its own limits.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Group {
    Head,
    Hands,
    Hips,
    Legs,
}

impl Group {
    pub const ALL: [Group; 4] = [Group::Head, Group::Hands, Group::Hips, Group::Legs];

    pub fn label(self) -> &'static str {
        match self {
            Group::Head => "Head",
            Group::Hands => "Hands",
            Group::Hips => "Hips",
            Group::Legs => "Legs",
        }
    }
}

/// What a device is, from libmonado's `MND_PROPERTY_DEVICE_TYPE_U32`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceKind {
    Headset,
    LeftHand,
    RightHand,
    /// A hand controller that isn't known to be left or right.
    Hand,
    Tracker,
}

impl DeviceKind {
    /// From a `mnd_device_type_t`: the headset (1), hand controllers (right 2,
    /// left 3, any 4) and generic trackers (6). Monado's lighthouse driver
    /// leaves the type of a tracker unknown (0) unless the tracker says what
    /// it is for, so a device of unknown type whose pose can be overridden,
    /// which only lighthouse devices can, is a tracker too.
    pub fn from_monado(device_type: u32, can_override: bool) -> Option<Self> {
        match device_type {
            1 => Some(DeviceKind::Headset),
            2 => Some(DeviceKind::RightHand),
            3 => Some(DeviceKind::LeftHand),
            4 => Some(DeviceKind::Hand),
            6 => Some(DeviceKind::Tracker),
            0 if can_override => Some(DeviceKind::Tracker),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            DeviceKind::Headset => "Headset",
            DeviceKind::LeftHand => "Left controller",
            DeviceKind::RightHand => "Right controller",
            DeviceKind::Hand => "Controller",
            DeviceKind::Tracker => "Tracker",
        }
    }
}

/// Whether a device's recording is played: as the guard decides, or as the
/// user said for the rest of this sleep.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceMode {
    #[default]
    Auto,
    /// Played whatever it does, also through fast movements and button presses.
    Always,
    /// Never played, and its movements don't give the others back.
    Never,
}

/// One device as read on one tick.
#[derive(Clone, PartialEq, Debug)]
pub struct Reading {
    /// Identifies the device over ticks (indices move when Monado restarts).
    pub serial: String,
    pub kind: DeviceKind,
    /// Where the device really is, also while its pose is overridden.
    pub pose: Pose,
    /// Powered on and fully tracked. The pose of a device that isn't says nothing.
    pub tracked: bool,
}

impl TrackingGuardConfig {
    /// The limits of a body part, clamped (a hand-edited config can't take them out of range).
    pub fn limit(&self, group: Group) -> GuardLimit {
        let l = match group {
            Group::Head => self.head,
            Group::Hands => self.hands,
            Group::Hips => self.hips,
            Group::Legs => self.legs,
        };
        GuardLimit {
            enabled: l.enabled,
            distance_cm: l.distance_cm.clamp(*DISTANCE_CM.start(), *DISTANCE_CM.end()),
            angle_deg: l.angle_deg.clamp(*ANGLE_DEG.start(), *ANGLE_DEG.end()),
        }
    }

    /// The calibrated position closest to `lying` (how you lay in a
    /// recording), if there is one it can be compared with.
    pub fn position_for(&self, lying: &Lying) -> Option<usize> {
        self.positions
            .iter()
            .enumerate()
            .filter_map(|(i, p)| Some((i, p.lying.angle_to(lying)?)))
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(i, _)| i)
    }

    /// The limits of a body part for a recording in which you lay like
    /// `lying`: the ones of the closest calibrated position, or the general
    /// ones while there is none (or neither headset nor hip tracker was
    /// recorded). Whether the body part is guarded at all is the general switch.
    pub fn limit_for(&self, group: Group, lying: &Lying) -> GuardLimit {
        let general = self.limit(group);
        match self.position_for(lying) {
            Some(i) => {
                let r = self.positions[i].range(group);
                GuardLimit {
                    enabled: general.enabled,
                    distance_cm: r.distance_cm.clamp(*DISTANCE_CM.start(), *DISTANCE_CM.end()),
                    angle_deg: r.angle_deg.clamp(*ANGLE_DEG.start(), *ANGLE_DEG.end()),
                }
            }
            None => general,
        }
    }

    /// Take over what a calibration measured, and say what it was taken for.
    /// When it is known how you lay it belongs to a position: the calibrated
    /// one within `SAME_POSITION_DEG` of it, or a new one (named after how
    /// you lay; body parts that had no device start from the general limits).
    /// Else it sets the general limits.
    pub fn apply_calibration(&mut self, c: &Calibration) -> String {
        let measured = |group: Group| c.ranges.get(&group).map(|&(distance_cm, angle_deg)| GuardRange { distance_cm, angle_deg });
        if !c.lying.is_known() {
            for group in Group::ALL {
                if let Some(r) = measured(group) {
                    let enabled = self.limit(group).enabled;
                    self.set_limit(group, GuardLimit { enabled, distance_cm: r.distance_cm, angle_deg: r.angle_deg });
                }
            }
            return "the general limits".into();
        }
        let same = self
            .position_for(&c.lying)
            .filter(|&i| self.positions[i].lying.angle_to(&c.lying).is_some_and(|a| a <= SAME_POSITION_DEG));
        if let Some(i) = same {
            let p = &mut self.positions[i];
            p.lying = c.lying;
            for group in Group::ALL {
                if let Some(r) = measured(group) {
                    p.set_range(group, r);
                }
            }
            return p.name.clone();
        }
        let mut p = GuardPosition { lying: c.lying, ..Default::default() };
        for group in Group::ALL {
            let general = self.limit(group);
            let r = measured(group).unwrap_or(GuardRange { distance_cm: general.distance_cm, angle_deg: general.angle_deg });
            p.set_range(group, r);
        }
        // "On my back", then "On my back 2" for a second one that is tilted differently enough.
        let base = c.lying.name();
        p.name = (1..)
            .map(|n| if n == 1 { base.to_string() } else { format!("{base} {n}") })
            .find(|name| !self.positions.iter().any(|q| &q.name == name))
            .unwrap_or_else(|| base.to_string());
        if self.positions.len() >= MAX_POSITIONS {
            self.positions.remove(0);
        }
        self.positions.push(p);
        self.positions.last().map(|p| p.name.clone()).unwrap_or_default()
    }

    pub fn set_limit(&mut self, group: Group, limit: GuardLimit) {
        match group {
            Group::Head => self.head = limit,
            Group::Hands => self.hands = limit,
            Group::Hips => self.hips = limit,
            Group::Legs => self.legs = limit,
        }
    }

    pub fn start_delay(&self) -> f64 {
        f64::from(self.start_delay_secs.clamp(*START_DELAY_SECS.start(), *START_DELAY_SECS.end()))
    }

    pub fn settle(&self) -> f64 {
        f64::from(self.settle_secs.clamp(*SETTLE_SECS.start(), *SETTLE_SECS.end()))
    }

    pub fn record(&self) -> f64 {
        f64::from(self.record_secs.clamp(*RECORD_SECS.start(), *RECORD_SECS.end()))
    }

    pub fn hold_after(&self) -> f64 {
        f64::from(self.hold_after_secs.clamp(*HOLD_AFTER_SECS.start(), *HOLD_AFTER_SECS.end()))
    }

    /// The speed that gives every device back, in metres a second.
    pub fn release_speed(&self) -> f32 {
        self.release_speed_cm_s.clamp(*RELEASE_SPEED_CM_S.start(), *RELEASE_SPEED_CM_S.end()) as f32 / 100.0
    }

    /// ... and the turning speed, in degrees a second.
    pub fn release_turn(&self) -> f32 {
        self.release_turn_deg_s.clamp(*RELEASE_TURN_DEG_S.start(), *RELEASE_TURN_DEG_S.end()) as f32
    }

    /// How long a device has to keep that speed up, in seconds.
    pub fn release_after(&self) -> f64 {
        f64::from(self.release_after_ms.clamp(*RELEASE_AFTER_MS.start(), *RELEASE_AFTER_MS.end())) / 1000.0
    }

    /// The volume of the sounds, 0–1.
    pub fn volume(&self) -> f32 {
        f32::from(self.sound_volume.clamp(*SOUND_VOLUME.start(), *SOUND_VOLUME.end())) / 100.0
    }

    /// The body part a device is on. `head` is where the headset lies, if
    /// known: a tracker with no role set is told apart by its distance to it.
    pub fn group_of(&self, serial: &str, kind: DeviceKind, at: &Pose, head: Option<&Pose>) -> Group {
        match kind {
            DeviceKind::Headset => Group::Head,
            DeviceKind::LeftHand | DeviceKind::RightHand | DeviceKind::Hand => Group::Hands,
            DeviceKind::Tracker => match self.tracker_roles.get(serial).copied().unwrap_or_default() {
                TrackerRole::Hips => Group::Hips,
                TrackerRole::Legs => Group::Legs,
                TrackerRole::Auto => match head {
                    Some(h) if at.distance(h) > AUTO_HIPS_WITHIN_M => Group::Legs,
                    _ => Group::Hips,
                },
            },
        }
    }
}

/// One device's part of a recording.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Track {
    pub serial: String,
    pub kind: DeviceKind,
    pub group: Group,
    /// The middle of the recorded movement: what the device is compared with.
    pub anchor: Pose,
    /// One pose per entry of `Recording::times`.
    pub samples: Vec<Pose>,
    /// The share of the recording it was tracked for (0–1); untracked
    /// samples repeat the last tracked pose.
    #[serde(default)]
    pub tracked_share: Option<f32>,
}

/// What was recorded at the start of one sleep.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Recording {
    /// Given when the user saves it; the ones made every night have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// When it was made (Unix seconds).
    pub recorded_at: u64,
    /// When each sample was taken, in seconds from the first one.
    pub times: Vec<f32>,
    pub tracks: Vec<Track>,
    /// How you lay in it (from the anchors of the headset and the hip
    /// tracker): what picks the calibrated position whose limits apply.
    #[serde(default)]
    pub lying: Lying,
    /// The devices seen while recording that were never tracked during it.
    #[serde(default)]
    pub left_out: Vec<LeftOut>,
    /// Where the playspace was (Monado's STAGE reference space offset), one
    /// per entry of `times`; empty if it couldn't be read.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stage: Vec<Pose>,
}

/// The longest name of a saved recording.
pub const MAX_RECORDING_NAME: usize = 60;

/// A recording kept on disk, as the UIs list it.
#[derive(Clone, PartialEq, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RecordingInfo {
    /// Its file name without the extension: what the actions refer to it by.
    pub id: String,
    /// `None` for one made at the start of a sleep and not saved.
    pub name: Option<String>,
    pub recorded_at: u64,
    pub devices: usize,
}

/// What can be done with the recordings on disk.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum RecordingAction {
    /// Keep a recording under a name: the one `id` names, or the one in use.
    /// An empty name is made up from how you lay and when.
    Save { id: Option<String>, name: String },
    /// Play this recording on all its devices now, asleep or not, until `Stop`.
    Play { id: String },
    Stop,
    Rename { id: String, name: String },
    /// Only saved recordings can be deleted.
    Delete { id: String },
}

/// A device that was seen while recording but never tracked, so it has no
/// part in the recording.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct LeftOut {
    pub serial: String,
    pub kind: DeviceKind,
}

impl Recording {
    /// How long it is, in seconds.
    pub fn duration(&self) -> f32 {
        self.times.last().copied().unwrap_or(0.0)
    }

    /// The samples to blend at `t` seconds of playing: the recording runs to
    /// its end, then backwards to its start, and so on, so the loop has no
    /// jump in it (someone lying there breathing looks the same both ways).
    fn at(&self, t: f64) -> (usize, usize, f32) {
        let d = f64::from(self.duration());
        if self.times.len() < 2 || d <= 0.0 {
            return (0, 0, 0.0);
        }
        let p = t.rem_euclid(2.0 * d);
        let u = (if p <= d { p } else { 2.0 * d - p }) as f32;
        let hi = self.times.partition_point(|&x| x <= u).clamp(1, self.times.len() - 1);
        let lo = hi - 1;
        let span = self.times[hi] - self.times[lo];
        let f = if span > 0.0 { ((u - self.times[lo]) / span).clamp(0.0, 1.0) } else { 0.0 };
        (lo, hi, f)
    }

    /// Where the playspace was at `t` seconds of playing, if that was recorded.
    pub fn stage_at(&self, t: f64) -> Option<Pose> {
        let (lo, hi, f) = self.at(t);
        Some(self.stage.get(lo)?.lerp(self.stage.get(hi)?, f))
    }

    /// Whether the playspace was moved or turned while it was recorded.
    pub fn moves_playspace(&self) -> bool {
        self.stage.first().is_some_and(|first| {
            self.stage.iter().any(|p| p.distance(first) > SAME_STAGE_M || p.angle_deg(first) > SAME_STAGE_DEG)
        })
    }

    /// The recording carried by `by`: every device's poses as if the body
    /// had lain there.
    fn moved(mut self, by: &Pose) -> Recording {
        for track in &mut self.tracks {
            track.anchor = by.then(&track.anchor);
            track.samples.iter_mut().for_each(|p| *p = by.then(p));
        }
        self
    }

    /// Where `track` is at `t` seconds of playing.
    pub fn sample(&self, track: &Track, t: f64) -> Pose {
        let (lo, hi, f) = self.at(t);
        match (track.samples.get(lo), track.samples.get(hi)) {
            (Some(a), Some(b)) => a.lerp(b, f),
            _ => track.anchor,
        }
    }

    /// Whether this is a recording that can be played: sane numbers, a
    /// sample per time for every track. For one read from a file.
    pub fn is_valid(&self) -> bool {
        self.times.len() >= 2
            && self.times.iter().all(|t| t.is_finite() && *t >= 0.0)
            && self.times.windows(2).all(|w| w[0] <= w[1])
            && !self.tracks.is_empty()
            && self.tracks.iter().all(|t| {
                t.samples.len() == self.times.len() && t.anchor.is_finite() && t.samples.iter().all(Pose::is_finite)
            })
            && (self.stage.is_empty() || self.stage.len() == self.times.len() && self.stage.iter().all(Pose::is_finite))
    }
}

/// The hip tracker among some devices: the tracker on the hips, the one with
/// the lowest serial if there are several (a chest tracker counts as hips).
fn hip_tracker<'a>(devices: impl Iterator<Item = (&'a str, DeviceKind, Group, &'a Pose)>) -> Option<&'a Pose> {
    devices.filter(|d| d.1 == DeviceKind::Tracker && d.2 == Group::Hips).min_by_key(|d| d.0).map(|d| d.3)
}

/// One device of a recording being made.
struct Taking {
    serial: String,
    kind: DeviceKind,
    /// One per tick from the first one it was tracked on, empty before.
    samples: Vec<Pose>,
    /// On how many ticks it was tracked.
    tracked: u32,
    tracked_now: bool,
}

/// What carries `rec` onto where you lie now: the turn around the up axis
/// and the move that put its hip tracker (else its headset) at its first
/// sample where that device is now. With the serial of that device.
fn replay_anchor(rec: &Recording, devices: &[Reading]) -> Option<(String, Pose)> {
    let tracked = |serial: &str| devices.iter().find(|r| r.serial == serial && r.tracked && r.pose.is_finite());
    let hips = rec.tracks.iter().filter(|t| t.kind == DeviceKind::Tracker && t.group == Group::Hips);
    let head = rec.tracks.iter().filter(|t| t.kind == DeviceKind::Headset);
    hips.chain(head).find_map(|track| {
        let now = tracked(&track.serial)?.pose;
        let then = track.samples.first()?;
        let rot = yaw_between(then.rot, now.rot);
        let turned = quat_rotate(rot, then.pos);
        let by = Pose { pos: [now.pos[0] - turned[0], now.pos[1] - turned[1], now.pos[2] - turned[2]], rot };
        Some((track.serial.clone(), by))
    })
}

/// A recording being made.
struct Builder {
    started: f64,
    times: Vec<f32>,
    devices: Vec<Taking>,
    /// From the first tick the playspace could be read on.
    stage: Vec<Pose>,
}

impl Builder {
    fn new(now: f64) -> Self {
        Builder { started: now, times: Vec::new(), devices: Vec::new(), stage: Vec::new() }
    }

    fn add(&mut self, now: f64, devices: &[Reading], stage: Option<Pose>) {
        let n = self.times.len();
        self.times.push((now - self.started) as f32);
        match (stage.filter(Pose::is_finite), self.stage.last().copied()) {
            (Some(at), _) => {
                self.stage.resize(n, at);
                self.stage.push(at);
            }
            (None, Some(last)) => self.stage.push(last),
            (None, None) => {}
        }
        self.devices.iter_mut().for_each(|d| d.tracked_now = false);
        for r in devices.iter().filter(|r| !r.serial.is_empty()) {
            let i = match self.devices.iter().position(|d| d.serial == r.serial) {
                Some(i) => i,
                None => {
                    self.devices.push(Taking {
                        serial: r.serial.clone(),
                        kind: r.kind,
                        samples: Vec::new(),
                        tracked: 0,
                        tracked_now: false,
                    });
                    self.devices.len() - 1
                }
            };
            let taking = &mut self.devices[i];
            taking.tracked_now = r.tracked && r.pose.is_finite();
            if taking.tracked_now {
                // A device that shows up late is where it is now for the time before.
                taking.samples.resize(n, r.pose);
                taking.samples.push(r.pose);
                taking.tracked += 1;
            }
        }
        // A device that isn't tracked on this tick stays where it last was.
        for taking in &mut self.devices {
            if let (true, Some(&last)) = (taking.samples.len() <= n, taking.samples.last()) {
                taking.samples.resize(n + 1, last);
            }
        }
    }

    /// The share of the recording so far that `taking` was tracked for.
    fn share(&self, taking: &Taking) -> f32 {
        taking.tracked as f32 / self.times.len().max(1) as f32
    }

    /// The recording, or what was left out of it when no device made it in.
    fn finish(self, cfg: &TrackingGuardConfig, recorded_at: u64) -> Result<Recording, Vec<LeftOut>> {
        let n = self.times.len();
        if n < 2 {
            return Err(Vec::new());
        }
        let (kept, left): (Vec<Taking>, Vec<Taking>) = self.devices.into_iter().partition(|d| !d.samples.is_empty());
        let left_out: Vec<LeftOut> = left.into_iter().map(|d| LeftOut { serial: d.serial, kind: d.kind }).collect();
        let anchor = |samples: &[Pose]| {
            let mut m = Mean::new();
            samples.iter().for_each(|p| m.add(p));
            m.get().unwrap_or(Pose::IDENTITY)
        };
        let head = kept.iter().find(|d| d.kind == DeviceKind::Headset).map(|d| anchor(&d.samples));
        let tracks: Vec<Track> = kept
            .into_iter()
            .map(|Taking { serial, kind, samples, tracked, .. }| {
                let anchor = anchor(&samples);
                let group = cfg.group_of(&serial, kind, &anchor, head.as_ref());
                Track { serial, kind, group, anchor, samples, tracked_share: Some(tracked as f32 / n as f32) }
            })
            .collect();
        if tracks.is_empty() {
            return Err(left_out);
        }
        let lying = Lying::of(head.as_ref(), hip_tracker(tracks.iter().map(|t| (t.serial.as_str(), t.kind, t.group, &t.anchor))));
        Ok(Recording { name: None, recorded_at, times: self.times, tracks, lying, left_out, stage: self.stage })
    }
}

/// What the guard is doing, for the UI.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    /// Not asleep, switched off, or no Monado that can override poses.
    #[default]
    Off,
    /// Asleep: the sound and the recording come after the start delay.
    Waiting,
    /// The sound has played, the recording starts in a moment.
    Settling,
    Recording,
    /// Comparing the devices with the recording, playing it where needed.
    Watching,
    /// Calibration: the sound has played, get into the pose you sleep in.
    CalibrateSettle,
    /// Calibration: lie still, that pose is being taken.
    CalibrateReference,
    /// Calibration: move the way that should still count as lying there.
    CalibrateMove,
}

impl Stage {
    pub fn is_calibrating(self) -> bool {
        matches!(self, Stage::CalibrateSettle | Stage::CalibrateReference | Stage::CalibrateMove)
    }
}

/// The sounds: one tone when something starts, two when it is done.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Cue {
    Start,
    Done,
}

/// What the user can ask for.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Command {
    /// Make a new recording now: sound, settle, record. Asleep it replaces
    /// the one in use; awake (or with the guard off) it is only made, for
    /// playing later.
    Record,
    /// Start measuring the limits: sound, settle, take the pose, then move
    /// until `Finish`.
    Calibrate,
    /// Stop the calibration that is running and keep what it measured.
    Finish,
    /// Stop the calibration that is running and keep nothing.
    Cancel,
}

/// What a calibration measured.
#[derive(Clone, PartialEq, Debug, Default, Serialize, Deserialize)]
pub struct Calibration {
    /// How you lay in the pose it started in: which calibrated position this is.
    pub lying: Lying,
    /// Per body part that had a device: how far it went from the pose it
    /// started in (cm) and how far it turned (degrees), with the margin added
    /// and within the accepted limits.
    pub ranges: BTreeMap<Group, (u32, u32)>,
}

/// What happened on a tick, for the log.
#[derive(Clone, PartialEq, Debug)]
pub enum Event {
    /// A recording is made, of this many devices. `manual`: asked for while
    /// no sleep was being guarded, it is only kept, not watched.
    Recorded { devices: usize, manual: bool },
    /// No device was tracked during the recording: trying again later. The
    /// devices that were seen.
    NothingRecorded(Vec<LeftOut>),
    /// This device is away from its recording for too long: it plays it now.
    Held(String),
    /// This device is back within its limits: it tracks again.
    Returned(String),
    /// This device moved fast (or, `None`, the user did something on
    /// purpose): every device tracks again.
    Released(Option<String>),
    /// A replay starts. The recording was carried onto where you lie now
    /// by its device with this serial (moved this many metres, turned this
    /// many degrees), or by nothing (no device of it is tracked now). And
    /// whether it moves the playspace.
    Replaying { anchor: Option<(String, f32, f32)>, playspace: bool },
    Calibrated(Calibration),
    /// A calibration that saw no tracked device, or was stopped before it
    /// had taken the pose to measure from.
    NothingCalibrated,
    /// A calibration nobody stopped: it ended by itself, nothing is kept.
    CalibrationAbandoned,
}

/// One tick's input.
pub struct Input<'a> {
    /// A monotonic clock, in seconds.
    pub now: f64,
    /// The clock for a recording's date (Unix seconds).
    pub unix_now: u64,
    /// In the Sleep phase.
    pub asleep: bool,
    /// Monado is running and can override poses.
    pub available: bool,
    /// Every device Monado has. May be empty on ticks where `wants()` said
    /// they aren't needed.
    pub devices: &'a [Reading],
    /// Where the playspace is (Monado's STAGE reference space offset), read
    /// with the devices.
    pub stage: Option<Pose>,
    /// The user is doing something on purpose (a button was just pressed, the
    /// alarm rings): no device is played while they do.
    pub user_active: bool,
    pub command: Option<Command>,
}

/// One tick's answer.
#[derive(Default, Debug)]
pub struct Output {
    pub cue: Option<Cue>,
    /// The poses to report in place of the devices' own (by serial), to be
    /// sent on every tick they are listed.
    pub overrides: Vec<(String, Pose)>,
    /// The devices whose override ends now.
    pub release: Vec<String>,
    /// The playspace offset to set now (a replay that moves the playspace).
    pub stage: Option<Pose>,
    pub events: Vec<Event>,
}

/// How often the guard has to be ticked.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pace {
    /// A few times a second, and no device has to be read.
    Idle,
    /// Watching: some ten times a second, with the devices.
    Slow,
    /// Recording, calibrating or playing: every frame or two, with the devices.
    Fast,
}

enum Step {
    Off,
    Waiting { until: f64, sound: bool },
    Settling { until: f64 },
    Recording { until: f64, builder: Builder },
    Watching,
}

enum Calib {
    Settle { until: f64 },
    Reference { until: f64, means: Vec<(String, DeviceKind, Mean)> },
    Move {
        /// Ends by itself here, if nobody stops it.
        until: f64,
        anchors: Vec<(String, Group, Pose)>,
        lying: Lying,
        /// The furthest each body part went (metres, degrees) up to `CALIBRATE_TRAIL_SECS` ago ...
        max: BTreeMap<Group, (f32, f32)>,
        /// ... and what was measured since, which only counts once it is that old.
        recent: VecDeque<(f64, Group, f32, f32)>,
    },
}

/// A device of the recording, while watching.
#[derive(Default)]
struct Dev {
    /// 0 = the device itself, 1 = its recording; what is reported is blended.
    weight: f32,
    /// Where `weight` is heading.
    hold: bool,
    /// Away from its recording since.
    out_since: Option<f64>,
    /// Back within its limits since (while played).
    in_since: Option<f64>,
    /// Where it really was when last tracked.
    last_real: Option<Pose>,
    /// Its last tracked poses, for its speed.
    motion: VecDeque<(f64, Pose)>,
    tracked: bool,
    /// Monado has an override for it.
    overridden: bool,
    /// How far from its recording it is (metres, degrees), while tracked.
    deviation: Option<(f32, f32)>,
}

/// The playspace moves of a replay, played as changes to wherever the
/// playspace is: carried by the same turn and move as the devices.
struct SpaceReplay {
    /// What carried the recording onto where you lie now.
    by: Pose,
    /// The inverse of the recording's first playspace offset.
    first_inv: Pose,
    /// Where the playspace was when the replay started.
    base: Pose,
    /// What you moved the playspace by yourself since, in the room. It
    /// stays when the replay ends.
    dragged: Pose,
    /// The offset set last.
    set: Option<Pose>,
    /// 0 = none of the replay's changes, 1 = all of them.
    weight: f32,
    /// When it was set last: the playspace is also moved between ticks.
    last: Option<f64>,
}

/// One device as the UI shows it.
#[derive(Clone, PartialEq, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DeviceStatus {
    pub serial: String,
    pub kind: Option<DeviceKind>,
    pub group: Option<Group>,
    pub tracked: bool,
    /// It has a part in the recording, so it can be played.
    pub recorded: bool,
    /// The share of the recording (so far, while recording) that the device
    /// was tracked for (0–1).
    pub tracked_share: Option<f32>,
    /// Its recording is played in its place.
    pub held: bool,
    pub mode: DeviceMode,
    /// How far from its recording it is right now, if tracked.
    pub distance_cm: Option<f32>,
    pub angle_deg: Option<f32>,
}

/// The guard as the UI shows it.
#[derive(Clone, PartialEq, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Status {
    pub stage: Stage,
    /// Whole seconds until the current stage ends, for the ones that do.
    pub seconds_left: Option<u32>,
    /// When the recording in use was made (Unix seconds).
    pub recorded_at: Option<u64>,
    /// The calibrated position whose limits the recording in use goes by
    /// (`None`: the general limits).
    pub position: Option<String>,
    /// While recording, every device seen. While watching, the devices of
    /// the recording, then the ones that aren't in it.
    pub devices: Vec<DeviceStatus>,
    /// A recording the user asked for is played on all its devices.
    pub replaying: bool,
    /// The name of the recording in use, if it is a saved one.
    pub name: Option<String>,
}

/// The guard over the ticks of the app's life: one recording per sleep.
pub struct Guard {
    step: Step,
    calib: Option<Calib>,
    recording: Option<Recording>,
    devices: HashMap<String, Dev>,
    /// Devices read while watching that aren't in the recording: what they
    /// are and whether they are tracked.
    others: Vec<(String, DeviceKind, bool)>,
    /// What the user set for a device, by serial, for the rest of this sleep.
    modes: HashMap<String, DeviceMode>,
    /// Playing a recording the user asked for, asleep or not.
    replaying: bool,
    /// Making a recording that was asked for while no sleep was guarded.
    manual: bool,
    /// A replay asked for, started on the next tick that has the devices.
    pending_replay: Option<Recording>,
    space: Option<SpaceReplay>,
    /// The clock the recording plays on starts here.
    play_origin: f64,
    last_tick: Option<f64>,
}

impl Default for Guard {
    fn default() -> Self {
        Guard {
            step: Step::Off,
            calib: None,
            recording: None,
            devices: HashMap::new(),
            others: Vec::new(),
            modes: HashMap::new(),
            replaying: false,
            manual: false,
            pending_replay: None,
            space: None,
            play_origin: 0.0,
            last_tick: None,
        }
    }
}

impl Guard {
    pub fn stage(&self) -> Stage {
        match (&self.calib, &self.step) {
            (Some(Calib::Settle { .. }), _) => Stage::CalibrateSettle,
            (Some(Calib::Reference { .. }), _) => Stage::CalibrateReference,
            (Some(Calib::Move { .. }), _) => Stage::CalibrateMove,
            (None, Step::Off) => Stage::Off,
            (None, Step::Waiting { .. }) => Stage::Waiting,
            (None, Step::Settling { .. }) => Stage::Settling,
            (None, Step::Recording { .. }) => Stage::Recording,
            (None, Step::Watching) => Stage::Watching,
        }
    }

    /// The recording in use (kept after the sleep it was made for, until the next one is made).
    pub fn recording(&self) -> Option<&Recording> {
        self.recording.as_ref()
    }

    /// Play a device's recording always, never, or as the guard decides,
    /// until this sleep ends.
    pub fn set_mode(&mut self, serial: &str, mode: DeviceMode) {
        match mode {
            DeviceMode::Auto => self.modes.remove(serial),
            _ => self.modes.insert(serial.to_string(), mode),
        };
    }

    /// Play `rec` on all its devices from now on, whatever they do and
    /// whether you are asleep or not, until `stop_replay` (or a new recording).
    /// Starts on the next tick that has the devices: the recording is carried
    /// onto where you lie then, and the playspace moves in it are played as
    /// changes to where the playspace is then.
    pub fn replay(&mut self, rec: Recording) {
        self.pending_replay = Some(rec);
    }

    fn start_replay(&mut self, rec: Recording, input: &Input, out: &mut Output) {
        let anchor = replay_anchor(&rec, input.devices);
        let by = anchor.as_ref().map_or(Pose::IDENTITY, |a| a.1);
        let playspace = rec.moves_playspace() && input.stage.is_some();
        self.space = match (playspace, rec.stage.first(), input.stage) {
            (true, Some(first), Some(now)) => {
                Some(SpaceReplay {
                    by,
                    first_inv: first.inverse(),
                    base: now,
                    dragged: Pose::IDENTITY,
                    set: None,
                    weight: 0.0,
                    last: None,
                })
            }
            _ => None,
        };
        out.events.push(Event::Replaying {
            anchor: anchor.map(|(serial, by)| {
                let turned = by.angle_deg(&Pose::IDENTITY);
                (serial, (by.pos[0].powi(2) + by.pos[2].powi(2)).sqrt(), turned)
            }),
            playspace,
        });
        self.modes = rec.tracks.iter().map(|t| (t.serial.clone(), DeviceMode::Always)).collect();
        self.recording = Some(rec.moved(&by));
        self.devices.clear();
        self.others.clear();
        self.play_origin = input.now;
        self.step = Step::Watching;
        self.replaying = true;
    }

    /// Give the devices back. Asleep, the guard goes on watching them with
    /// the replayed recording.
    pub fn stop_replay(&mut self) {
        self.replaying = false;
        self.pending_replay = None;
        self.modes.clear();
    }

    pub fn is_replaying(&self) -> bool {
        self.replaying || self.pending_replay.is_some()
    }

    fn mode(&self, serial: &str) -> DeviceMode {
        self.modes.get(serial).copied().unwrap_or_default()
    }

    /// How often the next ticks should come, and whether they need the devices.
    pub fn wants(&self) -> Pace {
        let playing = self.devices.values().any(|d| d.weight > 0.0 || d.overridden)
            || self.space.is_some()
            || self.pending_replay.is_some();
        match (&self.calib, &self.step) {
            (Some(Calib::Settle { .. }), _) if !playing => Pace::Idle,
            (Some(_), _) => Pace::Fast,
            (None, Step::Recording { .. }) => Pace::Fast,
            _ if playing => Pace::Fast,
            (None, Step::Watching) => Pace::Slow,
            _ => Pace::Idle,
        }
    }

    pub fn status(&self, cfg: &TrackingGuardConfig, now: f64) -> Status {
        let stage = self.stage();
        let until = match (&self.calib, &self.step) {
            (Some(Calib::Settle { until }), _) | (Some(Calib::Reference { until, .. }), _) => Some(*until),
            // Moving lasts until it is stopped.
            (Some(Calib::Move { .. }), _) => None,
            (None, Step::Waiting { until, .. })
            | (None, Step::Settling { until })
            | (None, Step::Recording { until, .. }) => Some(*until),
            _ => None,
        };
        let devices = match (&self.calib, &self.step, self.recording.as_ref()) {
            (None, Step::Recording { builder, .. }, _) => builder
                .devices
                .iter()
                .map(|t| DeviceStatus {
                    serial: t.serial.clone(),
                    kind: Some(t.kind),
                    tracked: t.tracked_now,
                    tracked_share: Some(builder.share(t)),
                    mode: self.mode(&t.serial),
                    ..Default::default()
                })
                .collect(),
            (None, Step::Watching, Some(rec)) => {
                let recorded = rec.tracks.iter().map(|t| {
                    let d = self.devices.get(&t.serial);
                    let deviation = d.and_then(|d| d.deviation);
                    DeviceStatus {
                        serial: t.serial.clone(),
                        kind: Some(t.kind),
                        group: Some(t.group),
                        tracked: d.is_some_and(|d| d.tracked),
                        recorded: true,
                        tracked_share: t.tracked_share,
                        held: d.is_some_and(|d| d.hold),
                        mode: self.mode(&t.serial),
                        distance_cm: deviation.map(|(m, _)| (m * 1000.0).round() / 10.0),
                        angle_deg: deviation.map(|(_, a)| (a * 10.0).round() / 10.0),
                    }
                });
                let share = |serial: &str| rec.left_out.iter().any(|l| l.serial == serial).then_some(0.0);
                let seen = self.others.iter().map(|(serial, kind, tracked)| DeviceStatus {
                    serial: serial.clone(),
                    kind: Some(*kind),
                    tracked: *tracked,
                    tracked_share: share(serial),
                    mode: self.mode(serial),
                    ..Default::default()
                });
                let gone = rec.left_out.iter().filter(|l| !self.others.iter().any(|o| o.0 == l.serial)).map(|l| DeviceStatus {
                    serial: l.serial.clone(),
                    kind: Some(l.kind),
                    tracked_share: Some(0.0),
                    mode: self.mode(&l.serial),
                    ..Default::default()
                });
                recorded.chain(seen).chain(gone).collect()
            }
            _ => Vec::new(),
        };
        let watching = stage == Stage::Watching;
        let (recorded_at, position) = match self.recording.as_ref().filter(|_| watching) {
            Some(rec) => (Some(rec.recorded_at), cfg.position_for(&rec.lying).map(|i| cfg.positions[i].name.clone())),
            None => (None, None),
        };
        let name = self.recording.as_ref().filter(|_| watching).and_then(|r| r.name.clone());
        Status { replaying: self.replaying, name, stage, seconds_left: until.map(|u| (u - now).max(0.0).ceil() as u32), recorded_at, position, devices }
    }

    /// One tick. `cfg` is the configuration of the moment.
    pub fn tick(&mut self, cfg: &TrackingGuardConfig, input: &Input) -> Output {
        let mut out = Output::default();
        let now = input.now;
        let dt = self.last_tick.map(|t| (now - t).clamp(0.0, 0.2) as f32).unwrap_or(0.0);
        self.last_tick = Some(now);

        self.command(cfg, input, &mut out);
        if input.available && !input.devices.is_empty() {
            if let Some(rec) = self.pending_replay.take() {
                self.start_replay(rec, input, &mut out);
            }
        }

        // Asleep with the switch on: one recording per sleep.
        let active = (cfg.enabled && input.asleep || self.replaying || self.manual) && input.available;
        match (&self.step, active) {
            (Step::Off, true) => self.step = Step::Waiting { until: now + cfg.start_delay(), sound: true },
            (Step::Off, false) => {}
            (_, false) => {
                self.step = Step::Off;
                self.modes.clear();
                self.replaying = false;
                self.manual = false;
            }
            _ => {}
        }

        if self.calib.is_some() {
            self.calibrate(cfg, input, &mut out);
        } else {
            self.advance(cfg, input, &mut out);
        }

        let watch = self.calib.is_none() && matches!(self.step, Step::Watching);
        self.devices(cfg, input, dt, watch, &mut out);
        out.stage = if input.available {
            self.playspace(now, input.stage)
        } else {
            self.space = None;
            None
        };
        out
    }

    /// Whether a replay moves the playspace now.
    pub fn moves_playspace(&self) -> bool {
        self.space.is_some()
    }

    /// The playspace offset of a replay at `now`, blended in and out with
    /// it, given the offset as it is (`stage`). A move of the playspace that
    /// isn't ours (you dragged it) is kept, and stays when the replay ends.
    /// Also called between ticks, with Monado available.
    pub fn playspace(&mut self, now: f64, stage: Option<Pose>) -> Option<Pose> {
        let (Some(space), Some(rec)) = (self.space.as_mut(), self.recording.as_ref()) else {
            self.space = None;
            return None;
        };
        if let (Some(measured), Some(set)) = (stage, space.set) {
            if measured.distance(&set) > SET_STAGE_M || measured.angle_deg(&set) > SET_STAGE_DEG {
                space.dragged = measured.then(&set.inverse()).then(&space.dragged);
            }
        }
        let dt = space.last.map_or(0.0, |t| (now - t).clamp(0.0, 0.2) as f32);
        space.last = Some(now);
        let step = if self.replaying { dt / BLEND_IN_SECS } else { -dt / BLEND_OUT_SECS };
        space.weight = (space.weight + step).clamp(0.0, 1.0);
        let recorded = rec.stage_at(now - self.play_origin).map_or(Pose::IDENTITY, |s| s.then(&space.first_inv));
        let change = space.by.then(&recorded).then(&space.by.inverse());
        let applied = Pose::IDENTITY.lerp(&change, smoothstep(space.weight));
        let set = space.dragged.then(&applied).then(&space.base);
        space.set = Some(set);
        if !self.replaying && space.weight <= 0.0 {
            self.space = None;
        }
        Some(set)
    }

    fn command(&mut self, cfg: &TrackingGuardConfig, input: &Input, out: &mut Output) {
        let now = input.now;
        match input.command {
            Some(Command::Record) => {
                if self.calib.is_none() && input.available {
                    self.manual = matches!(self.step, Step::Off);
                    self.stop_replay();
                    self.step = Step::Settling { until: now + cfg.settle() };
                    out.cue = Some(Cue::Start);
                }
            }
            Some(Command::Calibrate) => {
                if self.calib.is_none() && input.available {
                    self.calib = Some(Calib::Settle { until: now + cfg.settle() });
                    out.cue = Some(Cue::Start);
                    // A recording that was about to be made, or half made, is
                    // made right after the calibration.
                    if matches!(self.step, Step::Settling { .. } | Step::Recording { .. }) {
                        self.step = Step::Waiting { until: now, sound: true };
                    }
                }
            }
            Some(Command::Finish) => match self.calib.take() {
                Some(Calib::Move { lying, max, .. }) => {
                    let ranges: BTreeMap<Group, (u32, u32)> = max
                        .iter()
                        .map(|(g, (metres, degrees))| {
                            let cm = (metres * 100.0 * CALIBRATE_MARGIN).ceil() as u32;
                            let deg = (degrees * CALIBRATE_MARGIN).ceil() as u32;
                            let cm = cm.clamp(*DISTANCE_CM.start(), *DISTANCE_CM.end());
                            (*g, (cm, deg.clamp(*ANGLE_DEG.start(), *ANGLE_DEG.end())))
                        })
                        .collect();
                    out.events.push(if ranges.is_empty() {
                        Event::NothingCalibrated
                    } else {
                        Event::Calibrated(Calibration { lying, ranges })
                    });
                    out.cue = Some(Cue::Done);
                }
                // Stopped before there was a pose to measure from.
                Some(_) => {
                    out.events.push(Event::NothingCalibrated);
                    out.cue = Some(Cue::Done);
                }
                None => {}
            },
            Some(Command::Cancel) => self.calib = None,
            None => {}
        }
    }

    /// The steps of a sleep: wait, sound, settle, record, watch.
    fn advance(&mut self, cfg: &TrackingGuardConfig, input: &Input, out: &mut Output) {
        let now = input.now;
        match &mut self.step {
            Step::Waiting { until, sound } if now >= *until => {
                if *sound {
                    out.cue = out.cue.or(Some(Cue::Start));
                    self.step = Step::Settling { until: now + cfg.settle() };
                } else {
                    self.step = Step::Recording { until: now + cfg.record(), builder: Builder::new(now) };
                }
            }
            Step::Settling { until } if now >= *until => {
                self.step = Step::Recording { until: now + cfg.record(), builder: Builder::new(now) };
            }
            Step::Recording { until, builder } => {
                builder.add(now, input.devices, input.stage);
                if now >= *until {
                    let Step::Recording { builder, .. } = std::mem::replace(&mut self.step, Step::Watching) else {
                        return;
                    };
                    match builder.finish(cfg, input.unix_now) {
                        Ok(rec) => {
                            out.events.push(Event::Recorded { devices: rec.tracks.len(), manual: self.manual });
                            self.manual = false;
                            out.cue = out.cue.or(Some(Cue::Done));
                            self.recording = Some(rec);
                            self.devices.clear();
                            self.play_origin = now;
                        }
                        Err(left_out) => {
                            // Nothing was tracked (headset off, base stations
                            // off): look again in a while, without the sound.
                            out.events.push(Event::NothingRecorded(left_out));
                            self.step = if std::mem::take(&mut self.manual) {
                                out.cue = out.cue.or(Some(Cue::Done));
                                Step::Off
                            } else {
                                Step::Waiting { until: now + RETRY_SECS, sound: false }
                            };
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn calibrate(&mut self, cfg: &TrackingGuardConfig, input: &Input, out: &mut Output) {
        let now = input.now;
        let tracked = || input.devices.iter().filter(|r| !r.serial.is_empty() && r.tracked && r.pose.is_finite());
        match self.calib.as_mut() {
            Some(Calib::Settle { until }) if now >= *until => {
                self.calib = Some(Calib::Reference { until: now + CALIBRATE_REFERENCE_SECS, means: Vec::new() });
            }
            Some(Calib::Reference { until, means }) => {
                for r in tracked() {
                    match means.iter_mut().find(|m| m.0 == r.serial) {
                        Some(m) => m.2.add(&r.pose),
                        None => {
                            let mut m = Mean::new();
                            m.add(&r.pose);
                            means.push((r.serial.clone(), r.kind, m));
                        }
                    }
                }
                if now >= *until {
                    let poses: Vec<(String, DeviceKind, Pose)> =
                        means.iter().filter_map(|(s, k, m)| Some((s.clone(), *k, m.get()?))).collect();
                    if poses.is_empty() {
                        out.events.push(Event::NothingCalibrated);
                        out.cue = Some(Cue::Done);
                        self.calib = None;
                        return;
                    }
                    let head = poses.iter().find(|p| p.1 == DeviceKind::Headset).map(|p| p.2);
                    let lying = Lying::of(
                        head.as_ref(),
                        hip_tracker(poses.iter().map(|(s, k, p)| (s.as_str(), *k, cfg.group_of(s, *k, p, head.as_ref()), p))),
                    );
                    let anchors = poses
                        .into_iter()
                        .map(|(s, k, p)| {
                            let group = cfg.group_of(&s, k, &p, head.as_ref());
                            (s, group, p)
                        })
                        .collect();
                    // The second sound: now move, until you say stop.
                    out.cue = Some(Cue::Start);
                    self.calib = Some(Calib::Move {
                        until: now + CALIBRATE_MAX_SECS,
                        anchors,
                        lying,
                        max: BTreeMap::new(),
                        recent: VecDeque::new(),
                    });
                }
            }
            Some(Calib::Move { until, anchors, max, recent, .. }) => {
                for r in tracked() {
                    if let Some((_, group, anchor)) = anchors.iter().find(|a| a.0 == r.serial) {
                        recent.push_back((now, *group, r.pose.distance(anchor), r.pose.angle_deg(anchor)));
                    }
                }
                // What is old enough not to be the reach for the stop button counts.
                while recent.front().is_some_and(|m| m.0 <= now - CALIBRATE_TRAIL_SECS) {
                    if let Some((_, group, metres, degrees)) = recent.pop_front() {
                        let m = max.entry(group).or_insert((0.0, 0.0));
                        m.0 = m.0.max(metres);
                        m.1 = m.1.max(degrees);
                    }
                }
                if now >= *until {
                    out.events.push(Event::CalibrationAbandoned);
                    out.cue = Some(Cue::Done);
                    self.calib = None;
                }
            }
            _ => {}
        }
    }

    /// The devices of the recording: who is away, who moves, what to report.
    /// With `watch` off (not watching, calibrating) every device is given
    /// back, gently.
    fn devices(&mut self, cfg: &TrackingGuardConfig, input: &Input, dt: f32, watch: bool, out: &mut Output) {
        let now = input.now;
        let Some(rec) = self.recording.as_ref() else { return };
        let window = cfg.release_after();

        // Where every device is, and whether one of them moves fast.
        let mut mover: Option<String> = None;
        for track in &rec.tracks {
            let dev = self.devices.entry(track.serial.clone()).or_default();
            let reading = input.devices.iter().find(|r| r.serial == track.serial);
            let real = reading.filter(|r| r.tracked && r.pose.is_finite()).map(|r| r.pose);
            // A device that comes back from being lost jumps: that is no movement.
            if real.is_some() != dev.tracked {
                dev.motion.clear();
            }
            dev.tracked = real.is_some();
            dev.deviation = real.map(|p| (p.distance(&track.anchor), p.angle_deg(&track.anchor)));
            let Some(p) = real else { continue };
            dev.last_real = Some(p);
            dev.motion.push_back((now, p));
            // Keep one sample that is a window old, drop the ones before it.
            while dev.motion.len() > 2 && dev.motion[1].0 <= now - window {
                dev.motion.pop_front();
            }
            let auto = self.modes.get(&track.serial).is_none_or(|m| *m == DeviceMode::Auto);
            if !watch || !auto || !cfg.limit_for(track.group, &rec.lying).enabled || mover.is_some() {
                continue;
            }
            if let Some((t0, p0)) = dev.motion.front() {
                let span = (now - t0) as f32;
                if span >= window as f32 * 0.8 && span > 0.0 {
                    let fast = p.distance(p0) / span >= cfg.release_speed() || p.angle_deg(p0) / span >= cfg.release_turn();
                    if fast {
                        mover = Some(track.serial.clone());
                    }
                }
            }
        }

        if watch {
            self.others = input
                .devices
                .iter()
                .filter(|r| !rec.tracks.iter().any(|t| t.serial == r.serial))
                .map(|r| (r.serial.clone(), r.kind, r.tracked))
                .collect();
        }

        let mode = |serial: &str| self.modes.get(serial).copied().unwrap_or_default();
        let released = watch && (mover.is_some() || input.user_active);
        if released && self.devices.iter().any(|(serial, d)| d.hold && mode(serial) == DeviceMode::Auto) {
            out.events.push(Event::Released(mover));
        }

        for track in &rec.tracks {
            let Some(dev) = self.devices.get_mut(&track.serial) else { continue };
            let limit = cfg.limit_for(track.group, &rec.lying);
            let mode = mode(&track.serial);
            if watch && mode == DeviceMode::Always {
                dev.hold = true;
                dev.out_since = None;
                dev.in_since = None;
            } else if !watch || mode == DeviceMode::Never || !limit.enabled || released {
                // Nothing is played, and "away for too long" starts from now.
                dev.hold = false;
                dev.out_since = None;
                dev.in_since = None;
            } else {
                let (max_m, max_deg) = (limit.distance_cm as f32 / 100.0, limit.angle_deg as f32);
                let away = dev.deviation.is_none_or(|(m, a)| m > max_m || a > max_deg);
                let back = dev.deviation.is_some_and(|(m, a)| m <= max_m * RETURN_FRACTION && a <= max_deg * RETURN_FRACTION);
                if !dev.hold {
                    if away {
                        let since = *dev.out_since.get_or_insert(now);
                        if now - since >= cfg.hold_after() {
                            dev.hold = true;
                            dev.in_since = None;
                            out.events.push(Event::Held(track.serial.clone()));
                        }
                    } else {
                        dev.out_since = None;
                    }
                } else if back {
                    let since = *dev.in_since.get_or_insert(now);
                    if now - since >= RETURN_SECS {
                        dev.hold = false;
                        dev.out_since = None;
                        out.events.push(Event::Returned(track.serial.clone()));
                    }
                } else {
                    dev.in_since = None;
                }
            }

            let step = if dev.hold { dt / BLEND_IN_SECS } else { -dt / BLEND_OUT_SECS };
            dev.weight = (dev.weight + step).clamp(0.0, 1.0);
            if dev.weight > 0.0 {
                let played = rec.sample(track, now - self.play_origin);
                // Where it is, or where it was last seen if it is lost.
                let pose = match dev.last_real {
                    Some(r) => r.lerp(&played, smoothstep(dev.weight)),
                    None => played,
                };
                out.overrides.push((track.serial.clone(), pose));
                dev.overridden = true;
            } else if dev.overridden {
                out.release.push(track.serial.clone());
                dev.overridden = false;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TICK: f64 = 1.0 / 30.0;

    fn cfg() -> TrackingGuardConfig {
        TrackingGuardConfig { enabled: true, start_delay_secs: 2, settle_secs: 1, record_secs: 10, hold_after_secs: 3, ..Default::default() }
    }

    fn at(x: f32, y: f32, z: f32) -> Pose {
        Pose { pos: [x, y, z], rot: [0.0, 0.0, 0.0, 1.0] }
    }

    /// Turned by `deg` around the up axis.
    fn turned(p: Pose, deg: f32) -> Pose {
        let h = deg.to_radians() / 2.0;
        Pose { pos: p.pos, rot: [0.0, h.sin(), 0.0, h.cos()] }
    }

    fn dev(serial: &str, kind: DeviceKind, pose: Pose) -> Reading {
        Reading { serial: serial.into(), kind, pose, tracked: true }
    }

    /// Someone lying on their back: headset, two controllers, hip and two feet trackers.
    fn body() -> Vec<Reading> {
        vec![
            dev("HMD", DeviceKind::Headset, at(0.0, 0.3, 0.0)),
            dev("LEFT", DeviceKind::LeftHand, at(-0.4, 0.2, 0.6)),
            dev("RIGHT", DeviceKind::RightHand, at(0.4, 0.2, 0.6)),
            dev("HIP", DeviceKind::Tracker, at(0.0, 0.2, 0.7)),
            dev("FOOT-L", DeviceKind::Tracker, at(-0.15, 0.15, 1.6)),
            dev("FOOT-R", DeviceKind::Tracker, at(0.15, 0.15, 1.6)),
        ]
    }

    /// A guard and a clock to drive it with.
    struct Rig {
        guard: Guard,
        cfg: TrackingGuardConfig,
        now: f64,
        asleep: bool,
        devices: Vec<Reading>,
        stage: Option<Pose>,
        cues: Vec<Cue>,
        events: Vec<Event>,
        /// What the last tick answered.
        last: Output,
    }

    impl Rig {
        fn new() -> Self {
            Rig {
                guard: Guard::default(),
                cfg: cfg(),
                now: 100.0,
                asleep: true,
                devices: body(),
                stage: None,
                cues: Vec::new(),
                events: Vec::new(),
                last: Output::default(),
            }
        }

        fn tick_with(&mut self, command: Option<Command>, user_active: bool) {
            self.now += TICK;
            let input = Input {
                now: self.now,
                unix_now: 1_800_000_000,
                asleep: self.asleep,
                available: true,
                devices: &self.devices,
                stage: self.stage,
                user_active,
                command,
            };
            let out = self.guard.tick(&self.cfg, &input);
            self.cues.extend(out.cue);
            self.events.extend(out.events.iter().cloned());
            self.last = out;
        }

        fn run(&mut self, secs: f64) {
            for _ in 0..(secs / TICK).round() as u32 {
                self.tick_with(None, false);
            }
        }

        /// Through the start delay, the settling and the recording.
        fn recorded() -> Self {
            let mut r = Rig::new();
            r.run(14.0);
            assert_eq!(r.guard.stage(), Stage::Watching);
            r
        }

        fn device(&mut self, serial: &str) -> &mut Reading {
            self.devices.iter_mut().find(|d| d.serial == serial).unwrap()
        }

        fn overridden(&self, serial: &str) -> Option<Pose> {
            self.last.overrides.iter().find(|o| o.0 == serial).map(|o| o.1)
        }

        fn held(&self) -> Vec<String> {
            let mut v: Vec<String> = self.guard.status(&self.cfg, self.now).devices.into_iter().filter(|d| d.held).map(|d| d.serial).collect();
            v.sort();
            v
        }
    }

    #[test]
    fn defaults_are_off_30_s_then_5_s_then_a_minute() {
        let c = TrackingGuardConfig::default();
        assert!(!c.enabled);
        assert_eq!((c.start_delay_secs, c.settle_secs, c.record_secs), (30, 5, 60));
        assert_eq!(c.hold_after_secs, 10);
        assert!(c.sound);
        assert!(Group::ALL.iter().all(|g| c.limit(*g).enabled));
    }

    #[test]
    fn out_of_range_values_are_clamped() {
        let mut c = TrackingGuardConfig { record_secs: 0, hold_after_secs: 0, release_after_ms: 0, sound_volume: 0, ..Default::default() };
        c.head = GuardLimit { enabled: true, distance_cm: 0, angle_deg: 999 };
        assert_eq!(c.record(), 10.0);
        assert_eq!(c.hold_after(), 1.0);
        assert_eq!(c.release_after(), 0.1);
        assert_eq!(c.volume(), 0.05);
        assert_eq!(c.limit(Group::Head), GuardLimit { enabled: true, distance_cm: 1, angle_deg: 180 });
    }

    #[test]
    fn a_sleep_waits_plays_the_sound_settles_records_and_watches() {
        let mut r = Rig::new();
        r.run(1.0);
        assert_eq!(r.guard.stage(), Stage::Waiting);
        assert_eq!(r.guard.wants(), Pace::Idle);
        assert!(r.cues.is_empty());
        r.run(1.5);
        assert_eq!(r.guard.stage(), Stage::Settling);
        assert_eq!(r.cues, [Cue::Start]);
        r.run(1.0);
        assert_eq!(r.guard.stage(), Stage::Recording);
        assert_eq!(r.guard.wants(), Pace::Fast);
        r.run(10.5);
        assert_eq!(r.guard.stage(), Stage::Watching);
        assert_eq!(r.guard.wants(), Pace::Slow);
        assert_eq!(r.cues, [Cue::Start, Cue::Done]);
        assert_eq!(r.events, [Event::Recorded { devices: 6, manual: false }]);
        let rec = r.guard.recording().unwrap();
        assert!(rec.is_valid());
        assert!((rec.duration() - 10.0).abs() < 0.1);
        assert_eq!(rec.recorded_at, 1_800_000_000);
        // Nothing moved: nothing is overridden.
        assert!(r.last.overrides.is_empty());
    }

    #[test]
    fn trackers_are_told_apart_by_their_distance_to_the_headset_unless_a_role_is_set() {
        let r = Rig::recorded();
        let group = |serial: &str| r.guard.recording().unwrap().tracks.iter().find(|t| t.serial == serial).unwrap().group;
        assert_eq!(group("HMD"), Group::Head);
        assert_eq!(group("LEFT"), Group::Hands);
        assert_eq!(group("HIP"), Group::Hips);
        assert_eq!(group("FOOT-L"), Group::Legs);

        let mut r = Rig::new();
        r.cfg.tracker_roles.insert("HIP".into(), TrackerRole::Legs);
        r.cfg.tracker_roles.insert("FOOT-L".into(), TrackerRole::Hips);
        r.run(14.0);
        let group = |serial: &str| r.guard.recording().unwrap().tracks.iter().find(|t| t.serial == serial).unwrap().group;
        assert_eq!(group("HIP"), Group::Legs);
        assert_eq!(group("FOOT-L"), Group::Hips);
        assert_eq!(group("FOOT-R"), Group::Legs);
    }

    #[test]
    fn a_device_that_stays_away_too_long_plays_its_recording_and_the_others_track() {
        let mut r = Rig::recorded();
        // The headset slides off the pillow, slowly: half a metre in five seconds.
        for i in 0..150 {
            r.device("HMD").pose = at(0.5 * (i as f32 / 150.0), 0.3, 0.0);
            r.tick_with(None, false);
        }
        // Away since about a second and a half in (15 cm), held three seconds later.
        assert_eq!(r.held(), ["HMD"]);
        assert!(r.events.contains(&Event::Held("HMD".into())));
        r.run(2.0);
        // Fully on its recording by now: where it lay, not where it is.
        let p = r.overridden("HMD").unwrap();
        assert!(p.distance(&at(0.0, 0.3, 0.0)) < 0.001, "{p:?}");
        assert_eq!(r.last.overrides.len(), 1);
        assert_eq!(r.guard.wants(), Pace::Fast);
    }

    #[test]
    fn a_short_trip_out_of_range_changes_nothing() {
        let mut r = Rig::recorded();
        r.device("LEFT").pose = at(-0.4, 0.2, 1.2);
        r.run(2.0);
        r.device("LEFT").pose = at(-0.4, 0.2, 0.6);
        r.run(5.0);
        assert!(r.held().is_empty());
        assert!(r.last.overrides.is_empty());
    }

    #[test]
    fn turning_too_far_counts_like_moving_too_far() {
        let mut r = Rig::recorded();
        let p = r.device("HMD").pose;
        // Slowly, so that it is no fast movement: 60 degrees in six seconds.
        for i in 0..180 {
            r.device("HMD").pose = turned(p, 60.0 * i as f32 / 180.0);
            r.tick_with(None, false);
        }
        r.run(2.0);
        assert_eq!(r.held(), ["HMD"]);
    }

    #[test]
    fn the_blend_into_the_recording_is_gradual() {
        let mut r = Rig::recorded();
        r.device("HIP").pose = at(0.0, 0.2, 1.1);
        // The jump there is a fast movement; then it rests away.
        r.run(3.6);
        assert_eq!(r.held(), ["HIP"]);
        let early = r.overridden("HIP").unwrap();
        r.run(0.5);
        let mid = r.overridden("HIP").unwrap();
        r.run(1.5);
        let late = r.overridden("HIP").unwrap();
        // From where it is (z 1.1) to where it lay (z 0.7).
        assert!(early.pos[2] > mid.pos[2] && mid.pos[2] > late.pos[2], "{early:?} {mid:?} {late:?}");
        assert!((late.pos[2] - 0.7).abs() < 0.001);
    }

    #[test]
    fn a_fast_movement_gives_every_device_back_and_resting_away_takes_them_again() {
        let mut r = Rig::recorded();
        r.device("HMD").pose = at(0.6, 0.0, 0.0);
        r.device("HIP").pose = at(0.0, 0.2, 1.3);
        r.run(6.0);
        assert_eq!(r.held(), ["HIP", "HMD"]);
        r.events.clear();

        // A hand that was never away moves fast: half a metre in half a second.
        for i in 0..15 {
            r.device("RIGHT").pose = at(0.4, 0.2 + 0.5 * (i as f32 / 15.0), 0.6);
            r.tick_with(None, false);
        }
        assert!(r.held().is_empty());
        assert!(r.events.contains(&Event::Released(Some("RIGHT".into()))));
        // Given back gently, then really given back.
        r.run(1.0);
        assert!(r.last.overrides.is_empty());
        assert_eq!(r.guard.wants(), Pace::Slow);

        // The hand is back and still; the headset and hip still lie where they fell.
        r.device("RIGHT").pose = at(0.4, 0.2, 0.6);
        r.run(1.5);
        assert!(r.held().is_empty(), "not yet: away for too long counts from the movement");
        r.run(3.0);
        assert_eq!(r.held(), ["HIP", "HMD"]);
    }

    #[test]
    fn a_device_that_finds_its_way_back_tracks_again() {
        let mut r = Rig::recorded();
        r.device("LEFT").pose = at(-0.4, 0.2, 1.3);
        r.run(6.0);
        assert_eq!(r.held(), ["LEFT"]);
        // Back, slowly: 70 cm in seven seconds.
        for i in 0..210 {
            r.device("LEFT").pose = at(-0.4, 0.2, 1.3 - 0.7 * (i as f32 / 210.0));
            r.tick_with(None, false);
        }
        r.run(3.0);
        assert!(r.held().is_empty());
        assert!(r.events.contains(&Event::Returned("LEFT".into())));
        assert!(r.last.overrides.is_empty());
    }

    #[test]
    fn a_device_that_loses_tracking_is_played_and_its_jump_back_is_no_movement() {
        let mut r = Rig::recorded();
        r.device("FOOT-L").tracked = false;
        r.run(4.0);
        assert_eq!(r.held(), ["FOOT-L"]);
        r.run(2.0);
        // Its last real pose was where it lay, so that is where it stays.
        assert!(r.overridden("FOOT-L").unwrap().distance(&at(-0.15, 0.15, 1.6)) < 0.001);
        r.events.clear();

        // Tracking comes back with the tracker somewhere else entirely.
        r.device("FOOT-L").tracked = true;
        r.device("FOOT-L").pose = at(-0.15, 0.15, 2.4);
        r.run(1.0);
        assert_eq!(r.held(), ["FOOT-L"]);
        assert!(!r.events.iter().any(|e| matches!(e, Event::Released(_))), "{:?}", r.events);
    }

    #[test]
    fn a_switched_off_body_part_is_never_played_and_does_not_give_the_others_back() {
        let mut r = Rig::recorded();
        r.cfg.hands.enabled = false;
        r.device("LEFT").pose = at(-0.4, 0.2, 1.5);
        r.device("HMD").pose = at(0.6, 0.0, 0.0);
        r.run(6.0);
        assert_eq!(r.held(), ["HMD"]);
        // The hands wave about: they are not watched.
        for i in 0..30 {
            r.device("LEFT").pose = at(-0.4, 0.2 + 0.03 * i as f32, 1.5);
            r.tick_with(None, false);
        }
        assert_eq!(r.held(), ["HMD"]);
    }

    #[test]
    fn doing_something_on_purpose_gives_every_device_back() {
        let mut r = Rig::recorded();
        r.device("HMD").pose = at(0.6, 0.0, 0.0);
        r.run(6.0);
        assert_eq!(r.held(), ["HMD"]);
        r.tick_with(None, true);
        assert!(r.held().is_empty());
        // For as long as it lasts, nothing is taken.
        for _ in 0..300 {
            r.tick_with(None, true);
        }
        assert!(r.held().is_empty());
        assert!(r.last.overrides.is_empty());
        r.run(4.0);
        assert_eq!(r.held(), ["HMD"]);
    }

    #[test]
    fn waking_gives_the_devices_back_and_the_next_sleep_records_again() {
        let mut r = Rig::recorded();
        r.device("HMD").pose = at(0.6, 0.0, 0.0);
        r.run(6.0);
        assert!(r.overridden("HMD").is_some());

        r.asleep = false;
        r.tick_with(None, false);
        assert_eq!(r.guard.stage(), Stage::Off);
        r.run(1.0);
        assert!(r.last.overrides.is_empty());
        assert_eq!(r.guard.wants(), Pace::Idle);
        assert_eq!(r.guard.devices.values().filter(|d| d.overridden).count(), 0);

        // Asleep again, lying somewhere else: a new recording, the old one is not used.
        r.cues.clear();
        r.asleep = true;
        r.run(14.0);
        assert_eq!(r.guard.stage(), Stage::Watching);
        assert_eq!(r.cues, [Cue::Start, Cue::Done]);
        r.run(5.0);
        assert!(r.held().is_empty(), "the headset lies where the new recording has it");
    }

    #[test]
    fn the_override_ends_exactly_once_when_a_device_is_given_back() {
        let mut r = Rig::recorded();
        r.device("HMD").pose = at(0.6, 0.0, 0.0);
        r.run(6.0);
        let mut releases = 0;
        r.asleep = false;
        for _ in 0..60 {
            r.tick_with(None, false);
            releases += r.last.release.iter().filter(|s| *s == "HMD").count();
        }
        assert_eq!(releases, 1);
    }

    #[test]
    fn switching_the_feature_off_stops_it_and_on_again_starts_over() {
        let mut r = Rig::recorded();
        r.cfg.enabled = false;
        r.run(0.5);
        assert_eq!(r.guard.stage(), Stage::Off);
        r.cfg.enabled = true;
        r.run(0.5);
        assert_eq!(r.guard.stage(), Stage::Waiting);
    }

    #[test]
    fn record_again_skips_the_start_delay_and_replaces_the_recording() {
        let mut r = Rig::recorded();
        r.cues.clear();
        // Lying differently now.
        r.device("HMD").pose = at(0.3, 0.3, 0.0);
        r.tick_with(Some(Command::Record), false);
        assert_eq!(r.guard.stage(), Stage::Settling);
        assert_eq!(r.cues, [Cue::Start]);
        r.run(11.5);
        assert_eq!(r.guard.stage(), Stage::Watching);
        let head = r.guard.recording().unwrap().tracks.iter().find(|t| t.serial == "HMD").unwrap().anchor;
        assert!(head.distance(&at(0.3, 0.3, 0.0)) < 0.001);
    }

    #[test]
    fn a_recording_that_catches_nothing_is_tried_again_without_the_sound() {
        let mut r = Rig::new();
        r.devices.iter_mut().for_each(|d| d.tracked = false);
        r.run(14.0);
        assert_eq!(r.guard.stage(), Stage::Waiting);
        assert!(matches!(r.events.as_slice(), [Event::NothingRecorded(seen)] if seen.len() == 6));
        assert_eq!(r.cues, [Cue::Start]);
        r.devices.iter_mut().for_each(|d| d.tracked = true);
        r.run(RETRY_SECS + 11.0);
        assert_eq!(r.guard.stage(), Stage::Watching);
        assert_eq!(r.cues, [Cue::Start, Cue::Done]);
    }

    #[test]
    fn a_device_tracked_for_part_of_the_recording_is_kept_and_one_never_tracked_is_left_out() {
        let mut r = Rig::new();
        r.device("FOOT-L").tracked = false;
        r.run(3.5);
        assert_eq!(r.guard.stage(), Stage::Recording);
        r.device("FOOT-R").tracked = false;
        let recording = r.guard.status(&r.cfg, r.now).devices;
        let foot_r = recording.iter().find(|d| d.serial == "FOOT-R").unwrap();
        assert!(foot_r.tracked && foot_r.tracked_share.is_some_and(|s| s > 0.9));
        r.run(10.5);

        let rec = r.guard.recording().unwrap();
        let foot_r = rec.tracks.iter().find(|t| t.serial == "FOOT-R").unwrap();
        assert!(foot_r.tracked_share.is_some_and(|s| s > 0.0 && s < 0.1));
        assert_eq!(rec.tracks.len(), 5);
        assert_eq!(rec.left_out, [LeftOut { serial: "FOOT-L".into(), kind: DeviceKind::Tracker }]);

        let shown = r.guard.status(&r.cfg, r.now).devices;
        let foot_l = shown.iter().find(|d| d.serial == "FOOT-L").unwrap();
        assert!(!foot_l.recorded && !foot_l.tracked && foot_l.tracked_share == Some(0.0));
        assert_eq!(shown.len(), 6);
    }

    #[test]
    fn a_device_set_to_always_plays_through_wake_ups_and_one_set_to_never_does_not() {
        let mut r = Rig::recorded();
        r.guard.set_mode("FOOT-L", DeviceMode::Always);
        r.run(2.0);
        assert_eq!(r.held(), ["FOOT-L"]);
        assert!(r.overridden("FOOT-L").is_some());
        r.tick_with(None, true);
        r.run(1.0);
        assert_eq!(r.held(), ["FOOT-L"]);

        r.guard.set_mode("FOOT-R", DeviceMode::Never);
        r.device("FOOT-R").pose = at(1.0, 0.15, 1.6);
        r.run(f64::from(r.cfg.hold_after_secs) + 2.0);
        assert_eq!(r.held(), ["FOOT-L"]);
        assert!(r.overridden("FOOT-R").is_none());

        r.asleep = false;
        r.run(1.0);
        r.asleep = true;
        r.run(14.0);
        assert_eq!(r.guard.mode("FOOT-L"), DeviceMode::Auto);
    }

    #[test]
    fn a_replayed_recording_plays_every_device_awake_until_stopped() {
        let mut r = Rig::recorded();
        let mut saved = r.guard.recording().unwrap().clone();
        saved.name = Some("Nap".into());
        r.asleep = false;
        r.run(1.0);
        assert_eq!(r.guard.stage(), Stage::Off);

        r.guard.replay(saved);
        r.run(2.0);
        let status = r.guard.status(&r.cfg, r.now);
        assert!(status.replaying);
        assert_eq!(status.name.as_deref(), Some("Nap"));
        assert_eq!(r.held().len(), 6);
        r.tick_with(None, true);
        r.run(1.0);
        assert_eq!(r.held().len(), 6);

        r.guard.stop_replay();
        r.run(1.0);
        assert_eq!(r.guard.stage(), Stage::Off);
        assert!(r.last.overrides.is_empty());
    }

    #[test]
    fn a_recording_asked_for_awake_is_made_and_kept_but_not_watched() {
        let mut r = Rig::new();
        r.asleep = false;
        r.cfg.enabled = false;
        r.run(1.0);
        assert_eq!(r.guard.stage(), Stage::Off);
        r.tick_with(Some(Command::Record), false);
        assert_eq!(r.guard.stage(), Stage::Settling);
        r.run(1.5);
        assert_eq!(r.guard.stage(), Stage::Recording);
        r.run(10.0);
        assert_eq!(r.events, [Event::Recorded { devices: 6, manual: true }]);
        assert_eq!(r.cues, [Cue::Start, Cue::Done]);
        r.run(0.5);
        assert_eq!(r.guard.stage(), Stage::Off);
        assert!(r.guard.recording().is_some());

        // Nothing tracked: no retry, it just ends.
        r.devices.iter_mut().for_each(|d| d.tracked = false);
        r.tick_with(Some(Command::Record), false);
        r.run(12.0);
        assert!(matches!(r.events.last(), Some(Event::NothingRecorded(_))));
        assert_eq!(r.guard.stage(), Stage::Off);
    }

    /// The whole body moved by `by`.
    fn move_body(r: &mut Rig, by: &Pose) {
        r.devices.iter_mut().for_each(|d| d.pose = by.then(&d.pose));
    }

    /// Ticks for `secs` with Monado reporting back the playspace offset the guard sets.
    fn run_with_playspace(r: &mut Rig, secs: f64) {
        for _ in 0..(secs / TICK).round() as u32 {
            r.tick_with(None, false);
            r.stage = r.last.stage.or(r.stage);
        }
    }

    fn close(a: &Pose, b: &Pose) -> bool {
        a.distance(b) < 0.005 && a.angle_deg(b) < 0.5
    }

    #[test]
    fn poses_compose_and_invert() {
        let a = Pose { pos: [1.0, 2.0, 3.0], rot: turned(Pose::IDENTITY, 90.0).rot };
        let b = Pose { pos: [0.5, 0.0, -1.0], rot: turned(Pose::IDENTITY, 30.0).rot };
        assert!(close(&a.then(&a.inverse()), &Pose::IDENTITY));
        assert!(close(&a.then(&b).then(&b.inverse()), &a));
        // Turning 90° around up takes +x to -z.
        assert!(close(&a.then(&at(1.0, 0.0, 0.0)), &Pose { pos: [1.0, 2.0, 2.0], rot: a.rot }));
    }

    #[test]
    fn a_replay_is_carried_onto_where_you_lie_now() {
        let mut r = Rig::recorded();
        let saved = r.guard.recording().unwrap().clone();
        r.asleep = false;
        r.run(1.0);
        // You lie elsewhere in the room now, turned the other way.
        let by = Pose { pos: [2.0, 0.0, -1.0], rot: turned(Pose::IDENTITY, 180.0).rot };
        move_body(&mut r, &by);

        r.guard.replay(saved);
        r.run(0.1);
        assert!(matches!(r.events.last(), Some(Event::Replaying { anchor: Some((serial, _, turned)), playspace: false }) if serial == "HIP" && (*turned - 180.0).abs() < 0.5));
        r.run(2.0);
        // Lying still, every device plays right where it is: nothing jumps away.
        for d in &r.devices {
            let played = r.overridden(&d.serial).unwrap();
            assert!(close(&played, &d.pose), "{} plays at {played:?}, is at {:?}", d.serial, d.pose);
        }
    }

    /// A recording during which the playspace is turned 40°, a bit at a
    /// time, and the rig awake after it.
    fn recorded_turning_the_playspace() -> (Rig, Recording) {
        let mut r = Rig::new();
        r.stage = Some(Pose::IDENTITY);
        r.run(3.5);
        for i in 1..=40 {
            r.stage = Some(turned(Pose::IDENTITY, i as f32));
            r.run(0.1);
        }
        r.run(10.0);
        let saved = r.guard.recording().unwrap().clone();
        assert!(saved.moves_playspace());
        r.asleep = false;
        r.run(1.0);
        (r, saved)
    }

    #[test]
    fn a_replay_turns_the_playspace_the_way_it_was_turned_and_gives_it_back() {
        let (mut r, saved) = recorded_turning_the_playspace();

        // Played lying turned 90° from then, with the playspace somewhere else.
        let by = Pose { pos: [1.0, 0.0, 0.0], rot: turned(Pose::IDENTITY, 90.0).rot };
        move_body(&mut r, &by);
        let base = Pose { pos: [0.3, 0.0, 0.2], rot: turned(Pose::IDENTITY, -20.0).rot };
        r.stage = Some(base);
        r.guard.replay(saved.clone());
        run_with_playspace(&mut r, 2.0 * TICK);
        assert!(close(&r.last.stage.unwrap(), &base));

        // Fully in: the playspace is turned by what it was turned by since the
        // recording's start, around the recording carried onto where you lie.
        run_with_playspace(&mut r, 4.0);
        let t = r.now - r.guard.play_origin;
        let carry = replay_anchor(&saved, &r.devices).unwrap().1;
        let change = saved.stage_at(t).unwrap().then(&saved.stage[0].inverse());
        let expected = carry.then(&change).then(&carry.inverse()).then(&base);
        assert!(close(&r.last.stage.unwrap(), &expected));
        assert!(r.last.stage.unwrap().angle_deg(&base) > 1.0);

        // You drag the playspace yourself: that is kept.
        let dragged = Pose { pos: [0.5, 0.0, 0.0], rot: Pose::IDENTITY.rot }.then(&r.last.stage.unwrap());
        r.stage = Some(dragged);
        run_with_playspace(&mut r, TICK);
        r.guard.stop_replay();
        run_with_playspace(&mut r, 1.0);
        let back = Pose { pos: [0.5, 0.0, 0.0], rot: Pose::IDENTITY.rot }.then(&base);
        assert!(close(&r.stage.unwrap(), &back), "{:?}", r.stage);
        assert!(r.guard.space.is_none());
    }

    #[test]
    fn a_replay_moves_the_playspace_between_ticks_and_keeps_a_slow_drag() {
        let (mut r, saved) = recorded_turning_the_playspace();
        r.stage = Some(Pose::IDENTITY);
        r.guard.replay(saved);
        run_with_playspace(&mut r, TICK);
        assert!(r.guard.moves_playspace());

        // Three steps between each two ticks, the blend in takes as long.
        let start = r.now;
        let mut moved_between = false;
        while r.now - start < 12.0 {
            let tick = r.last.stage.unwrap();
            for i in 1..=3 {
                let at = r.guard.playspace(r.now + TICK * i as f64 / 4.0, r.stage).unwrap();
                moved_between |= at.angle_deg(&tick) > 0.01;
                r.stage = Some(at);
            }
            run_with_playspace(&mut r, TICK);
            if r.now - start < BLEND_IN_SECS as f64 * 0.5 {
                assert!(r.guard.space.as_ref().unwrap().weight < 0.9);
            }
        }
        assert!(moved_between);

        // Dragged half a millimetre a step: every bit of it is kept.
        let before = r.last.stage.unwrap();
        for _ in 0..100 {
            let at = r.stage.unwrap();
            r.stage = Some(Pose { pos: [0.0005, 0.0, 0.0], rot: Pose::IDENTITY.rot }.then(&at));
            let set = r.guard.playspace(r.now + TICK / 2.0, r.stage).unwrap();
            r.stage = Some(set);
            run_with_playspace(&mut r, TICK);
        }
        let dragged = r.guard.space.as_ref().unwrap().dragged;
        assert!((dragged.pos[0] - 0.05).abs() < 0.001, "{dragged:?}");
        assert!(r.last.stage.unwrap().distance(&before) > 0.04);
    }

    #[test]
    fn the_recording_plays_forwards_then_backwards_without_a_jump() {
        let rec = Recording {
            name: None,
            recorded_at: 0,
            times: vec![0.0, 1.0, 2.0],
            tracks: vec![Track {
                serial: "A".into(),
                kind: DeviceKind::Tracker,
                group: Group::Hips,
                anchor: at(1.0, 0.0, 0.0),
                samples: vec![at(0.0, 0.0, 0.0), at(1.0, 0.0, 0.0), at(2.0, 0.0, 0.0)],
                tracked_share: Some(1.0),
            }],
            lying: Lying::default(),
            left_out: Vec::new(),
            stage: Vec::new(),
        };
        let x = |t: f64| rec.sample(&rec.tracks[0], t).pos[0];
        assert!((x(0.5) - 0.5).abs() < 1e-5);
        assert!((x(2.0) - 2.0).abs() < 1e-5);
        assert!((x(2.5) - 1.5).abs() < 1e-5);
        assert!((x(4.0) - 0.0).abs() < 1e-5);
        assert!((x(4.5) - 0.5).abs() < 1e-5);
        // No step anywhere over two loops.
        let mut prev = x(0.0);
        for i in 1..800 {
            let v = x(f64::from(i) * 0.01);
            assert!((v - prev).abs() < 0.011, "jump at {i}");
            prev = v;
        }
    }

    #[test]
    fn a_calibration_measures_how_far_each_body_part_went() {
        let mut r = Rig::new();
        r.asleep = false;
        r.tick_with(Some(Command::Calibrate), false);
        assert_eq!(r.guard.stage(), Stage::CalibrateSettle);
        r.run(1.2);
        assert_eq!(r.guard.stage(), Stage::CalibrateReference);
        r.run(CALIBRATE_REFERENCE_SECS);
        assert_eq!(r.guard.stage(), Stage::CalibrateMove);
        // The head goes 10.4 cm and turns 29 degrees; a hand goes 24 cm.
        r.device("HMD").pose = turned(at(0.104, 0.3, 0.0), 29.0);
        r.device("LEFT").pose = at(-0.4, 0.44, 0.6);
        r.run(5.0);
        r.device("HMD").pose = at(0.0, 0.3, 0.0);
        // It runs until it is stopped, however long that takes.
        r.run(90.0);
        assert_eq!(r.guard.stage(), Stage::CalibrateMove);
        assert_eq!(r.guard.status(&r.cfg, r.now).seconds_left, None);
        r.tick_with(Some(Command::Finish), false);
        assert_eq!(r.guard.stage(), Stage::Off);
        assert_eq!(r.cues, [Cue::Start, Cue::Start, Cue::Done]);
        let Some(Event::Calibrated(result)) = r.events.last() else { panic!("{:?}", r.events) };
        // With the margin of a fifth, rounded up.
        assert_eq!(result.ranges[&Group::Head], (13, 35));
        assert_eq!(result.ranges[&Group::Hands], (29, 1));
        // What didn't move gets the smallest limits there are.
        assert_eq!(result.ranges[&Group::Hips], (1, 1));
        assert_eq!(result.ranges[&Group::Legs], (1, 1));
        // The headset stood upright in this pose, and so did the hip tracker.
        assert!(tilt_angle_deg(result.lying.head.unwrap(), [0.0, -1.0, 0.0]).unwrap() < 0.1);
        assert!(tilt_angle_deg(result.lying.hip.unwrap(), [0.0, -1.0, 0.0]).unwrap() < 0.1);
    }

    #[test]
    fn the_reach_for_the_stop_button_is_not_measured() {
        let mut r = Rig::new();
        r.asleep = false;
        r.tick_with(Some(Command::Calibrate), false);
        r.run(1.2 + CALIBRATE_REFERENCE_SECS);
        assert_eq!(r.guard.stage(), Stage::CalibrateMove);
        // 10.4 cm up from where it lay.
        r.device("RIGHT").pose = at(0.4, 0.304, 0.6);
        r.run(10.0);
        // The hand goes up to point at the menu, then the button is pressed.
        r.device("RIGHT").pose = at(0.4, 0.9, 0.3);
        r.run(CALIBRATE_TRAIL_SECS - 1.0);
        r.tick_with(Some(Command::Finish), false);
        let Some(Event::Calibrated(result)) = r.events.last() else { panic!("{:?}", r.events) };
        assert_eq!(result.ranges[&Group::Hands], (13, 1));
    }

    #[test]
    fn a_calibration_stopped_too_early_or_never_keeps_nothing() {
        // Stopped while it still takes the pose to measure from.
        let mut r = Rig::new();
        r.asleep = false;
        r.tick_with(Some(Command::Calibrate), false);
        r.run(2.0);
        assert_eq!(r.guard.stage(), Stage::CalibrateReference);
        r.tick_with(Some(Command::Finish), false);
        assert_eq!(r.guard.stage(), Stage::Off);
        assert_eq!(r.events, [Event::NothingCalibrated]);

        // Stopped before anything measured is old enough to count.
        let mut r = Rig::new();
        r.asleep = false;
        r.tick_with(Some(Command::Calibrate), false);
        r.run(1.2 + CALIBRATE_REFERENCE_SECS + 1.0);
        r.tick_with(Some(Command::Finish), false);
        assert_eq!(r.events, [Event::NothingCalibrated]);

        // Never stopped: it ends by itself.
        let mut r = Rig::new();
        r.asleep = false;
        r.tick_with(Some(Command::Calibrate), false);
        r.run(CALIBRATE_MAX_SECS + 10.0);
        assert_eq!(r.guard.stage(), Stage::Off);
        assert_eq!(r.events, [Event::CalibrationAbandoned]);

        // Discarded.
        let mut r = Rig::new();
        r.asleep = false;
        r.tick_with(Some(Command::Calibrate), false);
        r.run(20.0);
        r.tick_with(Some(Command::Cancel), false);
        assert_eq!(r.guard.stage(), Stage::Off);
        assert!(r.events.is_empty());
    }

    /// The headset lying on its back / on its left side at `p`.
    fn on_back(p: Pose) -> Pose {
        let h = std::f32::consts::FRAC_PI_4;
        Pose { pos: p.pos, rot: [h.sin(), 0.0, 0.0, h.cos()] }
    }
    fn on_left(p: Pose) -> Pose {
        let h = std::f32::consts::FRAC_PI_4;
        Pose { pos: p.pos, rot: [0.0, 0.0, h.sin(), h.cos()] }
    }

    #[test]
    fn the_headsets_tilt_tells_how_you_lie() {
        let g = gravity_in(on_back(Pose::IDENTITY).rot);
        assert!(tilt_angle_deg(g, [0.0, 0.0, 1.0]).unwrap() < 0.1, "{g:?}");
        assert_eq!(position_name(g), "On my back");
        let g = gravity_in(on_left(Pose::IDENTITY).rot);
        assert!(tilt_angle_deg(g, [-1.0, 0.0, 0.0]).unwrap() < 0.1, "{g:?}");
        assert_eq!(position_name(g), "On my left side");
        assert_eq!(position_name(gravity_in(Pose::IDENTITY.rot)), "Sitting up");
        // Which way you face makes no difference.
        let facing = turned(Pose::IDENTITY, 137.0);
        let lying = Pose { pos: [0.0; 3], rot: slerp(facing.rot, facing.rot, 0.0) };
        assert!(tilt_angle_deg(gravity_in(lying.rot), [0.0, -1.0, 0.0]).unwrap() < 0.1);
    }

    /// Lying some way, as the headset alone tells it.
    fn head_only(rot: [f32; 4]) -> Lying {
        Lying { head: Some(gravity_in(rot)), hip: None }
    }

    #[test]
    fn calibrations_become_positions_and_the_closest_one_sets_the_limits() {
        let mut c = TrackingGuardConfig::default();
        let (back_rot, left_rot) = (on_back(Pose::IDENTITY).rot, on_left(Pose::IDENTITY).rot);
        let (back, left) = (head_only(back_rot), head_only(left_rot));
        let cal = |lying, head: (u32, u32)| Calibration { lying, ranges: [(Group::Head, head)].into_iter().collect() };

        // Without one, the general limits.
        assert_eq!(c.limit_for(Group::Head, &back), c.limit(Group::Head));

        assert_eq!(c.apply_calibration(&cal(back, (8, 20))), "On my back");
        assert_eq!(c.apply_calibration(&cal(left, (30, 70))), "On my left side");
        assert_eq!(c.positions.len(), 2);
        // A body part the calibration had no device for starts from the general limits.
        assert_eq!(c.positions[0].hands, GuardRange { distance_cm: 25, angle_deg: 60 });

        assert_eq!(c.limit_for(Group::Head, &back), GuardLimit { enabled: true, distance_cm: 8, angle_deg: 20 });
        assert_eq!(c.limit_for(Group::Head, &left), GuardLimit { enabled: true, distance_cm: 30, angle_deg: 70 });
        // In between, the closer one: a quarter of the way from back to left is still "back".
        let between = head_only(slerp(back_rot, left_rot, 0.25));
        assert_eq!(c.limit_for(Group::Head, &between).distance_cm, 8);
        // A recording with neither headset nor hip tracker goes by the general limits.
        assert_eq!(c.limit_for(Group::Head, &Lying::default()), c.limit(Group::Head));
        // The switch of a body part is the general one.
        c.head.enabled = false;
        assert!(!c.limit_for(Group::Head, &back).enabled);

        // Calibrating the same way of lying again updates it, one far enough from it is a new one.
        let nearly_back = head_only(slerp(back_rot, left_rot, 0.15));
        assert_eq!(c.apply_calibration(&cal(nearly_back, (9, 21))), "On my back");
        assert_eq!((c.positions.len(), c.positions[0].head), (2, GuardRange { distance_cm: 9, angle_deg: 21 }));
        let halfway = head_only(slerp(back_rot, left_rot, 0.5));
        let name = c.apply_calibration(&cal(halfway, (5, 5)));
        assert_eq!(c.positions.len(), 3);
        assert!(name == "On my back 2" || name == "On my left side 2", "{name}");

        // When it isn't known how you lay, a calibration sets the general limits.
        c.head.enabled = true;
        let general = Calibration { lying: Lying::default(), ranges: [(Group::Legs, (40, 50))].into_iter().collect() };
        assert_eq!(c.apply_calibration(&general), "the general limits");
        assert_eq!(c.legs, GuardLimit { enabled: true, distance_cm: 40, angle_deg: 50 });
        assert_eq!(c.positions.len(), 3);
    }

    #[test]
    fn with_a_hip_tracker_turning_only_the_head_is_still_the_same_position() {
        let (back_rot, left_rot) = (on_back(Pose::IDENTITY).rot, on_left(Pose::IDENTITY).rot);
        let lying = |head: [f32; 4], hip: [f32; 4]| Lying { head: Some(gravity_in(head)), hip: Some(gravity_in(hip)) };
        let position = |name: &str, lying, cm| GuardPosition { name: name.into(), lying, head: GuardRange { distance_cm: cm, angle_deg: 90 }, ..Default::default() };
        let mut c = TrackingGuardConfig::default();
        c.positions = vec![position("Back", lying(back_rot, back_rot), 40), position("Side", lying(left_rot, left_rot), 5)];

        // On the back with the head turned all the way to the side: the body says back.
        assert_eq!(c.position_for(&lying(left_rot, back_rot)), Some(0));
        // On the side with the head turned up: the body says side.
        assert_eq!(c.position_for(&lying(back_rot, left_rot)), Some(1));
        // Without a hip tracker tonight the head is all there is.
        assert_eq!(c.position_for(&head_only(left_rot)), Some(1));
        // A position calibrated without one is compared by the head alone.
        c.positions.push(position("Front", head_only(slerp(back_rot, left_rot, 2.0)), 9));
        assert_eq!(c.position_for(&lying(back_rot, back_rot)), Some(0));

        // And the same when a calibration is taken: head turned, body on the back, is "Back" again.
        let again = Calibration { lying: lying(slerp(back_rot, left_rot, 0.6), back_rot), ranges: [(Group::Head, (11, 12))].into_iter().collect() };
        assert_eq!(c.apply_calibration(&again), "Back");
        assert_eq!(c.positions.len(), 3);
    }

    #[test]
    fn a_recording_goes_by_the_position_you_lay_in() {
        let head = body()[0].pose;
        let positions = || {
            let position = |name: &str, rot, cm| GuardPosition { name: name.into(), lying: head_only(rot), head: GuardRange { distance_cm: cm, angle_deg: 90 }, ..Default::default() };
            // Lying on the back the head may move 40 cm, on the side 5 cm.
            vec![position("Back", on_back(head).rot, 40), position("Side", on_left(head).rot, 5)]
        };
        let mut r = Rig::new();
        r.cfg.positions = positions();
        r.device("HMD").pose = on_back(head);
        r.run(14.0);
        assert_eq!(r.guard.stage(), Stage::Watching);
        assert_eq!(r.guard.status(&r.cfg, r.now).position.as_deref(), Some("Back"));
        // The hip tracker of the recording is the one on the hips, not a foot.
        assert!(r.guard.recording().unwrap().lying.hip.is_some());
        // 20 cm away: within what the back allows (and beyond the general 15 cm).
        r.device("HMD").pose = on_back(at(0.2, 0.3, 0.0));
        r.run(6.0);
        assert!(r.held().is_empty());

        // The same on the side is too far.
        let mut r = Rig::new();
        r.cfg.positions = positions();
        r.device("HMD").pose = on_left(head);
        r.run(14.0);
        assert_eq!(r.guard.status(&r.cfg, r.now).position.as_deref(), Some("Side"));
        r.device("HMD").pose = on_left(at(0.2, 0.3, 0.0));
        r.run(6.0);
        assert_eq!(r.held(), ["HMD"]);
    }

    #[test]
    fn a_calibration_gives_the_devices_back_and_the_watch_goes_on_after_it() {
        let mut r = Rig::recorded();
        r.device("HMD").pose = at(0.6, 0.0, 0.0);
        r.run(6.0);
        assert_eq!(r.held(), ["HMD"]);
        r.tick_with(Some(Command::Calibrate), false);
        r.run(1.0);
        assert!(r.last.overrides.is_empty());
        r.tick_with(Some(Command::Cancel), false);
        assert_eq!(r.guard.stage(), Stage::Watching);
        r.run(4.0);
        assert_eq!(r.held(), ["HMD"]);
    }

    #[test]
    fn a_calibration_during_the_recording_makes_the_recording_afterwards() {
        let mut r = Rig::new();
        r.run(5.0);
        assert_eq!(r.guard.stage(), Stage::Recording);
        r.tick_with(Some(Command::Calibrate), false);
        r.run(1.0 + CALIBRATE_REFERENCE_SECS + 8.0);
        r.tick_with(Some(Command::Finish), false);
        r.run(0.5);
        assert_eq!(r.guard.stage(), Stage::Settling);
        r.run(11.5);
        assert_eq!(r.guard.stage(), Stage::Watching);
    }

    #[test]
    fn poses_measure_and_blend() {
        let a = at(0.0, 0.0, 0.0);
        let b = turned(at(0.0, 3.0, 4.0), 90.0);
        assert!((a.distance(&b) - 5.0).abs() < 1e-5);
        assert!((a.angle_deg(&b) - 90.0).abs() < 1e-3);
        let m = a.lerp(&b, 0.5);
        assert!((m.pos[1] - 1.5).abs() < 1e-5);
        assert!((a.angle_deg(&m) - 45.0).abs() < 1e-3);
        // The same orientation written with the other sign is no turn at all.
        let neg = Pose { pos: b.pos, rot: [-b.rot[0], -b.rot[1], -b.rot[2], -b.rot[3]] };
        assert!(b.angle_deg(&neg) < 1e-3);
        assert!(b.lerp(&neg, 0.5).angle_deg(&b) < 1e-3);
    }

    #[test]
    fn kinds_from_libmonado_values() {
        assert_eq!(DeviceKind::from_monado(1, true), Some(DeviceKind::Headset));
        assert_eq!(DeviceKind::from_monado(2, true), Some(DeviceKind::RightHand));
        assert_eq!(DeviceKind::from_monado(3, true), Some(DeviceKind::LeftHand));
        assert_eq!(DeviceKind::from_monado(6, false), Some(DeviceKind::Tracker));
        assert_eq!(DeviceKind::from_monado(0, true), Some(DeviceKind::Tracker));
        assert_eq!(DeviceKind::from_monado(0, false), None);
        assert_eq!(DeviceKind::from_monado(8, true), None);
    }
}
