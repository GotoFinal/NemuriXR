<script lang="ts">
  import { app, goTo } from "$lib/state.svelte";

  const alerts = $derived(app.scriptAlerts);
  const since = (ms: number) => (ms > 0 ? new Date(ms).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" }) : "");
</script>

{#if alerts.length}
  <div class="banner" role="alert">
    <ul class="list">
      {#each alerts as a (a.file + "\u0000" + a.key)}
        <li>
          <span class="icon" aria-hidden="true">⚠</span>
          <strong>{a.file}</strong>
          {#if !a.key}<span class="tag">not running</span>{/if}
          <span class="text">{a.text}</span>
          {#if since(a.since_ms)}<span class="since">since {since(a.since_ms)}</span>{/if}
        </li>
      {/each}
    </ul>
    <button class="open" onclick={() => goTo("scripts")}>Open Scripts</button>
  </div>
{/if}

<style>
  .banner {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 16px;
    padding: 11px 18px;
    background: hsl(0 70% 45% / 0.28);
    border-bottom: 1px solid hsl(0 75% 55% / 0.5);
    border-left: 4px solid hsl(0 72% 52%);
    font-size: 14px;
    flex: none;
  }
  .list {
    list-style: none;
    margin: 0;
    padding: 0;
    display: flex;
    flex-direction: column;
    gap: 4px;
    min-width: 0;
    color: hsl(var(--foreground));
  }
  .icon {
    color: hsl(0 85% 65%);
    margin-right: 4px;
  }
  .tag {
    font-size: 12px;
    font-weight: 700;
    text-transform: uppercase;
    color: hsl(0 85% 70%);
    margin-left: 6px;
  }
  .text {
    margin-left: 6px;
    overflow-wrap: anywhere;
  }
  .since {
    margin-left: 8px;
    color: hsl(var(--muted-foreground));
    font-size: 12px;
  }
  .open {
    background: hsl(0 72% 52%);
    color: #fff;
    border: none;
    border-radius: var(--radius-s);
    padding: 8px 18px;
    font-size: 14px;
    font-weight: 700;
    font-family: inherit;
    cursor: pointer;
    flex: none;
    transition: background 0.15s var(--ease);
  }
  .open:hover {
    background: hsl(0 72% 58%);
  }
</style>
