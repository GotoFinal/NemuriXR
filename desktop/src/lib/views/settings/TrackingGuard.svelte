<script lang="ts">
  import { onMount, onDestroy } from "svelte";
  import { app, save, saveSoon } from "$lib/state.svelte";
  import {
    trackingGuardOverview,
    trackingGuardCommand,
    trackingGuardDeviceMode,
    trackingGuardRecording,
    trackingGuardTestSound,
  } from "$lib/api";
  import type {
    GuardCommand,
    GuardDeviceKind,
    GuardDeviceMode,
    GuardDeviceStatus,
    GuardRecordingAction,
    GuardRecordingInfo,
    GuardGroup,
    GuardStage,
    TrackerRole,
    TrackingGuardOverview,
  } from "$lib/types";
  import GlassCard from "$lib/components/GlassCard.svelte";
  import Toggle from "$lib/components/Toggle.svelte";
  import Slider from "$lib/components/Slider.svelte";

  let overview = $state<TrackingGuardOverview | null>(null);
  let error = $state<string | null>(null);
  let timer: ReturnType<typeof setInterval> | undefined;

  async function refresh() {
    try {
      overview = await trackingGuardOverview();
    } catch {
      overview = null;
    }
  }
  onMount(() => {
    refresh();
    timer = setInterval(refresh, 5000);
  });
  onDestroy(() => clearInterval(timer));

  async function saveAndRefresh() {
    await save();
    refresh();
  }

  async function send(command: GuardCommand) {
    error = null;
    try {
      // What is on the page is what gets used.
      await save();
      await trackingGuardCommand(command);
    } catch (e) {
      error = String(e);
    }
  }

  async function setMode(serial: string, mode: GuardDeviceMode) {
    error = null;
    try {
      await trackingGuardDeviceMode(serial, mode);
    } catch (e) {
      error = String(e);
    }
  }

  let recordingError = $state<string | null>(null);
  async function recording(action: GuardRecordingAction) {
    recordingError = null;
    try {
      await trackingGuardRecording(action);
    } catch (e) {
      recordingError = String(e);
    }
  }
  function rename(r: GuardRecordingInfo, name: string) {
    if (name.trim() && name !== r.name) recording({ action: "rename", id: r.id, name });
  }
  function recordedWhen(at: number): string {
    return new Date(at * 1000).toLocaleString(undefined, { day: "numeric", month: "short", hour: "2-digit", minute: "2-digit" });
  }
  const percent = (share: number | null) => (share === null ? "" : `${Math.round(share * 100)} %`);

  /** How the device is doing in the recording, for the Devices list. */
  function recordingNote(now: GuardDeviceStatus | undefined, stage: GuardStage): string | null {
    if (!now) return null;
    if (stage === "recording") return `${now.tracked ? "Tracked" : "Lost right now"}, tracked for ${percent(now.tracked_share)} so far`;
    if (stage !== "watching") return null;
    if (!now.recorded) return "Not in the recording: it was never tracked while recording";
    if (now.tracked_share !== null && now.tracked_share < 0.95) return `In the recording, tracked for ${percent(now.tracked_share)} of it`;
    return "In the recording";
  }

  const groups: { id: GuardGroup; label: string; what: string }[] = [
    { id: "head", label: "Head", what: "The headset" },
    { id: "hands", label: "Hands", what: "Both controllers" },
    { id: "hips", label: "Hips", what: "Trackers on the hips or chest" },
    { id: "legs", label: "Legs", what: "Trackers on knees or feet" },
  ];
  const groupLabel = (g: GuardGroup | null) => groups.find((x) => x.id === g)?.label ?? "–";

  function kindLabel(k: GuardDeviceKind | null): string {
    switch (k) {
      case "headset":
        return "Headset";
      case "left_hand":
        return "Left controller";
      case "right_hand":
        return "Right controller";
      case "hand":
        return "Controller";
      case "tracker":
        return "Tracker";
      default:
        return "Device";
    }
  }

  function setRole(serial: string, role: string) {
    const roles = app.config!.tracking_guard.tracker_roles;
    if (role === "auto") delete roles[serial];
    else roles[serial] = role as TrackerRole;
    saveAndRefresh();
  }

  function removePosition(i: number) {
    app.config!.tracking_guard.positions.splice(i, 1);
    save();
  }

  function seconds(n: number | null): string {
    if (n === null) return "";
    return n >= 90 ? `${Math.round(n / 60)} min` : `${n} s`;
  }
  function stageText(stage: GuardStage, left: number | null, enabled: boolean, held: number, replaying: string | null): string {
    if (stage === "watching" && replaying !== null) return `Playing ${replaying} on every device.`;
    switch (stage) {
      case "off":
        return enabled ? "Waiting for sleep mode. The recording is made when it starts." : "Switched off.";
      case "waiting":
        return `Asleep. The sound and the recording come in ${seconds(left)}.`;
      case "settling":
        return `Get comfortable: recording in ${seconds(left)}.`;
      case "recording":
        return `Recording how you lie, ${seconds(left)} left.`;
      case "watching":
        return held > 0
          ? `Watching. ${held} ${held === 1 ? "device plays" : "devices play"} the recording right now.`
          : "Watching. Every device is where it was recorded.";
      case "calibrate_settle":
        return `Calibration: lie the way you sleep, it starts in ${seconds(left)}.`;
      case "calibrate_reference":
        return `Calibration: lie still, ${seconds(left)}.`;
      case "calibrate_move":
        return "Calibration: move the way that should still be allowed, then stop it.";
    }
  }
  const calibrating = (s: GuardStage) => s.startsWith("calibrate");
