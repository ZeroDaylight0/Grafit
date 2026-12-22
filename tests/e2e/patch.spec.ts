import { expect, test } from "@playwright/test";
import { diffBody, parseConflicts, resolveConflicts } from "../../src/lib/git/patch";

const conflict = (ours: string[], base: string[], theirs: string[]) =>
  ["before", "<<<<<<< HEAD", ...ours, "||||||| base", ...base, "=======", ...theirs, ">>>>>>> side", "after", ""].join("\n");

test("taking a side that deleted the lines leaves no blank line", () => {
  const parts = parseConflicts(conflict([], ["old"], ["new"]));
  expect(resolveConflicts(parts, ["ours"], [""])).toBe("before\nafter\n");
  expect(resolveConflicts(parts, ["theirs"], [""])).toBe("before\nnew\nafter\n");
  expect(resolveConflicts(parts, ["both"], [""])).toBe("before\nnew\nafter\n");
});

test("a side that is one blank line keeps it", () => {
  const parts = parseConflicts(conflict([""], ["old"], ["new"]));
  expect(resolveConflicts(parts, ["ours"], [""])).toBe("before\n\nafter\n");
});

test("an underlined heading inside a conflict is not taken for a separator", () => {
  const ours = ["Title", "=======", "mine"];
  const theirs = ["Title", "=======", "yours"];
  const parts = parseConflicts(conflict(ours, ["x"], theirs));
  expect(resolveConflicts(parts, ["ours"], [""])).toBe(`before\n${ours.join("\n")}\nafter\n`);
  expect(resolveConflicts(parts, ["theirs"], [""])).toBe(`before\n${theirs.join("\n")}\nafter\n`);
});

test("conflicts without a common ancestor and with Windows line endings", () => {
  const text = ["<<<<<<< HEAD", "a", "=======", "b", ">>>>>>> side", ""].join("\r\n");
  const parts = parseConflicts(text);
  expect(resolveConflicts(parts, ["ours"], [""])).toBe("a\r\n");
  expect(resolveConflicts(parts, ["theirs"], [""])).toBe("b\r\n");
});

test("removed and added lines that look like file headers stay in the diff", () => {
  const text = "diff --git a/q.sql b/q.sql\nindex 1..2 100644\n--- a/q.sql\n+++ b/q.sql\n@@ -1,2 +1,2 @@\n--- old comment\n+++ counter\n select 1;";
  expect(diffBody(text)).toEqual(["@@ -1,2 +1,2 @@", "--- old comment", "+++ counter", " select 1;"]);
});
