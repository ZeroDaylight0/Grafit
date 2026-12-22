/** Builds the assistant's system prompt: how to behave, plus the open repository if sharing is on. */
import { api } from "$lib/api";
import { looksSecret } from "$lib/git/checks";
import { project } from "$lib/stores/project.svelte";

/** Keeps requests small and cheap: diffs beyond this are cut. */
const DIFF_BUDGET = 24_000;
const MAX_FILES = 200;
/** Files that are noise to a reviewer and expensive to send. */
const SKIP_DIFF = /(^|\/)(package-lock\.json|yarn\.lock|pnpm-lock\.yaml|Cargo\.lock|go\.sum|poetry\.lock|composer\.lock)$|\.(min\.js|map|svg|png|jpe?g|gif|webp|ico|pdf|zip)$/i;

const BASE = `You are the assistant built into Grafit, a desktop Git client. Help with Git, code review and the user's repository.
- Reply in the language the user writes in. Be concise and concrete; use Markdown.
- When asked for a commit message, reply with exactly one fenced code block (no language) holding only the message: a subject line of at most 72 characters in the imperative mood, a blank line, then a short body if useful. Follow the repository's existing style (for example Conventional Commits) when the recent commits show one.
- When you suggest git commands, put them in a fenced bash block and explain anything destructive before it.
- Do not invent file contents you were not shown.`;

export interface ContextSummary {
  branch: string | null;
  files: number;
}

export function summary(): ContextSummary | null {
  const s = project.status;
  if (!project.repo?.isRepo || !s) return null;
  return { branch: s.branch.head, files: s.files.length };
}

export async function systemPrompt(share: boolean): Promise<string> {
  const repo = project.repo;
  const s = project.status;
  if (!share || !repo?.isRepo || !s) return BASE;
  const parts = [BASE, "", `Repository: ${repo.name}`];
  const b = s.branch;
  parts.push(`Branch: ${b.head ?? "(detached)"}${b.upstream ? ` tracking ${b.upstream}, ${b.ahead} ahead, ${b.behind} behind` : ", not published"}`);

  try {
    const log = await api.repoLog(repo.path, 12, 0);
    if (log.length) parts.push("", "Recent commits:", ...log.map((c) => `- ${c.oid.slice(0, 7)} ${c.subject}`));
  } catch {
    /* an unborn branch has no history */
  }

  if (!s.files.length) {
    parts.push("", "The working tree is clean.");
    return parts.join("\n");
  }
  parts.push("", `Changed files (${s.files.length}):`);
  for (const f of s.files.slice(0, MAX_FILES)) {
    const where = f.staged && f.unstaged ? "staged and unstaged" : f.staged ? "staged" : "unstaged";
    parts.push(`- ${f.kind} ${f.origPath ? `${f.origPath} -> ` : ""}${f.path} (${where})`);
  }
  if (s.files.length > MAX_FILES) parts.push(`- …and ${s.files.length - MAX_FILES} more`);

  let budget = DIFF_BUDGET;
  const diffs: string[] = [];
  for (const f of s.files) {
    if (budget <= 0) break;
    // Passwords and private keys never leave the computer, even with sharing on.
    if (looksSecret(f.path) || (f.origPath && looksSecret(f.origPath))) continue;
    if (f.kind === "deleted" || SKIP_DIFF.test(f.path)) continue;
    try {
      const d = await api.worktreeDiff(repo.path, f.path, f.kind === "untracked");
      if (d.binary || !d.text.trim()) continue;
      const text = d.text.length > budget ? `${d.text.slice(0, budget)}\n[diff cut]` : d.text;
      budget -= text.length;
      diffs.push(text);
    } catch {
      /* the file changed again meanwhile; skip it */
    }
  }
  if (diffs.length) parts.push("", "Diff of the working tree:", "```diff", ...diffs, "```");
  if (budget <= 0) parts.push("(Some diffs were left out to keep the request small.)");
  return parts.join("\n");
}
