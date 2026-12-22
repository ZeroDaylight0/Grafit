<script lang="ts">
  import { onMount } from "svelte";
  import { api, type Diff, type ToolRequest, type MergeFiles } from "$lib/api";
  import { i18n, fmt } from "$lib/i18n/index.svelte";
  import { diffBody, parseConflicts, resolveConflicts, type Choice, type ConflictPart } from "$lib/git/patch";
  import Icon from "./Icon.svelte";

  let { request }: { request: ToolRequest } = $props();
  const t = $derived(i18n.t.hub);

  // ---- diff ----
  let diff = $state<Diff | null>(null);
  let split = $state(true);
  let error = $state<string | null>(null);

  interface Row {
    kind: "ctx" | "change" | "hunk";
    left?: { n: number; text: string; del?: boolean };
    right?: { n: number; text: string; add?: boolean };
    text?: string;
  }

  /** Pairs removed and added lines of a unified diff into side-by-side rows. */
  function rows(text: string): Row[] {
    const out: Row[] = [];
    let ln = 0;
    let rn = 0;
    let dels: { n: number; text: string }[] = [];
    let adds: { n: number; text: string }[] = [];
    const flush = () => {
      for (let i = 0; i < Math.max(dels.length, adds.length); i++) {
        const l = dels[i];
        const r = adds[i];
        out.push({ kind: "change", left: l && { ...l, del: true }, right: r && { ...r, add: true } });
      }
      dels = [];
      adds = [];
    };
    for (const line of diffBody(text)) {
      const h = /^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@(.*)$/.exec(line);
      if (h) {
        flush();
        ln = Number(h[1]);
        rn = Number(h[2]);
        out.push({ kind: "hunk", text: line });
      } else if (line.startsWith("-")) dels.push({ n: ln++, text: line.slice(1) });
      else if (line.startsWith("+")) adds.push({ n: rn++, text: line.slice(1) });
      else if (line.startsWith(" ")) {
        flush();
        out.push({ kind: "ctx", left: { n: ln++, text: line.slice(1) }, right: { n: rn++, text: line.slice(1) } });
      }
    }
    flush();
    return out;
  }

  const diffRows = $derived(diff ? rows(diff.text) : []);
  const stats = $derived({
    add: diffRows.filter((r) => r.right?.add).length,
    del: diffRows.filter((r) => r.left?.del).length,
  });

  // ---- merge ----
  let files = $state<MergeFiles | null>(null);
  let parts = $state<ConflictPart[]>([]);
  let choices = $state<Choice[]>([]);
  let custom = $state<string[]>([]);
  let saving = $state(false);
  const conflicts = $derived(parts.filter((p) => p.kind === "conflict") as Extract<ConflictPart, { kind: "conflict" }>[]);
  const result = $derived(resolveConflicts(parts, choices, custom));
  const allChosen = $derived(choices.every(Boolean));

  onMount(async () => {
    try {
      if (request.kind === "diff") diff = await api.toolDiff();
      else {
        files = await api.toolMergeFiles();
        parts = parseConflicts(files.merged);
        const n = parts.filter((p) => p.kind === "conflict").length;
        choices = Array(n).fill(undefined);
        custom = parts.flatMap((p) => (p.kind === "conflict" ? [[p.oursEmpty ? [] : p.ours, p.theirsEmpty ? [] : p.theirs].flat().join("\n")] : []));
      }
    } catch (e) {
      error = String(e);
    }
  });

  async function save(text = result) {
    saving = true;
    try {
      await api.toolMergeSave(text);
    } catch (e) {
      error = String(e);
      saving = false;
    }
  }

  const name = (p: string) => p.split(/[\\/]/).pop() ?? p;
  const title = $derived(request.kind === "diff" ? fmt(t.toolDiffTitle, { a: name(request.local), b: name(request.remote) }) : fmt(t.toolMergeTitle, { file: files?.name ?? name(request.merged) }));
</script>

<svelte:window onkeydown={(e) => e.key === "Escape" && api.toolClose()} />

