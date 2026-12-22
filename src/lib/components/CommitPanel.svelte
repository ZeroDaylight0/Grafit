<script lang="ts">
  import { untrack } from "svelte";
  import type { SvelteSet } from "svelte/reactivity";
  import { fly, slide } from "svelte/transition";
  import { flip } from "svelte/animate";
  import { api, type CommitPlan, type FileChange, type Person } from "$lib/api";
  import { i18n, fmt, plural } from "$lib/i18n/index.svelte";
  import { baseName } from "$lib/git/checks";
  import Icon from "./Icon.svelte";
  import { settings } from "$lib/stores/settings.svelte";
  import { shortcuts } from "$lib/stores/shortcuts.svelte";
  import { draft } from "$lib/stores/commitDraft.svelte";
  import { dropTarget } from "$lib/dnd.svelte";
  import { project } from "$lib/stores/project.svelte";
  import { ticketFromBranch } from "$lib/git/patch";
  import { tip } from "$lib/tooltip";


  let {
    files,
    selected,
    busy = false,
    described = $bindable(false),
    oncommit,
  }: {
    files: FileChange[];
    selected: SvelteSet<string>;
    busy?: boolean;
    /** True once there is something with a message ready to commit (drives the step guide). */
    described?: boolean;
    oncommit: (plans: CommitPlan[]) => void;
  } = $props();

  const t = $derived(i18n.t.commit);
  const templates = $derived(settings.templates);

  let messageInput: HTMLInputElement | undefined = $state();
  let message = $state("");
  let description = $state("");

  // A message offered by the assistant replaces what is typed.
  $effect(() => {
    const s = draft.suggestion;
    if (!s) return;
    untrack(() => {
      message = s.message;
      description = s.description;
      draft.suggestion = null;
      messageInput?.focus();
    });
  });

  const split = $derived(draft.mode === "split");
  // Files ticked right now that are not yet in a queued commit.
  const picked = $derived(files.filter((f) => selected.has(f.path) && !draft.assigned.has(f.path)));

  let amend = $state(false);
  let stagedOnly = $state(false);
  const h = $derived(i18n.t.hub);
  const advanced = $derived(settings.mode === "advanced");
  const partlyStaged = $derived(files.filter((f) => f.staged).length);
  const ticket = $derived(ticketFromBranch(project.status?.branch.head));
  const hasTicket = $derived(!!ticket && message.includes(ticket));

  // ---- Co-authors (GitHub, GitLab and Gitea show them on the commit) ----
  let coAuthors = $state<Person[]>([]);
  let people = $state<Person[]>([]);
  let coOpen = $state(false);
  let coQuery = $state("");
  const coMatches = $derived(
    people
      .filter((p) => !coAuthors.some((c) => c.email === p.email))
      .filter((p) => !coQuery || `${p.name} ${p.email}`.toLowerCase().includes(coQuery.toLowerCase()))
      .slice(0, 6),
  );
  const typed = $derived(coQuery.match(/^\s*(.+?)\s*<([^<>\s]+@[^<>\s]+)>\s*$/));

  async function openCoAuthors() {
    coOpen = !coOpen;
    if (coOpen && !people.length && project.repo) {
      try {
        people = await api.repoPeople(project.repo.path);
      } catch {
        people = [];
      }
    }
  }

  function addCoAuthor(p: Person) {
    coAuthors = [...coAuthors, p];
    coQuery = "";
  }

  /** Adds `Co-authored-by:` trailers after the description. */
  function withTrailers(d: string) {
    if (!coAuthors.length) return d;
    const lines = coAuthors.map((p) => `Co-authored-by: ${p.name} <${p.email}>`).join("\n");
    return d.trim() ? `${d.trimEnd()}\n\n${lines}` : lines;
  }

  // ---- commit.template from git config fills an empty message once per project ----
  let templateFor = "";
  async function applyGitTemplate() {
    const path = project.repo?.path;
    if (!path || !project.repo?.isRepo) return;
    templateFor = path;
    try {
      const text = await api.commitTemplate(path);
      if (!text || message || description || templateFor !== path) return;
      const [first, ...rest] = text.split("\n");
      message = first;
      description = rest.join("\n").replace(/^\n+/, "");
    } catch {
      /* no template */
    }
  }
  $effect(() => {
    const path = project.repo?.path;
    if (path && path !== templateFor) applyGitTemplate();
  });

  function addTicket() {
    if (!ticket || hasTicket) return;
    const m = message.match(/^(\w+(\(.+?\))?!?:\s*)(.*)$/);
    message = m ? `${m[1]}${ticket} ${m[3]}` : `${ticket} ${message}`.trimEnd() + (message ? "" : " ");
    messageInput?.focus();
  }

  function dropInto(id: number, paths: string[]) {
    draft.assignTo(id, paths);
    paths.forEach((p) => selected.delete(p));
  }

  function dropCompose(paths: string[]) {
    for (const p of paths) if (!draft.assigned.has(p)) selected.add(p);
  }

  // Renames need both paths in the commit so the old name is removed too. A copy leaves the
  // original in place, and its own changes were not picked.
  const withOrig = (paths: string[]) => {
    const out = new Set(paths);
    for (const f of files) if (f.kind === "renamed" && out.has(f.path) && f.origPath) out.add(f.origPath);
    return [...out];
  };

  /**
   * A whole commit message pasted into the one-line field would lose its line breaks:
   * the first line becomes the message and the rest goes to the description.
   */
  function pasteMessage(e: ClipboardEvent) {
    const text = e.clipboardData?.getData("text/plain") ?? "";
    if (!/\r?\n/.test(text.trim())) return;
    e.preventDefault();
    const [first, ...rest] = text.replace(/\r\n/g, "\n").trim().split("\n");
    const input = e.currentTarget as HTMLInputElement;
    const start = input.selectionStart ?? message.length;
    const end = input.selectionEnd ?? message.length;
    message = message.slice(0, start) + first.trim() + message.slice(end);
    const body = rest.join("\n").replace(/^\n+/, "").trimEnd();
    if (body) description = description.trim() ? `${description.trimEnd()}\n\n${body}` : body;
  }

  function applyTemplate(tpl: string) {
    const rest = message.replace(/^\w+(\(.+?\))?!?:\s*/, "");
    message = `${tpl}: ${rest}`;
    messageInput?.focus();
  }

  const canAdd = $derived(split && message.trim().length > 0 && picked.length > 0);

  /** Puts the ticked files into a new queued commit and clears the composer for the next one. */
  function addToQueue() {
    if (!canAdd) return;
    const paths = picked.map((f) => f.path);
    draft.add(message, description, paths);
    paths.forEach((p) => selected.delete(p));
    message = "";
    description = "";
    messageInput?.focus();
  }

  function eachFile() {
    for (const f of picked) draft.add(`update ${baseName(f.path)}`, "", [f.path]);
    picked.forEach((f) => selected.delete(f.path));
  }

  function byFolder() {
    const map = new Map<string, string[]>();
    for (const f of picked) {
      const i = f.path.indexOf("/");
      const key = i === -1 ? "." : f.path.slice(0, i);
      map.set(key, [...(map.get(key) ?? []), f.path]);
    }
    for (const [folder, paths] of map) {
      draft.add(folder === "." ? "update root files" : `update ${folder}`, "", paths);
      paths.forEach((p) => selected.delete(p));
    }
  }

  const singleReady = $derived(message.trim().length > 0 && (picked.length > 0 || amend || (stagedOnly && partlyStaged > 0)));
  const queueReady = $derived(draft.queue.length > 0 && draft.queue.every((c) => c.message.trim().length > 0));
  const ready = $derived(!busy && (split ? queueReady : singleReady));

  function submit() {
    if (!ready) return;
    if (split) {
      oncommit(draft.queue.map((c) => ({ message: c.message, description: c.description, files: withOrig(c.files) })));
    } else {
      // Amend, "staged only" and co-authors are cleared in reset(), after the commit
      // succeeds: a commit that fails (a hook, a lock) must be retried with the same
      // options, not turn an amend into a new commit.
      oncommit([{ message, description: withTrailers(description), files: stagedOnly ? [] : withOrig(picked.map((f) => f.path)), amend, stagedOnly }]);
    }
  }

  $effect(() => {
    described = split ? draft.queue.length > 0 : message.trim().length > 0;
  });

  // Ctrl+Enter: in separate mode it first adds the composed commit to the queue, then commits everything.
  $effect(() =>
    shortcuts.on("commit", () => {
      if (split && canAdd) addToQueue();
      else if (ready) submit();
      else messageInput?.focus();
    }),
  );

  export function reset() {
    message = "";
    description = "";
    amend = false;
    coAuthors = [];
    coOpen = false;
    stagedOnly = false;
    draft.clear();
    templateFor = "";
    applyGitTemplate();
  }
