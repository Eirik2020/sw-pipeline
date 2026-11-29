# sw-pipeline design notes

The working decisions behind the PoC. Each point says whether it came from the user or was proposed by Claude.

## Goal

Issue in, pull request out. The user reviews only the PR. This is a proof of concept: a wrong PR is acceptable because a human reviews it, and other QA work is deferred.

## Chain

`research → plan → implement`, one model. Each agent is a fresh `claude -p` process, so the handoff text is the next agent's whole starting context.

- The planner gets the issue plus the research. The implementer gets only the plan (user).
- Researchers cite `path:line` plus a snippet, never memory (user).

## Context budget (user)

- At most 40% of an agent's context window may be occupied at the start of its task.
- 40% = overhead (Claude's system prompt and tools) + job role + skills + input context.
- The job role is short (under a paragraph) and has its own budget. Role plus skills have a cap.
- The input context gets whatever is left over.

## Compaction and feedback

- Compaction sits on the line, like a gain block in Simulink (user).
- Each compaction attempt prints a WARNING. After X attempts it fails (user).
- On failure, the sending node is resumed with the error and rewrites its own output: feedback (user). After 2 rounds the run stops with `ERROR: <from> handoff to <to> failed at compaction` (Claude's cap).

## Diagram model

- **Block:** an agent (role + skills), a deterministic step, a service, or a terminal. A line is not a block (user).
- **Port:** name + direction (`in` | `out`) + type. Inputs, outputs, calls, fail and success are all ports (user).
- **Transaction** port type: the `out` end starts a request and the `in` end responds, on one drawn line (user). A transaction has exactly one responder for now (user, keep it simple).
- **Data fan-out** is pub/sub: one publisher, many subscribers, no reply (user).
- **Permissions:** an agent's tools are what its wired transaction ports reach (Claude's proposal, following "drawn arrows = permissions").
- **Validity:** a pipeline must have a start, a pass and a fail condition (user). Claude adds: every port is wired, the types match, and pass is reachable from start.

## Architecture (user)

- Frontend and backend are decoupled. The backend runs headless, and the frontend can be replaced.
- The pipeline file is the source of truth. The GUI only reads and writes it.
- Rust is preferred, not required.

## Deferred (user)

- A job coordinator that splits jobs too large for one line, using handoff failures as the signal. Deferred until the single line works.
- Scatter-gather (one transaction fanned out to several responders, with a merge rule).

## PoC implementation

- `pipelines/issue2pr.toml` holds blocks (`start`, `step`, `agent`, `service`, `pass`, `fail`) with explicit ports, plus lines `block.port -> block.port`.
- Agent tools are derived from the services the agent's transaction ports are wired to (repo-read, repo-write, github-pr).
- A block failure travels its error line to the fail block, and the run ends with `FAIL at <block> -> <fail block>: <message>`.
- The editor is React Flow in the browser (Claude's choice, since the user left the frontend open). It only uses the server's JSON API, which is the decoupling the user asked for.
- The desktop program (`crates/desktop`) is a thin shell (user chose a native window over a browser tab): it starts the same backend on a free local port, shows the web editor in a WebKitGTK window, and hands the backend a system file dialog. The editor asks the backend for a dialog over the API and falls back to its own in-page dialog when the backend has none, so the headless server and the browser route keep working unchanged.
- Block library (user asked for saving and reusing blocks): a library entry is a fragment in the pipeline file format, one or more blocks plus the lines between them. Inserting it copies the blocks into the open pipeline with fresh ids (Claude's choice: a copy, not a linked reference, so there is no subsystem hierarchy yet).
- A library entry is a self-contained package that is independent of the pipeline it came from (user). It is a folder `library/NAME/` with `block.toml` and a copy of every function block's code under `functions/`. Inserting writes a new code file per function block next to the target pipeline, so copies never share code (Claude's choice, following from independence).
- Function block (user: emulate Simulink's MATLAB Function block, editing the Rust file in VS Code is enough): the block's code is a Rust file next to the pipeline, and the signature of `pub fn run` defines the ports. Claude's choices: arguments are `&str`, outputs are `String` or the fields of `struct Out`, the file is compiled with plain `rustc` (standard library only) and cached by content, and inputs and outputs travel as files in a per-block work folder.
- Subsystem block (user asked for a pipeline usable as a block in a bigger pipeline): the block's `source` is another pipeline file, relative to the outer one. Claude's choices: each `start` block inside is an input port named after it, each `pass` block an output port, and any failure inside travels the subsystem's `fail` line. Validation recurses into inner pipelines and rejects a pipeline that contains itself. Stepping into or out of a subsystem in the editor saves the pipeline being left.
- To make that mapping work, a pipeline may now have more than one start block, and a fail block's error input may be left unwired (an empty pipeline template has one).
- Library packages carry each subsystem's inner pipeline folder, under `subsystems/<block>/`, with the code of any function blocks inside it.
- Python function blocks (user asked for Python next to Rust): the language follows the file extension, `.rs` or `.py`. Claude's choices: the same interface as Rust (`str` arguments, `-> str` for one `out` port or `-> Out` with annotated fields), exceptions go to `fail`, ports are read from the source text without running Python, and the code runs in the interpreter from `SW_PIPELINE_PYTHON` or `python3`, so it can use whatever packages that interpreter has. Each run starts a fresh interpreter, and no bytecode is written next to the code.
- A pipeline is a function (user: treat pipelines like functions or programs, so start and stop become inputs and outputs). Start blocks are named inputs, pass blocks named outputs, and reaching fail is an error with exit code 1. The CLI call is `issue2pr run [VALUE...] [--NAME VALUE...]`, the server's run request takes `inputs` by name, and the editor's run form has one field per start block. Claude's choices: `{name}` placeholders in step commands and job roles replace the fixed `{n}` and `{branch}` (the shipped pipeline writes `issue-{issue}` for the branch), a placeholder must name an input, a start block used only by placeholders may be unwired, outputs print raw when there is one and as `## name` sections or `--json` when there are several, function blocks see inputs as `PIPELINE_INPUT_<NAME>`, and the shipped pipeline's blocks are renamed so its signature is `issue2pr(issue) -> pr`.
- Pre-flight for real runs (user asked to fix these before the first end-to-end run): agent calls and step and function processes have timeouts (Claude's defaults: 30 minutes per agent, 5 minutes per step) and are stopped with their whole process group. Each run works in a fresh git worktree detached at origin's default branch (Claude's choice over a clone: faster, and shares objects), removed after a pass and kept after a failure. A rerun overwrites the earlier attempt on `issue-N` with `--force-with-lease` (user's choice). Each run gets a new artifact folder.
- Overhead per tool set (from the third real run, where 15k was 1.5 to 2.2 times the real first-request context): Claude's overhead is learned from earlier runs' `agent_call` events per tool set, plus a 10% margin, with defaults of 7k (read-only) and 11k (write) until measured. `ISSUE2PR_OVERHEAD` still fixes one number. An agent's input budget is the start limit minus its own overhead and job section. `run.json`'s `sw_pipeline.dirty` counts tracked changes only, and untracked files are listed apart.
- Factory folder (user: sw-factory is the home for pipeline run data and the library of settings, pipelines and blocks; sw-pipeline stays the tool): `SW_FACTORY`, or `sw-factory` next to the checkout, holds `settings.toml`, `pipelines/`, `library/` and `runs/`. Claude's choices: settings are the same variable names as the environment, and the environment wins; skills stay in the tool for now; the shipped `pipelines/issue2pr.toml` stays as the example and test fixture.
- Planner reads (third run): the planner re-read three whole files the research had cited by line. The planner skill now says to trust the citations and read only the lines that settle an Unknown.
- One central place (user: everything in the factory folder, nothing scattered over the PC): the function cache, the editor's web view data and each run's scratch files (TMPDIR) live in the factory, and Claude Code's per-session transcript, file-history and session-env files are moved into the run folder when the run ends (they must stay in `~/.claude` during the run, because feedback rounds resume sessions). Claude Code's login and settings stay in `~/.claude`.
