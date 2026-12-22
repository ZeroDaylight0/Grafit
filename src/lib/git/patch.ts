/** Splitting a unified diff into hunks, so single hunks can be staged or discarded. */

export interface Hunk {
  header: string;
  lines: string[];
}

export interface ParsedDiff {
  /** File header lines (`diff --git`, `---`, `+++`, …) needed to apply a hunk. */
  head: string[];
  hunks: Hunk[];
}

export function parseDiff(text: string): ParsedDiff {
  const head: string[] = [];
  const hunks: Hunk[] = [];
  for (const line of text.split("\n")) {
    if (line.startsWith("@@")) {
      hunks.push({ header: line, lines: [] });
    } else if (hunks.length === 0) {
      if (line) head.push(line);
    } else {
      hunks[hunks.length - 1].lines.push(line);
    }
  }
  // A trailing empty line is the end of the text, not part of the last hunk.
  const last = hunks.at(-1);
  if (last && last.lines.at(-1) === "") last.lines.pop();
  return { head, hunks };
}

/**
 * The lines of a diff without file headers. Inside a hunk `--- x` and `+++ x` are changed
 * lines (a removed SQL comment, for example), so only lines outside hunks are left out.
 */
export function diffBody(text: string): string[] {
  let inHunk = false;
  return text.split("\n").filter((l) => {
    if (l.startsWith("diff ")) inHunk = false;
    else if (l.startsWith("@@")) inHunk = true;
    return inHunk || !/^(diff |index |--- |\+\+\+ |new file mode|deleted file mode|similarity |rename )/.test(l);
  });
}

/** A patch with the file header and just one hunk. */
export function hunkPatch(diff: ParsedDiff, index: number): string {
  const h = diff.hunks[index];
  return [...diff.head, h.header, ...h.lines].join("\n") + "\n";
}

/**
 * A patch with only some changed lines of one hunk (line-level staging).
 * `selected` holds indexes into `hunk.lines`. Lines that are not selected are
 * turned into context or left out, so the patch applies on its own.
 *
 * Forward (stage): an unselected `+` line is dropped, an unselected `-` line
 * stays as context. Reverse (unstage, discard), the patch is applied with `-R`,
 * so the other way round: an unselected `+` line stays as context and an
 * unselected `-` line is dropped. Git recounts the header (`--recount`).
 */
export function linesPatch(diff: ParsedDiff, index: number, selected: Set<number>, reverse: boolean): string {
  const h = diff.hunks[index];
  const out: string[] = [];
  for (let i = 0; i < h.lines.length; i++) {
    const l = h.lines[i];
    const sign = l[0];
    if ((sign !== "+" && sign !== "-") || selected.has(i)) {
      out.push(l);
      continue;
    }
    const keepAsContext = reverse ? sign === "+" : sign === "-";
    if (keepAsContext) out.push(" " + l.slice(1));
    // A dropped line takes its "\ No newline at end of file" marker with it.
    else if (h.lines[i + 1]?.startsWith("\\")) i++;
  }
  return [...diff.head, h.header, ...out].join("\n") + "\n";
}

/** Indexes of the changed (`+` / `-`) lines of a hunk. */
export function changedLines(h: Hunk): number[] {
  const r: number[] = [];
  h.lines.forEach((l, i) => (l.startsWith("+") || l.startsWith("-")) && r.push(i));
  return r;
}

export function hunkStats(h: Hunk): { add: number; del: number } {
  let add = 0;
  let del = 0;
  for (const l of h.lines) {
    if (l.startsWith("+")) add++;
    else if (l.startsWith("-")) del++;
  }
  return { add, del };
}

// ---- Conflict markers -------------------------------------------------------

export type ConflictPart =
  | { kind: "text"; text: string }
  | {
      kind: "conflict";
      ours: string;
      base: string | null;
      theirs: string;
      oursLabel: string;
      theirsLabel: string;
      /** The side has no lines at all (it deleted them), which is not the same as one blank line. */
      oursEmpty: boolean;
      theirsEmpty: boolean;
    };

/** Splits a file with `<<<<<<<` / `=======` / `>>>>>>>` markers into plain text and conflicts. */
export function parseConflicts(content: string): ConflictPart[] {
  const parts: ConflictPart[] = [];
  const lines = content.split("\n");
  let text: string[] = [];
  let i = 0;
  while (i < lines.length) {
    const l = lines[i];
    if (l.startsWith("<<<<<<<")) {
      if (text.length) parts.push({ kind: "text", text: text.join("\n") });
      text = [];
      const oursLabel = l.slice(7).trim();
      const ours: string[] = [];
      const base: string[] = [];
      let hasBase = false;
      const theirs: string[] = [];
      i++;
      const end = lines.findIndex((x, k) => k >= i && x.startsWith(">>>>>>>"));
      const withBase = lines.slice(i, end === -1 ? undefined : end).some((x) => x.startsWith("|||||||"));
      // diff3 style adds the common ancestor ("base") between ||||||| and =======.
      let section: "ours" | "base" | "theirs" = "ours";
      let theirsLabel = "";
      while (i < lines.length && !lines[i].startsWith(">>>>>>>")) {
        const x = lines[i];
        if (section === "ours" && x.startsWith("|||||||")) {
          section = "base";
          hasBase = true;
        }
        // Only the first separator counts: "=======" is also an underline in Markdown and
        // reStructuredText, and such a line of the file itself must not get lost.
        else if (/^=======\r?$/.test(x) && section === (withBase ? "base" : "ours")) section = "theirs";
        else if (section === "ours") ours.push(x);
        else if (section === "base") base.push(x);
        else if (section === "theirs") theirs.push(x);
        i++;
      }
      if (i < lines.length) theirsLabel = lines[i].slice(7).trim();
      parts.push({ kind: "conflict", ours: ours.join("\n"), base: hasBase ? base.join("\n") : null, theirs: theirs.join("\n"), oursLabel, theirsLabel, oursEmpty: !ours.length, theirsEmpty: !theirs.length });
      i++;
      continue;
    }
    text.push(l);
    i++;
  }
  if (text.length) parts.push({ kind: "text", text: text.join("\n") });
  return parts;
}

export type Choice = "ours" | "theirs" | "both" | "custom";

/** Joins the parts back into a file using one choice per conflict. */
export function resolveConflicts(parts: ConflictPart[], choices: Choice[], custom: string[]): string {
  let k = 0;
  return parts
    .flatMap((p) => {
      if (p.kind === "text") return p.text;
      const c = choices[k];
      const own = custom[k];
      k++;
      // A side without lines adds nothing, not an empty line.
      const ours = p.oursEmpty ? [] : [p.ours];
      const theirs = p.theirsEmpty ? [] : [p.theirs];
      if (c === "ours") return ours;
      if (c === "theirs") return theirs;
      if (c === "both") return [...ours, ...theirs];
      return own ? [own] : [];
    })
    .join("\n");
}

/** Jira-style ticket id in a branch name: feature/SHOP-142-login → SHOP-142. */
export function ticketFromBranch(branch: string | null | undefined): string | null {
  const m = branch?.match(/\b([A-Z][A-Z0-9]{1,9}-\d+)\b/);
  return m ? m[1] : null;
}
