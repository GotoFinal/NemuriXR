<script lang="ts">
  // One script's Settings panel (Scripts tab), rendered from what the script
  // declares with `settings { … }`. Edits are checked by the backend (the same
  // validation and param_script parser the script sees). Ordinary settings are
  // saved explicitly and saving reloads the script; live ones (`on_change` /
  // `live = true`) save as you type and reach the running script in place.
  // Buttons call the running script's `on_click`.
  import { onDestroy, onMount } from "svelte";
  import ParamInput from "$lib/components/ParamInput.svelte";
  import Toggle from "$lib/components/Toggle.svelte";
  import { scriptsCheckSettings, scriptsPress, scriptsSetSettings, scriptsSettings } from "$lib/scripting";
  import type { LineHint, SettingDef, SettingValue, SettingsCheck, SettingsUpdate, SettingsView } from "$lib/scripting";

  interface Props {
    file: string;
    /** The script is running (buttons and live values reach it). */
    running?: boolean;
  }
  let { file, running = false }: Props = $props();

  /** Live settings typed but not saved yet (saved after a short pause). */
  let liveDirty = $state<Record<string, boolean>>({});
  let liveTimer: ReturnType<typeof setTimeout> | undefined;
  /** key → what happened to the last live save / button press. */
  let notes = $state<Record<string, { text: string; bad: boolean }>>({});
  let pressing = $state<string | null>(null);
  const LIVE_DELAY = 400;

  let view = $state<SettingsView | null>(null);
  let loadErr = $state("");
  /** key → value to store; null = use the default. */
  let draft = $state<SettingsUpdate>({});
  /** Text of number inputs and list/lines text areas, as typed. */
  let texts = $state<Record<string, string>>({});
  /** list/lines: list index → text-area line number (blank lines are dropped). */
  let lineNos: Record<string, number[]> = {};
  let check = $state<SettingsCheck>({ errors: {}, line_hints: {} });
  let checking = $state(false);
  let dirty = $state(false);
  let saving = $state(false);
  let msg = $state("");
  let checkTimer: ReturnType<typeof setTimeout> | undefined;

  const isText = (d: SettingDef) => d.type === "list" || d.type === "lines";

  function toText(d: SettingDef, v: SettingValue): string {
    if (isText(d)) return (v as string[]).join("\n");
    return String(v);
  }

  /** Text-area text → items (trimmed, blank lines dropped) + their line numbers. */
  function toItems(key: string, text: string): string[] {
    const items: string[] = [];
    const nos: number[] = [];
    text.split("\n").forEach((l, i) => {
      const t = l.trim();
      if (t) {
        items.push(t);
        nos.push(i + 1);
      }
    });
    lineNos[key] = nos;
    return items;
  }

  function reset(v: SettingsView) {
    view = v;
    const d: SettingsUpdate = {};
    const t: Record<string, string> = {};
    lineNos = {};
    for (const s of v.schema ?? []) {
      // A stored value that's valid is kept; an invalid one (warning) goes
      // back to the default when you save.
      const has = Object.prototype.hasOwnProperty.call(v.stored, s.key) && !(s.key in v.warnings);
      d[s.key] = has ? v.values[s.key] : null;
      const shown = has ? v.values[s.key] : s.default;
      t[s.key] = toText(s, shown);
      if (isText(s)) toItems(s.key, t[s.key]);
    }
    draft = d;
    texts = t;
    check = { errors: {}, line_hints: { ...v.line_hints } };
    dirty = false;
    clearTimeout(liveTimer);
    liveDirty = {};
  }

  async function load() {
    try {
      reset(await scriptsSettings(file));
      loadErr = "";
    } catch (e) {
      loadErr = String(e);
    }
  }

  onMount(load);
  onDestroy(() => {
    clearTimeout(checkTimer);
    // Don't lose a live value typed just before closing the panel.
    if (Object.keys(liveDirty).length > 0) flushLive();
  });

  function changed(d: SettingDef) {
    msg = "";
    if (d.live) {
      liveDirty[d.key] = true;
      delete notes[d.key];
      clearTimeout(liveTimer);
      liveTimer = setTimeout(flushLive, LIVE_DELAY);
    } else {
      dirty = true;
    }
    clearTimeout(checkTimer);
    checking = true;
    checkTimer = setTimeout(runCheck, 250);
  }

  /** Save pending live values (only those keys); the running script gets them in place. */
  async function flushLive() {
    clearTimeout(liveTimer);
    const keys = Object.keys(liveDirty);
    if (keys.length === 0) return;
    const update: SettingsUpdate = {};
    for (const k of keys) update[k] = draft[k];
    liveDirty = {};
    try {
      const c = await scriptsCheckSettings(file, update);
      if (Object.keys(c.errors).length > 0) {
        for (const k of keys) if (c.errors[k]) notes[k] = { text: c.errors[k], bad: true };
        return;
      }
      view = await scriptsSetSettings(file, update);
      const text = running ? "applied" : "saved — used when the script runs";
      for (const k of keys) notes[k] = { text, bad: false };
    } catch (e) {
      for (const k of keys) notes[k] = { text: String(e), bad: true };
    }
  }

  async function press(d: SettingDef) {
    pressing = d.key;
    delete notes[d.key];
    try {
      await flushLive();
      await scriptsPress(file, d.key);
      notes[d.key] = { text: "pressed", bad: false };
    } catch (e) {
      notes[d.key] = { text: String(e), bad: true };
    } finally {
      pressing = null;
    }
  }

  async function runCheck() {
    try {
      check = await scriptsCheckSettings(file, draft);
    } catch (e) {
      check = { errors: { "": String(e) }, line_hints: {} };
    } finally {
      checking = false;
    }
  }

  function setValue(d: SettingDef, v: SettingValue) {
    draft[d.key] = v;
    changed(d);
  }

  function onText(d: SettingDef, text: string) {
    texts[d.key] = text;
    if (isText(d)) {
      draft[d.key] = toItems(d.key, text);
    } else if (d.type === "number") {
      // Anything that isn't a number is sent as typed, so the check says why.
      const n = Number(text);
      draft[d.key] = text.trim() !== "" && Number.isFinite(n) ? n : text;
    } else {
      draft[d.key] = text;
    }
    changed(d);
  }

  function toDefault(d: SettingDef) {
    draft[d.key] = null;
    texts[d.key] = toText(d, d.default);
    if (isText(d)) toItems(d.key, texts[d.key]);
    changed(d);
  }

  async function save() {
    clearTimeout(checkTimer);
    saving = true;
    try {
      await flushLive();
      reset(await scriptsSetSettings(file, draft));
      msg = "Saved — the script reloads with these settings.";
    } catch (e) {
      msg = String(e);
    } finally {
      saving = false;
      checking = false;
    }
  }

  function current(d: SettingDef): SettingValue {
    return draft[d.key] ?? d.default;
  }

  function hints(key: string): { line: number; error: string }[] {
    const list: LineHint[] = check.line_hints[key] ?? [];
    return list.map((h) => ({ line: lineNos[key]?.[h.index] ?? h.index + 1, error: h.error }));
  }

  function rangeHint(d: SettingDef): string {
    const parts: string[] = [];
    if (d.min != null && d.max != null) parts.push(`${d.min}–${d.max}`);
    else if (d.min != null) parts.push(`≥ ${d.min}`);
    else if (d.max != null) parts.push(`≤ ${d.max}`);
    if (d.integer) parts.push("whole number");
    return parts.join(", ");
  }

  const hasErrors = $derived(Object.keys(check.errors).length > 0);
  const hasButtons = $derived((view?.schema ?? []).some((d) => d.type === "button"));
  /** Only live settings and buttons: nothing to save explicitly. */
  const allLive = $derived((view?.schema ?? []).every((d) => d.live));
