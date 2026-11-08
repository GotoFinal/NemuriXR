<script lang="ts">
  import { onMount, onDestroy, tick } from "svelte";
  import GlassCard from "$lib/components/GlassCard.svelte";
  import ScriptSettings from "$lib/components/ScriptSettings.svelte";
  import Toggle from "$lib/components/Toggle.svelte";
  import {
    NEW_SCRIPT_TEMPLATE,
    scriptsLog,
    scriptsOpenFolder,
    scriptsOverview,
    scriptsRead,
    scriptsReload,
    scriptsSetCommands,
    scriptsSetEnabled,
    scriptsSetMaster,
    scriptsSetOscInput,
    scriptsWrite,
    validScriptName,
  } from "$lib/scripting";
  import type { LogLine, NamedCommand, ScriptsOverview } from "$lib/scripting";

  const MAX_LOG = 1000;

  let ov = $state<ScriptsOverview | null>(null);
  let err = $state("");
  let lines = $state<LogLine[]>([]);
  let lastSeq = 0;
  let logFilter = $state("all");
  let showDebug = $state(false);
  let follow = $state(true);
  let logEl: HTMLDivElement | undefined = $state();

  // editor
  let editing = $state<string | null>(null);
  let isNew = $state(false);
  let newName = $state("");
  let text = $state("");
  let dirty = $state(false);
  let editorMsg = $state("");
  let closeArmed = $state(false);

  // the script whose Settings panel is open
  let settingsFor = $state<string | null>(null);

  // commands (edited locally, saved explicitly)
  let commands = $state<NamedCommand[]>([]);
  let commandsDirty = $state(false);

  let overviewTimer: ReturnType<typeof setInterval> | undefined;
  let logTimer: ReturnType<typeof setInterval> | undefined;

  async function refresh() {
    try {
      ov = await scriptsOverview();
      if (!commandsDirty) commands = ov.commands.map((c) => ({ ...c }));
      err = "";
    } catch (e) {
      err = String(e);
    }
  }

  async function pollLog() {
    try {
      const fresh = await scriptsLog(lastSeq);
      if (fresh.length === 0) return;
      lastSeq = fresh[fresh.length - 1].seq;
      lines = [...lines, ...fresh].slice(-MAX_LOG);
      if (follow) {
        await tick();
        logEl?.scrollTo({ top: logEl.scrollHeight });
      }
    } catch {
      /* ignore; next poll retries */
    }
  }

  onMount(() => {
    refresh();
    pollLog();
    overviewTimer = setInterval(refresh, 1500);
    logTimer = setInterval(pollLog, 1000);
  });
  onDestroy(() => {
    clearInterval(overviewTimer);
    clearInterval(logTimer);
  });

  const shown = $derived(
    lines.filter((l) => (logFilter === "all" || l.script === logFilter) && (showDebug || l.level !== "debug")),
  );

  async function toggleScript(file: string, enabled: boolean) {
    await scriptsSetEnabled(file, enabled).catch((e) => (err = String(e)));
    refresh();
  }
  async function toggleMaster(enabled: boolean) {
    await scriptsSetMaster(enabled).catch((e) => (err = String(e)));
    refresh();
  }
  async function reload(file: string | null) {
    await scriptsReload(file).catch((e) => (err = String(e)));
    refresh();
  }

  async function edit(file: string) {
    try {
      text = await scriptsRead(file);
      editing = file;
      isNew = false;
      dirty = false;
      editorMsg = "";
    } catch (e) {
      err = String(e);
    }
  }
  function startNew() {
    editing = "";
    isNew = true;
    newName = "my-script.lua";
    text = NEW_SCRIPT_TEMPLATE;
    dirty = true;
    editorMsg = "";
  }
  async function saveScript() {
    const file = isNew ? newName.trim() : editing;
    if (!file || !validScriptName(file)) {
      editorMsg = "Use letters, digits, - _ . and end the name in .lua";
      return;
    }
    if (isNew && ov?.scripts.some((s) => s.file === file)) {
      editorMsg = "A script with that name already exists";
      return;
    }
    try {
      await scriptsWrite(file, text);
      editing = file;
      isNew = false;
      dirty = false;
      editorMsg = "Saved — an enabled script reloads automatically.";
      refresh();
    } catch (e) {
      editorMsg = String(e);
    }
  }
  function closeEditor() {
    // Unsaved changes: the first click asks, the second discards.
    if (dirty && !closeArmed) {
      closeArmed = true;
      return;
    }
    closeArmed = false;
    editing = null;
  }
  function onEditorKey(e: KeyboardEvent) {
    if ((e.ctrlKey || e.metaKey) && e.key === "s") {
      e.preventDefault();
      saveScript();
    } else if (e.key === "Tab" && !e.shiftKey) {
      // Indent instead of leaving the textarea.
      e.preventDefault();
      const ta = e.target as HTMLTextAreaElement;
      const { selectionStart: a, selectionEnd: b } = ta;
      text = text.slice(0, a) + "    " + text.slice(b);
      dirty = true;
      tick().then(() => ta.setSelectionRange(a + 4, a + 4));
    }
  }

  function addCommand() {
    commands = [...commands, { name: "", command: "" }];
    commandsDirty = true;
  }
  function removeCommand(i: number) {
    commands = commands.filter((_, j) => j !== i);
    commandsDirty = true;
  }
  async function saveCommands() {
    try {
      commands = await scriptsSetCommands(commands);
      commandsDirty = false;
    } catch (e) {
      err = String(e);
    }
  }

  async function setAdvertise(advertise: boolean) {
    if (!ov) return;
    await scriptsSetOscInput({ ...ov.osc_input, advertise });
    refresh();
  }
  async function setPort(v: string) {
    if (!ov) return;
    const port = Math.max(0, Math.min(65535, Math.floor(Number(v) || 0)));
    await scriptsSetOscInput({ ...ov.osc_input, port });
    refresh();
  }

  function time(ms: number) {
    return new Date(ms).toLocaleTimeString([], { hour12: false });
  }
