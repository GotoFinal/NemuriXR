// Auto-sleep safety net: when you doze off (motion detection triggers sleep),
// optionally mute your mic and pose your avatar — but only if you didn't set
// yourself up (no FBT trackers, not already locked in place). A manual sleep
// never reaches here.
//
// Runs on its own thread because the checks are slow-ish (libmonado +
// OSCQuery HTTP). All of it is best-effort; failures just mean an action is
// skipped. What it did is recorded on the Engine so waking can revert it.
use std::sync::{Arc, Mutex};

use crate::activity::{Category, Level};
use crate::Engine;

pub fn run(engine: Arc<Mutex<Engine>>) {
    std::thread::spawn(move || orchestrate(&engine));
}

/// Undo the safety net's in-game mute on wake — again only when the current
/// state is known (muted), since Voice is a toggle and you may have unmuted
/// yourself in the meantime. Runs on its own thread (OSCQuery is slow-ish).
pub fn unmute_ingame(target: std::net::SocketAddr) {
    std::thread::spawn(move || match crate::oscquery::discover().and_then(crate::oscquery::mic_muted) {
        Some(true) => {
            crate::osc::voice_toggle(target);
            log::info!("safety net: unmuted you in-game");
        }
        Some(false) => log::info!("safety net: already unmuted in-game"),
        None => log::info!("safety net: in-game mute state unknown; leaving Voice alone"),
    });
}

fn orchestrate(engine: &Arc<Mutex<Engine>>) {
    let (sn, osc_cfg, osc_target) = {
        let g = engine.lock().unwrap();
        (g.config.safety_net.clone(), g.config.osc.clone(), g.osc_target)
    };
    if !sn.enabled {
        return;
    }
    log::info!("auto-sleep safety net: evaluating");
    let mut done: Vec<&str> = Vec::new();

    // 1. Mute the mic device.
    if sn.mute_device {
        crate::audio::set_mic_muted(true);
        engine.lock().unwrap().safety_net_muted_device = true;
        done.push("muted your mic");
    }

    // OSCQuery is only needed to read mute state / current pose.
    let need_query = sn.mute_ingame || (sn.pose && !sn.pose_override_existing);
    let http = if need_query { crate::oscquery::discover() } else { None };

    // 2. Mute in-game. VRChat's `/input/Voice` is a toggle, so pressing it
    //    without knowing the current state could UNmute someone who's muted.
    //    Only press it when OSCQuery says you're currently unmuted.
    if sn.mute_ingame {
        match http.and_then(crate::oscquery::mic_muted) {
            Some(false) => {
                if let Some(t) = crate::osc::resolve_target(&osc_cfg, osc_target) {
                    crate::osc::voice_toggle(t);
                    engine.lock().unwrap().safety_net_muted_ingame = true;
                    done.push("muted you in-game");
                    log::info!("safety net: muted you in-game");
                }
            }
            Some(true) => log::info!("safety net: already muted in-game"),
            None => log::info!("safety net: in-game mute state unknown (OSCQuery unavailable); not toggling Voice"),
        }
    }

    // 3. Fallback pose — unless trackers are on or you've locked yourself in place.
    if sn.pose {
        let skip_trackers = sn.pose_skip_if_trackers && crate::trackers::present();
        let already_locked =
            !sn.pose_override_existing && http.and_then(crate::oscquery::position_locked).unwrap_or(false);
        if skip_trackers {
            log::info!("safety net: FBT trackers connected — leaving the pose to you");
        } else if already_locked {
            log::info!("safety net: position already locked (Go/Stationary) — leaving it");
        } else {
            // Turn the pose system on for this sleep and apply the last known
            // direction immediately (the overlay only re-reports on change).
            let mut g = engine.lock().unwrap();
            g.safety_net_pose = true;
            let pos = g.last_position;
            g.apply_sleeping_pose(pos);
            done.push("posed your avatar");
            log::info!("safety net: posing your avatar");
        }
    }

    if !done.is_empty() {
        let mut g = engine.lock().unwrap();
        g.safety_net_acted = true;
        g.record(Category::Sleep, Level::Info, format!("Safety net: {}", done.join(", ")));
    }
}
