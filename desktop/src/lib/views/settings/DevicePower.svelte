<script lang="ts">
  import { onMount, onDestroy } from "svelte";
  import { app, save, saveSoon } from "$lib/state.svelte";
  import { devicePowerOverview, devicePowerOff } from "$lib/api";
  import type { DevicePowerOverview, PowerDevice } from "$lib/types";
  import GlassCard from "$lib/components/GlassCard.svelte";
  import Toggle from "$lib/components/Toggle.svelte";
  import Slider from "$lib/components/Slider.svelte";

  let overview = $state<DevicePowerOverview | null>(null);
  // Serial of the device a "Turn off" was just sent to, and what came back.
  let busy = $state<string | null>(null);
  let error = $state<string | null>(null);
  let timer: ReturnType<typeof setInterval> | undefined;

  async function refresh() {
    try {
      overview = await devicePowerOverview();
    } catch {
      overview = null;
    }
  }
  onMount(() => {
    refresh();
    timer = setInterval(refresh, 5000);
  });
  onDestroy(() => clearInterval(timer));

  // The saved thresholds decide which devices are marked low.
  async function saveAndRefresh() {
    await save();
    refresh();
  }

  async function turnOff(d: PowerDevice) {
    busy = d.serial;
    error = null;
    try {
      await devicePowerOff(d.serial);
      // It takes a moment to go dark.
      setTimeout(refresh, 2500);
    } catch (e) {
      error = String(e);
    } finally {
      busy = null;
    }
  }

  function delayText(minutes: number): string {
    if (minutes <= 0) return "as soon as you are asleep";
    const h = Math.floor(minutes / 60);
    const m = minutes % 60;
    const parts = [h ? `${h} h` : "", m ? `${m} min` : ""].filter(Boolean).join(" ");
    return `after ${parts} asleep`;
  }
  function kindLabel(d: PowerDevice): string {
    return d.kind === "controller" ? "Controller" : d.kind === "tracker" ? "Tracker" : "Device";
  }
</script>

