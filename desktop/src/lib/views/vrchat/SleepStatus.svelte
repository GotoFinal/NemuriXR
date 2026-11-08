<script lang="ts">
  import { app, save, saveSoon } from "$lib/state.svelte";
  import GlassCard from "$lib/components/GlassCard.svelte";
  import Toggle from "$lib/components/Toggle.svelte";
  import type { PhaseStatus } from "$lib/types";

  // VRChat's limit on the status description (characters).
  const MAX = 32;

  const statuses = [
    { v: "join_me", l: "Join Me" },
    { v: "active", l: "Active" },
    { v: "ask_me", l: "Ask Me" },
    { v: "busy", l: "Busy" },
  ] as const;

  const phases = [
    { k: "on_wake", t: "Awake", d: "Set when you wake up (not when the app starts)" },
    { k: "on_prepare", t: "Preparing", d: "Set when you start winding down" },
    { k: "on_sleep", t: "Asleep", d: "Set when you fall asleep" },
  ] as const;

  /** What NemuriXR does with a description before sending it (mirrors core). */
  function sanitize(s: string): string {
    const cleaned = s.replace(/[\u0000-\u001f\u007f-\u009f]/g, "").trim();
    return [...cleaned].slice(0, MAX).join("").trimEnd();
  }
  const chars = (s: string) => [...s].length;

  function setDescription(p: PhaseStatus, on: boolean) {
    p.description = on ? "" : null;
    save();
  }
</script>

<GlassCard
  title="Sleep Status"
  desc="Change your VRChat status and its description as you fall asleep and wake up — e.g. Busy · “Sleeping zzz” while asleep. Anything left on “Unchanged” isn't touched."
>
  {#if !app.vrchatLogin.logged_in}
    <p class="msg">Sign in under <strong>Settings → VRChat Account</strong> to use the sleep status.</p>
  {:else if app.config}
    {@const ss = app.config.vrchat.sleep_status}
    <div class="rows">
      <div class="row">
        <div class="txt"><span class="t">Enable</span></div>
        <Toggle bind:checked={ss.enabled} label="Sleep status" onchange={save} />
      </div>

      {#each phases as ph (ph.k)}
        {@const p = ss[ph.k]}
        <div class="phase">
          <div class="row">
            <div class="txt"><span class="t">{ph.t}</span><span class="d">{ph.d}</span></div>
            <select bind:value={p.status} onchange={save} aria-label="{ph.t} status">
              <option value={null}>Unchanged</option>
              {#each statuses as s (s.v)}<option value={s.v}>{s.l}</option>{/each}
            </select>
          </div>
          <div class="row sub">
            <div class="txt"><span class="t">Status description</span></div>
            <Toggle checked={p.description !== null} label="{ph.t} description" onchange={() => setDescription(p, p.description === null)} />
          </div>
          {#if p.description !== null}
            {@const n = chars(p.description)}
            {@const clean = sanitize(p.description)}
            <div class="desc">
              <input
                type="text"
                bind:value={p.description}
                oninput={saveSoon}
                placeholder={ph.k === "on_sleep" ? "e.g. Sleeping zzz" : "Empty clears your description"}
                aria-label="{ph.t} status description"
              />
              <span class="count" class:over={n > MAX}>{n}/{MAX}</span>
            </div>
            {#if clean !== p.description}
              <p class="warn">
                {n > MAX ? `VRChat allows ${MAX} characters; ` : ""}sent as “{clean}”.
              </p>
            {/if}
          {/if}
        </div>
      {/each}

      <div class="row">
        <div class="txt">
          <span class="t">Restore on wake</span>
          <span class="d">
            Put back the status and description you had before going to sleep, for whatever Awake leaves unchanged. Skipped
            for anything you changed yourself in the meantime.
          </span>
        </div>
        <Toggle bind:checked={ss.restore_on_wake} label="Restore on wake" onchange={save} />
      </div>

      <div class="row">
        <div class="txt">
          <span class="t">With Status Automations</span>
          <span class="d">
            {ss.priority === "sleep_wins"
              ? "A status set for the current phase wins; the player-count automation decides only in phases left on Unchanged."
              : "The player-count automation wins while it's active (in a world, and asleep if it's set to only then); the phase status fills in otherwise."}
            Descriptions only come from here.
          </span>
        </div>
        <select bind:value={ss.priority} onchange={save} aria-label="Priority">
          <option value="sleep_wins">Sleep status wins</option>
          <option value="player_count_wins">Player count wins</option>
        </select>
      </div>
    </div>
    <p class="hint">
      A status is only sent when the wanted value changes, so setting your status by hand isn't undone until the next phase
      change. Status changes are limited to 6 a minute.
    </p>
  {/if}
</GlassCard>

<style>
  .msg {
    margin: 0;
    color: hsl(var(--muted-foreground));
    font-size: 13.5px;
    line-height: 1.5;
  }
  .msg strong {
    color: hsl(var(--foreground));
  }
  .rows {
    display: flex;
    flex-direction: column;
  }
  .row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 16px;
    padding: 14px 0;
    border-top: 1px solid hsl(var(--glass-border) / 0.06);
  }
  .rows > .row:first-child {
    border-top: none;
  }
  .row.sub {
    border-top: none;
    padding: 4px 0 10px;
  }
  .row.sub .t {
    font-weight: 500;
    font-size: 13.5px;
    color: hsl(var(--muted-foreground));
  }
  .phase {
    display: flex;
    flex-direction: column;
  }
  .phase > .row:first-child {
    border-top: 1px solid hsl(var(--glass-border) / 0.06);
  }
  .txt {
    display: flex;
    flex-direction: column;
    gap: 3px;
  }
  .txt .t {
    font-weight: 600;
    font-size: 14.5px;
  }
  .txt .d {
    color: hsl(var(--muted-foreground));
    font-size: 12.5px;
    max-width: 480px;
  }
  .desc {
    display: flex;
    align-items: center;
    gap: 10px;
    padding-bottom: 12px;
  }
  .desc input {
    flex: 1;
    height: 36px;
    border-radius: var(--radius-s);
    border: 1px solid hsl(var(--glass-border) / 0.1);
    background: hsl(var(--glass-bg) / 0.5);
    color: hsl(var(--foreground));
    padding: 0 12px;
    font-size: 14px;
    font-family: inherit;
  }
  .desc input:focus {
    outline: none;
    border-color: hsl(var(--primary) / 0.6);
  }
  .count {
    font-size: 12.5px;
    color: hsl(var(--muted-foreground));
    font-variant-numeric: tabular-nums;
  }
  .count.over {
    color: hsl(0 70% 68%);
  }
  .warn {
    margin: -6px 0 12px;
    font-size: 12.5px;
    color: hsl(40 85% 65%);
  }
  .hint {
    margin: 12px 0 0;
    font-size: 12px;
    color: hsl(var(--muted-foreground));
  }
  select {
    height: 36px;
    border-radius: var(--radius-s);
    border: 1px solid hsl(var(--glass-border) / 0.1);
    background: hsl(var(--glass-bg) / 0.5);
    color: hsl(var(--foreground));
    padding: 0 12px;
    font-size: 14px;
    font-family: inherit;
  }
  select:focus {
    outline: none;
    border-color: hsl(var(--primary) / 0.6);
  }
</style>
