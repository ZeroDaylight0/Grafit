<script lang="ts">
  import { fade, scale } from "svelte/transition";
  import { api } from "$lib/api";
  import { i18n, fmt } from "$lib/i18n/index.svelte";
  import { project } from "$lib/stores/project.svelte";
  import { localizeGitError } from "$lib/gitHints";
  import { toasts } from "$lib/stores/toasts.svelte";
  import { parseConflicts, resolveConflicts, type Choice, type ConflictPart } from "$lib/git/patch";
  import Icon from "./Icon.svelte";

  let { files, kind, onclose, onchange }: { files: string[]; kind: string | null; onclose: () => void; onchange: () => void } = $props();
  const t = $derived(i18n.t.hub);

  let current = $state<string | null>(null);
  $effect(() => {
    if (!current || !files.includes(current)) current = files[0] ?? null;
  });
  let parts = $state<ConflictPart[]>([]);
  let choices = $state<Choice[]>([]);
  let custom = $state<string[]>([]);
  let error = $state<string | null>(null);
  let busy = $state(false);

  const conflicts = $derived(parts.filter((p) => p.kind === "conflict") as Extract<ConflictPart, { kind: "conflict" }>[]);
  const result = $derived(resolveConflicts(parts, choices, custom));
  const allChosen = $derived(choices.length === conflicts.length && choices.every(Boolean));

  /** The file whose text is in `parts`; Save is only offered for that one. */
  let loaded = $state<string | null>(null);

  $effect(() => {
    const f = current;
    if (!f) return;
    error = null;
    // Never show (or save) the previous file's text under this file's name.
    loaded = null;
    parts = [];
    choices = [];
    custom = [];
    api.conflictRead(project.repo!.path, f).then(
      (text) => {
        // A slower read of a file the user already left must not overwrite this one.
        if (current !== f) return;
        loaded = f;
        parts = parseConflicts(text);
        const n = parts.filter((p) => p.kind === "conflict").length;
        choices = Array(n).fill(undefined);
        custom = parts.filter((p) => p.kind === "conflict").map((p) => (p.kind === "conflict" ? [p.oursEmpty ? [] : p.ours, p.theirsEmpty ? [] : p.theirs].flat().join("\n") : ""));
      },
      (e) => {
        if (current === f) error = localizeGitError(String(e));
      },
    );
  });

  async function done(next: () => Promise<void>, message: string) {
    busy = true;
    error = null;
    try {
      await next();
      toasts.ok(message);
      onchange();
      const rest = files.filter((f) => f !== current);
      current = rest[0] ?? null;
      if (!current) onclose();
    } catch (e) {
      error = String(e);
    } finally {
      busy = false;
    }
  }

  const save = () => done(() => api.conflictResolve(project.repo!.path, current!, result), fmt(t.resolved, { path: current! }));
  const take = (side: "ours" | "theirs") => done(() => api.conflictTake(project.repo!.path, current!, side), fmt(t.resolved, { path: current! }));
</script>

<svelte:window
  onkeydown={(e) => {
    // Escape inside the hand-edit box must not throw the edits away.
    if (e.key === "Escape" && !(e.target instanceof HTMLTextAreaElement)) onclose();
  }}
/>

