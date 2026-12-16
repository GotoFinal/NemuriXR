<script lang="ts">
  import { onMount, onDestroy } from "svelte";
  import GlassCard from "$lib/components/GlassCard.svelte";
  import { activityClear, activityLog } from "$lib/api";
  import type { ActivityCategory, ActivityEntry } from "$lib/types";

  const CATEGORIES: { id: ActivityCategory | "all"; label: string }[] = [
    { id: "all", label: "All" },
    { id: "sleep", label: "Sleep" },
    { id: "vrchat", label: "VRChat" },
    { id: "devices", label: "Devices" },
    { id: "tracking_guard", label: "Tracking guard" },
  ];
  const LABEL = Object.fromEntries(CATEGORIES.map((c) => [c.id, c.label])) as Record<ActivityCategory, string>;

  let entries = $state<ActivityEntry[]>([]);
  let lastSeq = 0;
  let category = $state<ActivityCategory | "all">("all");
  let problemsOnly = $state(false);
  let clearArmed = $state(false);
  let err = $state("");
  let timer: ReturnType<typeof setInterval> | undefined;

  async function poll() {
    try {
      const fresh = await activityLog(lastSeq);
      err = "";
      if (fresh.length === 0) return;
      lastSeq = fresh[fresh.length - 1].seq;
      entries = [...entries, ...fresh];
    } catch (e) {
      err = String(e);
    }
  }

  onMount(() => {
    poll();
    timer = setInterval(poll, 2000);
  });
  onDestroy(() => clearInterval(timer));

  async function clear() {
    if (!clearArmed) {
      clearArmed = true;
      return;
    }
    clearArmed = false;
    try {
      await activityClear();
      entries = [];
    } catch (e) {
      err = String(e);
    }
  }

  function dayLabel(d: Date): string {
    const today = new Date();
    const yesterday = new Date(today);
    yesterday.setDate(today.getDate() - 1);
    if (d.toDateString() === today.toDateString()) return "Today";
    if (d.toDateString() === yesterday.toDateString()) return "Yesterday";
    return d.toLocaleDateString(undefined, { weekday: "long", day: "numeric", month: "long" });
  }
  const time = (d: Date) => d.toLocaleTimeString(undefined, { hour: "2-digit", minute: "2-digit", second: "2-digit" });

  const days = $derived.by(() => {
    const out: { label: string; rows: { e: ActivityEntry; when: Date }[] }[] = [];
    const shown = entries.filter((e) => (category === "all" || e.category === category) && (!problemsOnly || e.level === "warning"));
    for (const e of [...shown].reverse()) {
      const when = new Date(e.at * 1000);
      const label = dayLabel(when);
      if (out.at(-1)?.label !== label) out.push({ label, rows: [] });
      out.at(-1)!.rows.push({ e, when });
    }
    return out;
  });
  const problems = $derived(entries.filter((e) => e.level === "warning").length);
</script>

<div class="section">
  <GlassCard
    title="Activity"
    desc="What NemuriXR did on its own: replies to invites, sleep phases, devices turned off, the tracking guard. Kept across restarts (the last 1000)."
  >
    <div class="bar">
      {#each CATEGORIES as c (c.id)}
        <button class="chip state-layer" class:on={category === c.id} onclick={() => (category = c.id)}>{c.label}</button>
      {/each}
      <span class="grow"></span>
      <label class="problems">
        <input type="checkbox" bind:checked={problemsOnly} />
        Problems only{#if problems > 0}<span class="count">{problems}</span>{/if}
      </label>
      <button class="btn tonal state-layer small" onclick={clear} onblur={() => (clearArmed = false)}>
        {clearArmed ? "Clear everything?" : "Clear"}
      </button>
    </div>
    {#if err}<p class="err">{err}</p>{/if}
    {#each days as day (day.label)}
      <h4 class="day">{day.label}</h4>
      <div class="rows">
        {#each day.rows as { e, when } (e.seq)}
          <div class="row" class:warning={e.level === "warning"}>
            <span class="ts">{time(when)}</span>
            <span class="cat">{LABEL[e.category]}</span>
            <span class="tx">{e.text}</span>
          </div>
        {/each}
      </div>
    {:else}
      <p class="empty">{entries.length ? "Nothing matches." : "Nothing yet."}</p>
    {/each}
  </GlassCard>
</div>

<style>
  .section {
    max-width: 860px;
    margin: 0 auto;
  }
  .bar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 8px;
    margin-bottom: 14px;
  }
  .grow {
    flex: 1;
  }
  .btn.small {
    height: 30px;
    padding: 0 12px;
    font-size: 12.5px;
  }
  .chip {
    height: 30px;
    padding: 0 14px;
    border-radius: var(--radius-pill);
    background: hsl(var(--glass-bg) / 0.55);
    border: 1px solid hsl(var(--glass-border) / 0.08);
    font-size: 13px;
    font-weight: 600;
  }
  .chip.on {
    background: hsl(var(--primary));
    border-color: transparent;
    color: hsl(var(--primary-foreground));
  }
  .problems {
    display: flex;
    align-items: center;
    gap: 6px;
    font-size: 13px;
    color: hsl(var(--muted-foreground));
    margin-right: 6px;
  }
  .count {
    margin-left: 2px;
    padding: 0 7px;
    border-radius: var(--radius-pill);
    background: hsl(var(--warn) / 0.2);
    color: hsl(var(--warn));
    font-weight: 700;
    font-size: 12px;
  }
  .day {
    margin: 16px 0 6px;
    font-size: 12px;
    font-weight: 700;
    letter-spacing: 0.06em;
    text-transform: uppercase;
    color: hsl(var(--muted-foreground));
  }
  .day:first-of-type {
    margin-top: 0;
  }
  .rows {
    display: flex;
    flex-direction: column;
    border-radius: var(--radius-s);
    background: hsl(var(--glass-strong) / 0.7);
    padding: 4px 0;
  }
  .row {
    display: grid;
    grid-template-columns: 72px 112px 1fr;
    gap: 10px;
    padding: 5px 12px;
    font-size: 13px;
    line-height: 1.45;
  }
  .ts {
    color: hsl(var(--muted-foreground));
    font-size: 12px;
    font-variant-numeric: tabular-nums;
    padding-top: 1px;
  }
  .cat {
    color: hsl(var(--primary));
    font-weight: 600;
    font-size: 12px;
    padding-top: 1px;
  }
  .tx {
    overflow-wrap: anywhere;
  }
  .row.warning .tx {
    color: hsl(var(--warn));
  }
  .empty,
  .err {
    font-size: 13px;
    color: hsl(var(--muted-foreground));
  }
  .err {
    color: hsl(var(--error));
  }
</style>