</script>

<div class="settings">
  {#if loadErr}
    <p class="bad">{loadErr}</p>
  {:else if !view}
    <p class="muted">Loading settings…</p>
  {:else if !view.schema}
    {#if view.error}
      <p class="bad">The script stopped before it declared its settings, so they can't be edited until that's fixed:</p>
      <pre class="err">{view.error}</pre>
    {:else}
      <p class="muted">
        This script declares no settings. A script declares them with <code>settings {"{ … }"}</code> at its top level (see the
        scripting docs).
      </p>
    {/if}
    {#if Object.keys(view.stored).length > 0}
      <p class="muted">Stored settings (read-only):</p>
      <pre class="raw">{JSON.stringify(view.stored, null, 2)}</pre>
    {/if}
  {:else if view.schema.length === 0}
    <p class="muted">This script declares an empty settings list.</p>
  {:else}
    {#if hasButtons && !running}
      <p class="muted">The buttons work while the script is running.</p>
    {/if}
    {#each view.schema as d, i (d.key)}
      {#if d.group && d.group !== view.schema[i - 1]?.group}
        <h4 class="group">{d.group}</h4>
      {/if}
      {#if d.type === "button"}
        <div class="setting button-row">
          <button class="btn tonal state-layer" disabled={!running || pressing !== null} onclick={() => press(d)}>{d.label}</button>
          {#if d.help}<span class="d">{d.help}</span>{/if}
          {#if notes[d.key]}<span class="note" class:bad={notes[d.key].bad}>{notes[d.key].text}</span>{/if}
        </div>
      {:else}
      <div class="setting" class:block={isText(d)}>
        <div class="head">
          <div class="txt">
            <span class="t">{d.label}</span>
            {#if d.help}<span class="d">{d.help}</span>{/if}
          </div>
          <div class="ctl">
            {#if d.type === "bool"}
              <Toggle checked={current(d) === true} label={d.label} onchange={() => setValue(d, !(current(d) === true))} />
            {:else if d.type === "number"}
              <input
                class="field num"
                type="number"
                min={d.min ?? undefined}
                max={d.max ?? undefined}
                step={d.step ?? (d.integer ? 1 : "any")}
                value={texts[d.key]}
                oninput={(e) => onText(d, e.currentTarget.value)}
              />
            {:else if d.type === "string"}
              <input
                class="field str"
                type="text"
                maxlength={d.max_length}
                value={texts[d.key]}
                oninput={(e) => onText(d, e.currentTarget.value)}
              />
            {:else if d.type === "param"}
              <div class="param-wrap">
                <ParamInput class="field param mono" value={texts[d.key]} placeholder="Parameter name" maxlength={128} oninput={(v) => onText(d, v)} />
              </div>
            {:else if d.type === "choice"}
              <select class="field" value={current(d)} onchange={(e) => setValue(d, e.currentTarget.value)}>
                {#each d.options ?? [] as o (o)}
                  <option value={o}>{o}</option>
                {/each}
              </select>
            {/if}
            <button
              class="btn tonal state-layer small"
              title="Use the script's default"
              disabled={draft[d.key] === null}
              onclick={() => toDefault(d)}>Default</button
            >
          </div>
        </div>
        {#if isText(d)}
          <textarea
            class="field area mono"
            spellcheck="false"
            rows={Math.min(12, Math.max(3, texts[d.key].split("\n").length + 1))}
            placeholder={d.type === "lines" ? "One parameter line per line, e.g. #Pulse=true" : "One item per line"}
            value={texts[d.key]}
            oninput={(e) => onText(d, e.currentTarget.value)}
          ></textarea>
        {/if}
        <div class="meta">
          {#if d.live}<span class="badge" title="Changes reach the running script right away, without reloading it">live</span>{/if}
          {#if draft[d.key] === null}<span class="badge">default</span>{/if}
          {#if d.type === "number" && rangeHint(d)}<span class="muted">{rangeHint(d)}</span>{/if}
          {#if liveDirty[d.key]}<span class="muted">…</span>{:else if notes[d.key]}<span class="note" class:bad={notes[d.key].bad}>{notes[d.key].text}</span>{/if}
        </div>
        {#if check.errors[d.key]}<p class="bad">{check.errors[d.key]}</p>{/if}
        {#if !dirty && view.warnings[d.key]}<p class="warn">{view.warnings[d.key]}; using the default.</p>{/if}
        {#each hints(d.key) as h (h.line)}
          <p class="warn mono">line {h.line}: {h.error} — param_script will skip it</p>
        {/each}
      </div>
      {/if}
    {/each}

    {#if view.unknown.length > 0}
      <p class="muted">
        Kept in the config but not used by this script (it doesn't declare them now): <code>{view.unknown.join(", ")}</code>
      </p>
    {/if}
    {#if check.errors[""]}<p class="bad">{check.errors[""]}</p>{/if}
    {#if !allLive}
      <div class="actions">
        <button class="btn filled state-layer" onclick={save} disabled={!dirty || hasErrors || checking || saving}>Save settings</button>
        <button class="btn tonal state-layer" onclick={load} disabled={saving}>{dirty ? "Discard changes" : "Refresh"}</button>
        {#if msg}<span class="msg">{msg}</span>{/if}
      </div>
    {/if}
  {/if}
</div>

<style>
  .settings {
    margin: 10px 0 4px 19px;
    padding: 12px 14px;
    border-radius: var(--radius-s);
    background: hsl(var(--glass-strong) / 0.45);
  }
  .group {
    margin: 14px 0 2px;
    font-size: 12.5px;
    font-weight: 600;
    text-transform: uppercase;
    letter-spacing: 0.04em;
    color: hsl(var(--muted-foreground));
  }
  .group:first-child {
    margin-top: 0;
  }
  .setting {
    padding: 8px 0;
    border-top: 1px solid hsl(var(--glass-border) / 0.06);
  }
  .head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 14px;
  }
  .txt {
    display: flex;
    flex-direction: column;
    gap: 2px;
    min-width: 0;
  }
  .txt .t {
    font-weight: 600;
    font-size: 13.5px;
  }
  .txt .d {
    color: hsl(var(--muted-foreground));
    font-size: 12px;
    overflow-wrap: anywhere;
  }
  .ctl {
    display: flex;
    align-items: center;
    gap: 8px;
    flex: none;
  }
  .field {
    height: 32px;
    border-radius: var(--radius-s);
    border: 1px solid hsl(var(--glass-border) / 0.1);
    background: hsl(var(--glass-bg) / 0.5);
    color: hsl(var(--foreground));
    padding: 0 10px;
    font-size: 13px;
    min-width: 0;
  }
  .field:focus {
    outline: none;
    border-color: hsl(var(--primary) / 0.6);
  }
  .num {
    width: 120px;
  }
  .str {
    width: 240px;
  }
  .param-wrap {
    display: flex;
    width: 260px;
  }
  .param-wrap :global(input.param) {
    height: 32px;
    border-radius: var(--radius-s);
    border: 1px solid hsl(var(--glass-border) / 0.1);
    background: hsl(var(--glass-bg) / 0.5);
    color: hsl(var(--foreground));
    padding: 0 10px;
    font-size: 13px;
    font-family: var(--font-mono, ui-monospace, "JetBrains Mono", monospace);
  }
  .param-wrap :global(input.param:focus) {
    outline: none;
    border-color: hsl(var(--primary) / 0.6);
  }
  .area {
    display: block;
    width: 100%;
    box-sizing: border-box;
    height: auto;
    margin-top: 8px;
    padding: 8px 10px;
    resize: vertical;
    font-size: 12.5px;
    line-height: 1.5;
    white-space: pre;
  }
  .mono {
    font-family: var(--font-mono, ui-monospace, "JetBrains Mono", monospace);
  }
  .meta {
    display: flex;
    gap: 10px;
    margin-top: 4px;
    font-size: 11.5px;
  }
  .meta:empty {
    display: none;
  }
  .button-row {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 6px 12px;
  }
  .button-row .btn {
    height: 32px;
    padding: 0 14px;
    font-size: 13px;
  }
  .button-row .d {
    color: hsl(var(--muted-foreground));
    font-size: 12px;
    flex: 1 1 200px;
    min-width: 0;
    overflow-wrap: anywhere;
  }
  .note {
    color: hsl(var(--success));
    font-size: 11.5px;
  }
  .note.bad {
    color: hsl(var(--error));
  }
  .badge {
    color: hsl(var(--muted-foreground));
    border: 1px solid hsl(var(--glass-border) / 0.14);
    border-radius: var(--radius-pill);
    padding: 0 7px;
  }
  .muted {
    color: hsl(var(--muted-foreground));
    font-size: 12.5px;
    margin: 6px 0;
  }
  .bad,
  .warn {
    margin: 4px 0 0;
    font-size: 12px;
    overflow-wrap: anywhere;
  }
  .bad {
    color: hsl(var(--error));
  }
  .warn {
    color: hsl(var(--warn));
  }
  pre {
    margin: 6px 0;
    padding: 8px 10px;
    border-radius: var(--radius-s);
    font-size: 12px;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }
  pre.err {
    background: hsl(var(--error) / 0.1);
    color: hsl(var(--error));
  }
  pre.raw {
    background: hsl(var(--glass-bg) / 0.5);
  }
  .actions {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 8px;
    margin-top: 12px;
  }
  .actions .btn {
    height: 32px;
    padding: 0 14px;
    font-size: 13px;
  }
  .btn.small {
    height: 30px;
    padding: 0 12px;
    font-size: 12.5px;
  }
  .msg {
    color: hsl(var(--muted-foreground));
    font-size: 12.5px;
  }
  code {
    font-size: 12px;
  }
</style>
