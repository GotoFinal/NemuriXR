<script lang="ts">
  // Home: brightness, fan speed and color temperature, applied live (the
  // engine validates and throttles every change). Like OyasumiVR's quick
  // brightness / fan / CCT controls. A change here wins over a running sleep
  // fade for that slider until the next phase change.
  import { app } from "$lib/state.svelte";
  import { quickSet } from "$lib/api";
  import type { QuickSet } from "$lib/types";
  import GlassCard from "$lib/components/GlassCard.svelte";
  import Slider from "$lib/components/Slider.svelte";
  import {
    BEYOND_OVERDRIVE,
    BEYOND_RISK,
    CCT_MAX,
    CCT_MIN,
    CCT_NEUTRAL,
    CCT_STEP,
    CCT_TRACK,
    cctAvailable,
    cctNote,
    snapCct,
  } from "$lib/headset";

  const q = $derived(app.state?.quick ?? null);
  const beyond = $derived(app.state?.brightness_backend === "Bigscreen Beyond");

  // Local values while you drag; they follow the engine again once you stop.
  let brightness = $state(100);
  let fan = $state(100);
  let kelvin = $state(CCT_NEUTRAL);
  let holdUntil = 0;
  let error = $state<string | null>(null);

  $effect(() => {
    if (!q || Date.now() < holdUntil) return;
    brightness = q.brightness;
    fan = q.fan;
    kelvin = q.color_temperature;
  });

  async function send(values: QuickSet) {
    holdUntil = Date.now() + 1500;
    try {
      await quickSet(values);
      error = null;
    } catch (e) {
      error = String(e);
    }
  }

  const fanShown = $derived(q?.fan_forced ? 100 : fan);
  const cctOk = $derived(cctAvailable(q?.color_temperature_status));
  const cctHint = $derived(cctNote(q?.color_temperature_status));
</script>

{#if q}
  <GlassCard title="Quick controls">
    <div class="sliders">
      <div class="one">
        <Slider
          label="Brightness"
          suffix="%"
          min={q.brightness_min}
          max={q.brightness_max}
          disabled={!q.brightness_available}
          bind:value={brightness}
          onchange={() => send({ brightness })}
        />
        {#if !q.brightness_available}
          <span class="hint">No Bigscreen Beyond or libmonado headset found</span>
        {:else if beyond && brightness > BEYOND_RISK}
          <span class="hint warn">Above {BEYOND_RISK} % isn't supported by Bigscreen</span>
        {:else if beyond && brightness > BEYOND_OVERDRIVE}
          <span class="hint warn">Overdrive{q.fan_forced ? " · fan held at 100 %" : ""}</span>
        {/if}
      </div>

      <div class="one">
        <Slider
          label="Fan speed"
          suffix="%"
          min={q.fan_min}
          max={100}
          disabled={!q.fan_available || q.fan_forced}
          bind:value={() => fanShown, (v) => (fan = v)}
          onchange={() => send({ fan })}
        />
        {#if !q.fan_available}
          <span class="hint">Needs a Bigscreen Beyond</span>
        {:else if q.fan_forced}
          <span class="hint warn">Held at 100 % while brightness is above 100 % (overdrive fan safety)</span>
        {:else if q.fan_min > 0}
          <span class="hint">{q.fan_min} % minimum — the lowest Bigscreen supports</span>
        {/if}
      </div>

      <div class="one">
        <Slider
          label="Color temperature"
          suffix="K"
          min={CCT_MIN}
          max={CCT_MAX}
          step={CCT_STEP}
          disabled={!cctOk}
          track={cctOk ? CCT_TRACK : undefined}
          bind:value={kelvin}
          onchange={() => {
            kelvin = snapCct(kelvin);
            send({ color_temperature: kelvin });
          }}
        />
        {#if cctHint}
          <span class="hint" class:warn={!cctOk}>{cctHint}</span>
        {:else if kelvin === CCT_NEUTRAL}
          <span class="hint">Neutral</span>
        {/if}
      </div>
    </div>
    {#if error}
      <p class="err">{error}</p>
    {:else if !q.levels_known && q.brightness_available}
      <p class="foot">Showing this phase's configured level — NemuriXR hasn't set the headset yet.</p>
    {/if}
  </GlassCard>
{/if}

<style>
  .sliders {
    display: grid;
    grid-template-columns: repeat(3, 1fr);
    gap: 22px;
  }
  .one {
    display: flex;
    flex-direction: column;
    gap: 8px;
    min-width: 0;
  }
  .hint {
    font-size: 12px;
    color: hsl(var(--muted-foreground));
    line-height: 1.35;
  }
  .hint.warn {
    color: hsl(38 92% 62%);
  }
  .err {
    margin: 14px 0 0;
    font-size: 12.5px;
    color: hsl(0 70% 68%);
  }
  .foot {
    margin: 14px 0 0;
    font-size: 12px;
    color: hsl(var(--muted-foreground));
  }
  @media (max-width: 760px) {
    .sliders {
      grid-template-columns: 1fr;
    }
  }
</style>
