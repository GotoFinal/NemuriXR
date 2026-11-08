<script lang="ts">
  // A reply / invite message setting: on/off, the message slot, and its text.
  //
  // With `target` set (the Sleep Auto-Reply and Auto-Accept's decline), the
  // text is the reply text stored in config: before each reply the backend
  // checks the slot still says it and repairs the slot if it changed (see
  // `vrchat_reply_slot.rs`). This shows what the slot says as last seen from
  // VRChat, a mismatch warning, and what the next reply will do.
  //
  // Without `target` it edits the slot's text on VRChat directly. (All current
  // uses pass a target: the Sleep Auto-Reply, and Auto-Accept's invite and
  // decline messages.)
  import { onMount } from "svelte";
  import {
    INVITE_MESSAGE_MAX,
    normalizeInviteMessage,
    vrchatMessages,
    vrchatReplyCheck,
    vrchatUpdateMessage,
    type MessageKind,
  } from "$lib/api";
  import { app } from "$lib/state.svelte";
  import type { InviteMessage, ReplyCheck, ReplyTarget } from "$lib/types";
  import Toggle from "./Toggle.svelte";

  interface Props {
    kind: MessageKind;
    title: string;
    desc: string;
    enabled: boolean;
    slot: number;
    /** The reply this sets up; enables the stored, checked reply text. */
    target?: ReplyTarget;
    /** The reply text (with `target`). */
    text?: string;
    onchange?: () => void;
    placeholder?: string;
  }
  let {
    kind,
    title,
    desc,
    enabled = $bindable(false),
    slot = $bindable(0),
    target,
    text = $bindable(""),
    onchange,
    placeholder = "",
  }: Props = $props();

  let messages = $state<InviteMessage[]>([]);
  let check = $state<ReplyCheck | null>(null);
  let loading = $state(false);
  let error = $state<string | null>(null);
  let editText = $state("");
  let saving = $state(false);
  let note = $state<string | null>(null);

  const selected = $derived(messages.find((m) => m.slot === slot));
  const normalized = $derived(normalizeInviteMessage(text ?? ""));
  // Wording: an invite message goes with an accept, the others are replies.
  const isInvite = $derived(target === "invite_message");
  const textName = $derived(isInvite ? "message text" : "reply text");
  const uses = $derived(isInvite ? "accepts send" : "replies send");
  const warning = $derived(target ? (app.state?.vrchat_reply_warnings ?? []).find((w) => w.target === target) : undefined);

  async function load(force = false) {
    loading = true;
    error = null;
    try {
      if (target) {
        check = await vrchatReplyCheck(target, slot, normalized, force);
        messages = check.messages;
        error = check.error && check.messages.length === 0 ? check.error : null;
      } else {
        messages = await vrchatMessages(kind, force);
        syncText();
      }
    } catch (e) {
      error = String(e);
    } finally {
      loading = false;
    }
  }
  function syncText() {
    editText = selected?.message ?? "";
    note = null;
  }
  function onToggle() {
    onchange?.();
    if (enabled && messages.length === 0) load();
  }
  function onSlot() {
    onchange?.();
    if (target) load();
    else syncText();
  }
  /** The reply text was edited: store it normalized, then re-check. */
  function onText() {
    text = normalizeInviteMessage(text ?? "");
    note = null;
    onchange?.();
    load();
  }
  /** Old configs: take what the slot says now as the reply text. */
  function adoptSlotText() {
    if (!check?.slot_text) return;
    text = normalizeInviteMessage(check.slot_text);
    onchange?.();
    load();
  }
  async function saveText() {
    saving = true;
    note = null;
    try {
      messages = await vrchatUpdateMessage(kind, slot, target ? normalized : editText);
      note = "Saved to VRChat.";
      if (target) await load();
    } catch (e) {
      note = String(e);
    } finally {
      saving = false;
    }
  }

  function slotLabel(n: number) {
    return `slot ${n + 1}`;
  }
  function ago(secs: number | null) {
    if (secs === null) return "never";
    if (secs < 60) return "just now";
    const m = Math.round(secs / 60);
    return m < 60 ? `${m} min ago` : `${Math.round(m / 60)} h ago`;
  }
  function at(unix: number | null) {
    if (!unix) return "later (VRChat didn't say when)";
    const mins = Math.max(0, Math.ceil((unix * 1000 - Date.now()) / 60000));
    const time = new Date(unix * 1000).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
    return mins === 0 ? `now (${time})` : `at ${time} (in ~${mins} min)`;
  }

  onMount(() => {
    if (enabled) load();
  });
