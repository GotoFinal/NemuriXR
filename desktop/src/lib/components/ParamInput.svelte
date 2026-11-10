<script lang="ts">
  // A text field for an avatar parameter name, with suggestions from every
  // parameter NemuriXR has seen (crates/scripting/src/catalog.rs): partial
  // words in order (`eyClo` → EyeClosed…), the current avatar's first, then
  // the most recently seen. ↑/↓ to move, Enter to pick, Esc to close.
  //
  // `prefix` (e.g. "/avatar/parameters/") is kept in the field: the part after
  // it is what's searched, and a pick fills in prefix + name.
  //
  // The list is moved to <body> and placed with `position: fixed` under (or,
  // without room, above) the field: the glass cards each form their own
  // stacking context, so a list inside one would be painted over by the next.
  import { onDestroy } from "svelte";
  import { paramsSuggest } from "$lib/scripting";
  import type { ParamSuggestion } from "$lib/scripting";

  interface Props {
    value: string;
    prefix?: string;
    placeholder?: string;
    maxlength?: number;
    /** Extra class for the input (sizing). */
    class?: string;
    oninput?: (value: string) => void;
    /** After a suggestion was picked (`value` already updated). */
    onpick?: (s: ParamSuggestion) => void;
  }
  let { value = $bindable(), prefix = "", placeholder = "", maxlength, class: cls = "", oninput, onpick }: Props = $props();

  const listId = `param-list-${Math.random().toString(36).slice(2, 9)}`;
  let open = $state(false);
  let items = $state<ParamSuggestion[]>([]);
  let known = $state(0);
  let active = $state(-1);
  let timer: ReturnType<typeof setTimeout> | undefined;
  let again: ReturnType<typeof setTimeout> | undefined;
  let blurTimer: ReturnType<typeof setTimeout> | undefined;
  let seq = 0;
  let inputEl: HTMLInputElement | undefined = $state();
  let pos = $state({ left: 0, top: 0, width: 320, maxHeight: 320, above: false });

  onDestroy(() => {
    clearTimeout(timer);
    clearTimeout(again);
    clearTimeout(blurTimer);
  });

  /** Move the node to <body> (out of every card's stacking context). */
  function portal(node: HTMLElement) {
    document.body.appendChild(node);
    return { destroy: () => node.remove() };
  }

  function place() {
    if (!inputEl) return;
    const r = inputEl.getBoundingClientRect();
    const gap = 4;
    const margin = 8;
    const below = window.innerHeight - r.bottom - gap - margin;
    const aboveRoom = r.top - gap - margin;
    const above = below < 180 && aboveRoom > below;
    const maxHeight = Math.max(80, Math.min(320, above ? aboveRoom : below));
    const width = Math.min(Math.max(r.width, 320), 520, window.innerWidth - 2 * margin);
    const left = Math.max(margin, Math.min(r.left, window.innerWidth - width - margin));
    pos = { left, top: above ? r.top - gap : r.bottom + gap, width, maxHeight, above };
  }

  // Follow the field while the list is open (scrolling, resizing).
  $effect(() => {
    if (!open) return;
    place();
    const onMove = () => place();
    window.addEventListener("scroll", onMove, true);
    window.addEventListener("resize", onMove);
    return () => {
      window.removeEventListener("scroll", onMove, true);
      window.removeEventListener("resize", onMove);
    };
  });

  function query(): string {
    const v = value ?? "";
    return prefix && v.startsWith(prefix) ? v.slice(prefix.length) : v;
  }

  async function fetch() {
    const my = ++seq;
    try {
      const r = await paramsSuggest(query());
      if (my !== seq) return;
      items = r.items;
      known = r.known;
      active = items.length > 0 && query() !== "" ? 0 : -1;
      // The avatar's list is being fetched from VRChat: look again soon.
      clearTimeout(again);
      if (r.refreshing) again = setTimeout(() => open && fetch(), 2500);
    } catch {
      items = [];
    }
  }

  function soon() {
    clearTimeout(timer);
    timer = setTimeout(fetch, 70);
  }

  function onInput(e: Event & { currentTarget: HTMLInputElement }) {
    value = e.currentTarget.value;
    oninput?.(value);
    open = true;
    soon();
  }

  function onFocus() {
    clearTimeout(blurTimer);
    open = true;
    soon();
  }

  function onBlur() {
    blurTimer = setTimeout(() => (open = false), 120);
  }

  function pick(s: ParamSuggestion) {
    value = prefix + s.name;
    oninput?.(value);
    onpick?.(s);
    open = false;
  }

  function onKey(e: KeyboardEvent) {
    if (!open || items.length === 0) {
      if (e.key === "ArrowDown") {
        open = true;
        soon();
        e.preventDefault();
      }
      return;
    }
    if (e.key === "ArrowDown") {
      active = (active + 1) % items.length;
      e.preventDefault();
    } else if (e.key === "ArrowUp") {
      active = active <= 0 ? items.length - 1 : active - 1;
      e.preventDefault();
    } else if (e.key === "Enter" && active >= 0) {
      pick(items[active]);
      e.preventDefault();
    } else if (e.key === "Escape") {
      open = false;
      e.preventDefault();
    }
  }

  /** The name cut into plain and matched parts. */
  function parts(s: ParamSuggestion): { t: string; hit: boolean }[] {
    const chars = Array.from(s.name);
    const out: { t: string; hit: boolean }[] = [];
    let at = 0;
    for (const [a, b] of s.hits) {
      if (a > at) out.push({ t: chars.slice(at, a).join(""), hit: false });
      out.push({ t: chars.slice(a, b).join(""), hit: true });
      at = b;
    }
    if (at < chars.length) out.push({ t: chars.slice(at).join(""), hit: false });
    return out;
  }

  function ago(ms: number): string {
    const s = Math.max(0, (Date.now() - ms) / 1000);
    if (s < 60) return "just now";
    if (s < 3600) return `${Math.floor(s / 60)} min ago`;
    if (s < 86400) return `${Math.floor(s / 3600)} h ago`;
    return `${Math.floor(s / 86400)} d ago`;
  }
