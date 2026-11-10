<script lang="ts">
  import { onDestroy, onMount } from "svelte";
  import { app, save, saveSoon } from "$lib/state.svelte";
  import { sendOsc } from "$lib/api";
  import { oscInputOverview, scriptsSetOscInput } from "$lib/scripting";
  import type { OscInputOverview } from "$lib/scripting";
  import type { OscMessage } from "$lib/types";
  import GlassCard from "$lib/components/GlassCard.svelte";
  import OscRow from "$lib/components/OscRow.svelte";
  import Toggle from "$lib/components/Toggle.svelte";

  const target = $derived(app.state?.osc_target ?? null);

  // Receiving from VRChat (the scripts' OSC input).
  let inp = $state<OscInputOverview | null>(null);
  let inpTimer: ReturnType<typeof setInterval> | undefined;
  async function refreshInput() {
    try {
      inp = await oscInputOverview();
    } catch {
      /* next poll retries */
    }
  }
  onMount(() => {
    refreshInput();
    inpTimer = setInterval(refreshInput, 1500);
  });
  onDestroy(() => clearInterval(inpTimer));

  async function setAdvertise(advertise: boolean) {
    if (!inp) return;
    await scriptsSetOscInput({ ...inp.osc_input, advertise });
    refreshInput();
  }
  async function setPort(v: string) {
    if (!inp) return;
    const port = Math.max(0, Math.min(65535, Math.floor(Number(v) || 0)));
    await scriptsSetOscInput({ ...inp.osc_input, port });
    refreshInput();
  }

  function addMsg(list: OscMessage[]) {
    list.push({ address: "/avatar/parameters/", args: [{ kind: "bool", value: true }], delay_ms: 0 });
    save();
  }
  function removeMsg(list: OscMessage[], i: number) {
    list.splice(i, 1);
    save();
  }
</script>