</script>

<div class="view">
  <h2>Scripts</h2>
  <p class="lede">
    Small sandboxed Lua scripts that react to VRChat and sleep events — someone joining, a world change, an avatar parameter,
    falling asleep — and set avatar parameters, post to the chatbox or run a command you defined. They can't read files,
    use the network or run programs on their own.
  </p>
  {#if err}<p class="error">{err}</p>{/if}

  <GlassCard title="Your scripts">
    {#if ov}
      <div class="row head">
        <div class="txt">
          <span class="t">Run scripts</span>
          <span class="d mono">{ov.dir}</span>
        </div>
        <Toggle checked={ov.enabled} label="Run scripts" onchange={() => toggleMaster(!ov!.enabled)} />
      </div>

      {#each ov.scripts as s (s.file)}
        <div class="script" class:dim={!ov.enabled}>
          <div class="line">
            <span class="dot" class:on={s.status === "running"} class:err={s.status === "error"}></span>
            <span class="name mono">{s.file}</span>
            <span class="status {s.status}">{s.status}</span>
            <span class="grow"></span>
            <button
              class="btn tonal state-layer small"
              class:active={settingsFor === s.file}
              onclick={() => (settingsFor = settingsFor === s.file ? null : s.file)}>Settings</button
            >
            <button class="btn tonal state-layer small" onclick={() => edit(s.file)}>Edit</button>
            <button class="btn tonal state-layer small" onclick={() => reload(s.file)} disabled={!s.enabled}>Reload</button>
            <Toggle checked={s.enabled} label={`Enable ${s.file}`} onchange={() => toggleScript(s.file, !s.enabled)} />
          </div>
          {#if s.last_error}
            <pre class="lasterr">{s.last_error}</pre>
          {/if}
          {#if settingsFor === s.file}
            {#key s.file}
              <ScriptSettings file={s.file} running={s.status === "running"} />
            {/key}
          {/if}
        </div>
      {:else}
        <p class="empty">No scripts yet. Add a <code>.lua</code> file to the folder, or create one here.</p>
      {/each}

      <div class="actions">
        <button class="btn tonal state-layer" onclick={() => scriptsOpenFolder().catch((e) => (err = String(e)))}>
          Open scripts folder
        </button>
        <button class="btn tonal state-layer" onclick={() => reload(null)}>Reload all</button>
        <button class="btn tonal state-layer" onclick={startNew}>+ New script</button>
      </div>
      {#if !ov.signed_in}
        <p class="note">
          <code>is_favorite()</code> and <code>my_status()</code> use NemuriXR's VRChat sign-in (Settings → VRChat Account).
        </p>
      {/if}
      <p class="note">New scripts start switched off. A script that keeps failing is switched off and its error shown here.</p>
    {:else}
      <p class="empty">Loading…</p>
    {/if}
  </GlassCard>

  {#if editing !== null}
    <GlassCard title={isNew ? "New script" : `Editing ${editing}`}>
      {#if isNew}
        <input class="field mono" type="text" bind:value={newName} placeholder="name.lua" />
      {/if}
      <textarea
        class="editor mono"
        spellcheck="false"
        bind:value={text}
        oninput={() => {
          dirty = true;
          closeArmed = false;
        }}
        onkeydown={onEditorKey}
      ></textarea>
      <div class="actions">
        <button class="btn filled state-layer" onclick={saveScript} disabled={!dirty && !isNew}>Save</button>
        <button class="btn tonal state-layer" onclick={closeEditor}>{closeArmed ? "Discard changes" : "Close"}</button>
        {#if editorMsg}<span class="msg">{editorMsg}</span>{/if}
      </div>
    </GlassCard>
  {/if}

  <GlassCard title="Log">
    <div class="logbar">
      <select bind:value={logFilter}>
        <option value="all">All scripts</option>
        {#each ov?.scripts ?? [] as s (s.file)}
          <option value={s.file}>{s.file}</option>
        {/each}
        <option value="scripts">(system)</option>
      </select>
      <label><input type="checkbox" bind:checked={showDebug} /> Details</label>
      <label><input type="checkbox" bind:checked={follow} /> Follow</label>
      <span class="grow"></span>
      <button class="btn tonal state-layer small" onclick={() => (lines = [])}>Clear</button>
    </div>
    <div class="log mono" bind:this={logEl}>
      {#each shown as l (l.seq)}
        <div class="ll {l.level}">
          <span class="ts">{time(l.at_ms)}</span>
          <span class="src">{l.script}</span>
          <span class="tx">{l.text}</span>
        </div>
      {:else}
        <div class="ll muted">Nothing yet.</div>
      {/each}
    </div>
  </GlassCard>

  <GlassCard
    title="Commands for scripts"
    desc="The only commands a script can start, by name: run_command(&quot;lights_off&quot;). Scripts never pass a command line of their own."
  >
    {#each commands as c, i (i)}
      <div class="cmd">
        <input class="field mono name-in" type="text" placeholder="name" bind:value={c.name} oninput={() => (commandsDirty = true)} />
        <input
          class="field mono"
          type="text"
          placeholder="e.g. notify-send 'Someone joined'"
          bind:value={c.command}
          oninput={() => (commandsDirty = true)}
        />
        <button class="btn tonal state-layer small" onclick={() => removeCommand(i)}>Remove</button>
      </div>
    {:else}
      <p class="empty">No commands defined.</p>
    {/each}
    <div class="actions">
      <button class="btn tonal state-layer" onclick={addCommand}>+ Add command</button>
      <button class="btn filled state-layer" onclick={saveCommands} disabled={!commandsDirty}>Save commands</button>
    </div>
    <p class="note">Commands run through <code>sh -c</code> on this computer. Only enter commands you trust.</p>
  </GlassCard>

  {#if ov}
    {@const st = ov.osc_status}
    <GlassCard
      title="Avatar parameters from VRChat"
      desc="Scripts receive VRChat's avatar parameters without taking over its OSC output port: NemuriXR announces itself over OSCQuery and VRChat sends to it alongside any other OSC app. This runs only while a script is running."
    >
      <div class="rows">
        <div class="row">
          <div class="txt"><span class="t">Status</span></div>
          <span class="val">
            {#if st.running}
              listening on UDP {st.udp_port ?? "—"}{st.advertised ? ` · OSCQuery http ${st.http_port}` : ""} · {st.packets} packets
            {:else}
              off (no script running)
            {/if}
          </span>
        </div>
        <div class="row">
          <div class="txt"><span class="t">VRChat OSCQuery</span><span class="d">Where parameter types and values are read</span></div>
          <span class="val">{st.vrchat_oscquery ?? "not found"}</span>
        </div>
        <div class="row">
          <div class="txt"><span class="t">Current avatar</span></div>
          <span class="val mono">{st.avatar_id ?? "unknown"} · {st.params_known} parameters</span>
        </div>
        <div class="row">
          <div class="txt">
            <span class="t">Advertise over OSCQuery</span>
            <span class="d">Off = only listen on the fixed port below (e.g. fed by an OSC router)</span>
          </div>
          <Toggle checked={ov.osc_input.advertise} label="Advertise over OSCQuery" onchange={() => setAdvertise(!ov!.osc_input.advertise)} />
        </div>
        <div class="row">
          <div class="txt"><span class="t">UDP port</span><span class="d">0 = pick a free port (normal with OSCQuery)</span></div>
          <input class="field port" type="number" min="0" max="65535" value={ov.osc_input.port} onchange={(e) => setPort(e.currentTarget.value)} />
        </div>
      </div>
    </GlassCard>
  {/if}
</div>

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
    max-width: 680px;
  }
  .error {
    color: hsl(var(--error));
    margin: 0;
    font-size: 13px;
  }
  .mono {
    font-family: var(--font-mono, ui-monospace, "JetBrains Mono", monospace);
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
    padding: 12px 0;
    border-top: 1px solid hsl(var(--glass-border) / 0.06);
  }
  .row:first-child,
  .row.head {
    border-top: none;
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
    overflow-wrap: anywhere;
  }
  .script {
    padding: 10px 0;
    border-top: 1px solid hsl(var(--glass-border) / 0.06);
  }
  .script.dim {
    opacity: 0.55;
  }
  .line {
    display: flex;
    align-items: center;
    gap: 10px;
  }
  .grow {
    flex: 1;
  }
  .name {
    font-weight: 600;
    font-size: 14px;
  }
  .dot.err {
    background: hsl(var(--error));
  }
  .status {
    font-size: 12px;
    color: hsl(var(--muted-foreground));
  }
  .status.running {
    color: hsl(var(--success));
  }
  .status.error {
    color: hsl(var(--error));
  }
  .lasterr {
    margin: 8px 0 0 19px;
    padding: 8px 10px;
    border-radius: var(--radius-s);
    background: hsl(var(--error) / 0.1);
    color: hsl(var(--error));
    font-size: 12px;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }
  .empty {
    color: hsl(var(--muted-foreground));
    font-size: 13px;
    margin: 6px 0;
  }
  .actions {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 8px;
    margin-top: 14px;
  }
  .actions .btn {
    height: 34px;
    padding: 0 14px;
    font-size: 13px;
  }
  .btn.small {
    height: 30px;
    padding: 0 12px;
    font-size: 12.5px;
  }
  .btn.small.active {
    outline: 1px solid hsl(var(--primary) / 0.6);
  }
  .note {
    margin: 12px 0 0;
    color: hsl(var(--muted-foreground));
    font-size: 12.5px;
    line-height: 1.5;
  }
  .note code,
  .empty code {
    font-size: 12px;
  }
  .msg {
    color: hsl(var(--muted-foreground));
    font-size: 12.5px;
  }
  .field {
    height: 34px;
    border-radius: var(--radius-s);
    border: 1px solid hsl(var(--glass-border) / 0.1);
    background: hsl(var(--glass-bg) / 0.5);
    color: hsl(var(--foreground));
    padding: 0 10px;
    font-size: 13px;
    min-width: 0;
  }
  .field:focus,
  .editor:focus {
    outline: none;
    border-color: hsl(var(--primary) / 0.6);
  }
  .field.port {
    width: 96px;
  }
  .editor {
    display: block;
    width: 100%;
    box-sizing: border-box;
    min-height: 380px;
    margin-top: 10px;
    resize: vertical;
    border-radius: var(--radius-s);
    border: 1px solid hsl(var(--glass-border) / 0.1);
    background: hsl(var(--glass-strong) / 0.7);
    color: hsl(var(--foreground));
    padding: 12px;
    font-size: 12.5px;
    line-height: 1.5;
    tab-size: 4;
    white-space: pre;
  }
  .logbar {
    display: flex;
    align-items: center;
    gap: 14px;
    margin-bottom: 10px;
    font-size: 13px;
  }
  .logbar select {
    height: 30px;
    border-radius: var(--radius-s);
    border: 1px solid hsl(var(--glass-border) / 0.1);
    background: hsl(var(--glass-bg) / 0.5);
    padding: 0 8px;
  }
  .logbar label {
    display: flex;
    align-items: center;
    gap: 6px;
    color: hsl(var(--muted-foreground));
  }
  .log {
    height: 260px;
    overflow-y: auto;
    border-radius: var(--radius-s);
    background: hsl(var(--glass-strong) / 0.7);
    padding: 8px 10px;
    font-size: 12px;
    line-height: 1.55;
  }
  .ll {
    display: flex;
    gap: 10px;
  }
  .ll .ts {
    color: hsl(var(--muted-foreground));
    flex: none;
  }
  .ll .src {
    color: hsl(var(--primary));
    flex: none;
    max-width: 220px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .ll .tx {
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }
  .ll.debug .tx,
  .ll.muted {
    color: hsl(var(--muted-foreground));
  }
  .ll.warn .tx {
    color: hsl(var(--warn));
  }
  .ll.error .tx {
    color: hsl(var(--error));
  }
  .cmd {
    display: flex;
    gap: 8px;
    padding: 5px 0;
  }
  .cmd .field {
    flex: 1;
  }
  .cmd .name-in {
    flex: 0 0 160px;
  }
  .val {
    font-size: 13px;
    font-variant-numeric: tabular-nums;
    text-align: right;
    overflow-wrap: anywhere;
  }
</style>
