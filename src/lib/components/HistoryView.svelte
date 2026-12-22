<script lang="ts">
  import { api, type Commit, type CommitFile, type Diff } from "$lib/api";
  import { i18n, fmt } from "$lib/i18n/index.svelte";
  import { layoutGraph } from "$lib/git/graph";
  import { project } from "$lib/stores/project.svelte";
  import { settings } from "$lib/stores/settings.svelte";
  import { toasts } from "$lib/stores/toasts.svelte";
  import { openExternal } from "$lib/folders";
  import type { ResetMode } from "$lib/api";
  import { untrack } from "svelte";
  import Icon from "./Icon.svelte";
  import VirtualRows from "./VirtualRows.svelte";
  import ConfirmDialog from "./ConfirmDialog.svelte";
  import RebaseDialog from "./RebaseDialog.svelte";
  import DiffBlock from "./stage/DiffBlock.svelte";
  import CompareView from "./stage/CompareView.svelte";
  import { compareKind } from "$lib/diff/structured";
  import { safety } from "$lib/stores/safety.svelte";
  import { tip } from "$lib/tooltip";
  import type { ReflogEntry } from "$lib/api";
  import { timeAgo } from "$lib/time";

  /** Splits a subject into text and ticket numbers (SHOP-142) when ticket links are set up. */
  function ticketParts(subject: string): { text: string; id?: string }[] {
    if (!settings.ticketUrl) return [{ text: subject }];
    const out: { text: string; id?: string }[] = [];
    let last = 0;
    for (const m of subject.matchAll(/\b[A-Z][A-Z0-9]{1,9}-\d+\b/g)) {
      if (m.index! > last) out.push({ text: subject.slice(last, m.index) });
      out.push({ text: m[0], id: m[0] });
      last = m.index! + m[0].length;
    }
    if (last < subject.length) out.push({ text: subject.slice(last) });
    return out;
  }

  function openTicket(e: Event, id: string) {
    e.stopPropagation();
    openExternal(settings.ticketUrl.replace("{id}", encodeURIComponent(id)));
  }

  let rebaseOpen = $state(false);
  let showReflog = $state(false);
  let reflog = $state<ReflogEntry[]>([]);

  async function toggleReflog() {
    showReflog = !showReflog;
    if (showReflog) reflog = await api.repoReflog(project.repo!.path).catch(() => []);
  }

  async function restore(e: ReflogEntry) {
    const name = `restored-${e.oid.slice(0, 7)}`;
    await project.op(h.opFailed, (p) => api.branchCreate(p, name, false, e.oid), fmt(h.restored, { name }));
  }

  const h = $derived(i18n.t.hub);
  let menu = $state<{ c: Commit; x: number; y: number } | null>(null);
  let ask = $state<{ title: string; text: string; confirm: string; run: () => void } | null>(null);
  let naming = $state<{ c: Commit; kind: "tag" | "branch" } | null>(null);
  let newName = $state("");

  function openMenu(e: MouseEvent, c: Commit) {
    e.preventDefault();
    const x = Math.min(e.clientX, window.innerWidth - 240);
    const y = Math.min(e.clientY, window.innerHeight - 340);
    menu = { c, x, y };
  }

  function guard(title: string, text: string, confirm: string, run: () => void) {
    if (settings.confirmDangerous) ask = { title, text, confirm, run };
    else run();
  }

  const short = (c: Commit) => c.oid.slice(0, 7);
  // History lists every branch, so the newest commit is not necessarily HEAD.
  const isHead = (c: Commit) => {
    const head = project.status?.branch.oid ?? "";
    return head.length > 0 && c.oid.startsWith(head);
  };

  async function act(kind: string, c: Commit, mode?: ResetMode) {
    menu = null;
    const path = project.repo!.path;
    switch (kind) {
      case "copy":
        try {
          await navigator.clipboard.writeText(c.oid);
          toasts.ok(fmt(h.copiedSha, { sha: short(c) }));
        } catch (e) {
          toasts.error(h.opFailed, e);
        }
        break;
      case "web": {
        const r = await api.hostingRepo(path).catch(() => null);
        if (r) openExternal(`${r.webUrl}/commit/${c.oid}`);
        break;
      }
      case "cherry":
        await project.op(h.opFailed, (p) => api.commitCherryPick(p, c.oid), fmt(h.cherryDone, { sha: short(c) }));
        break;
      case "revert":
        guard(h.revertTitle, fmt(h.revertText, { subject: c.subject }), h.revert, () =>
          project.op(h.opFailed, (p) => api.commitRevert(p, c.oid), fmt(h.revertDone, { sha: short(c) })),
        );
        break;
      case "reset": {
        const run = () => project.op(h.opFailed, (p) => api.repoReset(p, c.oid, mode!), fmt(h.resetDone, { sha: short(c) }));
        // Safe operations show what is at stake; without them, the plain question.
        if (settings.safeOps) {
          if (await safety.allow(path, { kind: "reset", target: c.oid, mode: mode! })) await run();
        } else guard(h.resetTitle, fmt(mode === "hard" ? h.resetHardText : h.resetText, { sha: short(c) }), h.reset, run);
        break;
      }
      case "undo":
        await project.op(h.undoFailed, (p) => api.commitUndo(p), h.undone);
        break;
      case "tag":
      case "branch":
        naming = { c, kind };
        newName = "";
        break;
    }
    void path;
  }

  async function createNamed(e: Event) {
    e.preventDefault();
    if (!naming || !newName.trim()) return;
    const { c, kind } = naming;
    const name = newName.trim();
    naming = null;
    if (kind === "tag") await project.op(h.tagFailed, (p) => api.tagCreate(p, name, c.oid), fmt(h.tagCreated, { name }));
    else await project.op(h.opFailed, (p) => api.branchCreate(p, name, true, c.oid), fmt(h.branchCreated, { name }));
  }

  const t = $derived(i18n.t.advanced);
  const LANE = 16;
  const ROW = 34;
  const palette = ["var(--accent-text)", "var(--danger)", "var(--success)", "var(--warning)", "var(--accent)"];
  const colorOf = (i: number) => palette[i % palette.length];

  let commits = $state<Commit[]>([]);
  let selected = $state<Commit | null>(null);
  let files = $state<CommitFile[]>([]);
  let file = $state<string | null>(null);
  let diff = $state<Diff | null>(null);
  let error = $state<string | null>(null);

  // Search over the loaded history: message, author, e-mail, commit id or branch/tag name.
  let query = $state("");
  const q = $derived(query.trim().toLowerCase());
  const matches = (c: Commit) =>
    c.subject.toLowerCase().includes(q) ||
    c.author.toLowerCase().includes(q) ||
    c.email.toLowerCase().includes(q) ||
    c.oid.startsWith(q) ||
    c.refs.some((r) => r.toLowerCase().includes(q));
  const graphRows = $derived(layoutGraph(commits));
  // While searching, the found commits are not neighbours, so the graph lines would lie:
  // they are shown as a plain list with a dot each.
  const rows = $derived(
    q ? commits.filter(matches).map((commit) => ({ commit, column: 0, color: 0, segments: [], width: 1 })) : graphRows,
  );
  // A reduce, not Math.max(...rows): spreading 100 000 arguments overflows the stack.
  const graphWidth = $derived(Math.min(8, rows.reduce((m, r) => Math.max(m, r.width), 1)) * LANE + 12);

  /** History loads in pages as the list scrolls, so a million commits open instantly. */
  const PAGE = 1000;
  let wanted = PAGE;
  let exhausted = $state(false);
  let loadingMore = false;

  // Reload history whenever the repository or its status changes (new commits, branch switch).
  $effect(() => {
    const path = project.repo?.path;
    void project.status;
    void project.revision;
    if (!path) return;
    const n = untrack(() => Math.max(PAGE, Math.ceil(commits.length / PAGE) * PAGE));
    wanted = n;
    api.repoLog(path, n, 0).then(
      (list) => {
        // Another repository was opened while this one was read.
        if (project.repo?.path !== path) return;
        error = null;
        commits = list;
        exhausted = list.length < n;
        if (selected && !list.some((c) => c.oid === selected!.oid)) selected = null;
      },
      (e) => project.repo?.path === path && (error = String(e)),
    );
  });

  function loadMore(force = false) {
    const path = project.repo?.path;
    if (!path || exhausted || loadingMore || commits.length < wanted) return;
    // A search filters what is loaded; the next page comes on request (searchMore).
    if (q && !force) return;
    loadingMore = true;
    const skip = commits.length;
    api
      .repoLog(path, PAGE, skip)
      .then((list) => {
        if (project.repo?.path !== path || commits.length !== skip) return;
        commits = [...commits, ...list];
        wanted = commits.length;
        exhausted = list.length < PAGE;
      })
      .catch(() => (exhausted = true))
      .finally(() => (loadingMore = false));
  }

  async function pick(c: Commit) {
    selected = c;
    file = null;
    diff = null;
    files = [];
    try {
      const list = await api.commitFiles(project.repo!.path, c.oid);
      // A slower answer for a commit the user already left must not replace this one.
      if (selected?.oid !== c.oid) return;
      files = list;
      if (files[0]) await openFile(files[0].path);
    } catch (e) {
      if (selected?.oid === c.oid) toasts.error(h.opFailed, e);
    }
  }

  let ignoreSpace = $state(false);
  let comparing = $state(false);
  const kind = $derived(file ? compareKind(file) : null);

  async function openFile(path: string, full = false) {
    // Pictures have no useful text diff, so they open compared.
    if (path !== file) comparing = compareKind(path) === "image";
    file = path;
    const oid = selected!.oid;
    try {
      const d = ignoreSpace
        ? await api.diffIgnoringSpace(project.repo!.path, path, oid)
        : await api.commitDiff(project.repo!.path, oid, path, full);
      if (file === path && selected?.oid === oid) diff = d;
    } catch (e) {
      if (file === path) toasts.error(h.opFailed, e);
    }
  }

  const rtf = $derived(new Intl.RelativeTimeFormat(i18n.locale, { numeric: "auto" }));
  function ago(time: number) {
    const s = time - Date.now() / 1000;
    const abs = Math.abs(s);
    if (abs < 3600) return rtf.format(Math.round(s / 60), "minute");
    if (abs < 86400) return rtf.format(Math.round(s / 3600), "hour");
    if (abs < 86400 * 30) return rtf.format(Math.round(s / 86400), "day");
    return new Date(time * 1000).toLocaleDateString(i18n.locale);
  }

  function refClass(ref: string) {
    if (ref.startsWith("tag: ")) return "tag";
    if (ref.includes("/")) return ref.startsWith("origin/") ? "remote" : "local";
    return "local";
  }
