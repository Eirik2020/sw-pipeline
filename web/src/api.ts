import type { Pipeline } from "./types";

// The only coupling to the backend: the HTTP API served by crates/server.

async function json<T>(res: Response): Promise<T> {
  if (!res.ok) throw new Error(await res.text());
  return res.json() as Promise<T>;
}

export interface Listing {
  dir: string;
  parent: string | null;
  dirs: string[];
  files: string[];
  startup: string;
}

async function done(res: Response): Promise<void> {
  if (!res.ok) throw new Error(await res.text());
}

const q = (file: string) => `?file=${encodeURIComponent(file)}`;

export const api = {
  info: () => fetch("/api/info").then((r) => json<{ startup: string; native_dialogs: boolean }>(r)),
  /** Shows a system file dialog on the backend's machine. Resolves to null if it was cancelled. */
  dialog: (mode: "open" | "save", dir?: string, name?: string) =>
    fetch("/api/dialog", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ mode, dir, name }),
    }).then((r) => json<{ path: string | null }>(r)),
  fs: (dir?: string) =>
    fetch(`/api/fs${dir ? `?dir=${encodeURIComponent(dir)}` : ""}`).then((r) => json<Listing>(r)),
  load: (file: string) =>
    fetch(`/api/pipeline${q(file)}`).then((r) => json<{ pipeline: Pipeline; errors: string[] }>(r)),
  save: (file: string, p: Pipeline) =>
    fetch(`/api/pipeline${q(file)}`, {
      method: "PUT",
      headers: { "content-type": "application/json" },
      body: JSON.stringify(p),
    }).then((r) => json<{ errors: string[] }>(r)),
  validate: (p: Pipeline) =>
    fetch("/api/validate", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify(p),
    }).then((r) => json<{ errors: string[] }>(r)),
  library: () => fetch("/api/library").then((r) => json<{ name: string; pipeline: Pipeline }[]>(r)),
  saveToLibrary: (name: string, p: Pipeline) =>
    fetch(`/api/library/${encodeURIComponent(name)}`, {
      method: "PUT",
      headers: { "content-type": "application/json" },
      body: JSON.stringify(p),
    }).then(done),
  removeFromLibrary: (name: string) =>
    fetch(`/api/library/${encodeURIComponent(name)}`, { method: "DELETE" }).then(done),
  skills: () => fetch("/api/skills").then((r) => json<string[]>(r)),
  run: (file: string, issue: number, repo: string) =>
    fetch("/api/runs", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ issue, repo, file }),
    }).then((r) => json<{ id: number }>(r)),
  events: (id: number) => new EventSource(`/api/runs/${id}/events`),
};
