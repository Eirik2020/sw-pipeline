import type { Pipeline, Port } from "./types";

// The only coupling to the backend: the HTTP API served by crates/server.

async function json<T>(res: Response): Promise<T> {
  if (!res.ok) throw new Error(await res.text());
  return res.json() as Promise<T>;
}

export interface FunctionInfo {
  path: string;
  exists: boolean;
  ports: Port[];
  problem: string | null;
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
  validate: (p: Pipeline, file: string | null) =>
    fetch(`/api/validate${file ? q(file) : ""}`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify(p),
    }).then((r) => json<{ errors: string[] }>(r)),
  library: () => fetch("/api/library").then((r) => json<{ name: string; pipeline: Pipeline }[]>(r)),
  /** Saves blocks, with the code of their function blocks, as a self-contained library entry. */
  saveToLibrary: (name: string, p: Pipeline, file: string | null) =>
    fetch(`/api/library/${encodeURIComponent(name)}${file ? q(file) : ""}`, {
      method: "PUT",
      headers: { "content-type": "application/json" },
      body: JSON.stringify(p),
    }).then(done),
  /** A copy of a library entry for a pipeline: fresh ids, and its own code files next to it. */
  insertFromLibrary: (name: string, file: string | null, taken: string[]) =>
    fetch(`/api/library/${encodeURIComponent(name)}/insert`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ file, taken }),
    }).then((r) => json<Pipeline>(r)),
  removeFromLibrary: (name: string) =>
    fetch(`/api/library/${encodeURIComponent(name)}`, { method: "DELETE" }).then(done),
  /** A function block's code file: where it is, the ports its signature asks for, and any problem. */
  fn: (file: string, source: string) =>
    fetch(`/api/function${q(file)}&source=${encodeURIComponent(source)}`).then((r) => json<FunctionInfo>(r)),
  /** Creates the code file from the template if it is missing, and with "edit" opens it in VS Code. */
  fnAction: (action: "create" | "edit", file: string, source: string, id: string) =>
    fetch("/api/function", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ action, file, source, id }),
    }).then((r) => json<FunctionInfo>(r)),
  /** A subsystem's inner pipeline: where it is, the ports its start and pass blocks ask for. */
  sub: (file: string, source: string) =>
    fetch(`/api/subsystem${q(file)}&source=${encodeURIComponent(source)}`).then((r) => json<FunctionInfo>(r)),
  /** Creates the inner pipeline from a starting template if it is missing. */
  subCreate: (file: string, source: string) =>
    fetch("/api/subsystem", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ action: "create", file, source }),
    }).then((r) => json<FunctionInfo>(r)),
  skills: () => fetch("/api/skills").then((r) => json<string[]>(r)),
  /** Starts a run with a value for each input (start block) of the pipeline. */
  run: (file: string, inputs: Record<string, string>, repo: string) =>
    fetch("/api/runs", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ inputs, repo, file }),
    }).then((r) => json<{ id: number }>(r)),
  events: (id: number) => new EventSource(`/api/runs/${id}/events`),
};
