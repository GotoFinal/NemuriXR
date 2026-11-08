<script lang="ts">
  import { app, save, saveSoon } from "$lib/state.svelte";
  import { applyBrightness } from "$lib/api";
  import type { BrightnessLevel, HeadsetConfig, SleepPhase } from "$lib/types";
  import GlassCard from "$lib/components/GlassCard.svelte";
  import Toggle from "$lib/components/Toggle.svelte";
  import Slider from "$lib/components/Slider.svelte";
  import {
    BEYOND_HW_MAX,
    BEYOND_MIN_SAFE_FAN,
    BEYOND_OVERDRIVE,
    BEYOND_RISK,
    BRIGHTNESS_WARNING,
    CCT_MAX,
    CCT_MIN,
    CCT_STEP,
    CCT_TRACK,
    FAN_WARNING,
    OVERDRIVE_FAN_WARNING,
    cctAvailable,
    cctNote,
    snapCct,
  } from "$lib/headset";

  // Fan control only exists on the Bigscreen Beyond (HID); the libmonado fallback
  // can't set fans. Show the fan sliders only when a Beyond is actually detected
  // (Beyond owners plug in to configure fans) — otherwise hide them, so headset
  // owners with their device disconnected aren't shown controls they can't use.
  const showFans = $derived(app.state?.brightness_backend === "Bigscreen Beyond");
  const q = $derived(app.state?.quick);
  // The engine's ranges (OyasumiVR's Beyond limits on a Beyond, 0–100 % otherwise).
  const bMin = $derived(q?.brightness_min ?? 0);
  const bMax = $derived(q?.brightness_max ?? 100);
  const fanMin = $derived(q?.fan_min ?? 0);
  const cctOk = $derived(cctAvailable(q?.color_temperature_status));
  const cctHint = $derived(cctNote(q?.color_temperature_status));

  type CctKey = "cct_on_wake" | "cct_on_prepare" | "cct_on_sleep";
  // Phase → its brightness level (Awake uses on_wake, etc.) and color temperature target.
  const cards: { key: SleepPhase; title: string; level: () => BrightnessLevel; cct: CctKey; warm: number }[] = [
    { key: "awake", title: "When I wake up", level: () => app.config!.brightness.on_wake, cct: "cct_on_wake", warm: 6600 },
    { key: "prepare", title: "When I prepare to sleep", level: () => app.config!.brightness.on_prepare, cct: "cct_on_prepare", warm: 4000 },
    { key: "sleep", title: "When I go to sleep", level: () => app.config!.brightness.on_sleep, cct: "cct_on_sleep", warm: 2700 },
  ];

  const headset = (): HeadsetConfig => app.config!.headset;

  // Turning a safety limit back on pulls the saved levels inside it (as OyasumiVR does).
  function fanLimitChanged() {
    if (headset().beyond.limit_fan_speed) {
      for (const c of cards) c.level().fan = Math.max(c.level().fan, BEYOND_MIN_SAFE_FAN);
    }
    save();
  }
  function brightnessLimitChanged() {
    const b = headset().beyond;
    if (b.limit_brightness && b.max_brightness > BEYOND_RISK) b.max_brightness = BEYOND_RISK;
    save();
  }
</script>

