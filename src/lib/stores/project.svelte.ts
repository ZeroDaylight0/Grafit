import { listen } from "@tauri-apps/api/event";
import { invoke } from "@tauri-apps/api/core";
import { api, isTauri, type CloneOptions, type FileList, type GitProgress, type RepoInfo, type Status } from "$lib/api";
import { safety } from "$lib/stores/safety.svelte";
import { settings } from "$lib/stores/settings.svelte";
import { toasts } from "$lib/stores/toasts.svelte";
import { i18n } from "$lib/i18n/index.svelte";

export interface RecentProject {
  path: string;
  name: string;
  openedAt: number;
  /** Last known state, shown on the start screen without re-reading every repository. */
  isRepo?: boolean;
  branch?: string | null;
  changes?: number;
}

const RECENT_KEY = "grafit.recent.v1";
const RECENT_LIMIT = 12;

function loadRecent(): RecentProject[] {
  try {
    return JSON.parse(localStorage.getItem(RECENT_KEY) ?? "[]") as RecentProject[];
  } catch {
    return [];
  }
}

class Project {
  repo = $state<RepoInfo | null>(null);
  status = $state<Status | null>(null);
  /** Every tracked file in the project; untracked files come with the status. */
  allFiles = $state.raw<string[]>([]);
  #filesStamp: string | undefined;
  recent = $state<RecentProject[]>([]);
  loading = $state(false);
  error = $state<string | null>(null);
  /** Network operation in progress, shown on the sync buttons. */
  syncing = $state<"fetch" | "pull" | "push" | null>(null);
  /** Bumped after operations that rewrite history so views reload. */
  revision = $state(0);
  /** Last progress line of a running clone, fetch, pull or push. */
  progress = $state<GitProgress | null>(null);

  #refreshing = false;
  #queued = false;

  #lastFetch = 0;
  /** Counts opened projects, so a slow one cannot replace a project opened after it. */
  #opening = 0;

