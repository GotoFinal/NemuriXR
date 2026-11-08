<script lang="ts">
  import { app, save, saveSoon } from "$lib/state.svelte";
  import { applyPerformance } from "$lib/api";
  import type { PerformanceLevel, SleepPhase } from "$lib/types";
  import GlassCard from "$lib/components/GlassCard.svelte";
  import Toggle from "$lib/components/Toggle.svelte";
  import Slider from "$lib/components/Slider.svelte";

  // Phase → its performance level (Awake uses on_wake, etc.).
  const cards: { key: SleepPhase; title: string; level: () => PerformanceLevel }[] = [
    { key: "awake", title: "When I wake up", level: () => app.config!.performance.on_wake },
    { key: "prepare", title: "When I prepare to sleep", level: () => app.config!.performance.on_prepare },
    { key: "sleep", title: "When I go to sleep", level: () => app.config!.performance.on_sleep },
  ];

  const FPS_OPTIONS: { value: string; label: string }[] = [
    { value: "", label: "Don't change" },
    { value: "1", label: "Full" },
    { value: "2", label: "Half" },
    { value: "3", label: "A third" },
  ];
  const REFRESH_RATES = [60, 72, 75, 80, 90, 120, 144];
  const refreshOptions = (current: number | null) =>
    current != null && !REFRESH_RATES.includes(current) ? [...REFRESH_RATES, current].sort((a, b) => a - b) : REFRESH_RATES;

  // The selects store "" for "Don't change" (null in the config).
  function setFps(lvl: PerformanceLevel, v: string) {
    lvl.fps_divisor = v === "" ? null : Number(v);
    save();
  }
  function setRefresh(lvl: PerformanceLevel, v: string) {
    lvl.refresh_hz = v === "" ? null : Number(v);
    save();
  }

  const perfState = $derived(app.state?.performance);
  const applied = $derived(perfState?.applied);
  const fpsLabel = (n: number | null | undefined) => (n == null ? null : n === 1 ? "full fps" : n === 2 ? "½ fps" : n === 3 ? "⅓ fps" : `fps ÷${n}`);
  const appliedText = $derived.by(() => {
    if (!applied) return "";
    const parts = [
      applied.render_scale_percent != null ? `${applied.render_scale_percent}% resolution` : null,
      fpsLabel(applied.fps_divisor),
      applied.refresh_hz != null ? `${applied.refresh_hz} Hz` : null,
    ].filter(Boolean);
    return parts.length ? parts.join(" · ") : "nothing changed yet";
  });
</script>

{#if app.config}
  <div class="view">
    <div class="head">
      <div>
        <h2>Performance</h2>
        <p>
          Lower resolution and frame rate while asleep to cut GPU power (and heat and fan noise). Each phase can set the
          render resolution, a frame-rate cap and the refresh rate; anything left on "Don't change" is left alone. Your
          Awake values are restored when you wake up — set them to what you normally use.
        </p>
      </div>
      <Toggle bind:checked={app.config.performance.enabled} label="Performance automations" onchange={save} />
    </div>

    <div class="grid">
      {#each cards as c (c.key)}
        {@const lvl = c.level()}
        <GlassCard title={c.title}>
          <div class="rows">
            <div class="row">
              <div class="txt"><span class="t">Change resolution</span></div>
              <Toggle
                bind:checked={() => lvl.render_scale_percent != null, (on) => (lvl.render_scale_percent = on ? 100 : null)}
                label="Change resolution"
                onchange={save}
              />
            </div>
            {#if lvl.render_scale_percent != null}
              <div class="row slider">
                <Slider
                  label="Render resolution"
                  suffix="%"
                  min={10}
                  max={500}
                  step={5}
                  bind:value={() => lvl.render_scale_percent ?? 100, (v) => (lvl.render_scale_percent = v)}
                  onchange={saveSoon}
                />
              </div>
            {/if}

            <div class="row">
              <div class="txt"><span class="t">Frame rate</span></div>
              <select
                aria-label="Frame rate"
                bind:value={() => (lvl.fps_divisor == null ? "" : String(lvl.fps_divisor)), (v) => setFps(lvl, v)}
              >
                {#each FPS_OPTIONS as o (o.value)}
                  <option value={o.value}>{o.label}</option>
                {/each}
              </select>
            </div>

            <div class="row">
              <div class="txt"><span class="t">Refresh rate</span></div>
              <select
                aria-label="Refresh rate"
                bind:value={() => (lvl.refresh_hz == null ? "" : String(lvl.refresh_hz)), (v) => setRefresh(lvl, v)}
              >
                <option value="">Don't change</option>
                {#each refreshOptions(lvl.refresh_hz) as hz (hz)}
                  <option value={String(hz)}>{hz} Hz</option>
                {/each}
              </select>
            </div>
          </div>
          <button class="btn tonal state-layer preview" onclick={() => applyPerformance(c.key)}>Apply now</button>
        </GlassCard>
      {/each}
    </div>

    <GlassCard title="vrctl">
      <div class="rows">
        <div class="row">
          <div class="txt">
            <span class="t">vrctl location</span>
            <span class="d">Absolute path to the <code>vrctl</code> helper. Leave empty to use the one on your PATH, or <code>~/.local/bin/vrctl</code>.</span>
          </div>
          <input type="text" placeholder="~/.local/bin/vrctl" spellcheck="false" bind:value={app.config.performance.vrctl_path} onchange={save} />
        </div>
        <div class="row">
          <div class="txt">
            <span class="t">Right now</span>
            <span class="d">{appliedText}</span>
          </div>
        </div>
        {#if perfState?.error}
          <p class="err">{perfState.error}</p>
        {/if}
      </div>
    </GlassCard>

    <p class="note">
      Runs <code>vrctl fps-cap</code>, <code>vrctl scale set</code> and <code>vrctl refresh</code> on each phase change —
      in that order going to sleep, the reverse when waking. If NemuriXR quits while you're asleep it puts the Awake
      values back first.
    </p>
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
    max-width: 620px;
    line-height: 1.45;
  }
  .grid {
    display: grid;
    grid-template-columns: repeat(3, 1fr);
    gap: 18px;
  }
  .rows {
    display: flex;
    flex-direction: column;
  }
  .row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 14px;
    padding: 12px 0;
    border-top: 1px solid hsl(var(--glass-border) / 0.06);
  }
  .row:first-child {
    border-top: none;
  }
  .row.slider {
    display: block;
    padding-top: 6px;
  }
  .txt {
    display: flex;
    flex-direction: column;
    gap: 3px;
  }
  .txt .t {
    font-weight: 600;
    font-size: 14px;
  }
  .txt .d {
    color: hsl(var(--muted-foreground));
    font-size: 12.5px;
    max-width: 520px;
  }
  .txt code,
  .note code {
    font-family: var(--font-mono, monospace);
    font-size: 12px;
  }
  input,
  select {
    height: 36px;
    border-radius: var(--radius-s);
    border: 1px solid hsl(var(--glass-border) / 0.1);
    background: hsl(var(--glass-bg) / 0.5);
    color: hsl(var(--foreground));
    padding: 0 10px;
    font-size: 13.5px;
    font-family: inherit;
    flex: none;
  }
  input {
    width: 280px;
  }
  input:focus,
  select:focus {
    outline: none;
    border-color: hsl(var(--primary) / 0.6);
  }
  .preview {
    margin-top: 18px;
    height: 34px;
    padding: 0 16px;
    font-size: 13px;
    width: 100%;
  }
  .err {
    margin: 4px 0 0;
    color: hsl(var(--error));
    font-size: 13px;
    line-height: 1.45;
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
