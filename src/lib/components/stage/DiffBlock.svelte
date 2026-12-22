<script lang="ts">
  import { i18n } from "$lib/i18n/index.svelte";
  import { movedLines } from "$lib/diff/moved";
  import { hunkWords } from "$lib/diff/words";
  import { diffBody } from "$lib/git/patch";
  import VirtualRows from "../VirtualRows.svelte";
  import DiffLine from "./DiffLine.svelte";

  /**
   * A read-only unified diff with highlighting, changed words and moved blocks. Long
   * diffs render only the lines in view, so they can be shown whole.
   */
  let { text, path }: { text: string; path: string } = $props();

  const VIRTUAL_FROM = 1500;

  const lines = $derived(diffBody(text));
  const words = $derived(hunkWords(lines));
  const moved = $derived(movedLines(lines));
  const kind = (l: string) => (l.startsWith("@@") ? "hunk" : l.startsWith("+") ? "add" : l.startsWith("-") ? "del" : "ctx");
</script>

{#snippet row(line: string, i: number)}
  <div class="ln {kind(line)}" class:moved={moved.has(i)} title={moved.has(i) ? i18n.t.stage.view.moved : undefined}>
    <DiffLine {line} {path} words={words.get(i)} />
  </div>
{/snippet}

{#if lines.length >= VIRTUAL_FROM}
  <VirtualRows class="diff-virtual" items={lines} key={(_, i) => i} {row} estimate={19} overscan={30} />
{:else}
  <div class="diff-block">
    {#each lines as line, i (i)}{@render row(line, i)}{/each}
  </div>
{/if}

<style>
  .diff-block {
    min-width: max-content;
  }

  :global(.diff-virtual) {
    height: 100%;
    flex: 1;
  }

  .ln {
    padding: 0 12px;
    min-height: 1.55em;
    white-space: pre;
  }

  .ln.add {
    background: var(--diff-add-bg);
    color: var(--diff-add-text);
  }

  .ln.del {
    background: var(--diff-del-bg);
    color: var(--diff-del-text);
  }

  .ln.hunk {
    color: var(--accent-text);
    padding-top: 4px;
  }

  .ln.moved {
    background: color-mix(in srgb, var(--accent) 14%, transparent);
    color: var(--text-2);
    box-shadow: inset 3px 0 0 var(--accent);
  }
</style>