<div class="backdrop" transition:fade={{ duration: 140 }} onpointerdown={(e) => e.target === e.currentTarget && onclose()} role="presentation">
  <div class="dialog cf" role="dialog" aria-modal="true" aria-labelledby="cf-h" transition:scale={{ start: 0.98, duration: 160 }}>
    <div class="head">
      <h2 id="cf-h">{t.resolveConflicts}</h2>
      {#if kind}<span class="chip accent">{kind}</span>{/if}
      <span class="grow"></span>
      <button class="btn icon small" aria-label={i18n.t.common.cancel} onclick={onclose}><Icon name="close" size={13} /></button>
    </div>
    <div class="layout">
      <nav class="files">
        {#each files as f (f)}
          <button class="file mono" class:on={current === f} onclick={() => (current = f)}><Icon name="warning" size={12} />{f}</button>
        {/each}
      </nav>
      <div class="main">
        {#if current}
          <div class="bar">
            <span class="mono fname">{current}</span>
            <button class="btn small" disabled={busy} onclick={() => take("ours")}>{t.takeAllOurs}</button>
            <button class="btn small" disabled={busy} onclick={() => take("theirs")}>{t.takeAllTheirs}</button>
          </div>
          <div class="blocks">
            {#each conflicts as c, i (i)}
              <div class="block" class:three={c.base !== null}>
                <div class="side ours" class:chosen={choices[i] === "ours" || choices[i] === "both"}>
                  <div class="label"><span>{t.ours} <small class="mono">{c.oursLabel}</small></span><button class="btn small" onclick={() => (choices[i] = "ours")}>{t.useThis}</button></div>
                  <pre>{c.ours || " "}</pre>
                </div>
                {#if c.base !== null}
                  <div class="side base">
                    <div class="label"><span>{t.base}</span></div>
                    <pre>{c.base || " "}</pre>
                  </div>
                {/if}
                <div class="side theirs" class:chosen={choices[i] === "theirs" || choices[i] === "both"}>
                  <div class="label"><span>{t.theirs} <small class="mono">{c.theirsLabel}</small></span><button class="btn small" onclick={() => (choices[i] = "theirs")}>{t.useThis}</button></div>
                  <pre>{c.theirs || " "}</pre>
                </div>
                <div class="opts">
                  <button class="btn small" class:primary={choices[i] === "both"} onclick={() => (choices[i] = "both")}>{t.useBoth}</button>
                  <button class="btn small" class:primary={choices[i] === "custom"} onclick={() => (choices[i] = "custom")}>{t.editByHand}</button>
                </div>
                {#if choices[i] === "custom"}
                  <textarea class="input mono edit" rows="5" bind:value={custom[i]}></textarea>
                {/if}
              </div>
            {:else}
              <p class="muted">{t.noMarkers}</p>
            {/each}
          </div>
          <div class="result-title">{t.result}</div>
          <pre class="result mono">{result}</pre>
        {/if}
        {#if error}<div class="error-box">{error}</div>{/if}
        <div class="dialog-actions">
          <button class="btn" onclick={onclose}>{i18n.t.common.cancel}</button>
          <button class="btn primary" disabled={busy || !current || loaded !== current || (conflicts.length > 0 && !allChosen)} onclick={save}>
            {#if busy}<span class="spinner"></span>{/if}{t.saveResolved}
          </button>
        </div>
      </div>
    </div>
  </div>
</div>

<style>
  .cf {
    width: min(1180px, 100%);
    height: min(800px, calc(100vh - 60px));
    padding: 16px;
  }

  .head {
    display: flex;
    align-items: center;
    gap: 10px;
  }

  .grow {
    flex: 1;
  }

  .layout {
    flex: 1;
    min-height: 0;
    display: grid;
    grid-template-columns: 240px minmax(0, 1fr);
    gap: 12px;
  }

  .files {
    overflow: auto;
    display: flex;
    flex-direction: column;
    gap: 2px;
  }

  .file {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 8px 10px;
    border: 0;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--text-2);
    text-align: left;
    font-size: 12px;
    overflow: hidden;
    white-space: nowrap;
    text-overflow: ellipsis;
  }

  .file :global(svg) {
    color: var(--warning);
    flex: none;
  }

  .file.on {
    background: var(--selected);
    color: var(--text);
  }

  .main {
    min-height: 0;
    overflow: auto;
    display: flex;
    flex-direction: column;
    gap: 10px;
  }

  .bar {
    display: flex;
    align-items: center;
    gap: 8px;
  }

  .fname {
    flex: 1;
    font-weight: 600;
  }

  .blocks {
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
    background: var(--bg-sunken);
    border: 1px solid var(--line);
  }

  .block.three {
    grid-template-columns: 1fr 1fr 1fr;
  }

  .base .label {
    background: var(--surface-2);
    color: var(--text-muted);
  }

  .side {
    min-width: 0;
    border-radius: var(--radius-sm);
    border: 1px solid var(--line);
    overflow: hidden;
    transition: border-color var(--dur-fast);
  }

  .side.chosen {
    border-color: var(--accent);
  }

  .label {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding: 6px 8px;
    font-weight: 600;
    font-size: 12px;
  }

  .ours .label {
    background: var(--diff-add-bg);
  }

  .theirs .label {
    background: color-mix(in srgb, var(--accent) 16%, transparent);
  }

  small {
    font-weight: 400;
    color: var(--text-faint);
  }

  pre {
    margin: 0;
    padding: 8px 10px;
    font-family: var(--font-mono);
    font-size: 12px;
    white-space: pre-wrap;
    user-select: text;
  }

  .opts {
    grid-column: 1 / -1;
    display: flex;
    gap: 8px;
  }

  .edit {
    grid-column: 1 / -1;
    height: auto;
    padding: 8px 10px;
    font-size: 12px;
  }

  .result-title {
    font-size: 11px;
    font-weight: 600;
    letter-spacing: 0.08em;
    text-transform: uppercase;
    color: var(--text-faint);
  }

  .result {
    max-height: 220px;
    overflow: auto;
    border-radius: var(--radius-md);
    background: var(--bg-sunken);
    border: 1px solid var(--line);
  }
</style>