</script>

<svelte:window onkeydown={(e) => e.key === "Escape" && menu && (e.stopPropagation(), (menu = null))} />

{#if menu}
  {@const c = menu.c}
  <div class="catcher" role="presentation" onpointerdown={() => (menu = null)} oncontextmenu={(e) => (e.preventDefault(), (menu = null))}></div>
  <div class="menu" role="menu" style:left="{menu.x}px" style:top="{menu.y}px">
    <button role="menuitem" onclick={() => act("copy", c)}><Icon name="copy" size={14} />{h.copySha}</button>
    {#if project.repo?.remotes.length}<button role="menuitem" onclick={() => act("web", c)}><Icon name="external" size={14} />{h.openCommitWeb}</button>{/if}
    <hr />
    <button role="menuitem" onclick={() => act("branch", c)}><Icon name="branch" size={14} />{h.branchHere}</button>
    <button role="menuitem" onclick={() => act("tag", c)}><Icon name="tag" size={14} />{h.tagHere}</button>
    <hr />
    <button role="menuitem" onclick={() => act("cherry", c)}><Icon name="check" size={14} />{h.cherryPick}</button>
    <button role="menuitem" onclick={() => act("revert", c)}><Icon name="undo" size={14} />{h.revert}</button>
    {#if isHead(c)}<button role="menuitem" onclick={() => act("undo", c)}><Icon name="undo" size={14} />{h.undoCommit}</button>{/if}
    <hr />
    <button role="menuitem" onclick={() => act("reset", c, "soft")}>{h.resetSoft}</button>
    <button role="menuitem" onclick={() => act("reset", c, "mixed")}>{h.resetMixed}</button>
    <button role="menuitem" class="danger" onclick={() => act("reset", c, "hard")}>{h.resetHard}</button>
  </div>
{/if}
{#if ask}
  {@const a = ask}
  <ConfirmDialog title={a.title} text={a.text} confirm={a.confirm} danger onconfirm={a.run} onclose={() => (ask = null)} />
{/if}
{#if naming}
  <div class="backdrop" role="presentation" onpointerdown={(e) => e.target === e.currentTarget && (naming = null)}>
    <form class="dialog name-dialog" onsubmit={createNamed}>
      <h2>{naming.kind === "tag" ? h.tagHere : h.branchHere}</h2>
      <p class="muted mono">{naming.c.oid.slice(0, 7)} · {naming.c.subject}</p>
      <!-- svelte-ignore a11y_autofocus -->
      <input class="input mono" bind:value={newName} autofocus placeholder={naming.kind === "tag" ? "v1.0.0" : "feature/name"} />
      <div class="dialog-actions">
        <button type="button" class="btn" onclick={() => (naming = null)}>{i18n.t.common.cancel}</button>
        <button class="btn primary" disabled={!newName.trim()}>{h.create}</button>
      </div>
    </form>
  </div>
{/if}

{#if rebaseOpen}<RebaseDialog onclose={() => (rebaseOpen = false)} />{/if}

<div class="history-wrap">
<div class="hbar">
  {#if !showReflog}
    <label class="hsearch">
      <Icon name="search" size={13} />
      <span class="sr-only">{h.historySearch}</span>
      <input type="search" placeholder={h.historySearch} bind:value={query} onkeydown={(e) => e.key === "Escape" && query && (e.preventDefault(), e.stopPropagation(), (query = ""))} />
      {#if q}<span class="hcount">{rows.length}{exhausted ? "" : "+"}</span>{/if}
    </label>
    <span class="grow"></span>
  {/if}
  {#if settings.mode === "advanced"}
    <button class="btn small" onclick={() => (rebaseOpen = true)} title={h.rbTitle}><Icon name="branch" size={12} />{h.rbOpen}</button>
  {/if}
  <button class="btn small" class:on={showReflog} onclick={toggleReflog} title={h.reflogHint}><Icon name="undo" size={12} />{h.reflog}</button>
</div>
{#if showReflog}
  <section class="reflog">
    <p class="rl-hint">{h.reflogHint}</p>
    {#each reflog as e (e.selector)}
      <div class="rl">
        <span class="mono sel">{e.selector}</span>
        <span class="act">{e.action}</span>
        <span class="mono oid">{e.oid.slice(0, 7)}</span>
        <span class="when">{timeAgo(e.time)}</span>
        <button class="btn small" onclick={() => restore(e)}>{h.restoreBranch}</button>
      </div>
    {/each}
  </section>
{:else}
<div class="history">
  <section class="list" aria-label={t.history}>
    {#if error}
      <div class="empty error">{error}</div>
    {:else if commits.length === 0}
      <div class="empty">{t.noCommits}</div>
    {:else if q && rows.length === 0}
      <div class="empty">
        {exhausted ? h.historyNoMatch : fmt(h.historyNoMatchLoaded, { n: commits.length })}
        {#if !exhausted}<button class="btn small more" onclick={() => loadMore(true)}>{h.historyLoadMore}</button>{/if}
      </div>
    {:else}
      <VirtualRows class="commits" items={rows} key={(row) => row.commit.oid} estimate={ROW} onnearend={loadMore} label={t.history}>
        {#snippet row(row)}
        <button class="commit" class:active={selected?.oid === row.commit.oid} onclick={() => pick(row.commit)} oncontextmenu={(e) => openMenu(e, row.commit)}>
          <svg width={graphWidth} height={ROW} aria-hidden="true">
            {#each row.segments as s, i (i)}
              <path
                d={s.x1 === s.x2
                  ? `M ${s.x1 * LANE + 12} ${s.y1 * ROW} L ${s.x2 * LANE + 12} ${s.y2 * ROW}`
                  : `M ${s.x1 * LANE + 12} ${s.y1 * ROW} C ${s.x1 * LANE + 12} ${((s.y1 + s.y2) / 2) * ROW}, ${s.x2 * LANE + 12} ${((s.y1 + s.y2) / 2) * ROW}, ${s.x2 * LANE + 12} ${s.y2 * ROW}`}
                stroke={colorOf(s.color)}
                stroke-width="2"
                stroke-linecap="round"
                fill="none"
              />
            {/each}
            <circle
              cx={row.column * LANE + 12}
              cy={ROW / 2}
              r={row.commit.parents.length > 1 ? 4 : 4.5}
              fill={row.commit.parents.length > 1 ? "var(--bg)" : colorOf(row.color)}
              stroke={colorOf(row.color)}
              stroke-width="2"
            />
          </svg>
          <span class="subject">
            <!-- One label and a "+N" for the rest keeps room for the message; all names are in the tooltip. -->
            {#each row.commit.refs.slice(0, 1) as ref (ref)}
              <span class="ref {refClass(ref)}" title={ref.replace("tag: ", "")}>{ref.replace("tag: ", "")}</span>
            {/each}
            {#if row.commit.refs.length > 1}
              <span class="ref more" title={row.commit.refs.slice(1).join(", ")}>+{row.commit.refs.length - 1}</span>
            {/if}
            <span class="subj-text">{#each ticketParts(row.commit.subject) as part, k (k)}{#if part.id}<span class="ticket-link" role="link" tabindex="-1" onclick={(e) => openTicket(e, part.id!)} onkeydown={() => {}}>{part.text}</span>{:else}{part.text}{/if}{/each}</span>
          </span>
          <span class="who">{row.commit.author}</span>
          <span class="mono when">{ago(row.commit.time)}</span>
          <span class="mono oid">{row.commit.oid.slice(0, 7)}</span>
        </button>
        {/snippet}
      </VirtualRows>
      {#if q && !exhausted}
        <button class="btn small more-bar" onclick={() => loadMore(true)}>{fmt(h.historySearchedIn, { n: commits.length })} · {h.historyLoadMore}</button>
      {/if}
    {/if}
  </section>

  <section class="detail" aria-label={t.changes}>
    {#if !selected}
      <div class="empty">{t.pickCommit}</div>
    {:else}
      <header class="detail-head">
        <div class="detail-title-row">
          <div class="detail-title">{selected.subject}</div>
          <button class="btn small icon" aria-label={h.commitActions} title={h.commitActions} onclick={(e) => openMenu(e, selected!)}><Icon name="more" size={14} /></button>
        </div>
        <div class="detail-meta">
          <span class="mono">{selected.oid.slice(0, 7)}</span>
          <span>{selected.author}</span>
          <span>{new Date(selected.time * 1000).toLocaleString(i18n.locale)}</span>
          <span>{fmt(t.filesChanged, { n: files.length })}</span>
        </div>
      </header>
      <div class="files">
        {#each files as f (f.path)}
          <button class="file mono" class:on={file === f.path} onclick={() => openFile(f.path)} title={f.path}>
            <span class="st st-{f.status}">{f.status}</span>
            <span class="fname">{f.path}</span>
            {#if f.additions !== null}
              <span class="plus">+{f.additions}</span><span class="minus">−{f.deletions}</span>
            {/if}
          </button>
        {/each}
      </div>
      {#if file}
        <div class="diff-tools">
          {#if kind}
            <button class="btn small" class:primary={comparing} aria-pressed={comparing} onclick={() => (comparing = !comparing)}>{i18n.t.stage.view.compare}</button>
          {/if}
          <button class="btn small" class:primary={ignoreSpace} aria-pressed={ignoreSpace} use:tip={i18n.t.stage.view.ignoreSpaceHint} onclick={() => ((ignoreSpace = !ignoreSpace), openFile(file!))}>{i18n.t.stage.view.ignoreSpace}</button>
        </div>
      {/if}
      <div class="diff mono">
        {#if comparing && kind && file}
          <CompareView {file} {kind} oid={selected.oid} />
        {:else if diff?.binary}
          <div class="empty">{t.binary}</div>
        {:else if diff && file}
          <DiffBlock text={diff.text} path={file} />
          {#if diff.truncated}
            <div class="truncated">
              {t.truncated}
              <button onclick={() => file && openFile(file, true)}>{t.showAnyway}</button>
            </div>
          {/if}
        {/if}
      </div>
    {/if}
  </section>
</div>
{/if}
</div>

<style>
  .ticket-link {
    color: var(--accent-text);
    text-decoration: underline;
    text-decoration-style: dotted;
    cursor: pointer;
  }

  .history-wrap {
    flex: 1;
    min-height: 0;
    display: flex;
    flex-direction: column;
    gap: 8px;
  }

  .hbar {
    display: flex;
    gap: 8px;
    justify-content: flex-end;
  }

  .hsearch {
    display: flex;
    align-items: center;
    gap: 6px;
    width: min(320px, 45%);
    height: 28px;
    padding: 0 10px;
    border: 1px solid var(--line);
    border-radius: var(--radius-sm);
    background: var(--surface);
    color: var(--text-faint);
  }

  .hsearch:focus-within {
    border-color: var(--accent);
  }

  .hsearch input {
    flex: 1;
    min-width: 0;
    height: 100%;
    padding: 0;
    border: 0;
    outline: 0;
    background: transparent;
    color: var(--text);
    font-size: 12.5px;
  }

  .more {
    margin-top: 10px;
  }

  .more-bar {
    flex: none;
    margin: 6px auto;
  }

  .hcount {
    font-size: 11.5px;
    font-variant-numeric: tabular-nums;
  }

  .hbar .grow {
    flex: 1;
  }

  .hbar .on {
    border-color: var(--accent);
    color: var(--accent-text);
  }

  .reflog {
    flex: 1;
    min-height: 0;
    overflow: auto;
    border: 1px solid var(--line);
    border-radius: var(--radius-lg);
    background: var(--surface);
  }

  .rl-hint {
    margin: 0;
    padding: 12px 14px;
    color: var(--text-muted);
    border-bottom: 1px solid var(--line);
  }

  .rl {
    display: grid;
    grid-template-columns: 90px minmax(0, 1fr) 70px 120px auto;
    align-items: center;
    gap: 12px;
    padding: 8px 14px;
    border-bottom: 1px solid var(--line);
  }

  .rl .sel,
  .rl .oid,
  .rl .when {
    color: var(--text-faint);
    font-size: 12px;
  }

  .rl .act {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .catcher {
    position: fixed;
    inset: 0;
    z-index: 599;
  }

  .detail-title-row {
    display: flex;
    align-items: flex-start;
    gap: 8px;
  }

  .detail-title-row .detail-title {
    flex: 1;
    min-width: 0;
  }

  .name-dialog {
    width: min(420px, 100%);
  }

  .history {
    flex: 1;
    min-height: 0;
    display: flex;
    gap: 16px;
  }

  .list,
  .detail {
    min-width: 0;
    background: var(--surface);
    border: 1px solid var(--line);
    border-radius: var(--radius-lg);
    overflow: auto;
  }

  .list {
    flex: 1 1 50%;
    display: flex;
    flex-direction: column;
    overflow: hidden;
  }

  .list > :global(.vr) {
    flex: 1;
    padding: 6px 0;
  }

  .detail {
    flex: 1 1 50%;
    display: flex;
    flex-direction: column;
  }

  .commit {
    width: 100%;
    height: 34px;
    display: grid;
    /* Fixed widths for author, time and hash, so they form straight columns. */
    grid-template-columns: auto minmax(0, 1fr) 52px 104px 56px;
    align-items: center;
    gap: 10px;
    padding: 0 12px 0 4px;
    border: 0;
    background: transparent;
    color: var(--text-2);
    text-align: left;
  }

  .commit:hover {
    background: var(--surface-2);
  }

  .commit.active {
    background: var(--selected);
    color: var(--text);
  }

  /* Branch labels shrink first, so the commit message always stays readable. */
  .subject {
    display: flex;
    align-items: center;
    min-width: 0;
    overflow: hidden;
    white-space: nowrap;
  }

  .subj-text {
    flex: 1 1 0;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .ref {
    display: inline-block;
    flex: 0 0 auto;
    min-width: 0;
    max-width: min(130px, 40%);
    overflow: hidden;
    text-overflow: ellipsis;
    margin-right: 6px;
    padding: 0 6px;
    font-family: var(--font-mono);
    font-size: 10.5px;
    line-height: 17px;
    border-radius: 5px;
    /* overflow: hidden moves an inline-block's baseline to its bottom edge, so align by the middle. */
    vertical-align: middle;
  }

  .ref.local {
    background: var(--accent-soft);
    color: var(--accent-text);
  }

  .ref.remote {
    border: 1px solid var(--line-strong);
    color: var(--text-muted);
  }

  .ref.more {
    flex: none;
    min-width: 0;
    color: var(--text-faint);
    border: 1px dashed var(--line-strong);
  }

  .ref.tag {
    background: var(--success-soft);
    color: var(--success);
  }

  .who {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .when {
    text-align: right;
  }

  .who,
  .when,
  .oid {
    font-size: 11.5px;
    color: var(--text-faint);
    white-space: nowrap;
  }

  .detail-head {
    padding: 14px 16px 10px;
    border-bottom: 1px solid var(--line);
  }

  .detail-title {
    font-size: 14px;
    font-weight: 600;
    user-select: text;
  }

  .detail-meta {
    display: flex;
    flex-wrap: wrap;
    gap: 14px;
    margin-top: 6px;
    font-size: 12px;
    color: var(--text-muted);
  }

  .files {
    display: flex;
    flex-direction: column;
    padding: 6px;
    border-bottom: 1px solid var(--line);
    max-height: 180px;
    overflow: auto;
  }

  .file {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 5px 8px;
    border: 0;
    border-radius: 6px;
    background: transparent;
    color: var(--text-2);
    font-size: 12px;
    text-align: left;
  }

  .file:hover {
    background: var(--surface-2);
  }

  .file.on {
    background: var(--selected);
    color: var(--text);
  }

  .fname {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .st {
    width: 14px;
    font-weight: 600;
  }

  .st-A {
    color: var(--success);
  }

  .st-M,
  .st-R {
    color: var(--warning);
  }

  .st-D {
    color: var(--danger);
  }

  .plus {
    color: var(--success);
  }

  .minus {
    color: var(--danger);
  }

  .diff {
    flex: 1;
    display: flex;
    flex-direction: column;
    overflow: auto;
    padding: 8px 0;
    font-size: 12px;
    line-height: 20px;
    background: var(--bg-sunken);
    user-select: text;
  }

  .diff-tools {
    display: flex;
    justify-content: flex-end;
    gap: 6px;
    padding: 6px 10px;
    border-top: 1px solid var(--line);
  }

  .truncated {
    margin: 10px 14px;
    padding: 10px 12px;
    border: 1px dashed var(--line-strong);
    border-radius: 8px;
    font-family: var(--font-sans);
    color: var(--text-muted);
  }

  .truncated button {
    margin-left: 8px;
    border: 0;
    background: transparent;
    color: var(--accent-text);
    text-decoration: underline;
  }

  .empty {
    display: grid;
    place-items: center;
    height: 100%;
    min-height: 160px;
    padding: 20px;
    color: var(--text-faint);
    font-family: var(--font-sans);
  }

  .error {
    color: var(--danger-text);
  }
</style>
