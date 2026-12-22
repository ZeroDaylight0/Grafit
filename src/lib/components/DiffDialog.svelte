<script lang="ts">
  import { onMount, untrack } from "svelte";
  import { fade, scale } from "svelte/transition";
  import { api, type Diff, type FileChange } from "$lib/api";
  import { i18n, fmt } from "$lib/i18n/index.svelte";
  import { project } from "$lib/stores/project.svelte";
  import { settings } from "$lib/stores/settings.svelte";
  import { toasts } from "$lib/stores/toasts.svelte";
  import { diffBody, parseDiff, hunkPatch, hunkStats, linesPatch, type ParsedDiff } from "$lib/git/patch";
  import { tip } from "$lib/tooltip";
  import Icon from "./Icon.svelte";
  import DiffBlock from "./stage/DiffBlock.svelte";
  import DiffLine from "./stage/DiffLine.svelte";
  import CompareView from "./stage/CompareView.svelte";
  import { compareKind } from "$lib/diff/structured";
  import { hunkWords } from "$lib/diff/words";
  import { movedLines } from "$lib/diff/moved";

  let {
    change,
    onclose,
    ondiscard,
    onhistory,
  }: { change: FileChange; onclose: () => void; ondiscard: (c: FileChange) => void; onhistory?: (path: string) => void } = $props();
  const t = $derived(i18n.t.hub);

  // Untracked and deleted files are shown whole; tracked files are split into hunks.
  const byHunk = $derived(change.kind !== "untracked" && change.kind !== "deleted");
  let view = $state<"unstaged" | "staged">("unstaged");
  let diff = $state<Diff | null>(null);
  let parsed = $state<ParsedDiff | null>(null);
  let error = $state<string | null>(null);
  let busy = $state(false);
  /** Changed lines picked for line-level staging, per hunk: "hunk:line". */
  let picked = $state<Set<string>>(new Set());
  let lastPick: { h: number; j: number } | null = null;
  const pickedIn = (h: number) => {
    const r = new Set<number>();
    for (const k of picked) {
      const [a, b] = k.split(":").map(Number);
      if (a === h) r.add(b);
    }
    return r;
  };

  function togglePick(h: number, j: number, range: boolean) {
    if (settings.mode !== "advanced" || !parsed) return;
    const next = new Set(picked);
    const lines = parsed.hunks[h].lines;
    const isChange = (x: number) => lines[x]?.startsWith("+") || lines[x]?.startsWith("-");
    if (range && lastPick && lastPick.h === h) {
      const [a, b] = [Math.min(lastPick.j, j), Math.max(lastPick.j, j)];
      for (let x = a; x <= b; x++) if (isChange(x)) next.add(`${h}:${x}`);
    } else if (isChange(j)) {
      const k = `${h}:${j}`;
      if (next.has(k)) next.delete(k);
      else next.add(k);
    }
    lastPick = { h, j };
    picked = next;
  }

  let ignoreSpace = $state(false);
  const comparable = $derived(compareKind(change.path));
  // Pictures have no useful text diff, so they open compared.
  let comparing = $state(untrack(() => compareKind(change.path) === "image"));

  async function load(full = false) {
    error = null;
    try {
      if (ignoreSpace) {
        diff = await api.diffIgnoringSpace(project.repo!.path, change.path);
        parsed = null;
      } else if (byHunk) {
        const text = await api.fileDiff(project.repo!.path, change.path, view === "staged");
        parsed = parseDiff(text);
        diff = { text, truncated: false, binary: text.includes("\nBinary files ") };
      } else {
        diff = await api.worktreeDiff(project.repo!.path, change.path, change.kind === "untracked", full);
        parsed = null;
      }
    } catch (e) {
      error = String(e);
    }
  }

  onMount(() => load());

  async function hunkAction(index: number, action: "stage" | "unstage" | "discard") {
    if (!parsed) return;
    busy = true;
    try {
      const sel = pickedIn(index);
      const reverse = action !== "stage";
      const patch = sel.size ? linesPatch(parsed, index, sel, reverse) : hunkPatch(parsed, index);
      const path = project.repo!.path;
      if (action === "stage") await api.patchApply(path, patch, true, false);
      else if (action === "unstage") await api.patchApply(path, patch, true, true);
      else await api.patchApply(path, patch, false, true);
      toasts.ok(action === "stage" ? t.hunkStaged : action === "unstage" ? t.hunkUnstaged : t.hunkDiscarded);
      picked = new Set();
      lastPick = null;
      await project.refresh();
      await load();
    } catch (e) {
      toasts.error(t.opFailed, e);
    } finally {
      busy = false;
    }
  }

  const plainLines = $derived(
    diff && !diff.binary && !parsed ? diffBody(diff.text) : [],
  );
  const kind = (l: string) => (l.startsWith("@@") ? "hunk" : l.startsWith("+") ? "add" : l.startsWith("-") ? "del" : "ctx");
  const stats = $derived.by(() => {
    const lines = parsed ? parsed.hunks.flatMap((h) => h.lines) : plainLines;
    return { add: lines.filter((l) => l.startsWith("+")).length, del: lines.filter((l) => l.startsWith("-")).length };
  });

  /** Line numbers for the new side of a hunk, from "@@ -a,b +c,d @@". */
  function numbered(header: string, lines: string[]) {
    const m = header.match(/\+(\d+)/);
    let n = m ? Number(m[1]) : 1;
    return lines.map((l) => {
      if (l.startsWith("-")) return { l, n: "" };
      return { l, n: String(n++) };
    });
  }