</script>

<div class="wrap">
  <input
    bind:this={inputEl}
    class={cls}
    type="text"
    spellcheck="false"
    autocomplete="off"
    {placeholder}
    {maxlength}
    {value}
    role="combobox"
    aria-controls={listId}
    aria-expanded={open && items.length > 0}
    aria-autocomplete="list"
    oninput={onInput}
    onfocus={onFocus}
    onblur={onBlur}
    onkeydown={onKey}
  />
  {#if open}
    <div
      class="drop"
      class:above={pos.above}
      role="listbox"
      id={listId}
      use:portal
      style:left="{pos.left}px"
      style:top="{pos.top}px"
      style:width="{pos.width}px"
      style:max-height="{pos.maxHeight}px"
    >
      {#each items as s, i (s.name)}
        <button
          class="item"
          class:active={i === active}
          role="option"
          aria-selected={i === active}
          tabindex="-1"
          onmousedown={(e) => e.preventDefault()}
          onmouseenter={() => (active = i)}
          onclick={() => pick(s)}
        >
          <span class="dot" class:on={s.on_avatar} title={s.on_avatar ? "On your current avatar" : "Seen on another avatar"}></span>
          <span class="name">
            {#each parts(s) as p, j (j)}{#if p.hit}<b>{p.t}</b>{:else}{p.t}{/if}{/each}
          </span>
          <span class="type">{s.type}</span>
          <span class="when">{ago(s.last_seen_ms)}</span>
        </button>
      {:else}
        <div class="empty">
          {#if known === 0}
            No parameters seen yet. They're collected from VRChat (over OSCQuery) while it's running.
          {:else}
            No known parameter matches. Try parts of words in order, e.g. <code>eyClo</code>.
          {/if}
        </div>
      {/each}
    </div>
  {/if}
</div>

<style>
  .wrap {
    position: relative;
    display: flex;
    flex: 1;
    min-width: 0;
  }
  .wrap input {
    flex: 1;
    min-width: 0;
  }
  .drop {
    position: fixed;
    overflow-y: auto;
    z-index: 1000;
    padding: 4px;
    border-radius: var(--radius-s);
    border: 1px solid hsl(var(--glass-border) / 0.16);
    background: hsl(var(--glass-strong));
    box-shadow: 0 12px 32px hsl(0 0% 0% / 0.45);
  }
  .drop.above {
    transform: translateY(-100%);
  }
  .item {
    display: flex;
    align-items: center;
    gap: 8px;
    width: 100%;
    padding: 6px 8px;
    border-radius: calc(var(--radius-s) - 2px);
    text-align: left;
    font-size: 12.5px;
    color: hsl(var(--foreground));
  }
  .item.active {
    background: hsl(var(--primary) / 0.16);
  }
  .dot {
    width: 7px;
    height: 7px;
    border-radius: 50%;
    flex: none;
    background: hsl(var(--muted-foreground) / 0.35);
  }
  .dot.on {
    background: hsl(var(--success));
  }
  .name {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-family: var(--font-mono, ui-monospace, "JetBrains Mono", monospace);
  }
  .name b {
    color: hsl(var(--primary));
    font-weight: 700;
  }
  .type,
  .when {
    flex: none;
    color: hsl(var(--muted-foreground));
    font-size: 11px;
  }
  .type {
    width: 34px;
  }
  .when {
    width: 64px;
    text-align: right;
  }
  .empty {
    padding: 8px;
    font-size: 12px;
    color: hsl(var(--muted-foreground));
  }
</style>
