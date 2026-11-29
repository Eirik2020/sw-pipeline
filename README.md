# sw-pipeline

A proof of concept for an agentic software pipeline: a GitHub issue goes in, and a pull request comes out. The pipeline is a diagram of blocks and lines, saved as a plain TOML file, that you can edit graphically or run headless.

![Editor](docs/editor.png)

See [docs/design.md](docs/design.md) for the decisions behind it.

## Layout

| Path | What it is |
|---|---|
| `pipelines/issue2pr.toml` | The pipeline: blocks, ports and lines. This is the source of truth. |
| `crates/core` | Rust library: model, validation, chart export, headless runner. No UI code. |
| `crates/cli` | `issue2pr`: run, validate or chart a pipeline from the terminal. |
| `crates/server` | `sw-server`: HTTP/JSON API plus live run events. No UI code. |
| `web/` | React Flow editor. It talks only to the server's API, so it can be replaced. |
| `skills/` | Skills that agent blocks load. |

## Model

- **Blocks:** `start`, `step` (a command), `agent` (job role + skills), `service` (grants tools), `pass`, `fail`.
- **Ports:** name + direction (`in`/`out`) + type: `context` (data), `error` (failure) or `transaction` (request/response).
- **Lines** run from an `out` port to an `in` port of the same type.
- **An agent's tools** are exactly the tools of the services its transaction ports are wired to.
- **A valid pipeline** has one start, a pass and a fail. Every port is wired, the types match, a transaction has one responder, and pass is reachable from start.

## Use

Build:
```
cargo build --release
```

Headless run against a repository with GitHub issues:
```
cd /path/to/target-repo && /path/to/sw-pipeline/target/release/issue2pr run 123
```

Validate the pipeline, or print it as a Mermaid flowchart:
```
./target/release/issue2pr validate
```
```
./target/release/issue2pr graph
```

Editor (builds the web app once, then serves it with the API on http://127.0.0.1:8787):
```
cd web && npm install && npm run build && cd ..
```
```
./target/release/sw-server --web web/dist
```

In the editor, New, Open, Save and Save as work on the `.toml` files in the pipeline folder (the folder of `--pipeline`, by default `pipelines/`). Select a block or a line and press Delete or Backspace to remove it. Ctrl+S saves.

## Tests

Rust tests (validation, and end-to-end runs against stub `claude` and `gh` scripts, with no model calls):
```
cargo test
```

Browser smoke test (start `sw-server` with the stubs on `PATH` and a scratch copy of the pipeline folder first, see `web/smoke.cjs`):
```
cd web && SMOKE_URL=http://127.0.0.1:8787 node smoke.cjs
```

## Settings

| Variable | Default | Meaning |
|---|---|---|
| `ISSUE2PR_PIPELINE` | `pipelines/issue2pr.toml` | Pipeline file (or `--pipeline`) |
| `ISSUE2PR_MODEL` | `sonnet` | Model for every agent |
| `ISSUE2PR_WINDOW` | 1000000 | Context window in tokens |
| `ISSUE2PR_RATIO` | 0.4 | Maximum share of the window occupied at the start of a task |
| `ISSUE2PR_OVERHEAD` | 50000 | Claude's system prompt and tools |
| `ISSUE2PR_ROLE_BUDGET` | 150 | Maximum tokens for a job role |
| `ISSUE2PR_JOB_BUDGET` | 20000 | Maximum tokens for role plus skills |
| `ISSUE2PR_COMPACT_TRIES` | 2 | Compaction attempts before feedback |
| `ISSUE2PR_SKILLS` | `./skills` | Skill folder |
| `ISSUE2PR_OUT` | `~/.issue2pr` | Where run artifacts go |
