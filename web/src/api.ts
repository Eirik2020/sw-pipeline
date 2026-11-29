import type { Pipeline } from "./types";

// The only coupling to the backend: the HTTP API served by crates/server.

async function json<T>(res: Response): Promise<T> {
  if (!res.ok) throw new Error(await res.text());
  return res.json() as Promise<T>;
}

const q = (file: string) => `?file=${encodeURIComponent(file)}`;

export const api = {
  list: () => fetch("/api/pipelines").then((r) => json<{ files: string[]; default: string }>(r)),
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
  skills: () => fetch("/api/skills").then((r) => json<string[]>(r)),
  run: (file: string, issue: number, repo: string) =>
    fetch("/api/runs", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ issue, repo, file }),
    }).then((r) => json<{ id: number }>(r)),
  events: (id: number) => new EventSource(`/api/runs/${id}/events`),
};