</script>

{#if app.config}
  {@const tg = app.config.tracking_guard}
  {@const live = app.state?.tracking_guard}
  {@const stage = live?.status.stage ?? "off"}
  {@const ready = overview?.support === "ready"}
  <GlassCard
    title="Tracking Guard"
    desc="Keeps your avatar lying the way you fell asleep. When sleep mode starts NemuriXR plays a small sound and records where your headset, controllers and trackers are. If one of them later ends up somewhere else for too long (the headset slid off, a tracker lost tracking) the recording is played for that device, while the others keep tracking. Any fast movement gives everything back at once. Only the game sees the recording: with your head played, the picture stays where it is in the room and does not follow your head, and the in-headset menus still work with your real hands."
  >
    {#if overview?.support === "unsupported"}
      <p class="warn">
        This Monado can't override device poses. It needs the NemuriXR Monado build with libmonado 1.17
        (<code>mnd_root_set_device_pose_override</code>).
      </p>
    {:else if overview?.support === "no_monado"}
      <p class="warn">No Monado runtime found{overview.detail ? `: ${overview.detail}` : "."}</p>
    {/if}
    <div class="rows">
      <div class="row">
        <div class="txt"><span class="t">Guard my tracking while I sleep</span></div>
        <Toggle bind:checked={tg.enabled} label="Tracking guard" onchange={saveAndRefresh} />
      </div>

      <div class="row status">
        <div class="txt">
          <span class="t">Right now</span>
          <span class="d">
            {stageText(
              stage,
              live?.status.seconds_left ?? null,
              tg.enabled,
              live?.status.devices.filter((d) => d.held).length ?? 0,
              live?.status.replaying ? (live.status.name ? `“${live.status.name}”` : "a recording") : null,
            )}
          </span>
          {#if live?.problem}<span class="d warn-inline">{live.problem}</span>{/if}
        </div>
        <div class="right">
          {#if calibrating(stage)}
            <button class="btn filled state-layer" onclick={() => send("finish")}>Stop and save</button>
            <button class="btn tonal state-layer" onclick={() => send("cancel")}>Discard</button>
          {:else}
            {#if live?.status.replaying}
              <button class="btn filled state-layer" onclick={() => recording({ action: "stop" })}>Stop playing</button>
            {:else if stage === "watching"}
              <button
                class="btn tonal state-layer"
                title="Keeps the recording in use under a name, to play it again any time"
                onclick={() => recording({ action: "save", id: null, name: "" })}
              >
                Save this recording
              </button>
            {/if}
            <button
              class="btn tonal state-layer"
              disabled={!ready || stage === "recording"}
              title={stage === "off"
                ? "Makes a recording to play later: the sound, then the recording"
                : "Makes a new recording now: the sound, then the recording"}
              onclick={() => send("record")}
            >
              {stage === "off" ? "Record now" : "Record again"}
            </button>
          {/if}
        </div>
      </div>
      {#if error}<p class="warn">{error}</p>{/if}
    </div>
  </GlassCard>

  <GlassCard
    title="Saved recordings"
    desc="Play a recording on every device it has, asleep or awake, until you stop it: the game sees you the way you were then. It plays where you are now, turned the way you are, so it doesn't jump across the room, and if you moved or turned the playspace while it was recorded, that is done again from where your playspace is now (and undone when you stop; your own drags stay). Fast movements and buttons don't stop it. Also from the in-headset menu. A recording made when sleep mode starts is kept for the last ten sleeps; save it to keep it for good."
  >
    {@const newest = (live?.recordings ?? []).reduce<GuardRecordingInfo | null>(
      (best, r) => (best === null || r.recorded_at > best.recorded_at ? r : best),
      null,
    )}
    <div class="rows">
      <div class="row">
        <div class="txt">
          <span class="t">Record or play right now</span>
          <span class="d">
            No sleep mode needed: Record now plays the sound, waits {tg.settle_secs} s, records for {tg.record_secs} s and
            saves it. Hold the pose until the second sound.
          </span>
        </div>
        <div class="right">
          <button class="btn tonal state-layer" disabled={!ready || calibrating(stage) || stage === "recording"} onclick={() => send("record")}>
            Record now
          </button>
          <button
            class="btn filled state-layer"
            disabled={!ready || newest === null}
            title={newest ? `Plays ${newest.name ?? `the sleep of ${recordedWhen(newest.recorded_at)}`}` : "Nothing recorded yet"}
            onclick={() => newest && recording({ action: "play", id: newest.id })}
          >
            Play newest
          </button>
        </div>
      </div>
      {#each live?.recordings ?? [] as r (r.id)}
        <div class="row">
          <div class="txt name">
            {#if r.name !== null}
              <input
                class="name-input"
                type="text"
                maxlength="60"
                aria-label="Recording name"
                value={r.name}
                onchange={(e) => rename(r, e.currentTarget.value)}
              />
              <span class="d">{recordedWhen(r.recorded_at)} · {r.devices} devices</span>
            {:else}
              <span class="t">Sleep of {recordedWhen(r.recorded_at)}</span>
              <span class="d">{r.devices} devices · not saved</span>
            {/if}
          </div>
          <div class="right">
            {#if r.name === null}
              <button class="btn tonal state-layer" onclick={() => recording({ action: "save", id: r.id, name: "" })}>Save</button>
            {:else}
              <button class="btn tonal state-layer" onclick={() => recording({ action: "delete", id: r.id })}>Delete</button>
            {/if}
            <button class="btn filled state-layer" disabled={!ready} onclick={() => recording({ action: "play", id: r.id })}>Play</button>
          </div>
        </div>
      {:else}
        <p class="note none">No recordings yet. One is made every time sleep mode starts.</p>
      {/each}
      {#if live?.status.replaying}
        <div class="row">
          <div class="txt"><span class="t">Playing {live.status.name ? `“${live.status.name}”` : "a recording"}</span></div>
          <button class="btn filled state-layer" onclick={() => recording({ action: "stop" })}>Stop playing</button>
        </div>
      {/if}
      {#if recordingError}<p class="warn">{recordingError}</p>{/if}
    </div>
  </GlassCard>

  <GlassCard
    title="The recording"
    desc="Made once every time sleep mode starts (turning sleep mode off and on again makes a new one), or whenever you press Record now."
  >
    <div class="rows">
      <div class="row slider">
        <Slider
          label="Wait after sleep mode starts"
          min={0}
          max={600}
          step={5}
          suffix=" s"
          editable
          bind:value={tg.start_delay_secs}
          onchange={saveSoon}
        />
        <p class="hint">Time to lie down before the sound.</p>
      </div>
      <div class="row slider">
        <Slider label="From the sound to the recording" min={0} max={60} suffix=" s" bind:value={tg.settle_secs} onchange={saveSoon} />
      </div>
      <div class="row slider">
        <Slider label="Record for" min={10} max={600} step={5} suffix=" s" bind:value={tg.record_secs} onchange={saveSoon} />
        <p class="hint">
          The recording is played in a loop, forwards then backwards, so a minute of lying there breathing is plenty.
          Lie the way you will sleep while it runs.
        </p>
      </div>
      <div class="row">
        <div class="txt">
          <span class="t">Play a sound</span>
          <span class="d">One tone before the recording, two when it is done</span>
        </div>
        <Toggle bind:checked={tg.sound} label="Play a sound" onchange={save} />
      </div>
      <div class="row slider" class:dim={!tg.sound}>
        <Slider label="Sound volume" min={5} max={100} step={5} suffix=" %" bind:value={tg.sound_volume} onchange={saveSoon} />
        <button class="btn tonal state-layer test" onclick={async () => { await save(); trackingGuardTestSound(); }}>Test</button>
      </div>
    </div>
  </GlassCard>

  <GlassCard
    title="How far is too far"
    desc="A device is given its recording once it has been further from it than its limits, or untracked, for the time below. It tracks again as soon as it is back within its limits. These are the general limits: they apply until you have calibrated a position, and the switches say which body parts are guarded at all."
  >
    <div class="rows" class:dim={!tg.enabled}>
      <div class="row slider">
        <Slider label="Out of its limits for" min={1} max={120} suffix=" s" editable bind:value={tg.hold_after_secs} onchange={saveSoon} />
      </div>
      {#each groups as g (g.id)}
        {@const l = tg[g.id]}
        <div class="row group">
          <div class="head">
            <div class="txt">
              <span class="t">{g.label}</span>
              <span class="d">{g.what}</span>
            </div>
            <Toggle bind:checked={l.enabled} label={`Guard the ${g.label.toLowerCase()}`} onchange={save} />
          </div>
          <div class="pair" class:dim={!l.enabled}>
            <Slider label="Moved" min={1} max={100} suffix=" cm" editable bind:value={l.distance_cm} onchange={saveSoon} />
            <Slider label="Turned" min={1} max={180} suffix="°" bind:value={l.angle_deg} onchange={saveSoon} />
          </div>
        </div>
      {/each}
    </div>
  </GlassCard>

  <GlassCard
    title="Calibrated positions"
    desc="How far you move depends on how you lie: on your back, on a side. Calibrate each way of lying once and a recording goes by the limits of the position closest to how you lay in it, told by the tilt of the headset and, if you wear one, of the hip tracker (which counts for more, so turning only your head is still the same position)."
  >
    <div class="rows" class:dim={!tg.enabled}>
      <div class="row status">
        <div class="txt">
          <span class="t">Calibrate this position</span>
          <span class="d">
            Lie the way you sleep and start it (also from the in-headset menu). After the first sound hold still for a
            few seconds; after the second one move, turn and shift the way that should still count as lying there, for
            as long as you like, then stop it. The limits are what was measured plus a fifth; the last few seconds
            before the stop are not counted. Lying like a position you already have updates that one.
          </span>
        </div>
        <div class="right">
          {#if calibrating(stage)}
            <button class="btn filled state-layer" onclick={() => send("finish")}>Stop and save</button>
            <button class="btn tonal state-layer" onclick={() => send("cancel")}>Discard</button>
          {:else}
            <button class="btn filled state-layer" disabled={!ready} onclick={() => send("calibrate")}>Start</button>
          {/if}
        </div>
      </div>
      {#each tg.positions as p, i (i)}
        <div class="row group">
          <div class="head">
            <div class="txt name">
              <input class="name-input" type="text" maxlength="40" aria-label="Position name" bind:value={p.name} onchange={save} />
              <span class="d">
                Told by {p.lying.head && p.lying.hip ? "the headset and the hip tracker" : p.lying.hip ? "the hip tracker" : "the headset"}
              </span>
            </div>
            <div class="right">
              {#if stage === "watching" && live?.status.position === p.name}<span class="chip held">In use now</span>{/if}
              <button class="btn tonal state-layer" onclick={() => removePosition(i)}>Remove</button>
            </div>
          </div>
          {#each groups as g (g.id)}
            <div class="pair labelled" class:dim={!tg[g.id].enabled}>
              <span class="who">{g.label}</span>
              <Slider label="Moved" min={1} max={100} suffix=" cm" editable bind:value={p[g.id].distance_cm} onchange={saveSoon} />
              <Slider label="Turned" min={1} max={180} suffix="°" bind:value={p[g.id].angle_deg} onchange={saveSoon} />
            </div>
          {/each}
        </div>
      {:else}
        <p class="note none">No position calibrated yet: every recording goes by the general limits above.</p>
      {/each}
    </div>
  </GlassCard>

  <GlassCard
    title="Waking up"
    desc="A device that moves or turns this fast means you are awake: every device tracks again at once, also the ones that did not move. Pressing a button on a controller does the same. Whatever then comes to rest away from the recording is taken over again after the time above."
  >
    <div class="rows" class:dim={!tg.enabled}>
      <div class="row slider">
        <Slider label="Moving faster than" min={5} max={200} step={5} suffix=" cm/s" editable bind:value={tg.release_speed_cm_s} onchange={saveSoon} />
      </div>
      <div class="row slider">
        <Slider label="Or turning faster than" min={10} max={360} step={5} suffix="°/s" editable bind:value={tg.release_turn_deg_s} onchange={saveSoon} />
      </div>
      <div class="row slider">
        <Slider label="For at least" min={100} max={2000} step={50} suffix=" ms" bind:value={tg.release_after_ms} onchange={saveSoon} />
        <p class="hint">Longer ignores twitches in your sleep, shorter gives the devices back sooner.</p>
      </div>
    </div>
  </GlassCard>

  <GlassCard
    title="Devices"
    desc="What Monado reports right now, which body part each one counts as, and whether it made it into the recording. While the guard is watching, a device can be set to always or never play its recording until you wake up (or stop playing)."
  >
    {#if !overview}
      <p class="note">Reading the devices…</p>
    {:else if overview.support === "not_running"}
      <p class="note">Monado isn't running. Devices show up here once a VR session is up.</p>
    {:else if overview.devices.length === 0}
      <p class="note">{overview.support === "ready" ? "No headset, controllers or trackers found." : "Nothing to show."}</p>
    {:else}
      <div class="devices">
        {#each overview.devices as d (d.serial)}
          {@const now = live?.status.devices.find((x) => x.serial === d.serial)}
          {@const note = recordingNote(now, stage)}
          <div class="device" class:off={!d.tracked}>
            <div class="txt">
              <span class="t">{d.name}</span>
              <span class="d">{kindLabel(d.kind)} · {d.serial}</span>
              {#if note}<span class="d" class:warn-inline={now && (!now.recorded || (now.tracked_share ?? 1) < 0.95)}>{note}</span>{/if}
            </div>
            <div class="right">
              {#if !d.tracked}<span class="chip">Not tracked</span>{/if}
              {#if now?.held}
                <span class="chip held">Playing the recording</span>
              {:else if now && now.distance_cm !== null && now.angle_deg !== null}
                <span class="away">{now.distance_cm.toFixed(0)} cm · {now.angle_deg.toFixed(0)}°</span>
              {/if}
              {#if stage === "watching" && now?.recorded}
                <select
                  value={now.mode}
                  aria-label="Play its recording"
                  onchange={(e) => setMode(d.serial, e.currentTarget.value as GuardDeviceMode)}
                >
                  <option value="auto">Play when needed</option>
                  <option value="always">Always play</option>
                  <option value="never">Never play</option>
                </select>
              {/if}
              {#if d.kind === "tracker"}
                <select value={tg.tracker_roles[d.serial] ?? "auto"} onchange={(e) => setRole(d.serial, e.currentTarget.value)}>
                  <option value="auto">Auto ({groupLabel(d.group)})</option>
                  <option value="hips">Hips</option>
                  <option value="legs">Legs</option>
                </select>
              {:else}
                <span class="chip">{groupLabel(d.group)}</span>
              {/if}
            </div>
          </div>
        {/each}
      </div>
      <p class="hint">
        A tracker on Auto counts as hips if it lies within about a metre of the headset when the recording is made, else
        as a leg. While the guard is watching, the numbers show how far each device is from its recording.
      </p>
    {/if}
  </GlassCard>
{/if}

<style>
  .rows {
    display: flex;
    flex-direction: column;
  }
  .rows.dim,
  .dim {
    opacity: 0.4;
    pointer-events: none;
  }
  .row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 16px;
    padding: 14px 0;
    border-top: 1px solid hsl(var(--glass-border) / 0.06);
  }
  .row:first-child {
    border-top: none;
  }
  .row.slider,
  .row.group {
    display: block;
    position: relative;
  }
  .row.group .head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 16px;
    margin-bottom: 10px;
  }
  .pair {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 24px;
  }
  .pair.labelled {
    grid-template-columns: 56px 1fr 1fr;
    align-items: center;
    gap: 16px;
    margin-top: 6px;
  }
  .who {
    font-size: 13px;
    font-weight: 600;
    color: hsl(var(--muted-foreground));
  }
  .txt.name {
    flex: 1;
  }
  .name-input {
    height: 32px;
    max-width: 280px;
    border-radius: var(--radius-s);
    border: 1px solid hsl(var(--glass-border) / 0.1);
    background: hsl(var(--glass-bg) / 0.5);
    color: hsl(var(--foreground));
    padding: 0 10px;
    font-size: 14.5px;
    font-weight: 600;
    font-family: inherit;
  }
  .name-input:focus {
    outline: none;
    border-color: hsl(var(--primary) / 0.6);
  }
  .note.none {
    margin: 12px 0 0;
  }
  .txt {
    display: flex;
    flex-direction: column;
    gap: 3px;
    min-width: 0;
  }
  .txt .t {
    font-weight: 600;
    font-size: 14.5px;
  }
  .txt .d {
    color: hsl(var(--muted-foreground));
    font-size: 12.5px;
    line-height: 1.5;
  }
  .warn-inline {
    color: hsl(38 92% 62%) !important;
  }
  .hint,
  .note,
  .warn {
    margin: 10px 0 0;
    color: hsl(var(--muted-foreground));
    font-size: 12.5px;
    line-height: 1.5;
  }
  .note,
  .warn {
    margin: 0 0 6px;
  }
  .warn {
    color: hsl(38 92% 62%);
  }
  .warn code {
    font-family: var(--font-mono, monospace);
    font-size: 12px;
  }
  .right {
    display: flex;
    align-items: center;
    gap: 10px;
    flex: none;
  }
  .right .btn,
  .test {
    height: 34px;
    padding: 0 14px;
    font-size: 13px;
  }
  .test {
    margin-top: 10px;
  }
  .devices {
    display: flex;
    flex-direction: column;
  }
  .device {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 16px;
    padding: 12px 0;
    border-top: 1px solid hsl(var(--glass-border) / 0.06);
  }
  .device:first-child {
    border-top: none;
  }
  .device.off .txt {
    opacity: 0.5;
  }
  .away {
    font-size: 13px;
    color: hsl(var(--muted-foreground));
    font-variant-numeric: tabular-nums;
  }
  .chip.held {
    color: hsl(38 92% 62%);
    border-color: hsl(38 92% 62% / 0.35);
  }
  select {
    height: 34px;
    border-radius: var(--radius-s);
    border: 1px solid hsl(var(--glass-border) / 0.1);
    background: hsl(var(--glass-bg) / 0.5);
    color: hsl(var(--foreground));
    padding: 0 10px;
    font-size: 13px;
    font-family: inherit;
  }
  select:focus {
    outline: none;
    border-color: hsl(var(--primary) / 0.6);
  }
</style>