</script>

<div class="editor">
  <div class="row">
    <div class="txt">
      <span class="t">{title}</span>
      <span class="d">{desc}</span>
    </div>
    <Toggle bind:checked={enabled} label={title} onchange={onToggle} />
  </div>

  {#if enabled}
    <div class="body">
      {#if target}
        <label class="field">
          <span class="lbl">{isInvite ? "Message text" : "Reply text"} <span class="count">{Array.from(normalized).length}/{INVITE_MESSAGE_MAX}</span></span>
          <textarea bind:value={text} rows="2" maxlength={INVITE_MESSAGE_MAX * 2} {placeholder} onchange={onText}></textarea>
          {#if text && normalized !== text}
            <span class="sub">Sent as: “{normalized}”</span>
          {/if}
        </label>
      {/if}

      {#if loading && messages.length === 0}
        <p class="m">Loading messages…</p>
      {:else if error}
        <p class="m err">{error} <button class="link" onclick={() => load(true)}>Retry</button></p>
      {:else if messages.length}
        <label class="field">
          <span class="lbl">{target ? "Preferred slot" : "Message slot"}</span>
          <select bind:value={slot} onchange={onSlot}>
            {#each messages as m (m.slot)}
              <option value={m.slot}>Slot {m.slot + 1} — {m.message || "(empty)"}</option>
            {/each}
          </select>
        </label>

        {#if target && check}
          {@const p = check.plan}
          <div class="status" class:bad={check.matches === false || p.kind === "blocked"}>
            <p>
              Slot {check.slot + 1} on VRChat <span class="when">(checked {ago(check.checked_secs_ago)})</span>:
              <q>{check.slot_text || "(empty)"}</q>
            </p>
            {#if p.kind === "unchecked"}
              <p class="hint-warn">
                No {textName} set: {uses} whatever {slotLabel(check.slot)} says, unchecked. Set the {textName} above so it's
                checked (and put back if it changed) every time.
                {#if check.slot_text}
                  <button class="link" onclick={adoptSlotText}>Use the slot's current text</button>
                {/if}
              </p>
            {:else if check.matches}
              <p class="ok">✓ Matches your {textName} — {isInvite ? "accepts use" : "replies use"} {slotLabel(check.slot)}.</p>
            {:else}
              <p class="hint-warn">⚠ This isn't your {textName}.</p>
              {#if p.kind === "use_matching"}
                <p>{isInvite ? "Accepts" : "Replies"} will use {slotLabel(p.slot)}, which already says it.</p>
              {:else if p.kind === "repair_preferred"}
                <p>The next {isInvite ? "accept" : "reply"} first writes your text back into {slotLabel(p.slot)}.</p>
              {:else if p.kind === "write_other"}
                <p>
                  Slot {check.slot + 1} can't be edited yet, so the next {isInvite ? "accept" : "reply"} writes your text into {slotLabel(p.slot)} (the
                  highest free slot) and uses that.
                </p>
              {:else if p.kind === "blocked"}
                <p class="hint-warn">
                  No slot says it and none can be edited yet, so {isInvite ? "accepts" : "replies"} go out
                  without a message (never with other text) until a slot frees up {at(p.editable_at)}.
                </p>
              {/if}
            {/if}
            {#if warning}
              <p class="hint-warn">⚠ {warning.message}{warning.slot_free_at ? `. A slot frees up ${at(warning.slot_free_at)}.` : ""}</p>
            {/if}
            {#if check.error}
              <p class="m err">{check.error}</p>
            {/if}
          </div>
          <div class="actions">
            <button class="btn tonal state-layer" disabled={loading} onclick={() => load(true)}>
              {loading ? "Checking…" : "Check now"}
            </button>
            {#if normalized && check.matches === false}
              <button
                class="btn tonal state-layer"
                disabled={saving || selected?.can_update === false}
                onclick={saveText}
              >
                {saving ? "Saving…" : `Write to slot ${slot + 1} now`}
              </button>
            {/if}
            {#if selected && selected.can_update === false && check.matches === false}
              <span class="cd">Slot {slot + 1} editable again in ~{selected.cooldown_minutes} min</span>
            {:else if note}
              <span class="cd">{note}</span>
            {/if}
          </div>
          <p class="hint">
            Before each {isInvite ? "accept" : "reply"} the slot is checked against your text (VRChat's
            list is re-read at most every 5 minutes) and put back if it changed. VRChat allows editing a slot about once an
            hour; if no slot can be edited (or VRChat can't be reached), it goes out without a message instead.
          </p>
        {:else if !target}
          <label class="field">
            <span class="lbl">Message text</span>
            <textarea bind:value={editText} rows="2" maxlength={INVITE_MESSAGE_MAX} {placeholder}></textarea>
          </label>
          <div class="actions">
            <button
              class="btn tonal state-layer"
              disabled={saving || selected?.can_update === false || editText === (selected?.message ?? "")}
              onclick={saveText}
            >
              {saving ? "Saving…" : "Save to VRChat"}
            </button>
            {#if selected && selected.can_update === false}
              <span class="cd">Editable again in ~{selected.cooldown_minutes} min</span>
            {:else if note}
              <span class="cd">{note}</span>
            {/if}
          </div>
          <p class="hint">VRChat limits message edits to about once per hour per slot.</p>
        {/if}
      {:else}
        <p class="m">No messages found. <button class="link" onclick={() => load(true)}>Reload</button></p>
      {/if}
    </div>
  {/if}
</div>

<style>
  .editor {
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
  .body {
    display: flex;
    flex-direction: column;
    gap: 12px;
    padding: 2px 0 14px;
  }
  .field {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .field .lbl {
    font-size: 12.5px;
    font-weight: 600;
    color: hsl(var(--muted-foreground));
  }
  .field .count {
    font-weight: 400;
    margin-left: 6px;
  }
  .field .sub {
    font-size: 12px;
    color: hsl(var(--muted-foreground));
  }
  select,
  textarea {
    border-radius: var(--radius-s);
    border: 1px solid hsl(var(--glass-border) / 0.1);
    background: hsl(var(--glass-bg) / 0.5);
    color: hsl(var(--foreground));
    padding: 10px 12px;
    font-size: 14px;
    font-family: inherit;
  }
  select {
    height: 36px;
    padding: 0 12px;
  }
  textarea {
    resize: vertical;
  }
  select:focus,
  textarea:focus {
    outline: none;
    border-color: hsl(var(--primary) / 0.6);
  }
  .status {
    padding: 10px 12px;
    border-radius: var(--radius-s);
    border: 1px solid hsl(var(--glass-border) / 0.08);
    background: hsl(var(--glass-bg) / 0.35);
    font-size: 13px;
    line-height: 1.5;
  }
  .status.bad {
    border-color: hsl(var(--warn) / 0.45);
  }
  .status p {
    margin: 0;
  }
  .status p + p {
    margin-top: 6px;
  }
  .status q {
    font-weight: 600;
  }
  .status .when {
    color: hsl(var(--muted-foreground));
    font-size: 12px;
  }
  .ok {
    color: hsl(var(--success));
  }
  .hint-warn {
    color: hsl(var(--warn));
  }
  .actions {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 12px;
  }
  .actions .btn {
    height: 34px;
    padding: 0 16px;
    font-size: 13px;
  }
  .actions .btn:disabled {
    opacity: 0.45;
    cursor: default;
  }
  .cd {
    font-size: 12.5px;
    color: hsl(var(--muted-foreground));
  }
  .hint {
    margin: 0;
    font-size: 12px;
    color: hsl(var(--muted-foreground));
  }
  .m {
    margin: 0;
    color: hsl(var(--muted-foreground));
    font-size: 13.5px;
  }
  .m.err {
    color: hsl(var(--error));
  }
  .link {
    background: none;
    border: none;
    color: hsl(var(--primary));
    cursor: pointer;
    font: inherit;
    padding: 0;
    text-decoration: underline;
  }
</style>