<div class="tool">
  <header class="bar">
    <Icon name={request.kind === "diff" ? "file" : "branch"} size={15} />
    <h1>{title}</h1>
    {#if request.kind === "diff" && diff}
      <span class="plus">+{stats.add}</span><span class="minus">−{stats.del}</span>
      <span class="grow"></span>
      <div class="seg" role="group" aria-label={t.toolLayout}>
        <button class:on={split} aria-pressed={split} onclick={() => (split = true)}>{t.toolSplit}</button>
        <button class:on={!split} aria-pressed={!split} onclick={() => (split = false)}>{t.toolUnified}</button>
      </div>
      <button class="btn small" onclick={() => api.toolClose()}>{t.toolDone}</button>
    {:else if request.kind === "merge"}
      <span class="grow"></span>
      <button class="btn small" disabled={saving} onclick={() => api.toolClose()}>{t.toolLeaveUnresolved}</button>
      <button class="btn small" disabled={saving || !files} onclick={() => files && save(files.local)}>{t.takeAllOurs}</button>
      <button class="btn small" disabled={saving || !files} onclick={() => files && save(files.remote)}>{t.takeAllTheirs}</button>
      <button class="btn small primary" disabled={saving || !files || (conflicts.length > 0 && !allChosen)} onclick={() => save()}>
        {#if saving}<span class="spinner"></span>{/if}{t.saveResolved}
      </button>
    {/if}
  </header>

  {#if error}
    <div class="error-box">{error}</div>
  {/if}

  {#if request.kind === "diff"}
    <div class="paths mono">
      <span title={request.local}>{request.local}</span>
      {#if split}<span title={request.remote}>{request.remote}</span>{/if}
    </div>
    <div class="diff mono" class:split>
      {#if diff && !diffRows.length}
        <p class="empty">{t.toolSame}</p>
      {/if}
      {#each diffRows as r, i (i)}
        {#if r.kind === "hunk"}
          <div class="hunk">{r.text}</div>
        {:else if split}
          <div class="row">
            <span class="n">{r.left?.n ?? ""}</span><span class="c" class:del={r.left?.del} class:blank={!r.left}>{r.left?.text ?? ""}</span>
            <span class="n">{r.right?.n ?? ""}</span><span class="c" class:add={r.right?.add} class:blank={!r.right}>{r.right?.text ?? ""}</span>
          </div>
        {:else}
          {#if r.left && (r.kind === "ctx" || r.left.del)}
            <div class="row one"><span class="n">{r.left.n}</span><span class="c" class:del={r.left.del}>{r.kind === "ctx" ? " " : "-"}{r.left.text}</span></div>
          {/if}
          {#if r.right?.add}
            <div class="row one"><span class="n">{r.right.n}</span><span class="c add">+{r.right.text}</span></div>
          {/if}
        {/if}
      {/each}
      {#if diff?.truncated}<p class="empty">{i18n.t.advanced.truncated}</p>{/if}
    </div>
  {:else if files}
    <div class="merge">
      {#each conflicts as c, i (i)}
        <div class="block" class:three={c.base !== null}>
          <div class="side" class:chosen={choices[i] === "ours" || choices[i] === "both"}>
            <div class="label"><span>{t.ours} <small class="mono">{c.oursLabel}</small></span><button class="btn small" onclick={() => (choices[i] = "ours")}>{t.useThis}</button></div>
            <pre>{c.ours || " "}</pre>
          </div>
          {#if c.base !== null}
            <div class="side base">
              <div class="label"><span>{t.base}</span></div>
              <pre>{c.base || " "}</pre>
            </div>
          {/if}
          <div class="side" class:chosen={choices[i] === "theirs" || choices[i] === "both"}>
            <div class="label"><span>{t.theirs} <small class="mono">{c.theirsLabel}</small></span><button class="btn small" onclick={() => (choices[i] = "theirs")}>{t.useThis}</button></div>
            <pre>{c.theirs || " "}</pre>
          </div>
          <div class="opts">
            <span class="num">{fmt(t.toolConflictN, { n: i + 1, total: conflicts.length })}</span>
            <button class="btn small" class:primary={choices[i] === "both"} onclick={() => (choices[i] = "both")}>{t.useBoth}</button>
            <button class="btn small" class:primary={choices[i] === "custom"} onclick={() => (choices[i] = "custom")}>{t.editByHand}</button>
          </div>
          {#if choices[i] === "custom"}
            <textarea class="input mono edit" rows="5" bind:value={custom[i]} aria-label={t.editByHand}></textarea>
          {/if}
        </div>
      {:else}
        <p class="empty">{t.noMarkers}</p>
      {/each}
      <div class="result-title">{t.result}</div>
      <pre class="result mono">{result}</pre>
    </div>
  {/if}
</div>

<style>
  .tool {
    flex: 1;
    min-height: 0;
    display: flex;
    flex-direction: column;
    gap: 10px;
    padding: 14px 18px;
  }

  .bar {
    display: flex;
    align-items: center;
    gap: 10px;
  }

  .bar :global(svg) {
    color: var(--accent-text);
  }

  h1 {
    margin: 0;
    font-size: 15px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .grow {
    flex: 1;
  }

  .plus {
    color: var(--diff-add-text);
    font-size: 12px;
  }

  .minus {
    color: var(--diff-del-text);
    font-size: 12px;
  }

  .seg {
    display: flex;
    padding: 2px;
    border-radius: var(--radius-sm);
    background: var(--bg-sunken);
    border: 1px solid var(--line);
  }

  .seg button {
    height: 24px;
    padding: 0 10px;
    border: 0;
    border-radius: 5px;
    background: none;
    color: var(--text-muted);
    font-size: 12px;
  }

  .seg button.on {
    background: var(--surface);
    color: var(--text);
  }

  .paths {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 10px;
    font-size: 11.5px;
    color: var(--text-faint);
  }

  .paths span {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .diff {
    flex: 1;
    min-height: 0;
    overflow: auto;
    border: 1px solid var(--line);
    border-radius: var(--radius-md);
    background: var(--surface);
    font-size: 12px;
    line-height: 1.55;
  }

  .row {
    display: grid;
    grid-template-columns: 48px minmax(0, 1fr) 48px minmax(0, 1fr);
  }

  .row.one {
    grid-template-columns: 48px minmax(0, 1fr);
  }

  .n {
    padding: 0 8px;
    text-align: right;
    color: var(--text-faint);
    user-select: none;
    border-right: 1px solid var(--line);
  }

  .c {
    padding: 0 10px;
    white-space: pre;
    overflow: hidden;
    text-overflow: ellipsis;
    color: var(--text-2);
  }

  .c.add {
    background: var(--diff-add-bg);
    color: var(--diff-add-text);
  }

  .c.del {
    background: var(--diff-del-bg);
    color: var(--diff-del-text);
  }

  .c.blank {
    background: repeating-linear-gradient(-45deg, transparent 0 6px, var(--bg-sunken) 6px 8px);
  }

  .hunk {
    padding: 3px 12px;
    background: var(--bg-sunken);
    color: var(--text-faint);
  }

  .empty {
    padding: 16px;
    margin: 0;
    color: var(--text-faint);
  }

  .merge {
    flex: 1;
    min-height: 0;
    overflow: auto;
    display: flex;
    flex-direction: column;
    gap: 12px;
  }

  .block {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 8px;
    padding: 10px;
    border-radius: var(--radius-md);
    border: 1px solid var(--line);
    background: var(--surface);
  }

  .block.three {
    grid-template-columns: 1fr 1fr 1fr;
  }

  .side {
    min-width: 0;
    border-radius: var(--radius-sm);
    border: 1px solid var(--line);
    background: var(--bg-sunken);
  }

  .side.chosen {
    border-color: var(--accent);
  }

  .label {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding: 5px 8px;
    font-size: 12px;
    border-bottom: 1px solid var(--line);
  }

  .label small {
    color: var(--text-faint);
  }

  pre {
    margin: 0;
    padding: 8px;
    overflow: auto;
    font-size: 12px;
    max-height: 260px;
  }

  .opts {
    grid-column: 1 / -1;
    display: flex;
    align-items: center;
    gap: 6px;
  }

  .num {
    flex: 1;
    font-size: 12px;
    color: var(--text-faint);
  }

  .edit {
    grid-column: 1 / -1;
  }

  .result-title {
    font-size: 12px;
    font-weight: 600;
    color: var(--text-muted);
  }

  .result {
    margin: 0;
    padding: 10px;
    border-radius: var(--radius-md);
    border: 1px solid var(--line);
    background: var(--surface);
    max-height: none;
  }
</style>
