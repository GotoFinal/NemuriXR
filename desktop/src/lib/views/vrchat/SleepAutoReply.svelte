<script lang="ts">
  import { app, goTo, save, loadVrchatFriends } from "$lib/state.svelte";
  import GlassCard from "$lib/components/GlassCard.svelte";
  import Toggle from "$lib/components/Toggle.svelte";
  import FriendPicker from "$lib/components/FriendPicker.svelte";
  import InviteMessageEditor from "$lib/components/InviteMessageEditor.svelte";
</script>

<GlassCard
  title="Sleep Auto-Reply"
  desc="While you're asleep, answer invites and invite requests for you with one of your VRChat response messages — e.g. “Sleeping right now, talk later!” Each one is answered once."
>
  {#if !app.vrchatLogin.logged_in}
    <p class="msg">Sign in under <strong>Settings → VRChat Account</strong> to use the sleep auto-reply.</p>
  {:else if app.config}
    {@const ar = app.config.vrchat.sleep_auto_reply}
    {@const aa = app.config.vrchat.auto_accept}
    <div class="rows">
      <div class="row">
        <div class="txt"><span class="t">Enable</span></div>
        <Toggle bind:checked={ar.enabled} label="Sleep auto-reply" onchange={save} />
      </div>

      <div class="row">
        <div class="txt">
          <span class="t">Also while preparing</span>
          <span class="d">Reply during Prepare too, not only once you're asleep</span>
        </div>
        <Toggle bind:checked={ar.also_when_preparing} label="Also while preparing" onchange={save} />
      </div>

      <InviteMessageEditor
        kind="response"
        title="Reply to invites"
        desc="When someone invites you, reply with one of your invite responses"
        bind:enabled={ar.reply_to_invites}
        bind:slot={ar.invite_reply_slot}
        target="invite_reply"
        bind:text={ar.invite_reply_text}
        onchange={save}
        placeholder="e.g. Sleeping right now, talk later!"
      />

      <InviteMessageEditor
        kind="requestResponse"
        title="Reply to invite requests"
        desc="When someone asks you for an invite, reply with one of your request responses"
        bind:enabled={ar.reply_to_requests}
        bind:slot={ar.request_reply_slot}
        target="request_reply"
        bind:text={ar.request_reply_text}
        onchange={save}
        placeholder="e.g. Sleeping right now, talk later!"
      />

      <div class="row">
        <div class="txt">
          <span class="t">Who gets the reply</span>
          <span class="d">
            {ar.audience === "everyone"
              ? "Everyone who invites you or asks for an invite"
              : ar.audience === "whitelist"
                ? "Only the friends listed below"
                : "Everyone except the friends listed below"}
          </span>
        </div>
        <select bind:value={ar.audience} onchange={save} aria-label="Who gets the reply">
          <option value="everyone">Everyone</option>
          <option value="whitelist">Whitelist</option>
          <option value="blacklist">Blacklist</option>
        </select>
      </div>
    </div>

    <div class="order">
      <strong>Invite requests are handled in this order</strong>
      <ol>
        <li>
          <button class="link" onclick={() => goTo("vrchat", "autoaccept")}>Auto-Accept</button> invites the friend in, if it's
          on and they qualify{aa.enabled ? "" : " (off right now)"}.
        </li>
        <li>Otherwise, while asleep, this auto-reply answers them.</li>
        <li>
          Otherwise Auto-Accept's decline message, if set{aa.enabled && aa.decline_message_enabled ? "" : " (not set)"}.
        </li>
      </ol>
      <p>
        Invites only get this auto-reply. The request responses are the same slots as Auto-Accept's decline message: each
        keeps its own text, and neither overwrites a slot the other one uses. If a slot's text changed on VRChat, it's put
        back (or another slot is used) before replying; when no slot can be edited yet, the reply still goes out, but without
        a message rather than with the wrong text.
      </p>
    </div>

    {#if ar.audience !== "everyone"}
      <div class="list-head">
        <strong>{ar.audience === "whitelist" ? "Whitelist" : "Blacklist"}</strong>
        <span class="count">{ar.player_ids.length} added</span>
      </div>
      <FriendPicker bind:ids={ar.player_ids} friends={app.vrchatFriends} onLoad={loadVrchatFriends} onchange={save} />
    {/if}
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
  .row:first-child {
    border-top: none;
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
  .order {
    margin-top: 14px;
    padding: 14px 16px;
    border-radius: var(--radius-m);
    background: hsl(var(--glass-bg) / 0.35);
    border: 1px solid hsl(var(--glass-border) / 0.06);
    font-size: 13px;
    line-height: 1.5;
  }
  .order strong {
    font-size: 13.5px;
  }
  .order ol {
    margin: 8px 0;
    padding-left: 20px;
  }
  .order p {
    margin: 0;
    color: hsl(var(--muted-foreground));
    font-size: 12.5px;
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
  .list-head {
    display: flex;
    align-items: center;
    gap: 12px;
    margin: 20px 0 12px;
  }
  .list-head strong {
    font-size: 14.5px;
  }
  .list-head .count {
    color: hsl(var(--muted-foreground));
    font-size: 13px;
  }
</style>