{#if app.config}
  <div class="view">
    <div class="head">
      <div>
        <h2>Brightness{showFans ? " & Fans" : ""}</h2>
        <p>
          Each phase has its own brightness{showFans ? " and fan" : ""} level, with a fade time to ease into it, and can warm
          the color temperature along with it.
          {#if showFans}On the Bigscreen Beyond 100 % is the official maximum; above that is overdrive.{/if}
        </p>
      </div>
      <Toggle bind:checked={app.config.brightness.enabled} label="Brightness automations" onchange={save} />
    </div>

    <div class="grid">
      {#each cards as c (c.key)}
        {@const lvl = c.level()}
        {@const hs = app.config.headset}
        <GlassCard title={c.title}>
          <div class="sliders">
            <Slider label="Brightness" suffix="%" min={bMin} max={bMax} bind:value={lvl.brightness} onchange={saveSoon} />
            {#if showFans}
              <Slider label="Fan speed" suffix="%" min={fanMin} bind:value={lvl.fan} onchange={saveSoon} />
              {#if lvl.brightness > BEYOND_OVERDRIVE && hs.beyond.overdrive_fan_safety}
                <span class="hint warn">Overdrive: the fan runs at 100 % at this brightness</span>
              {/if}
            {/if}
            <Slider label="Fade time" suffix="s" max={120} editable bind:value={lvl.transition_seconds} onchange={saveSoon} />
            <div class="row">
              <div class="txt">
                <span class="t">Color temperature</span>
                {#if cctHint && !cctOk}<span class="d">{cctHint}</span>{/if}
              </div>
              <Toggle
                bind:checked={() => hs[c.cct] != null, (on) => (hs[c.cct] = on ? c.warm : null)}
                label="Change color temperature"
                onchange={save}
              />
            </div>
            {#if hs[c.cct] != null}
              <Slider
                label="Fades to"
                suffix="K"
                min={CCT_MIN}
                max={CCT_MAX}
                step={CCT_STEP}
                track={CCT_TRACK}
                bind:value={() => hs[c.cct] ?? c.warm, (v) => (hs[c.cct] = snapCct(v))}
                onchange={saveSoon}
              />
            {/if}
          </div>
          <button class="btn tonal state-layer preview" onclick={() => applyBrightness(c.key)}>Preview on headset</button>
        </GlassCard>
      {/each}
    </div>

    {#if showFans}
      {@const b = app.config.headset.beyond}
      <GlassCard title="Bigscreen Beyond safety" desc="The same limits OyasumiVR applies. They hold for the automations and the quick controls alike.">
        <div class="rows">
          <div class="row">
            <div class="txt">
              <span class="t">Limit to safe fan speeds</span>
              <span class="d">Never set the fan below {BEYOND_MIN_SAFE_FAN} %.</span>
              {#if !b.limit_fan_speed}<span class="d warn">{FAN_WARNING}</span>{/if}
            </div>
            <Toggle bind:checked={b.limit_fan_speed} label="Limit to safe fan speeds" onchange={fanLimitChanged} />
          </div>
          <div class="row">
            <div class="txt">
              <span class="t">Overdrive fan safety</span>
              <span class="d">Run the fan at 100 % while brightness is above {BEYOND_OVERDRIVE} %.</span>
              {#if !b.overdrive_fan_safety}<span class="d warn">{OVERDRIVE_FAN_WARNING}</span>{/if}
            </div>
            <Toggle bind:checked={b.overdrive_fan_safety} label="Overdrive fan safety" onchange={save} />
          </div>
          <div class="row">
            <div class="txt">
              <span class="t">Limit to safe brightness levels</span>
              <span class="d">Never set the brightness above {BEYOND_RISK} %.</span>
              {#if !b.limit_brightness}<span class="d warn">{BRIGHTNESS_WARNING}</span>{/if}
            </div>
            <Toggle bind:checked={b.limit_brightness} label="Limit to safe brightness levels" onchange={brightnessLimitChanged} />
          </div>
          <div class="row slider">
            <Slider
              label="Maximum brightness"
              suffix="%"
              min={BEYOND_OVERDRIVE}
              max={b.limit_brightness ? BEYOND_RISK : BEYOND_HW_MAX}
              bind:value={b.max_brightness}
              onchange={saveSoon}
            />
          </div>
        </div>
      </GlassCard>
    {:else}
      <p class="note">
        Fan control needs a Bigscreen Beyond. Plug in your Beyond to configure fan speeds; other headsets use
        libmonado for brightness, which has no fan control.
      </p>
    {/if}
  </div>
{/if}

<style>
  .view {
    display: flex;
    flex-direction: column;
    gap: 20px;
    max-width: 1000px;
    margin: 0 auto;
  }
  .head {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: 16px;
  }
  .head h2 {
    font-size: 22px;
  }
  .head p {
    margin: 6px 0 0;
    color: hsl(var(--muted-foreground));
    font-size: 13.5px;
    max-width: 560px;
    line-height: 1.45;
  }
  .grid {
    display: grid;
    grid-template-columns: repeat(3, 1fr);
    gap: 18px;
    transition: opacity 0.2s var(--ease);
  }
  .sliders {
    display: flex;
    flex-direction: column;
    gap: 20px;
  }
  .rows {
    display: flex;
    flex-direction: column;
  }
  .rows .row {
    padding: 12px 0;
    border-top: 1px solid hsl(var(--glass-border) / 0.06);
  }
  .rows .row:first-child {
    border-top: none;
  }
  .row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 14px;
  }
  .row.slider {
    display: block;
    padding-top: 6px;
  }
  .txt {
    display: flex;
    flex-direction: column;
    gap: 3px;
    min-width: 0;
  }
  .t {
    font-size: 13.5px;
    font-weight: 600;
  }
  .d {
    font-size: 12.5px;
    color: hsl(var(--muted-foreground));
    line-height: 1.4;
  }
  .hint {
    margin-top: -12px;
    font-size: 12px;
    color: hsl(var(--muted-foreground));
  }
  .warn {
    color: hsl(38 92% 62%);
  }
  .preview {
    margin-top: 20px;
    height: 34px;
    padding: 0 16px;
    font-size: 13px;
    width: 100%;
  }
  .note {
    color: hsl(var(--muted-foreground));
    font-size: 13px;
    background: hsl(var(--primary) / 0.1);
    border: 1px solid hsl(var(--primary) / 0.2);
    border-radius: var(--radius-m);
    padding: 12px 16px;
    line-height: 1.45;
  }
</style>
