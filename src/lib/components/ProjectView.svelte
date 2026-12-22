<script lang="ts">
  import { SvelteSet } from "svelte/reactivity";
  import { fade, fly } from "svelte/transition";
  import { api, type CommitPlan, type FileChange } from "$lib/api";
  import { i18n, fmt } from "$lib/i18n/index.svelte";
  import { project } from "$lib/stores/project.svelte";
  import { looksSecret } from "$lib/git/checks";
  import { localizeGitError } from "$lib/gitHints";
  import { pickFolder } from "$lib/folders";
  import FileList from "./FileList.svelte";
  import CommitPanel from "./CommitPanel.svelte";
  import Icon from "./Icon.svelte";
  import AdvancedView, { type AdvancedSection } from "./advanced/AdvancedView.svelte";
  import { settings } from "$lib/stores/settings.svelte";
  import { shortcuts } from "$lib/stores/shortcuts.svelte";
  import { draft } from "$lib/stores/commitDraft.svelte";
  import { toasts } from "$lib/stores/toasts.svelte";
  import { tip } from "$lib/tooltip";
  import { ui } from "$lib/stores/ui.svelte";
  import DiffDialog from "./DiffDialog.svelte";
  import ConfirmDialog from "./ConfirmDialog.svelte";
  import ConflictDialog from "./ConflictDialog.svelte";
  import FileHistoryDialog from "./FileHistoryDialog.svelte";
  import type { OperationState } from "$lib/api";

  let historyOf = $state<string | null>(null);
  let op = $state<OperationState>({ kind: null, conflicts: [] });
  let conflictsOpen = $state(false);

  async function loadOp() {
    if (!project.repo?.isRepo) return;
    op = await api.operationState(project.repo.path).catch(() => ({ kind: null, conflicts: [] }) as OperationState);
  }

  $effect(() => {
    void project.status;
    loadOp();
  });

  async function continueOp() {
    const ok = await project.op(i18n.t.hub.opFailed, (p) => api.operationContinue(p), i18n.t.hub.continued);
    if (ok) await loadOp();
  }

  async function abortOp() {
    const ok = await project.op(i18n.t.hub.opFailed, (p) => api.operationAbort(p), i18n.t.hub.aborted);
    if (ok) await loadOp();
  }

  let diffOf = $state<FileChange | null>(null);
  let discardOf = $state<FileChange | null>(null);

  function askDiscard(c: FileChange) {
    if (settings.confirmDangerous) discardOf = c;
    else discard(c);
  }

  async function discard(c: FileChange) {
    diffOf = null;
    const items = [{ path: c.path, untracked: c.kind === "untracked" }];
    // Undoing a rename also brings the old name back, unless a new file took its place.
    if (c.kind === "renamed" && c.origPath && !files.some((f) => f.path === c.origPath)) items.push({ path: c.origPath, untracked: false });
    await project.op(i18n.t.hub.discardFailed, (p) => api.filesDiscard(p, items), fmt(i18n.t.hub.discarded, { path: c.path }));
  }

  async function undoLast() {
    await project.op(i18n.t.hub.undoFailed, (p) => api.commitUndo(p), i18n.t.hub.undone);
  }

  type View = AdvancedSection;
  let view = $state<View>("changes");

  const t = $derived(i18n.t.project);

  const repo = $derived(project.repo!);
  const files = $derived(project.status?.files ?? []);

  // The whole project: pending changes plus every other file, shown as unchanged.
  const entries = $derived.by((): FileChange[] => {
    if (!settings.showUnchanged) return files;
    const changed = new Set(files.map((f) => f.path));
    const rest: FileChange[] = project.allFiles
      .filter((p) => !changed.has(p))
      .map((path) => ({ path, origPath: null, kind: "unchanged", staged: false, unstaged: false, size: null }));
    return [...files, ...rest];
  });
  const branch = $derived(project.status?.branch);
  const origin = $derived(repo.remotes.find((r) => r.name === "origin") ?? repo.remotes[0]);

  const selected = new SvelteSet<string>();
  let known = new Set<string>();
  let busy = $state(false);
  let notice = $state<{ kind: "ok" | "error"; text: string } | null>(null);
  let panel: ReturnType<typeof CommitPanel> | undefined = $state();

  $effect(() => draft.forRepo(repo.path));

  // In "one for all" mode new files start ticked (except secrets). In separate mode the user
  // picks files for each commit, so nothing is ticked for them. Vanished files drop out.
  $effect(() => {
    const paths = new Set(files.map((f) => f.path));
    const autoTick = draft.mode === "single";
    for (const f of files) {
      if (autoTick && !known.has(f.path) && !looksSecret(f.path)) selected.add(f.path);
    }
    for (const p of [...selected]) if (!paths.has(p)) selected.delete(p);
    draft.prune(paths);
    known = paths;
  });

  // Switching to separate commits starts with an empty pick; files already queued are never ticked.
  let lastMode = draft.mode;
  $effect(() => {
    const mode = draft.mode;
    if (mode !== lastMode) {
      lastMode = mode;
      if (mode === "split") selected.clear();
    }
  });
  $effect(() => {
    for (const p of draft.assigned.keys()) selected.delete(p);
  });

  async function commit(plans: CommitPlan[]) {
    busy = true;
    notice = null;
    try {
      const done = await api.repoCommit(repo.path, plans);
      // Success is told once, in a notification (with Undo for a single commit);
      // the banner above the files is kept for errors.
      const text =
        done.length === 1
          ? fmt(i18n.t.commit.doneOne, { message: done[0].message })
          : fmt(i18n.t.commit.doneMany, { n: done.length });
      panel?.reset();
      await project.refresh();
      project.revision++;
      if (done.length === 1) toasts.ok(text, undefined, { label: i18n.t.hub.undoCommit, run: undoLast });
      else toasts.ok(text);
    } catch (e) {
      notice = { kind: "error", text: localizeGitError(String(e)) };
      // Some of several commits may have landed before the failure.
      await project.refresh();
      project.revision++;
    } finally {
      busy = false;
    }
  }

  let described = $state(false);
  const guide = $derived([
    { title: i18n.t.guide.step1, hint: i18n.t.guide.step1Hint, done: selected.size > 0 || draft.queue.length > 0 },
    { title: i18n.t.guide.step2, hint: i18n.t.guide.step2Hint, done: described },
    { title: i18n.t.guide.step3, hint: i18n.t.guide.step3Hint, done: false },
  ]);
  const activeStep = $derived(guide.findIndex((s) => !s.done));

  const keyHint = (id: Parameters<typeof shortcuts.on>[0]) => (shortcuts.map[id] ? ` (${shortcuts.map[id]})` : "");

  $effect(() => {
    const showTab = (v: View) => () => {
      if (!repo.isRepo) return;
      if (v === "branches" && settings.mode !== "advanced") settings.setMode("advanced");
      view = v;
    };
    const off = [
      shortcuts.on("refresh", () => project.refresh()),
      shortcuts.on("tabChanges", showTab("changes")),
      shortcuts.on("tabHistory", showTab("history")),
      shortcuts.on("tabBranches", showTab("branches")),
    ];
    return () => off.forEach((f) => f());
  });

  $effect(() => {
    const want = ui.requestedSection as View | null;
    if (!want) return;
    ui.requestedSection = null;
    if (!repo.isRepo) return;
    if (want !== "changes" && want !== "history" && settings.mode !== "advanced") settings.setMode("advanced");
    view = want;
  });

  async function changeFolder() {
    const path = await pickFolder();
    if (path) await project.open(path);
  }

  function remoteLabel(url: string) {
    return url.replace(/^https?:\/\//, "").replace(/^git@([^:]+):/, "$1/").replace(/\.git$/, "");
  }
</script>

{#snippet repoInfo()}
  <div class="who">
    <div class="name-row">
      <h1>{repo.name}</h1>
      {#if branch?.head}
        <span class="pill mono"><Icon name="branch" size={12} />{branch.head}</span>
      {/if}
      {#if branch?.unborn}
        <span class="pill muted">{t.unborn}</span>
      {/if}
    </div>
    <div class="paths">
      <span class="mono">{repo.path}</span>
      {#if origin}
        <span class="link">{remoteLabel(origin.url)}</span>
      {:else if repo.isRepo}
        <span>{t.noRemote}</span>
      {/if}
    </div>
  </div>
  <button class="ghost" onclick={() => project.refresh()} disabled={!repo.isRepo} use:tip={i18n.t.hub.refreshHint + keyHint("refresh")}>
    <Icon name="sync" />{t.refresh}
  </button>
{/snippet}

{#snippet opBar()}
  {#if op.kind || op.conflicts.length}
    <div class="op-bar" class:done={op.conflicts.length === 0}>
      <Icon name="warning" size={15} />
      <span class="op-text">
        {op.conflicts.length
          ? fmt(i18n.t.hub.conflictsBanner, { kind: op.kind ?? "merge", n: op.conflicts.length })
          : fmt(i18n.t.hub.conflictsDone, { kind: op.kind ?? "merge" })}
      </span>
      {#if op.conflicts.length}
        <button class="btn small primary" onclick={() => (conflictsOpen = true)}>{i18n.t.hub.resolve}</button>
      {:else}
        <button class="btn small primary" onclick={continueOp}>{i18n.t.hub.continueOp}</button>
      {/if}
      <button class="btn small" onclick={abortOp}>{i18n.t.hub.abortOp}</button>
    </div>
  {/if}
{/snippet}

{#snippet noticeBar()}
  {#if notice}
    <div class="notice {notice.kind}" transition:fly={{ y: -6, duration: 200 }}>
      <Icon name={notice.kind === "ok" ? "check" : "warning"} />
      <span>{notice.text}</span>
      <button class="x" aria-label={i18n.t.common.close} onclick={() => (notice = null)}><Icon name="close" size={13} /></button>
    </div>
  {/if}
{/snippet}

{#snippet guideBar()}
  <ol class="guide" aria-label={i18n.t.guide.label}>
    {#if files.length === 0}
      <li class="guide-empty"><Icon name="info" size={15} />{i18n.t.guide.noChanges}</li>
    {:else}
      {#each guide as step, i (i)}
        <li class="step" class:done={step.done} class:current={i === activeStep} aria-current={i === activeStep ? "step" : undefined}>
          <span class="num">{#if step.done}<Icon name="check" size={13} stroke={2.4} />{:else}{i + 1}{/if}</span>
          <span class="step-text">
            <span class="step-title">{step.title}</span>
            <span class="step-hint">{step.hint}</span>
          </span>
        </li>
        {#if i < guide.length - 1}<li class="sep" aria-hidden="true"></li>{/if}
      {/each}
    {/if}
    <li class="guide-x">
      <button aria-label={i18n.t.guide.hide} title={i18n.t.guide.hide} onclick={() => settings.update("showHints", false)}>
        <Icon name="close" size={13} />
      </button>
    </li>
  </ol>
{/snippet}

{#snippet projects()}
  <nav class="side" aria-label={t.recent}>
    <div class="side-title">{t.recent}</div>
    {#each project.recent as p (p.path)}
      <button class="proj" class:active={p.path === repo.path} onclick={() => project.open(p.path)} use:tip={p.path}>
        <span class="dot" class:changed={p.path === repo.path ? files.length > 0 : (p.changes ?? 0) > 0} class:nogit={p.path !== repo.path && p.isRepo === false}></span>
        <span class="proj-name">{p.name}</span>
        {#if p.path === repo.path && files.length > 0}
          <span class="num-badge">{files.length}</span>
        {/if}
      </button>
    {/each}
    <div class="grow"></div>
    <button class="proj" onclick={changeFolder}><Icon name="folder" />{t.openFolder}</button>
    <button class="proj" onclick={() => project.close()} use:tip={i18n.t.hub.homeHint}><Icon name="home" />{i18n.t.hub.home}</button>
  </nav>
{/snippet}

{#snippet work()}
  <div class="work-col">
    {#if settings.mode === "simple" && settings.showHints}{@render guideBar()}{/if}
    {@render opBar()}
    {@render noticeBar()}
    <div class="work">
      <FileList files={entries} {selected} assigned={draft.assigned} onunassign={(p) => draft.removeFile(p)} onopen={(c) => (diffOf = c)} ondiscard={askDiscard} />
      <CommitPanel bind:this={panel} bind:described {files} {selected} {busy} oncommit={commit} />
    </div>
  </div>
{/snippet}

{#if diffOf}
  <DiffDialog change={diffOf} onclose={() => (diffOf = null)} ondiscard={askDiscard} onhistory={(f) => ((diffOf = null), (historyOf = f))} />
{/if}
{#if historyOf}
  <FileHistoryDialog file={historyOf} onclose={() => (historyOf = null)} />
{/if}
{#if conflictsOpen && op.conflicts.length}
  <ConflictDialog files={op.conflicts} kind={op.kind} onclose={() => (conflictsOpen = false)} onchange={() => (project.refresh(), loadOp())} />
{/if}
{#if discardOf}
  {@const c = discardOf}
  <ConfirmDialog
    title={i18n.t.hub.discardTitle}
    text={fmt(c.kind === "untracked" ? i18n.t.hub.discardUntracked : i18n.t.hub.discardText, { path: c.path })}
    confirm={i18n.t.hub.discard}
    danger
    onconfirm={() => discard(c)}
    onclose={() => (discardOf = null)}
  />
{/if}

{#if repo.isRepo}
  <AdvancedView
    bind:section={view}
    simple={settings.mode === "simple"}
    header={repoInfo}
    changes={work}
    side={settings.mode === "simple" ? projects : undefined}
  />
{:else}
<div class="view">
  {@render projects()}

  <main class="main">
    <header class="head">
      {@render repoInfo()}
      <button class="ghost" onclick={changeFolder} title={t.changeFolder + keyHint("openFolder")}>
        <Icon name="folder" />{t.changeFolder}
      </button>
    </header>

    {#if !repo.isRepo}
      {@render noticeBar()}
      <section class="init" in:fade={{ duration: 200 }}>
        <div class="init-icon"><Icon name="branch" size={24} stroke={1.5} /></div>
        {#if repo.parentRepo}
          <h2>{t.parentTitle}</h2>
          <p>{fmt(t.parentHint, { path: repo.parentRepo })}</p>
          <div class="row">
            <button class="primary" onclick={() => project.open(repo.parentRepo!)}>{t.openParent}</button>
            <button class="ghost" onclick={() => project.initRepo()}>{t.initHere}</button>
          </div>
        {:else}
          <h2>{t.notRepoTitle}</h2>
          <p>{t.notRepoHint}</p>
          <button class="primary" onclick={() => project.initRepo()} disabled={project.loading}>{t.initGit}</button>
        {/if}
      </section>
    {/if}
  </main>
</div>
{/if}

<style>
  .op-bar {
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 10px 14px;
    border-radius: var(--radius-md);
    border: 1px solid var(--warning);
    background: color-mix(in srgb, var(--warning) 12%, var(--surface));
  }

  .op-bar.done {
    border-color: var(--success);
    background: var(--success-soft);
  }

  .op-bar :global(svg) {
    color: var(--warning);
    flex: none;
  }

  .op-text {
    flex: 1;
    font-weight: 600;
  }

  .view {
    flex: 1;
    min-width: 0;
    min-height: 0;
    display: flex;
    overflow: hidden;
  }

  .side {
    width: 236px;
    flex: none;
    display: flex;
    flex-direction: column;
    gap: 2px;
    padding: 14px 10px;
    background: var(--bg-sunken);
    border-right: 1px solid var(--line);
    overflow: auto;
  }

  .side-title {
    padding: 4px 10px 8px;
    font-size: 11px;
    font-weight: 600;
    letter-spacing: 0.08em;
    text-transform: uppercase;
    color: var(--text-faint);
  }

  .proj {
    display: flex;
    align-items: center;
    gap: 10px;
    width: 100%;
    padding: 9px 10px;
    border: 0;
    border-radius: 8px;
    background: transparent;
    color: var(--text-2);
    text-align: left;
    transition: background-color var(--dur-fast);
  }

  .proj:hover {
    background: var(--surface-2);
  }

  .proj.active {
    background: var(--selected);
    color: var(--text);
  }

  .proj-name {
    flex: 1;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .dot {
    width: 8px;
    height: 8px;
    flex: none;
    border-radius: 50%;
    background: var(--success);
  }

  /* Uncommitted changes are work in progress, not an error: amber, as on the start screen. */
  .dot.changed {
    background: var(--warning);
  }

  .dot.nogit {
    background: var(--text-faint);
  }

  .grow {
    flex: 1;
  }

  .main {
    flex: 1;
    min-width: 0;
    min-height: 0;
    overflow: hidden;
    display: flex;
    flex-direction: column;
    gap: 16px;
    padding: 20px 22px;
  }

  .head {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 12px;
  }

  .who {
    flex: 1 1 320px;
    min-width: 0;
  }

  .name-row {
    display: flex;
    align-items: center;
    gap: 10px;
  }

  h1 {
    margin: 0;
    font-size: 22px;
    font-weight: 700;
    letter-spacing: -0.01em;
  }

  .pill {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    padding: 3px 9px;
    font-size: 11.5px;
    border-radius: var(--radius-pill);
    color: var(--text-2);
    background: var(--surface-2);
    border: 1px solid var(--line-strong);
  }

  .pill.muted {
    color: var(--text-faint);
  }

  .paths {
    display: flex;
    flex-wrap: wrap;
    gap: 14px;
    margin-top: 6px;
    font-size: 12.5px;
    color: var(--text-muted);
  }

  .link {
    color: var(--accent-text);
  }

  .ghost {
    display: flex;
    align-items: center;
    gap: 8px;
    height: 38px;
    padding: 0 14px;
    border: 1px solid var(--line-strong);
    border-radius: 8px;
    background: var(--surface);
    color: var(--text-2);
    transition: border-color var(--dur-fast);
  }

  .ghost:hover:not(:disabled) {
    border-color: var(--line-focus);
  }

  .ghost:disabled {
    opacity: 0.5;
  }

  .notice {
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 10px 14px;
    border-radius: var(--radius-md);
    border: 1px solid var(--line-strong);
    background: var(--surface);
  }

  .notice.ok :global(svg) {
    color: var(--success);
  }

  .notice.error {
    border-color: var(--danger);
    background: var(--danger-soft);
    color: var(--danger-text);
  }

  .notice span {
    flex: 1;
    user-select: text;
  }

  .x {
    display: flex;
    border: 0;
    background: transparent;
    color: var(--text-faint);
  }

  .init {
    flex: 1;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: 10px;
    text-align: center;
    padding: 40px;
    background: var(--surface);
    border: 1px solid var(--line);
    border-radius: var(--radius-lg);
  }

  .init-icon {
    width: 52px;
    height: 52px;
    display: grid;
    place-items: center;
    border-radius: 14px;
    background: var(--accent-soft);
    color: var(--accent-text);
  }

  .init h2 {
    margin: 6px 0 0;
    font-size: 18px;
  }

  .init p {
    max-width: 460px;
    margin: 0 0 8px;
    color: var(--text-muted);
  }

  .row {
    display: flex;
    gap: 10px;
  }

  .primary {
    padding: 11px 18px;
    border: 0;
    border-radius: var(--radius-md);
    background: var(--accent);
    color: var(--on-accent);
    font-size: 14px;
    font-weight: 600;
  }

  .primary:hover {
    background: var(--accent-hover);
  }

  .guide {
    display: flex;
    align-items: center;
    gap: 10px;
    margin: 0;
    padding: 10px 12px;
    list-style: none;
    background: var(--surface);
    border: 1px solid var(--line);
    border-radius: var(--radius-lg);
  }

  .step {
    display: flex;
    align-items: center;
    gap: 10px;
    min-width: 0;
    flex: 1;
    opacity: 0.55;
    transition: opacity var(--dur-med);
  }

  .step.current,
  .step.done {
    opacity: 1;
  }

  .num {
    width: 24px;
    height: 24px;
    flex: none;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    border-radius: 50%;
    font-family: var(--font-mono);
    font-size: 12px;
    font-weight: 700;
    line-height: 1;
    background: var(--surface-2);
    border: 1px solid var(--line-strong);
    color: var(--text-muted);
    transition:
      background-color var(--dur-med),
      color var(--dur-med);
  }

  .step.current .num {
    background: var(--accent);
    border-color: var(--accent);
    color: var(--on-accent);
  }

  .step.done .num {
    background: var(--success-soft);
    border-color: transparent;
    color: var(--success);
  }

  .step-text {
    display: flex;
    flex-direction: column;
    min-width: 0;
  }

  .step-title {
    font-weight: 600;
  }

  /* Up to two lines, so the hint is readable in a narrow window instead of cut off. */
  .step-hint {
    display: -webkit-box;
    -webkit-line-clamp: 2;
    line-clamp: 2;
    -webkit-box-orient: vertical;
    overflow: hidden;
    font-size: 0.9em;
    line-height: 1.35;
    color: var(--text-faint);
  }

  .sep {
    width: 24px;
    height: 1px;
    flex: none;
    background: var(--line-strong);
  }

  .guide-empty {
    flex: 1;
    display: flex;
    align-items: center;
    gap: 10px;
    color: var(--text-muted);
  }

  .guide-x button {
    display: flex;
    padding: 4px;
    border: 0;
    border-radius: 6px;
    background: transparent;
    color: var(--text-faint);
  }

  .guide-x button:hover {
    color: var(--text);
    background: var(--surface-2);
  }

  .work-col {
    flex: 1;
    min-height: 0;
    display: flex;
    flex-direction: column;
    gap: 12px;
  }

  .work {
    flex: 1;
    min-height: 0;
    display: flex;
    gap: 16px;
  }

  /* Narrow windows stack the panels; the column then scrolls instead of the whole app. */
  @media (max-width: 1020px) {
    .work {
      flex-direction: column;
      overflow: auto;
    }
  }
</style>