</script>

<section class="panel" aria-label={t.how}>
  <div class="head">
    <div class="title">{t.how}</div>
    <div class="seg" role="group" aria-label={t.modeLabel}>
      <span class="thumb" class:right={split}></span>
      <button class:on={!split} onclick={() => draft.setMode("single")}>{t.single}</button>
      <button class:on={split} onclick={() => draft.setMode("split")}>{t.split}</button>
    </div>
  </div>

  <div class="body">
    {#if split && draft.queue.length === 0}
      <p class="lead" in:fly={{ y: 6, duration: 180 }}>{t.splitLead}</p>
    {/if}

    {#if split && draft.queue.length > 0}
      {@render queueList()}
    {/if}

    <div class="stack" use:dropTarget={{ key: "compose", ondrop: dropCompose }}>
      <div class="tpls">
        {#each templates as tpl (tpl)}
          <button class="tpl mono" class:on={message.startsWith(tpl + ":")} onclick={() => applyTemplate(tpl)}>
            {tpl}
          </button>
        {/each}
      </div>
      {#if ticket && !hasTicket}
        <button class="ticket mono" onclick={addTicket} use:tip={h.ticketHint}><Icon name="tag" size={11} />{ticket}</button>
      {/if}
      <label class="field">
        <span class="label-row">
          <span>{split ? fmt(t.groupMessage, { n: draft.queue.length + 1 }) : t.message}</span>
          <!-- Git hosts and tools cut the first line at about 72 characters; 50 is the usual aim. -->
          {#if message.length > 50}
            <span class="len" class:warn={message.length > 72} use:tip={h.subjectLengthHint}>{message.length}/72</span>
          {/if}
        </span>
        <input
          bind:this={messageInput}
          bind:value={message}
          placeholder="feat: …"
          onpaste={pasteMessage}
          onkeydown={(e) => {
            if (split && e.key === "Enter" && !e.ctrlKey) {
              e.preventDefault();
              addToQueue();
            }
          }}
        />
      </label>
      <label class="field">
        {t.description}
        <textarea rows={split ? 2 : 3} bind:value={description}></textarea>
      </label>

      {#if split}
        <div class="quick">
          <span>{t.quick}</span>
          <button class="chip" disabled={!picked.length} onclick={eachFile}>{t.eachFile}</button>
          <button class="chip" disabled={!picked.length} onclick={byFolder}>{t.byFolder}</button>
        </div>
      {:else}
        <div class="hint">{stagedOnly ? fmt(h.stagedOnlyHint, { n: partlyStaged }) : fmt(t.willInclude, { n: picked.length })}</div>
        {#if advanced}
          <div class="opts">
            <label class="check-row" use:tip={h.amendHint}><input type="checkbox" bind:checked={amend} />{h.amend}</label>
            {#if partlyStaged > 0}
              <label class="check-row" use:tip={h.stagedOnlyTip}><input type="checkbox" bind:checked={stagedOnly} />{h.stagedOnly}</label>
            {/if}
            <button class="chip co-btn" class:on={coOpen} aria-expanded={coOpen} onclick={openCoAuthors} use:tip={h.coAuthorsHint}>
              <Icon name="user" size={11} />{coAuthors.length ? fmt(h.coAuthorsN, { n: coAuthors.length }) : h.coAuthors}
            </button>
          </div>
          {#if coAuthors.length}
            <div class="co-list">
              {#each coAuthors as p (p.email)}
                <span class="co-chip" transition:slide={{ duration: 120, axis: "x" }}>
                  {p.name}
                  <button aria-label={fmt(h.removeCoAuthor, { name: p.name })} onclick={() => (coAuthors = coAuthors.filter((c) => c !== p))}><Icon name="close" size={10} /></button>
                </span>
              {/each}
            </div>
          {/if}
          {#if coOpen}
            <div class="co-pick" transition:slide={{ duration: 140 }}>
              <input
                bind:value={coQuery}
                placeholder={h.coAuthorPlaceholder}
                aria-label={h.coAuthors}
                onkeydown={(e) => {
                  if (e.key === "Enter") {
                    e.preventDefault();
                    if (typed) addCoAuthor({ name: typed[1], email: typed[2], commits: 0 });
                    else if (coMatches[0]) addCoAuthor(coMatches[0]);
                  } else if (e.key === "Escape") {
                    e.stopPropagation();
                    coOpen = false;
                  }
                }}
              />
              {#each coMatches as p (p.email)}
                <button class="co-row" onclick={() => addCoAuthor(p)}>
                  <span class="co-name">{p.name}</span><span class="co-mail mono">{p.email}</span>
                </button>
              {:else}
                <div class="co-empty">{typed ? fmt(h.coAuthorAddTyped, { name: typed[1] }) : h.coAuthorNone}</div>
              {/each}
            </div>
          {/if}
        {/if}
      {/if}
    </div>
  </div>

  <div class="foot" class:split>
    {#if split}
      <!-- The add button lives in the footer so it never scrolls out of sight. -->
      <button class="add" disabled={!canAdd} onclick={addToQueue}>
        <Icon name="plus" size={15} />
        {picked.length ? fmt(t.addCommit, { files: plural(i18n.t.files.files, picked.length, i18n.locale) }) : t.addCommitEmpty}
      </button>
    {/if}
    <button
      class="primary"
      disabled={!ready}
      title={shortcuts.map.commit ? `${t.commitOnly} (${shortcuts.map.commit})` : t.commitOnly}
      onclick={submit}
    >
      <Icon name="check" />
      {split ? (draft.queue.length ? plural(t.commitN, draft.queue.length, i18n.locale) : t.commitNone) : t.commitOnly}
    </button>
  </div>
</section>

{#snippet queueList()}
      <div class="queue">
        <div class="queue-title">{fmt(t.queueTitle, { n: draft.queue.length })}</div>
        {#each draft.queue as c, i (c.id)}
          <div class="group" animate:flip={{ duration: 200 }} transition:slide={{ duration: 180 }} use:dropTarget={{ key: `commit:${c.id}`, ondrop: (p) => dropInto(c.id, p) }}>
            <div class="group-head">
              <span class="mono idx">{i + 1}</span>
              <input
                value={c.message}
                aria-label={fmt(t.groupMessage, { n: i + 1 })}
                oninput={(e) => draft.update(c.id, { message: (e.currentTarget as HTMLInputElement).value })}
              />
              <button class="x" aria-label={t.moveUp} title={t.moveUp} disabled={i === 0} onclick={() => draft.move(c.id, -1)}>
                <span class="up"><Icon name="chevronDown" size={13} /></span>
              </button>
              <button class="x" aria-label={t.moveDown} title={t.moveDown} disabled={i === draft.queue.length - 1} onclick={() => draft.move(c.id, 1)}>
                <Icon name="chevronDown" size={13} />
              </button>
              <button class="x danger" aria-label={t.removeCommit} title={t.removeCommit} onclick={() => draft.remove(c.id)}>
                <Icon name="close" size={13} />
              </button>
            </div>
            <div class="chips">
              {#each c.files as path (path)}
                <span class="file-chip mono" title={path}>
                  {baseName(path)}
                  <button aria-label={t.returnFile} title={t.returnFile} onclick={() => draft.removeFile(path)}>
                    <Icon name="close" size={10} />
                  </button>
                </span>
              {/each}
            </div>
          </div>
        {/each}
      </div>
{/snippet}

<style>
  .opts {
    display: flex;
    flex-wrap: wrap;
    gap: 6px 14px;
    font-size: 12.5px;
  }

  .co-btn {
    margin-left: auto;
    display: inline-flex;
    align-items: center;
    gap: 5px;
  }

  .co-btn.on {
    color: var(--accent-text);
    border-color: color-mix(in srgb, var(--accent) 45%, transparent);
  }

  .co-list {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
  }

  .co-chip {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    height: 22px;
    padding: 0 4px 0 9px;
    border-radius: 999px;
    background: color-mix(in srgb, var(--accent) 14%, transparent);
    color: var(--accent-text);
    font-size: 11.5px;
    white-space: nowrap;
  }

  .co-chip button {
    display: grid;
    place-items: center;
    width: 16px;
    height: 16px;
    padding: 0;
    border: 0;
    border-radius: 50%;
    background: transparent;
    color: inherit;
  }

  .co-chip button:hover {
    background: color-mix(in srgb, var(--accent) 25%, transparent);
  }

  .co-pick {
    display: flex;
    flex-direction: column;
    gap: 2px;
    padding: 6px;
    border: 1px solid var(--line);
    border-radius: var(--radius-md);
    background: var(--bg-sunken);
  }

  .co-pick input {
    height: 30px;
    margin-bottom: 4px;
  }

  .co-row {
    display: flex;
    align-items: baseline;
    gap: 8px;
    min-width: 0;
    padding: 5px 8px;
    border: 0;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--text);
    text-align: left;
  }

  .co-row:hover {
    background: var(--surface-hover, var(--surface));
  }

  .co-name {
    font-size: 12.5px;
  }

  .co-mail {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-size: 11px;
    color: var(--text-faint);
  }

  .co-empty {
    padding: 4px 8px 6px;
    font-size: 11.5px;
    color: var(--text-faint);
  }

  .ticket {
    align-self: flex-start;
    display: inline-flex;
    align-items: center;
    gap: 5px;
    padding: 3px 9px;
    border: 1px dashed var(--accent-soft-line);
    border-radius: 999px;
    background: transparent;
    color: var(--accent-text);
    font-size: 11.5px;
  }

  .panel {
    flex: 2 1 340px;
    min-width: 0;
    min-height: 0;
    display: flex;
    flex-direction: column;
    background: var(--surface);
    border: 1px solid var(--line);
    border-radius: var(--radius-lg);
    overflow: hidden;
  }

  .head {
    display: flex;
    flex-direction: column;
    gap: 10px;
    padding: 14px 14px 12px;
    border-bottom: 1px solid var(--line);
  }

  .title {
    font-weight: 600;
  }

  .seg {
    position: relative;
    display: grid;
    grid-template-columns: repeat(2, minmax(0, 1fr));
    padding: 3px;
    background: var(--bg-sunken);
    border: 1px solid var(--line);
    border-radius: var(--radius-md);
  }

  .thumb {
    position: absolute;
    top: 3px;
    bottom: 3px;
    left: 3px;
    width: calc(50% - 3px);
    border-radius: var(--radius-sm);
    background: var(--accent);
    transition: transform var(--dur-slow) var(--ease-out);
  }

  .thumb.right {
    transform: translateX(100%);
  }

  .seg button {
    position: relative;
    padding: 7px 0;
    border: 0;
    background: transparent;
    color: var(--text-muted);
    font-size: 12.5px;
    font-weight: 500;
    transition: color var(--dur-med);
  }

  .seg button.on {
    color: var(--on-accent);
    font-weight: 600;
  }

  .body {
    flex: 1;
    overflow: auto;
    padding: 14px;
    display: flex;
    flex-direction: column;
    gap: 14px;
  }

  .lead {
    margin: 0;
    padding: 10px 12px;
    font-size: 0.95em;
    color: var(--text-muted);
    background: var(--surface-2);
    border-radius: var(--radius-sm);
  }

  .stack {
    display: flex;
    flex-direction: column;
    gap: 12px;
  }

  .tpls {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
  }

  .tpl {
    padding: 4px 9px;
    font-size: 11.5px;
    color: var(--text-2);
    background: var(--surface-2);
    border: 1px solid var(--line-strong);
    border-radius: 6px;
    transition:
      border-color var(--dur-fast),
      color var(--dur-fast);
  }

  .tpl:hover,
  .tpl.on {
    border-color: var(--accent);
    color: var(--text);
  }

  .tpl.on {
    background: var(--accent-soft);
  }

  .field {
    display: flex;
    flex-direction: column;
    gap: 6px;
    font-size: 12px;
    color: var(--text-muted);
  }

  .field input,
  .field textarea {
    padding: 0 12px;
    background: var(--bg-sunken);
    border: 1px solid var(--line-strong);
    border-radius: var(--radius-sm);
    color: var(--text);
    font-size: 13.5px;
    outline: 0;
    transition: border-color var(--dur-fast);
  }

  .field input {
    height: 38px;
  }

  .label-row {
    display: flex;
    align-items: baseline;
    justify-content: space-between;
    gap: 8px;
  }

  .len {
    font-family: var(--font-mono);
    font-size: 11px;
    font-variant-numeric: tabular-nums;
    color: var(--text-faint);
  }

  .len.warn {
    color: var(--warning);
    font-weight: 600;
  }

  .field textarea {
    padding: 10px 12px;
    font-size: 13px;
    resize: none;
  }

  .field input:focus,
  .field textarea:focus {
    border-color: var(--accent);
  }

  .hint {
    font-size: 12px;
    color: var(--text-faint);
  }

  .add {
    display: flex;
    align-items: center;
    justify-content: center;
    gap: 8px;
    height: 38px;
    border: 1px solid var(--accent-soft-line);
    border-radius: var(--radius-sm);
    background: var(--accent-soft);
    color: var(--text);
    font-weight: 600;
    transition:
      border-color var(--dur-fast),
      opacity var(--dur-fast);
  }

  .add:hover:not(:disabled) {
    border-color: var(--accent);
  }

  .add:disabled {
    opacity: 0.5;
    cursor: default;
  }

  .quick {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 8px;
    font-size: 12px;
    color: var(--text-faint);
  }

  .chip {
    padding: 4px 10px;
    font-size: 12px;
    color: var(--text-muted);
    background: transparent;
    border: 1px solid var(--line-strong);
    border-radius: var(--radius-pill);
  }

  .chip:hover:not(:disabled) {
    color: var(--text);
    border-color: var(--line-focus);
  }

  .chip:disabled {
    opacity: 0.5;
  }

  .queue {
    display: flex;
    flex-direction: column;
    gap: 8px;
    padding-bottom: 12px;
    border-bottom: 1px solid var(--line);
  }

  .queue-title {
    font-size: 11px;
    font-weight: 600;
    letter-spacing: 0.08em;
    text-transform: uppercase;
    color: var(--text-faint);
  }


  .group {
    display: flex;
    flex-direction: column;
    gap: 8px;
    padding: 10px 12px;
    background: var(--bg-sunken);
    border: 1px solid var(--line-strong);
    border-radius: var(--radius-md);
  }

  .group-head {
    display: flex;
    align-items: center;
    gap: 6px;
  }

  .group-head input {
    flex: 1;
    min-width: 0;
    border: 0;
    outline: 0;
    background: transparent;
    font-weight: 500;
  }

  .idx {
    width: 18px;
    font-size: 11px;
    color: var(--accent-text);
  }

  .x {
    display: flex;
    padding: 3px;
    border: 0;
    border-radius: 5px;
    background: transparent;
    color: var(--text-faint);
  }

  .x:hover:not(:disabled) {
    color: var(--text);
    background: var(--surface-2);
  }

  .x.danger:hover {
    color: var(--danger);
  }

  .x:disabled {
    opacity: 0.3;
  }

  .up {
    display: flex;
    transform: rotate(180deg);
  }

  .chips {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
  }

  .file-chip {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    padding: 2px 4px 2px 8px;
    font-size: 11.5px;
    color: var(--text-2);
    background: var(--surface);
    border: 1px solid var(--line-strong);
    border-radius: 6px;
  }

  .file-chip button {
    display: flex;
    padding: 2px;
    border: 0;
    border-radius: 4px;
    background: transparent;
    color: var(--text-faint);
  }

  .file-chip button:hover {
    color: var(--danger);
  }

  .foot.split {
    flex-direction: column;
  }

  .foot {
    display: flex;
    gap: 8px;
    padding: 12px 14px;
    border-top: 1px solid var(--line);
  }

  .primary {
    flex: 1;
    min-height: 42px;
    display: flex;
    align-items: center;
    justify-content: center;
    gap: 9px;
    border: 0;
    border-radius: var(--radius-md);
    background: var(--accent);
    color: var(--on-accent);
    font-size: 14px;
    font-weight: 600;
    transition:
      background-color var(--dur-fast),
      opacity var(--dur-fast),
      transform var(--dur-fast);
  }

  .primary:hover:not(:disabled) {
    background: var(--accent-hover);
  }

  .primary:active:not(:disabled) {
    transform: translateY(1px);
  }

  .primary:disabled {
    opacity: 0.45;
    cursor: default;
  }
</style>