{#if app.config}
  {@const dp = app.config.device_power}
  <GlassCard
    title="Low Battery Power-Off"
    desc="While you sleep, turn off the controllers and trackers whose battery is low, so they aren't run flat overnight. A low device is left on until you have been asleep for the time below; one that is nearly empty is turned off right away. A device you switch back on stays on until the next sleep."
  >
    <div class="rows">
      <div class="row">
        <div class="txt"><span class="t">Turn off low devices while asleep</span></div>
        <Toggle bind:checked={dp.enabled} label="Low battery power-off" onchange={saveAndRefresh} />
      </div>

      <div class="row" class:dim={!dp.enabled}>
        <div class="txt">
          <span class="t">Controllers</span>
          <span class="d">Hand controllers</span>
        </div>
        <Toggle bind:checked={dp.controllers} label="Turn off controllers" onchange={saveAndRefresh} />
      </div>
      <div class="row" class:dim={!dp.enabled}>
        <div class="txt">
          <span class="t">Trackers</span>
          <span class="d">Body trackers</span>
        </div>
        <Toggle bind:checked={dp.trackers} label="Turn off trackers" onchange={saveAndRefresh} />
      </div>

      <div class="row" class:dim={!dp.enabled}>
        <div class="txt">
          <span class="t">Keep the last pose</span>
          <span class="d">
            A device that is off stays where it was for the game, so your avatar doesn't move. Off = the game sees it
            as gone
          </span>
        </div>
        <Toggle bind:checked={dp.hold_pose} label="Keep the last pose" onchange={saveAndRefresh} />
      </div>

      <div class="row slider" class:dim={!dp.enabled}>
        <Slider
          label="Low battery: turn off at or below"
          min={1}
          max={50}
          suffix=" %"
          bind:value={dp.battery_percent}
          onchange={saveSoon}
        />
      </div>
      <div class="row slider" class:dim={!dp.enabled}>
        <Slider
          label="...but not before I have been asleep for"
          min={0}
          max={720}
          step={15}
          suffix=" min"
          bind:value={dp.min_sleep_minutes}
          onchange={saveSoon}
        />
        <p class="hint">
          Low devices are turned off {delayText(dp.min_sleep_minutes)}. The time counts from the moment sleep mode
          switches to <strong>Sleep</strong> and starts over if you wake up in between.
        </p>
      </div>
      <div class="row slider" class:dim={!dp.enabled}>
        <Slider
          label="Nearly empty: turn off without waiting at or below"
          min={0}
          max={50}
          suffix=" %"
          bind:value={dp.critical_percent}
          onchange={saveSoon}
        />
        <p class="hint">
          {#if dp.critical_percent <= 0}
            Off: nothing is turned off before the time above.
          {:else}
            A device at {Math.min(dp.critical_percent, dp.battery_percent)} % or less is turned off as soon as you are
            asleep.
          {/if}
        </p>
      </div>
    </div>
  </GlassCard>

  <GlassCard title="Devices" desc="What Monado reports right now. Use Turn off to try it on a device.">
    {#if !overview}
      <p class="note">Reading the devices…</p>
    {:else}
      {#if overview.status === "unsupported"}
        <p class="warn">
          This Monado can't turn devices off. It needs the NemuriXR Monado build with libmonado 1.16
          (<code>mnd_root_power_off_device</code>). Batteries are still shown.
        </p>
      {:else if overview.status === "not_running"}
        <p class="note">Monado isn't running. Devices show up here once a VR session is up.</p>
      {:else if overview.status === "no_monado"}
        <p class="warn">No Monado runtime found{overview.detail ? `: ${overview.detail}` : "."}</p>
      {/if}

      {#if overview.devices.length > 0}
        <div class="devices">
          {#each overview.devices as d (d.serial + d.name)}
            <div class="device" class:off={!d.connected}>
              <div class="txt">
                <span class="t">{d.name}</span>
                <span class="d">{kindLabel(d)} · {d.serial || "no serial"}</span>
              </div>
              <div class="right">
                {#if !d.connected}
                  <span class="chip">Off</span>
                {:else}
                  {#if d.critical}<span class="chip low">Nearly empty</span>{:else if d.low}<span class="chip low">Low</span>{/if}
                  {#if d.charging}<span class="chip">Charging</span>{/if}
                  <span class="pct">{d.battery_percent === null ? "–" : `${d.battery_percent} %`}</span>
                  {#if d.can_power_off}
                    <button class="btn tonal state-layer" disabled={busy === d.serial} onclick={() => turnOff(d)}>
                      Turn off
                    </button>
                  {/if}
                {/if}
              </div>
            </div>
          {/each}
        </div>
      {:else if overview.status === "ready" || overview.status === "unsupported"}
        <p class="note">No controllers or trackers found.</p>
      {/if}
      {#if error}<p class="warn">{error}</p>{/if}
    {/if}
  </GlassCard>
{/if}

<style>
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
  .row.slider {
    display: block;
  }
  .row.dim {
    opacity: 0.4;
    pointer-events: none;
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
  }
  .hint,
  .note,
  .warn {
    margin: 10px 0 0;
    color: hsl(var(--muted-foreground));
    font-size: 12.5px;
    line-height: 1.5;
  }
  .hint strong {
    color: hsl(var(--foreground));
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
  .right {
    display: flex;
    align-items: center;
    gap: 10px;
    flex: none;
  }
  .pct {
    font-weight: 700;
    font-size: 15px;
    min-width: 52px;
    text-align: right;
    font-variant-numeric: tabular-nums;
  }
  .chip.low {
    color: hsl(38 92% 62%);
    border-color: hsl(38 92% 62% / 0.35);
  }
  .right .btn {
    height: 34px;
    padding: 0 14px;
    font-size: 13px;
  }
</style>
