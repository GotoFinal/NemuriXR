Disclaimer: This fork is part of my Linux/VR setup to make it usable compared to my old Windows setup. Most fixes are designed to only work for me and my setup and to integrate with my other forks. Use at your own risk and expect it to not work for your needs. A lot of code is AI slop mess. My goal is to clean it up, commit by commit, and push upstream so that hopefully one day I don't need to have half of KDE and the VR stack forked just to make the system usable.  
My setup: Fedora, KDE, Nvidia. VR: BSB2. Mostly default setups.  
You can find full details on my current VR setup here: https://github.com/GotoFinal/linux-vr-setup

Many of these need my [Monado fork](https://github.com/GotoFinal/monado) (render controls, colour gain, turning devices off, pose overrides, IO modes) and work alongside my [WayVR fork](https://github.com/GotoFinal/wayvr).

## List of changes

### Stability

- **The overlay shuts down cleanly when the desktop app quits.** It was killed with SIGKILL, which could leave the game's controller input blocked in Monado.
- **The desktop app quits cleanly on SIGTERM, SIGINT and SIGHUP** (logout, Envision stopping its plugins), so the overlay isn't orphaned and the awake settings are restored.
- **The safety net never presses Voice without knowing the mute state.** It toggled the mic whenever it didn't know you were muted, which unmuted you if you already were.
- **VRChat API:** the friends list is paged slowly instead of in a tight loop, reconnects back off, and a rejected sign-in stops reconnecting until you sign in again.
- **Recognises yourself in current VRChat logs.** VRChat changed its login line, so you counted as a remote player.
- **The config is written through a temp file**, so an interrupted save can't reset everything to defaults.

### Sleep automations

- **Performance per sleep phase:** render scale, frame rate cap and refresh rate, to save GPU power while asleep.
- **VRChat status per sleep phase**, restored on wake unless you changed it yourself, and an **automatic reply to invites while asleep**. 
- **Low battery:** controllers and trackers that run low while asleep are turned off so they don't run flat overnight, with the game seeing their last pose.
- **Tracking guard:** after you fall asleep, every device is recorded; a headset that slides off or a tracker that loses tracking under the blanket is given its recorded movement instead, so the avatar doesn't twitch, sink or stand up. Only the game sees the recording. 
- **Activity tab:** just a log of what happened, like the auto invites/replies sent.

### Headset

- **Colour temperature and quick controls** for brightness, fan and colour temperature, on the desktop and in a new Headset page in VR.

### Scripting

- **Event scripts in sandboxed Luau:** react to sleep phases, world changes, players joining or leaving, avatar changes and OSC, and send OSC, chatbox messages or named commands. 
- **Per-script settings** declared by the script and shown as a form in the Scripts tab.
- **Avatar parameters from VRChat over OSCQuery**

### Overlay and UI

- **Read-only tiles on the in-VR Home page** for performance and VRChat status.
- **The whole empty title bar drags the window.**
- **Per-phase automations grouped in one Automations tab**

---

<div align="center">

# 🌙 NemuriXR

**A sleeping utility for VR on Linux**

 dim your headset, quiet your audio, and let VRChat look after itself while you drift off.

Inspired by [OyasumiVR](https://github.com/Raphiiko/Oyasumi). *Nemuri* (眠り) means "sleep".

<p>
  <img src="desktop.png" alt="NemuriXR desktop app — Status tab with tonight's profile" width="57%">
  <img src="overlay.png" alt="NemuriXR in-headset dashboard" width="41%">
</p>

> **AI usage:** This project was developed with AI assistance (Anthropic's Claude), under human direction, testing, and review.

</div>

## What it does

NemuriXR can notice when you're heading to sleep in VR and handles the things you'd otherwise fumble with half-asleep:

- **🌙 Sleep Mode, in three phases**: *Awake → Prepare → Sleep*. Switch it manually, on a schedule, or automatically once you stop moving. Motion detection can be calibrated in-headset so it knows how *you* sleep.
- **⏰ Wake-up**: wake automatically at a set time with an optional alarm sound, independent of the sleep schedule, so you can use one without the other.
- **🔆 Brightness & fans**: ease the panel brightness and fan speed down as you settle in, with smooth fades. Native control for the **Bigscreen Beyond**; other Monado headsets dim through libmonado.
- **⚡ Performance**: lower the render resolution, frame rate and optionally the refresh rate while you sleep, and put them back when you wake, through the `vrctl` helper CLI. Off by default.
- **🔋 Low battery power-off**: while you sleep, turn off the controllers and trackers whose battery is low, so they aren't run flat overnight. Off by default.
- **🛡️ Tracking guard**: records where your devices are when you fall asleep, and plays that back to the game for a device that slips or loses tracking, so your avatar stays lying the way you fell asleep. Off by default.
- **🔊 Audio volume**: lower your output volume and mute your mic per phase. It finds the device VRChat is actually playing through and adjusts that one, falling back to your default device.
- **🎮 VRChat, hands-free**:
  - Join/leave **notification sounds** and a live player count, read straight from the game log.
  - **Auto-accept invite requests** from chosen friends, with player-count limits and an optional custom invite message, plus a custom decline message for the ones it turns down *(signing in unlocks this)*.
  - **Status automations**: flip to *Ask Me* or *Busy* as your world fills up.
  - **Sleeping pose**: lie your avatar down to match how you're really lying, via a GoGo Loco preset or your own OSC.
  - **In-headset toasts** when an invite is accepted or your status changes, so you know what happened without leaving VR.
- **📜 Activity**: a log of what the automations did while you slept, under Settings → Activity.
- **🛟 Auto-sleep safety net**: if you doze off on your own (motion detection), it can mute your mic and pose your avatar so you're not a muted pretzel, skipping it if you're already set up (FBT trackers on, or already posed). A manual sleep never touches any of it.
- **🖥️ Run commands**: run a shell command or app on each phase: smart lights, a notification, suspend, anything.
- **📡 OSC automations**: send sequences of OSC messages on each phase (avatar toggles, other apps, and so on).

You set everything up in a desktop app, and reach the toggles you actually want in VR from a quick in-headset menu.

## How it works

NemuriXR has two parts that share one configuration:

- **Desktop app**: where you set everything up. It runs the automations in the background and sits in the system tray, so the VRChat and OSC features keep working.
- **🌃 Night profiles**: some nights the door's open and your status follows the room; other nights it's whitelist only. Save each mood as a profile — a snapshot of everything that changes night to night: VRChat automations, brightness & fans, audio, schedule & detection, sleeping pose, safety net, OSC, commands — and pick tonight's with one tap in the headset, or from the Status tab. Calibrated sleep poses and connection settings stay put.
- **In-headset overlay**: a compact dashboard you open in VR, with a nav rail, a status bar, and pages for Sleep Mode with live status, feature toggles, sleep detection with pose calibration, and the tracking guard. The desktop app launches it for you when VR starts.

## Requirements

- **Linux** with a **Monado**-based OpenXR runtime (for example, set up with Envision).
- **PipeWire / PulseAudio** (`pactl`) for the audio features.
- **`vrctl`** for the Performance feature (optional).
- A Monado with **libmonado 1.16** (`mnd_root_power_off_device`) for the low battery power-off (optional).
- A Monado with **libmonado 1.17** (`mnd_root_set_device_pose_override`) for the tracking guard (optional).
- A **Bigscreen Beyond** for fan control and native brightness (optional) other headsets still dim via libmonado.
- **VRChat** via Steam/Proton for the VRChat features.

On GNOME the system tray needs the AppIndicator extension; on KDE it works out of the box.

## Install

### From release
- Just head over to the [latest release](https://github.com/Eidenz/NemuriXR/releases/latest) and download the file for your distro.

### Build from source
Build a package and install it:

```bash
cd desktop
pnpm install
pnpm tauri build
```

This produces a `.rpm`, `.deb`, and `.AppImage` in `desktop/src-tauri/target/release/bundle/`, install the one for your distro. On Fedora/Nobara the rpm and AppImage work out of the box; the `.deb` needs `dpkg`. The in-headset overlay is bundled inside the package, so there's nothing else to install.

## Using it

1. Launch NemuriXR and set up your phases, brightness, audio, and VRChat options.
2. *(Optional)* Sign in under **Settings → VRChat Account** to unlock auto-accept and status automations. Your password is never stored, the session token is kept in your system keyring.
3. Put on your headset; the overlay opens automatically. **Double-tap A** on the right controller to open the menu (point + trigger to click, grip to move it, double-tap A again or the ✕ in the status bar to close it). Tapping Sleep, Wake or Prepare closes it for you and leaves a card saying what's now in effect; a menu nobody points at closes itself after a minute so it can't hold off sleep detection all night.
4. *(Optional)* For motion-based sleep, turn it on under **Settings → Sleep Detection**, then calibrate in-headset: open the menu → the **Sleep detection** page in the left rail → **Capture a pose**, lie the way you sleep, and hold still until the buzz.
5. *(Optional)* Set up **VRChat → Night Profiles**: configure everything the way you like for one kind of night, save it as a profile, repeat for the other moods. The Home page of the in-headset menu then shows a *Tonight* row to pick from.

NemuriXR shows a banner when a new release is available; the version and a manual check live under **Settings → General**.

## Bigscreen Beyond

Brightness and fan control talk to the Beyond over HID, which needs a udev rule. When NemuriXR sees a Beyond it can't access, it offers to install the rule for you (you can also do it anytime from **Settings → General**) — you'll be asked to authorize the change.

To add it manually instead:

```
KERNEL=="hidraw*", SUBSYSTEM=="hidraw", ATTRS{idVendor}=="35bd", ATTRS{idProduct}=="0101", TAG+="uaccess"
```

Save it to `/etc/udev/rules.d/70-nemurixr-beyond.rules`, then `sudo udevadm control --reload-rules && sudo udevadm trigger`. Without the rule (or on any other headset) brightness falls back to libmonado and fan control isn't available.

## Development

```bash
# Desktop app (the engine + UI)
cd desktop && pnpm install && pnpm tauri dev

# Overlay on its own (normally the desktop app launches it for you)
cargo run -p nemurixr-overlay

# Render every overlay panel to PNGs, no GPU or headset needed (design checks)
cargo run -p nemurixr-overlay -- --preview overlay-preview
```

The project is a Rust workspace `crates/core` (shared config, live state, and the IPC protocol), `crates/overlay` (the OpenXR overlay) and `crates/scripting` (sandboxed Luau event scripts) alongside `desktop/`, a Tauri v2 + Svelte 5 app that hosts the always-on engine and has a tray. The two halves talk over a Unix socket, with the desktop as the server. The desktop only accepts the overlay it launched; to connect one you started by hand, launch the desktop app with `NEMURIXR_IPC_ALLOW_ANY_PEER=1`. Config lives at `~/.config/nemurixr/config.json`.

Overlay environment variables: `NEMURI_OPACITY` (0–1), `NEMURI_NO_ALPHA`, `NEMURI_NO_LASER`, `NEMURI_FLAT` (flat panels instead of the curved dashboard), `NEMURI_START_OPEN` (open the menu on launch, handy with Monado's simulated headset where there's no controller to double-tap).

## License

MIT. Inspired by [OyasumiVR](https://github.com/Raphiiko/Oyasumi).