  init() {
    this.recent = loadRecent();
    // Background fetch, like GitHub Desktop: quiet, skipped while offline, busy or hidden.
    setInterval(() => {
      const every = settings.autoFetchMinutes * 60_000;
      if (!every || settings.offline || document.hidden) return;
      if (!this.repo?.isRepo || !this.repo.remotes.length || this.syncing) return;
      if (Date.now() - this.#lastFetch >= every) void this.fetch(true);
    }, 30_000);
    if (isTauri) {
      listen<string>("repo-changed", (e) => {
        if (e.payload === this.repo?.path) this.refresh();
      });
      listen<GitProgress>("git-progress", (e) => {
        if (this.syncing || this.loading) this.progress = e.payload;
      });
    }
  }

  /** Re-applies the watcher after the "watch folder" setting changes. */
  rewatch() {
    this.watch();
  }

  private watch() {
    if (!isTauri) return;
    if (this.repo?.isRepo && settings.autoRefresh) invoke("watch_repo", { path: this.repo.path }).catch(() => {});
    else invoke("unwatch_repo").catch(() => {});
  }

  async open(path: string) {
    const turn = ++this.#opening;
    this.loading = true;
    this.error = null;
    try {
      const repo = await api.repoOpen(path);
      if (turn !== this.#opening) return;
      this.repo = repo;
      this.status = null;
      this.allFiles = [];
      this.#filesStamp = undefined;
      this.remember(this.repo);
      this.watch();
      this.#lastFetch = Date.now();
      await this.refresh();
      if (settings.fetchOnOpen && this.repo?.isRepo && this.repo.remotes.length) void this.fetch(true);
    } catch (e) {
      if (turn === this.#opening) this.error = String(e);
    } finally {
      if (turn === this.#opening) this.loading = false;
    }
  }

  /** Re-reads remotes and other repository facts (after publishing, adding a remote). */
  async reopen() {
    if (!this.repo) return;
    const path = this.repo.path;
    try {
      const repo = await api.repoOpen(path);
      // The user may have switched to another project meanwhile.
      if (this.repo?.path === path) this.repo = repo;
    } catch (e) {
      this.error = String(e);
    }
    await this.refresh();
  }

  async fetch(quiet = false) {
    if (!this.repo?.isRepo || this.syncing) return;
    this.syncing = "fetch";
    this.#lastFetch = Date.now();
    try {
      await api.repoFetch(this.repo.path);
      if (!quiet) toasts.ok(i18n.t.hub.fetched);
      await this.refresh();
      this.revision++;
    } catch (e) {
      if (!quiet) toasts.error(i18n.t.hub.fetchFailed, e);
    } finally {
      this.syncing = null;
      this.progress = null;
    }
  }

  async pull() {
    if (!this.repo?.isRepo || this.syncing) return;
    if (!(await safety.allow(this.repo.path, { kind: "pull" })) || this.syncing) return;
    this.syncing = "pull";
    try {
      const r = await api.repoPull(this.repo.path, settings.pullMode);
      toasts.ok(i18n.t.hub.pulled, lastLine(r.output));
      await this.refresh();
      this.revision++;
    } catch (e) {
      toasts.error(i18n.t.hub.pullFailed, e);
    } finally {
      this.syncing = null;
      this.progress = null;
    }
  }

  async push(force = false) {
    if (!this.repo?.isRepo || this.syncing) return;
    if (force && !(await safety.allow(this.repo.path, { kind: "forcePush" }))) return;
    // Another sync may have started while the safety dialog was open.
    if (this.syncing || !this.repo?.isRepo) return;
    this.syncing = "push";
    try {
      const r = await api.repoPush(this.repo.path, force, true);
      toasts.ok(i18n.t.hub.pushed, lastLine(r.output));
      await this.refresh();
      this.revision++;
    } catch (e) {
      toasts.error(i18n.t.hub.pushFailed, e);
    } finally {
      this.syncing = null;
      this.progress = null;
    }
  }

  /** Runs a local git operation, then refreshes everything; errors become notifications. */
  async op(title: string, run: (path: string) => Promise<unknown>, done?: string): Promise<boolean> {
    if (!this.repo) return false;
    try {
      await run(this.repo.path);
      if (done) toasts.ok(done);
      await this.refresh();
      this.revision++;
      return true;
    } catch (e) {
      toasts.error(title, e);
      await this.refresh();
      return false;
    }
  }

  /** Clones `url` into a new folder under `parent` and opens it. */
  async clone(url: string, parent: string, options?: CloneOptions): Promise<boolean> {
    this.loading = true;
    this.error = null;
    try {
      const repo = await api.repoClone(url, parent, options);
      await this.open(repo.path);
      return true;
    } catch (e) {
      this.error = String(e);
      return false;
    } finally {
      this.loading = false;
      this.progress = null;
    }
  }

  /** Opens a folder and initializes Git there if it has none yet. */
  async createLocal(path: string) {
    await this.open(path);
    if (this.repo && !this.repo.isRepo && !this.repo.parentRepo) await this.initRepo();
  }

  async initRepo() {
    if (!this.repo) return;
    this.loading = true;
    try {
      this.repo = await api.repoInit(this.repo.path, settings.defaultBranch);
      this.watch();
      await this.refresh();
    } catch (e) {
      this.error = String(e);
    } finally {
      this.loading = false;
    }
  }

  /** Coalesces bursts of refresh requests (watcher events) into at most one in flight + one queued. */
  async refresh() {
    if (!this.repo?.isRepo) return;
    if (this.#refreshing) {
      this.#queued = true;
      return;
    }
    this.#refreshing = true;
    try {
      do {
        this.#queued = false;
        const path: string = this.repo.path;
        let status: Status;
        let list: FileList;
        try {
          [status, list] = await Promise.all([api.repoStatus(path), api.repoFiles(path, this.#filesStamp)]);
        } catch (e) {
          // A failure of the previous project must not stop the refresh of the current one.
          if (this.repo?.path === path) throw e;
          continue;
        }
        if (this.repo?.path === path) {
          this.status = status;
          // Unchanged index: keep the list (a large repository's is tens of MB).
          if (list.files) this.allFiles = list.files;
          this.#filesStamp = list.stamp;
          this.noteState(path, { isRepo: true, branch: status.branch.head, changes: status.files.length });
        }
      } while (this.#queued && this.repo?.isRepo);
    } catch (e) {
      if (this.repo?.isRepo) this.error = String(e);
    } finally {
      this.#refreshing = false;
    }
  }

  close() {
    this.#opening++;
    this.loading = false;
    if (isTauri) invoke("unwatch_repo").catch(() => {});
    this.repo = null;
    this.status = null;
    this.error = null;
    this.allFiles = [];
    this.#filesStamp = undefined;
  }

  forget(path: string) {
    this.recent = this.recent.filter((p) => p.path !== path);
    this.persist();
  }

  private noteState(path: string, state: Pick<RecentProject, "isRepo" | "branch" | "changes">) {
    const i = this.recent.findIndex((p) => p.path === path);
    if (i === -1) return;
    const cur = this.recent[i];
    if (cur.isRepo === state.isRepo && cur.branch === state.branch && cur.changes === state.changes) return;
    this.recent[i] = { ...cur, ...state };
    this.persist();
  }

  private remember(repo: RepoInfo) {
    const prev = this.recent.find((p) => p.path === repo.path);
    const entry: RecentProject = { ...prev, path: repo.path, name: repo.name, openedAt: Date.now(), isRepo: repo.isRepo };
    this.recent = [entry, ...this.recent.filter((p) => p.path !== repo.path)].slice(0, RECENT_LIMIT);
    this.persist();
  }

  private persist() {
    try {
      localStorage.setItem(RECENT_KEY, JSON.stringify(this.recent));
    } catch {
      /* recent list is a convenience only */
    }
  }
}

function lastLine(text: string): string | undefined {
  const lines = text.split("\n").map((l) => l.trim()).filter(Boolean);
  return lines.at(-1);
}

export const project = new Project();