</script>

<svelte:window onkeydown={(e) => e.key === "Escape" && onclose()} />

<div class="backdrop" transition:fade={{ duration: 140 }} onpointerdown={(e) => e.target === e.currentTarget && onclose()} role="presentation">
  <div class="dialog diff-dialog" role="dialog" aria-modal="true" aria-label={change.path} transition:scale={{ start: 0.98, duration: 160 }}>
    <div class="head">
      <span class="path mono">{change.path}</span>
      <span class="mono add">+{stats.add}</span>
      <span class="mono del">−{stats.del}</span>
      {#if byHunk && settings.mode === "advanced"}
        <div class="seg" role="tablist">
          <button role="tab" aria-selected={view === "unstaged"} class:on={view === "unstaged"} onclick={() => ((view = "unstaged"), (picked = new Set()), load())}>{t.notStaged}</button>
          <button role="tab" aria-selected={view === "staged"} class:on={view === "staged"} onclick={() => ((view = "staged"), (picked = new Set()), load())}>{t.staged}</button>
        </div>
      {/if}
      {#if onhistory && change.kind !== "untracked"}
        <button class="btn small" onclick={() => onhistory(change.path)} use:tip={t.fileHistoryHint}><Icon name="history" size={12} />{t.fileHistory}</button>
      {/if}
      {#if comparable}
        <button class="btn small" class:primary={comparing} aria-pressed={comparing} onclick={() => (comparing = !comparing)}>{i18n.t.stage.view.compare}</button>
      {/if}
      {#if byHunk}
        <button class="btn small" class:primary={ignoreSpace} aria-pressed={ignoreSpace} use:tip={i18n.t.stage.view.ignoreSpaceHint} onclick={() => ((ignoreSpace = !ignoreSpace), (picked = new Set()), load())}>{i18n.t.stage.view.ignoreSpace}</button>
      {/if}
      <button class="btn small danger" onclick={() => ondiscard(change)}><Icon name="undo" size={12} />{t.discard}</button>
      <button class="btn icon small" aria-label={i18n.t.common.cancel} onclick={onclose}><Icon name="close" size={13} /></button>
    </div>
    <div class="body mono">
      {#if error}
        <div class="error-box">{error}</div>
      {:else if comparing && comparable}
        <CompareView file={change.path} kind={comparable} oldFile={change.origPath ?? undefined} />
      {:else if !diff}
        <span class="spinner"></span>
      {:else if diff.binary}
        <div class="note">{i18n.t.advanced.binary}</div>
      {:else if parsed}
        {#each parsed.hunks as h, i (i + h.header)}
          {@const s = hunkStats(h)}
          {@const sel = pickedIn(i).size}
          {@const words = hunkWords(h.lines)}
          {@const moved = movedLines(h.lines)}
          <div class="hunk">
            <div class="hunk-head">
              <span class="hh">{h.header}</span>
              <span class="hs">+{s.add} −{s.del}</span>
              {#if settings.mode === "advanced"}
                {#if view === "unstaged"}
                  <button class="btn small" disabled={busy} onclick={() => hunkAction(i, "stage")} use:tip={t.stageHunkHint}><Icon name="plus" size={11} />{sel ? fmt(t.stageLines, { n: sel }) : t.stageHunk}</button>
                  <button class="btn small" disabled={busy} onclick={() => hunkAction(i, "discard")} use:tip={t.discardHunkHint}><Icon name="undo" size={11} />{sel ? fmt(t.discardLines, { n: sel }) : t.discardHunk}</button>
                {:else}
                  <button class="btn small" disabled={busy} onclick={() => hunkAction(i, "unstage")}><Icon name="close" size={11} />{sel ? fmt(t.unstageLines, { n: sel }) : t.unstageHunk}</button>
                {/if}
              {/if}
            </div>
            {#each numbered(h.header, h.lines) as row, j (j)}
              {@const pickable = settings.mode === "advanced" && (row.l.startsWith("+") || row.l.startsWith("-"))}
              <div class="ln {kind(row.l)}" class:picked={picked.has(`${i}:${j}`)} class:moved={moved.has(j)}>{#if pickable}<button class="no pick" aria-pressed={picked.has(`${i}:${j}`)} aria-label={t.pickLine} onclick={(e) => togglePick(i, j, e.shiftKey)}>{row.n}</button>{:else}<span class="no">{row.n}</span>{/if}<DiffLine line={row.l} path={change.path} words={words.get(j)} /></div>
            {/each}
          </div>
        {:else}
          <div class="note">{view === "staged" ? t.nothingStaged : t.nothingHere}</div>
        {/each}
      {:else}
        <DiffBlock text={diff.text} path={change.path} />
        {#if diff.truncated}
          <div class="note">{i18n.t.advanced.truncated} <button class="btn small" onclick={() => load(true)}>{i18n.t.advanced.showAnyway}</button></div>
        {/if}
      {/if}
    </div>
    {#if byHunk && settings.mode === "advanced"}
      <p class="foot-note">{t.lineFootNote} {fmt(t.hunkFootNote, {})}</p>
    {/if}
  </div>
</div>

<style>
  .diff-dialog {
    width: min(1040px, 100%);
    height: min(760px, calc(100vh - 80px));
    gap: 10px;
    padding: 14px;
  }

  .head {
    display: flex;
    align-items: center;
    gap: 10px;
    flex-wrap: wrap;
  }

  .path {
    flex: 1;
    min-width: 160px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-weight: 600;
  }

  .add {
    color: var(--diff-add-text);
  }

  .del {
    color: var(--diff-del-text);
  }

  .seg {
    display: flex;
    gap: 2px;
    padding: 2px;
    border-radius: var(--radius-sm);
    background: var(--bg-sunken);
    border: 1px solid var(--line);
  }

  .seg button {
    height: 26px;
    padding: 0 10px;
    border: 0;
    border-radius: 5px;
    background: transparent;
    color: var(--text-muted);
    font-size: 12px;
  }

  .seg button.on {
    background: var(--surface);
    color: var(--text);
  }

  .body {
    flex: 1;
    min-height: 0;
    overflow: auto;
    font-size: 12px;
    line-height: 1.55;
    background: var(--bg-sunken);
    border: 1px solid var(--line);
    border-radius: var(--radius-md);
    padding: 6px 0;
    user-select: text;
  }

  .hunk + .hunk {
    margin-top: 8px;
    border-top: 1px solid var(--line);
  }

  .hunk-head {
    position: sticky;
    top: -6px;
    z-index: 1;
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 6px 12px;
    background: var(--surface);
    border-bottom: 1px solid var(--line);
    font-family: var(--font-sans);
  }

  .hh {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    color: var(--accent-text);
    font-family: var(--font-mono);
    font-size: 11.5px;
  }

  .hs {
    font-family: var(--font-mono);
    font-size: 11px;
    color: var(--text-faint);
  }

  .ln {
    padding: 0 12px 0 0;
    white-space: pre;
    /* Lines off screen are not laid out, so very long files stay smooth. */
    content-visibility: auto;
    contain-intrinsic-size: auto 19px;
  }

  .no {
    display: inline-block;
    width: 44px;
    padding-right: 10px;
    text-align: right;
    color: var(--text-faint);
    user-select: none;
  }

  .ln.add {
    background: var(--diff-add-bg);
    color: var(--diff-add-text);
  }

  .ln.del {
    background: var(--diff-del-bg);
    color: var(--diff-del-text);
  }

  .no.pick {
    height: auto;
    border: 0;
    background: transparent;
    font: inherit;
    cursor: pointer;
    position: relative;
  }

  .no.pick:hover {
    color: var(--text);
    background: color-mix(in srgb, var(--accent) 16%, transparent);
  }

  .ln.moved {
    background: color-mix(in srgb, var(--accent) 14%, transparent);
    color: var(--text-2);
  }

  .ln.picked {
    box-shadow: inset 3px 0 0 var(--accent);
  }

  .ln.picked .no.pick {
    color: var(--accent-text);
    background: color-mix(in srgb, var(--accent) 22%, transparent);
  }

  .ln.hunk {
    color: var(--accent-text);
    padding-top: 6px;
    padding-left: 12px;
  }

  .note {
    padding: 12px;
    color: var(--text-muted);
    font-family: var(--font-sans);
  }

  .foot-note {
    margin: 0;
    font-size: 11.5px;
    color: var(--text-faint);
  }
</style>