{#if app.config}
  {@const osc = app.config.osc}
  <div class="view">
    <h2>OSC</h2>
    <p class="lede">
      Send OSC messages to VRChat when you sleep and wake — e.g. flip an avatar parameter to trigger a sleep animation.
      Each message can wait a delay, so a list runs as a sequence. VRChat's OSC must be enabled (it is by default).
      Parameter fields suggest the parameters NemuriXR has seen — type parts of words in order, e.g. <code>eyClo</code>.
    </p>

    {#each [{ key: "awake" as const, title: "When I wake up", list: osc.on_wake }, { key: "prepare" as const, title: "When I prepare to sleep", list: osc.on_prepare }, { key: "sleep" as const, title: "When I go to sleep", list: osc.on_sleep }] as group (group.key)}
      <GlassCard title={group.title}>
        <div class="msgs">
          {#each group.list as msg, i (i)}
            <OscRow message={msg} onchange={saveSoon} onremove={() => removeMsg(group.list, i)} />
          {/each}
          {#if group.list.length === 0}
            <p class="empty">No messages — nothing is sent for this phase.</p>
          {/if}
        </div>
        <div class="actions">
          <button class="btn tonal state-layer" onclick={() => addMsg(group.list)}>+ Add message</button>
          <button class="btn tonal state-layer" disabled={group.list.length === 0} onclick={() => sendOsc(group.key)}>
            Send now
          </button>
        </div>
      </GlassCard>
    {/each}

    <GlassCard title="Sending to VRChat" desc="Where the messages above (and scripts' parameter changes) go.">
      <div class="rows">
        <div class="row">
          <div class="txt">
            <span class="t">Auto-discover VRChat (OSCQuery)</span>
            <span class="d">Find VRChat's OSC port automatically over the network</span>
          </div>
          <Toggle bind:checked={osc.use_oscquery} label="Use OSCQuery" onchange={save} />
        </div>
        <div class="row">
          <div class="txt"><span class="t">Current target</span><span class="d">Where messages are sent right now</span></div>
          <span class="target">{target ?? "not resolved"}</span>
        </div>
        <div class="row" class:dim={osc.use_oscquery}>
          <div class="txt"><span class="t">Manual host / port</span><span class="d">Used when OSCQuery is off (or as fallback)</span></div>
          <div class="hp">
            <input type="text" bind:value={osc.host} oninput={saveSoon} />
            <input type="number" min="1" max="65535" bind:value={osc.port} oninput={saveSoon} />
          </div>
        </div>
      </div>
    </GlassCard>

    {#if inp}
      {@const st = inp.osc_status}
      <GlassCard
        title="Receiving from VRChat"
        desc="Avatar parameters for scripts, without taking over VRChat's OSC output port: NemuriXR announces itself over OSCQuery and VRChat sends to it alongside any other OSC app. This runs only while a script is running."
      >
        <div class="rows">
          <div class="row">
            <div class="txt"><span class="t">Status</span></div>
            <span class="target">
              {#if st.running}
                listening on UDP {st.udp_port ?? "—"}{st.advertised ? ` · OSCQuery http ${st.http_port}` : ""} · {st.packets} packets
              {:else}
                off (no script running)
              {/if}
            </span>
          </div>
          <div class="row">
            <div class="txt"><span class="t">VRChat OSCQuery</span><span class="d">Where parameter types and values are read</span></div>
            <span class="target">{st.vrchat_oscquery ?? "not found"}</span>
          </div>
          <div class="row">
            <div class="txt"><span class="t">Current avatar</span></div>
            <span class="target">{st.avatar_id ?? "unknown"} · {st.params_known} parameters</span>
          </div>
          <div class="row">
            <div class="txt">
              <span class="t">Remembered parameters</span>
              <span class="d">Every parameter seen on any avatar, for the suggestions in parameter fields</span>
            </div>
            <span class="target">{inp.known_params}</span>
          </div>
          <div class="row">
            <div class="txt">
              <span class="t">Advertise over OSCQuery</span>
              <span class="d">Off = only listen on the fixed port below (e.g. fed by an OSC router)</span>
            </div>
            <Toggle checked={inp.osc_input.advertise} label="Advertise over OSCQuery" onchange={() => setAdvertise(!inp!.osc_input.advertise)} />
          </div>
          <div class="row">
            <div class="txt"><span class="t">UDP port</span><span class="d">0 = pick a free port (normal with OSCQuery)</span></div>
            <input class="port" type="number" min="0" max="65535" value={inp.osc_input.port} onchange={(e) => setPort(e.currentTarget.value)} />
          </div>
        </div>
      </GlassCard>
    {/if}
  </div>
{/if}

<style>
  .view {
    display: flex;
    flex-direction: column;
    gap: 18px;
    max-width: 880px;
    margin: 0 auto;
  }
  h2 {
    font-size: 22px;
  }
  .lede {
    margin: -8px 0 0;
    color: hsl(var(--muted-foreground));
    font-size: 13.5px;
    line-height: 1.45;
    max-width: 640px;
  }
  .msgs {
    display: flex;
    flex-direction: column;
  }
  .empty {
    color: hsl(var(--muted-foreground));
    font-size: 13px;
    margin: 4px 0;
  }
  .actions {
    display: flex;
    gap: 8px;
    margin-top: 14px;
  }
  .actions .btn {
    height: 34px;
    padding: 0 14px;
    font-size: 13px;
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
  .row:first-child {
    border-top: none;
  }
  .row.dim {
    opacity: 0.4;
    pointer-events: none;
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
  }
  .target {
    font-weight: 600;
    font-variant-numeric: tabular-nums;
  }
  .hp {
    display: flex;
    gap: 8px;
  }
  .hp input,
  input.port {
    height: 34px;
    border-radius: var(--radius-s);
    border: 1px solid hsl(var(--glass-border) / 0.1);
    background: hsl(var(--glass-bg) / 0.5);
    color: hsl(var(--foreground));
    padding: 0 10px;
    font-size: 13px;
    font-family: inherit;
  }
  .hp input[type="text"] {
    width: 130px;
  }
  .hp input[type="number"] {
    width: 84px;
  }
  input.port {
    width: 96px;
  }
  .target {
    text-align: right;
    overflow-wrap: anywhere;
  }
  .lede code {
    font-size: 12.5px;
  }
</style>
