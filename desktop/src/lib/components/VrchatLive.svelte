<script lang="ts">
  import { app } from "$lib/state.svelte";
  const players = $derived(app.state?.player_count ?? 0);
  const world = $derived(app.state?.vrchat_world ?? null);
  const STATUS: Record<string, string> = { "join me": "Join Me", active: "Active", "ask me": "Ask Me", busy: "Busy", offline: "Offline" };
  const status = $derived(app.vrchatLogin.logged_in ? (app.state?.vrchat_status ?? null) : null);
  const statusDesc = $derived(app.vrchatLogin.logged_in ? (app.state?.vrchat_status_description ?? "") : "");
</script>

<div class="live glass">
  <div class="left">
    <span class="n">{world ? players : "—"}</span>
    <span class="l">players in world</span>
  </div>
  <div class="right">
    <span class="w">{world ?? "Not in a world"}</span>
    {#if status}
      <span class="st" title="Your VRChat status">
        <span class="dot {status.replace(' ', '-')}"></span>{STATUS[status] ?? status}{statusDesc ? ` · ${statusDesc}` : ""}
      </span>
    {/if}
  </div>
</div>

<style>
  .live {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 16px;
    padding: 14px 20px;
    border-radius: var(--radius-m);
  }
  .left {
    display: flex;
    align-items: baseline;
    gap: 10px;
  }
  .n {
    font-size: 26px;
    font-weight: 700;
    line-height: 1;
  }
  .l {
    color: hsl(var(--muted-foreground));
    font-size: 13px;
  }
  .right {
    display: flex;
    flex-direction: column;
    align-items: flex-end;
    gap: 4px;
    min-width: 0;
    max-width: 55%;
  }
  .st {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    color: hsl(var(--muted-foreground));
    font-size: 12.5px;
    max-width: 100%;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .dot {
    width: 8px;
    height: 8px;
    border-radius: 50%;
    flex: none;
    background: hsl(var(--muted-foreground));
  }
  .dot.join-me {
    background: hsl(200 85% 60%);
  }
  .dot.active {
    background: hsl(130 60% 50%);
  }
  .dot.ask-me {
    background: hsl(30 90% 58%);
  }
  .dot.busy {
    background: hsl(0 75% 58%);
  }
  .w {
    color: hsl(var(--foreground));
    font-weight: 600;
    max-width: 100%;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
</style>
