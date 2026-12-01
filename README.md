# sw-pipeline

A proof of concept for an agentic software pipeline: a GitHub issue goes in, and a pull request comes out. The pipeline is a diagram of blocks and lines, saved as a plain TOML file, that you can edit graphically or run headless.

![Editor](docs/editor.png)

See [docs/design.md](docs/design.md) for the decisions behind it.

## Layout

| Path | What it is |
|---|---|
| `pipelines/issue2pr.toml` | The pipeline: blocks, ports and lines. This is the source of truth. |
| `pipelines/task2code.toml` | `task2code(task) -> report`: a plain-text request in, code in the `--repo` folder out. No GitHub, no PR; a folder that is not a git repository is worked on in place. Its implementer uses the `builder` skill. |
| `crates/core` | Rust library: model, validation, chart export, headless runner. No UI code. |
| `crates/cli` | `issue2pr`: run, validate or chart a pipeline from the terminal. |
| `crates/server` | `sw-server`: HTTP/JSON API plus live run events. No UI code. |
| `crates/desktop` | `sw-pipeline`: a window around the web editor, plus system file dialogs. Optional: not built by a plain `cargo build`. |
| `web/` | React Flow editor. It talks only to the server's API, so it can be replaced. |
| `skills/` | Skills that agent blocks load. |
| `library/` | Saved blocks for reuse, one package folder per entry, written by the editor. |

## Model

- **Blocks:** `start`, `step` (a command), `agent` (job role + skills), `function` (Rust or Python code), `subsystem` (another pipeline), `service` (grants tools), `pass`, `fail`.
- **Ports:** name + direction (`in`/`out`) + type: `context` (data), `error` (failure) or `transaction` (request/response).
- **Lines** run from an `out` port to an `in` port of the same type.
- **An agent's tools** are exactly the tools of the services its transaction ports are wired to. The runner passes them as `--tools` (built-in tools available) and `--allowedTools` (approved in advance), with `--strict-mcp-config`, so no other tool and no MCP server or connector is there.
- **A valid pipeline** has at least one start, a pass and a fail. Every port is wired (a start block may be left unwired when only placeholders use it), the types match, a transaction has one responder, every pass is reachable from a start, and every `{name}` placeholder names an input.

## A pipeline is a function

A pipeline is called like a function or a program. Each `start` block is a named input, and each `pass` block a named output. Reaching the `fail` block is an error: the run exits with code 1 and the message on stderr.

- The shipped pipeline is `issue2pr(issue) -> pr`. `issue2pr signature` prints a pipeline's signature.
- In the shipped pipeline, the research and plan agents can query the wiki, and the steps `wiki-research` and `wiki-implement` add the cited facts of the research and of the implementer's report to it, passing the text on unchanged (see Wiki).
- When a package that came through a `wiki add` step does not fit the next agent even after compaction, the feedback goes back through the step to the agent before it. The rewrite replaces what the agent and the step sent; the step is not run again.
- Step commands and agent job roles can use the inputs as `{name}` placeholders, like `gh issue view {issue}`. A placeholder that is not an input fails validation.
- Function blocks get the inputs as environment variables: input `issue` is `PIPELINE_INPUT_ISSUE`.
- A subsystem block is a call of its inner pipeline, with the same contract: its input ports feed the inner start blocks, and placeholders inside use the inner pipeline's own inputs.
- The editor's run form asks for one value per start block.
- A step block gets its context inputs on stdin. A single input arrives as it is; several arrive as `# <port>` sections, each followed by its value, joined by a blank line, in port order. A step with no context inputs gets no stdin.

Every block's process (agent calls, step commands and function blocks) gets these environment variables:

| Variable | Value |
|---|---|
| `ISSUE2PR_WIKI` | The wiki folder (see Wiki), or `off` |
| `ISSUE2PR_RUN` | The name of the run's folder |
| `ISSUE2PR_RUN_DIR` | The absolute path of the run's folder, also inside subsystems (see ADRs) |
| `ISSUE2PR_BLOCK` | The block's id, without the subsystems it is in |
| `PATH` | The folder of the running `issue2pr` first, so `issue2pr` in a step or in an agent's Bash is the same build as the runner |

## Function blocks

A function block runs a Rust function, and the function's signature is the block's interface, like a MATLAB Function block in Simulink. The code lives in a `.rs` file next to the pipeline file (by default `functions/<block>.rs`):

```rust
pub struct Out {
    pub title: String,
    pub body: String,
}

pub fn run(issue: &str, research: &str) -> Result<Out, String> {
    let (title, body) = issue.split_once('\n').ok_or("the issue has no body")?;
    Ok(Out { title: title.to_string(), body: format!("{body}\n{research}") })
}
```

- Each argument of `run` is a context input port of the same name. Arguments are `&str`.
- `Result<String, String>` gives one output port named `out`. `Result<Out, String>` gives one output port per field of `struct Out`.
- `Err(message)` goes down the block's `fail` line.
- In the editor, "Edit in VS Code" opens the file (it runs `code`, or the command in `SW_PIPELINE_EDITOR`), and "Update ports from code" sets the block's ports from the signature. A pipeline whose ports do not match the code is not valid.
- The file is compiled with `rustc` on first use and again when it changes, so `rustc` must be on the `PATH` where the pipeline runs. Only the standard library is available.
- The function runs in the target repository's folder, with the pipeline's inputs in its environment (input `issue` is `PIPELINE_INPUT_ISSUE`).

### Python

A function block can also be written in Python: the file ends in `.py` ("+ python" in the toolstrip creates one), and the interface works the same way.

```python
from dataclasses import dataclass


@dataclass
class Out:
    title: str
    body: str


def run(issue: str, research: str) -> Out:
    title, _, body = issue.partition("\n")
    if not body:
        raise Exception("the issue has no body")
    return Out(title=title, body=body + "\n" + research)
```

- Each argument of the top-level `def run` is a context input port. Arguments are `str` (an argument without an annotation counts as `str`).
- `-> str` (or no return annotation) gives one output port named `out`. `-> Out` gives one output port per annotated field of `class Out`, which can be a dataclass, a `NamedTuple` or a `TypedDict` (then `run` returns a dict).
- A raised exception goes down the block's `fail` line. A plain `Exception` gives just its message, and other types add the type and line number, like `ValueError: bad input (line 12)`.
- The ports are read from the source text, so checking a pipeline does not need Python. Running it needs `python3` on the `PATH`, or the interpreter in `SW_PIPELINE_PYTHON`. The code can import any package that interpreter has, and modules next to the file.
- Library packages copy `.py` files just like `.rs` files.

## Subsystems

A subsystem block runs another pipeline as one block, like a subsystem in Simulink. Its inner pipeline is a file next to the outer one (by default `subsystems/<block>.toml`), created when the block is added:

- Each `start` block inside is an input of the subsystem, named after the start block. Each `pass` block inside is an output.
- A failure anywhere inside sends the message out of the subsystem's `fail` port.
- Double-click the block (or "Open subsystem") to edit the inner pipeline. A trail above the canvas leads back up. Going in or out saves the pipeline you leave.
- If the inner start or pass blocks change, the outer pipeline shows a mismatch, and "Update ports from pipeline" fixes the block's ports.
- Saving a subsystem to the library copies its inner pipeline, and any code it uses, into the package.

## Use

Build:
```
cargo build --release
```

Headless run against a repository with GitHub issues:
```
cd /path/to/target-repo && /path/to/sw-pipeline/target/release/issue2pr run --issue 123
```

Each run works in a fresh git worktree of the repository, in the run's artifact folder, detached at the newest commit of `origin`'s default branch (after a fetch). The agents never touch your checkout or its uncommitted files. A passed run removes the worktree; a failed run keeps it for a look. `--in-place` works in the folder itself, and so does a folder that is not a git repository or has no commits yet. Each run gets its own artifact folder.

A rerun of the same issue replaces the earlier attempt: the implementer resets branch `issue-N` and pushes it with `--force-with-lease`, so an open PR from the earlier run shows the new attempt.

A hung agent or command is stopped after its timeout (see Settings), with everything it started, and the run fails with an ERROR.

Inputs can be given by position (`issue2pr run 123`) or by name (`--issue 123` or `--issue=123`). `--repo DIR` sets the folder the blocks run in (default: the current folder). One output prints as it is, several print under `## name` headings, and `--json` prints them as one JSON object. Artifacts go to `<runs>/<repo>-<pipeline>-<time>/`, where `<runs>` is `ISSUE2PR_OUT`, else the factory's `runs/`, else `~/.issue2pr`. See Telemetry for what a run records.

Validate the pipeline, or print it as a Mermaid flowchart:
```
./target/release/issue2pr validate
```
```
./target/release/issue2pr graph
```

Editor as a desktop program, on Linux. It needs WebKitGTK once:
```
sudo apt install libwebkit2gtk-4.1-dev
```

This builds what is missing and opens the editor in its own window:
```
./run.sh
```

Start it on another pipeline file:
```
./run.sh ~/pipelines/my-flow.toml
```

New asks where to save the new pipeline and creates the file straight away, so a pipeline always has a file. New, Open, Save and Save as work like in any desktop program: Open and Save as use the system file dialogs, and a pipeline can live in any folder as a `.toml` file. The window title shows the open file. Select a block or a line and press Delete or Backspace to remove it. Ctrl+S saves.

To reuse blocks, select one or more (Ctrl+click adds to the selection) and press "To library". They are saved under a name as a self-contained package, `library/NAME/`: `block.toml` holds the blocks and the lines between them, and `functions/` holds a copy of the code of every function block. The entry does not depend on the pipeline it came from, so that pipeline and its code files can change or be deleted.

"Saved" in the toolstrip inserts a copy into the pipeline that is open. Each copy is independent: it gets fresh ids, and each function block in it gets its own code file next to that pipeline (`functions/<block>.rs`). Editing a copy changes neither the library entry nor other copies. A pipeline must be saved before function blocks can be saved from it or inserted into it, so their code has a folder.

Editor in a browser tab instead, with no extra packages. The file dialogs are then drawn in the page, and browse the folders of the machine the server runs on:
```
./run.sh --browser
```

Both use the same backend and the same web editor. The backend only answers requests addressed to localhost, and it only reads and writes `.toml` files.

## Architect-first pipeline

`pipelines/architect2pr.toml` is `architect2pr(issue) -> pr`, run with `--pipeline pipelines/architect2pr.toml`. It starts with an architect instead of a researcher:

- **architect** (skill `architect`) maps the parts of the repository the issue touches, the patterns they follow and the active decisions (ADRs) that bind them, and expands the architecture when the issue needs new structure. It runs the researcher and the concept work as Claude Code subagents (the `subagents` service grants the `Agent` tool), and does the synthesis itself. It is read-only, and can query the wiki and the ADR store (`issue2pr adr query`).
- **wiki-architect** keeps the cited facts of its report in the wiki, as `wiki-research` does.
- **adr-gate** (`issue2pr adr gate`) stops the run when the architect drafted any ADR: the report starts with `ADRs: N`, and with N above 0 the drafts are saved in the run folder and the run fails with every draft in full and its approve command, before anything is planned. Only the user accepts an ADR, with `issue2pr adr approve` in their terminal. With N = 0 the report goes on unchanged.
- **plan** gets the issue and the architecture, and the rest is as in `issue2pr.toml`.

## Wiki

The wiki keeps facts about a repository, each tied to the code it cites, so that they can outlive the run that found them. It is a folder, one per target repository (such as `sw-factory/wiki/<repo>/`), named by `ISSUE2PR_WIKI`; unset, `run` and the `wiki`, `map` and `adr` commands use the factory's `wiki/<repo>/` (see Settings), and a run sets the variable for its blocks. For a command run by hand, `<repo>` is the folder name of the top level of the current git repository, or of the current folder outside git. So a linked worktree or a kept run worktree uses its own folder name (a command inside a run's `worktree` folder reads `wiki/worktree`), while `run --repo <subfolder>` names the wiki after the subfolder. There are four commands, `add`, `prune`, `query` and `check`; they run in the target repository (any folder of it):

```
ISSUE2PR_WIKI=/path/to/sw-factory/wiki/my-repo issue2pr wiki add < report.md
```
```
ISSUE2PR_WIKI=/path/to/sw-factory/wiki/my-repo issue2pr wiki prune
```
```
ISSUE2PR_WIKI=/path/to/sw-factory/wiki/my-repo issue2pr wiki query [TERM...] [--path PREFIX]... [--limit N]
```
```
ISSUE2PR_WIKI=/path/to/sw-factory/wiki/my-repo issue2pr wiki check [--all] [--model M] [--jobs N] [--limit N]
```

The shipped pipeline uses the wiki in four places. The `research` and `plan` agents are wired to the `wiki` service, so they can run `wiki query`: research starts with it, and the planner tries it to settle open questions. The step `wiki-research` adds the cited facts of the research before the plan gets it, and `wiki-implement` adds those in the **Wiki** section of the implementer's report (and any other cited bullet in it) before `verify-pr`.

Every run with the wiki on also prunes it at its start (see `wiki prune` below), after the worktree is prepared, checking against the run's worktree (with `--in-place`, the checkout as it is on disk). The run's log says how many entries were removed and how many merged.

To compare runs with and without the wiki, run with `ISSUE2PR_WIKI=off`: nothing is pruned, the two steps only pass their input on, and queries print `The wiki is off.`. A problem with the wiki never fails a run: when `wiki add` cannot add (for example on a malformed `entries.tsv`, or in a folder without a git commit), it prints a warning and still passes its input on, and when the prune at the start cannot run (a malformed `entries.tsv`, or no git repository), the log has a warning and the run goes on. `run.json` and `issue2pr report` show how much each run used the wiki (see Telemetry).

`wiki add` reads a report on stdin and writes it to stdout unchanged, so it can sit in a chain of commands. It keeps each cited fact, a bullet with indented lines below whose backticked pieces are the code the claim rests on:

```
- `src/lib.rs:16-30`: `count` walks the bytes once.
  It loops with `for &b in data {`.
```

The citation is `path:line` or `path:line-line`, followed by `:` and the claim. A bullet with no indented lines uses the backticked pieces of the claim; a bullet with no code at all is not kept. A code fragment is a backticked piece. A one-word piece (no whitespace, and at most one punctuation character besides `_` and `:`, such as `prune`, `Err` or `wiki::add`) says little about the code, so it is ignored when the bullet has any other piece. A bullet with only such pieces keeps them, and each must then be found as a whole word. A fact is valid while every fragment is still in the cited file, wherever it is and however the whitespace changed. Its line is that of its longest fragment. A fact that is stale when added is rejected. There is one entry per location (path and line): a fact replaces the entries with the same path and either the same current line or the same code, so the newest claim wins, and of several such bullets in one report the last wins. Claims are stored without the code they cite: backticked pieces of the claim that repeat the snippet are removed, together with a `/`, `...` or `…` between two of them. One-word pieces that are ignored as code stay, and a claim with nothing else left is kept as it is. The length of the cited range is kept (1 for `path:line` or a range that ends before it starts). The counts go to stderr. `ISSUE2PR_BLOCK` and `ISSUE2PR_RUN`, when set, are recorded as the block and run that reported the facts; the runner sets them for every block.

`wiki prune` first drops the ignored one-word pieces from stored entries and strips the cited code from stored claims. It merges the entries that then share path and current line, or path and code (the newest wins); stale entries have no current line, so they merge only by code. Then it removes the entries that are stale and whose commit is in `HEAD`. It prints how many it removed and how many it merged. Stale entries from other commits, such as unmerged branches, are kept. All three commands check the files as they are on disk, uncommitted changes included. Nothing locks the file, so two writers (`add`, `prune`, or the prune at a run's start) running at the same time can lose entries.

`wiki query` is how agents read the wiki: a service block that allows `Bash(issue2pr wiki query:*)` gives an agent the command as a tool. It shows only valid entries, each at the line where its code is now, grouped by file and sorted by path and line. An entry covering more than one line shows as `L<start>-<end>`, where the end is the current start plus the length minus 1:

```
## src/lib.rs
L7: `Counts` holds one input's counts and derives `Default`.
  `pub struct Counts { pub lines: usize, pub words: usize, pub bytes: usize, }`
L120-134: `format_row` accepts any number of columns.
  `pub fn format_row(values: &[usize], width: usize, name: Option<&str>) -> String`
```

An entry matches when any `TERM` is in its path, claim or code, ignoring case, or when its path starts with a `--path` prefix (relative to the repository root, case-sensitive). With neither terms nor prefixes the command prints an index instead: each file with its number of valid entries, then the total. At most `--limit` entries (default 40) are shown, followed by how many more matched. Everything after `--` is a term. When stale entries, or entries whose code does not support their claim (see `wiki check`), were hidden, the last lines say how many. With the wiki off (`ISSUE2PR_WIKI` empty or `off`, or unset with no factory) the command prints `The wiki is off.`, and with no entries `The wiki is empty.`; neither is an error.

The entries are in `entries.tsv`: a header line, then one line per entry with these tab-separated columns. In the text columns a backslash, a tab and a newline are written as `\\`, `\t` and `\n`.

| Column | What it holds |
|---|---|
| `path` | The cited file, relative to the repository root |
| `line` | The line of the longest piece of code when the entry was added |
| `lines` | The length of the cited range, 1 for a single line |
| `snippet` | The pieces of code, one per line |
| `claim` | What is said about the code, without the code it cites |
| `commit` | `HEAD` when the entry was added |
| `block` | `ISSUE2PR_BLOCK` |
| `run` | `ISSUE2PR_RUN` |
| `added` | Time added, in milliseconds since the Unix epoch |
| `verdict` | What `wiki check` said, as `supported` or `unsupported`, the checker version (`v2`) and a hash of the code it judged; empty when not checked yet |
| `offset` | How many lines the cited range starts above `line`, so the range moves with its code |

A file with the old eight columns (no `lines`) is still read, each row counting as 1 line, and so are one with nine (no `verdict`, each row unchecked) and one with ten (no `offset`, each range starting at its longest fragment). The next write uses eleven columns.

`wiki add` keeps the cited range where the agent put it: when the longest fragment is inside `path:N-M`, the range starts `offset` lines above it, wherever the fragment moves. Otherwise the range starts at the fragment. `wiki query` shows the range from that start.

`wiki check` asks a small model whether each entry's cited lines support its claim. A matching snippet proves the code is there, not that the claim is true. For each valid entry the check reads the whole cited range from the current file (located through the fragments, as validity is, `lines` long, at most 200 lines shown), so a citation should hold all the code its claim rests on. The model sees only the claim and those lines: no path, no other entry, no tools, no MCP servers and no CLAUDE.md (it runs with its own short system prompt in an empty folder). The prompt tells it that anything the lines do not show makes the claim unsupported. It must answer with a short reason and then a last line that is exactly `SUPPORTED` or `UNSUPPORTED`; any other reply is a failure, and the entry stays unchecked. The verdict goes in the `verdict` column of every entry with that claim and code. By default only entries without a current verdict are asked; `--all` asks every valid entry again. Stale entries are skipped. `--model` defaults to `haiku`, `--jobs` (calls at once) to 4, and `--limit` caps the number of calls. It runs `claude -p` with `ANTHROPIC_API_KEY` removed, so it always uses the subscription login, never API credits. Each judged claim prints one line (verdict, `path:start-end`, claim, reason), then a summary. Verdicts are saved every 10 claims and at the end, re-reading the file first, so a stop loses little and entries added meanwhile are kept. Each call appends one JSON object to `checks.jsonl` in the wiki folder: time, model, checker version, path, range, claim, code, verdict, reason (or error), the raw reply, cost, usage and wall time.

A verdict counts only while it is current: made by this version of the checker (verdicts of the first checker, which judged the fragments alone, and bare `supported`/`unsupported` values count as unchecked) on the same cited code, whitespace aside. When the code in the range changes, the entry counts as unchecked again. `wiki add` of the same claim on the same code keeps the verdict, and a new claim, or a claim or snippet that `wiki prune` rewrites, starts unchecked. `wiki query` hides entries with a current `unsupported` verdict; they stay in the file, and the query log counts them. `map coverage` does not count them either.

Each query appends one JSON object to `queries.jsonl` in the same folder, so that runs can measure whether the wiki is used. Nothing is logged when the wiki is off or its folder does not exist. A query that cannot be logged is still answered, with a warning on stderr.

| Field | What it holds |
|---|---|
| `time` | Time of the query, in milliseconds since the Unix epoch |
| `run` | `ISSUE2PR_RUN`, or null |
| `block` | `ISSUE2PR_BLOCK`, or null |
| `terms` | The terms, as given |
| `paths` | The `--path` prefixes, as given |
| `matched` | Valid entries that matched; for the index, all valid entries (unsupported ones excluded in both) |
| `shown` | Entries printed; 0 for the index |
| `stale` | All stale entries in the wiki, whether or not they would match |
| `unsupported` | All valid entries hidden because their current `wiki check` verdict is unsupported |

### Mapping a whole repository

The wiki can also be built for a whole repository from its code alone, without trusting its docs (design: `designs/repo-mapper.md` in the project files). The first part is the skeleton, which involves no model:

```
issue2pr map units [--repo DIR] [--split N] [--stdout]
issue2pr map coverage [--repo DIR] [--json]
```

`map units` cuts the repository (`--repo`, else the current folder) into units and writes `units.tsv` in its wiki folder, or to stdout with `--stdout`. It takes the files git lists (tracked, and untracked ones that are not ignored) and leaves out prose (Markdown, plain text, reStructuredText and the like, README, LICENSE, CHANGELOG, and anything under `docs/` or `doc/`), lock files, binaries and empty files; manifests such as `Cargo.toml`, `package.json` and `requirements*.txt` are kept. Each file is one unit, unless it is estimated above `--split` tokens (default 50000, or `ISSUE2PR_MAP_SPLIT`). Such a Rust file is cut into its items with tree-sitter, and an item still above the budget (an impl, a trait, an inline module) into its own items; any other file is cut into chunks of whole lines. A unit that cannot be cut further is kept with a warning. Rust units get the units they use, from `use` declarations, paths, called functions, types and capitalised names, resolved through the crates and modules of the repository's `Cargo.toml` files (module files by the usual `src/` layout; `#[path]` and macros are not followed). Names from outside the repository, and method calls on values, are not resolved.

`units.tsv` has a header line, then one unit per line, tab-separated:

| Column | What it holds |
|---|---|
| `id` | `path` for a whole file, `path#name` for an item (`path#Type`, `path#Type::method`, `path#impl Trait for Type`, `path#tests::it` in an inline module), `path#L<first>-<last>` for a chunk; `~2`, `~3` mark repeats. Never holds a tab or a comma |
| `path` | The file, relative to the repository root |
| `first_line`, `last_line` | The lines, from 1, inclusive; an item's attributes and doc comments count |
| `kind` | `file`, `manifest`, `module` (a whole Rust file or an inline module), `fn`, `type` (struct, enum, union, type alias, trait), `impl`, `test` (a `#[test]` function, a `#[cfg(test)]` module, or a file under `tests/` or `benches/`), or `item` (const, static, `macro_rules!`) |
| `tokens` | The estimated tokens of its lines (characters / 4) |
| `deps` | The ids of the units it uses, comma-separated, empty for none |

`map coverage` reads `units.tsv` and `entries.tsv`, checks each entry against the code, and prints the share of units (and of their tokens) that at least one valid entry cites, then each unit none cites. An entry cites a unit when its lines, where its code is now, overlap the unit's lines. Stale entries do not count, nor do entries with a current `unsupported` verdict (see `wiki check`). An entry's lines are its cited range where its code is now. When the mapping ledger `map-jobs.tsv` is in the wiki folder, each uncited unit also shows its last state there, and the count of uncited units marked `done` or `empty` is printed. `--json` prints the same as a JSON object.

The second part, `issue2pr map run`, fills the wiki from the units with agents that are stopped before they would compact. It reads `units.tsv` in the wiki folder and runs in the target repository, or on `--repo DIR`:

```
issue2pr map run [--repo DIR] [--since COMMIT] [--blank-comments] [--max-jobs N] [--plan]
```

- **Jobs.** The queued units are ordered leaves first by their `deps` and packed into jobs. A job's input is its units' code, numbered by line, plus the wiki facts of their dependencies outside the job; it fits the same input budget as the runner's agents (`ISSUE2PR_WINDOW` × `ISSUE2PR_RATIO`, minus Claude's overhead for Read, Grep and Glob, the memory files, the role and the `mapper` skill). Facts that do not fit are left out, code never is. A unit too big for any job is split into line chunks `path#L<a>-<b>`. The jobs are packed again after each one, so a job gets the facts the jobs before it added. `--plan` prints the jobs and runs none.
- **Workspace.** The agents work in a worktree of the repository at `HEAD`, in the run folder, with prose removed: Markdown, reStructuredText, text and similar files, `README`, `LICENSE`, `CHANGELOG` and the like, and every `docs/` and `doc/` folder. `--blank-comments` also blanks whole-line comments (`//`, `/* */` and `#` by language), keeping every line in its place. A unit whose file is not there is `skipped`.
- **Agents.** One fresh `claude -p` per job (`ISSUE2PR_MAP_MODEL`, else `ISSUE2PR_MODEL`, else `sonnet`) with the `mapper` skill and only Read, Grep and Glob. It writes one report per unit as it goes, `UNIT <id>` followed by cited bullets, or the line `none: <why>`. The runner reads the agent's message stream as it arrives and sends each report through the same code as `wiki add` at once (block `mapper`, run = the run folder's name), so a stop loses nothing.
- **Hard stop.** Claude Code's compaction is turned off for the agents (`DISABLE_AUTO_COMPACT`, `DISABLE_COMPACT`). The runner adds up each request's context; when it reaches `ISSUE2PR_MAP_STOP` (default 0.85 × `ISSUE2PR_WINDOW`), or Claude Code still begins to compact, it kills the agent and everything it started. The units the agent did not report go back to the queue and next run alone; a unit whose agent was stopped while it ran alone, with nothing reported, is split in two. A unit fails after `ISSUE2PR_MAP_ATTEMPTS` (default 3) attempts. An agent that never gets to a first request (no login, no `claude`) stops the whole run and leaves the queue as it was.
- **Ledger.** `map-jobs.tsv` in the wiki folder has one line per unit: `unit`, `state` (`queued`, `running`, `done`, `empty`, `split`, `failed`, `skipped`), `job`, `run`, `attempts` and `note`. It is written after every report, so a run can stop at any point: the next one picks up the queue, and units left `running` are queued again. `--max-jobs N` stops after N jobs. `--since COMMIT` queues again the units of the files changed since that commit.
- **Records.** The run folder (`<ISSUE2PR_OUT>/<repo>-map-<time>/`) holds `run.log`, each job's stdin (`job-NNNN.stdin.md`) and message stream (`job-NNNN.jsonl`), and `events.jsonl` with one `map_job` event per job: units, estimated input, first and peak context, whether and why it was stopped, units reported, entries added and units queued again.

## ADRs

Architecture decision records (ADRs) are kept in the folder `adr/` inside the wiki folder, one decision per file, named `ADR-NNN-YYYY-MM-DD-slug.md`:

```
# ADR-012: One owner per UART (2026-11-29)

ADR-012 - Status: accepted
Tags: uart, ownership
Paths: src/uart/, crates/core/src/run.rs
Supersedes: ADR-004

## Context
...
## Decision
...
## Rejected
...
## Consequences
...
```

The statuses are `accepted`, `promoted`, `superseded` and `rejected`. `Tags` and `Paths` are comma-separated and required, and a path ending in `/` covers a folder. The `Supersedes` and `Promoted to: <path>` lines are optional; a draft can carry `Promoted to`, and no command adds it. All four sections are required, and no other `## ` heading is allowed. A file may have at most `ISSUE2PR_ADR_BYTES` bytes.

Like `wiki`, the `adr` commands need no pipeline file, and use the same wiki folder as the `wiki` commands (`ISSUE2PR_WIKI`, else the factory's).

### Drafts and the gate

An agent that cannot write files carries its drafts in its report: a line `ADRs: N`, and a section `## Draft ADRs` with each draft in full, headed `# ADR-draft-N: Title (YYYY-MM-DD)`, with the line `Status: proposed`, then `Tags`, `Paths`, an optional `Supersedes` and the four sections. A draft ends at the next draft, at another `# ` heading, or at a `## ` heading that is not one of the four.

`issue2pr adr gate` is a step command that reads such a report on stdin. With `ADRs: 0`, or no `ADRs:` line, it writes the report to stdout unchanged. With drafts, it writes each to `<run>/adr/draft-<slug>.md` (`ISSUE2PR_RUN_DIR`), prints each in full to stderr with the command that approves it, adds it to the pending list `adr/pending.tsv`, and exits 1, so the run stops. `issue2pr adr pending` prints every draft that waits for approval, in full, with its approve command. Approving a draft takes it off the list, and deleting its draft file discards it. A wrong count, a draft with a bad shape or one over the size limit is an error, and nothing is written.

### Approval

Only the owner approves, in a terminal. No pipeline calls these commands and no service grants them:

```
ISSUE2PR_WIKI=/path/to/wiki issue2pr adr approve <draft-file> [--note TEXT]
```
```
ISSUE2PR_WIKI=/path/to/wiki issue2pr adr status <ADR-NNN> <status> [--by ADR-MMM]
```

Both show the ADR in full and ask `[y/N]` on `/dev/tty`, so the answer cannot be piped. They refuse without a terminal, and when `ISSUE2PR_RUN` is set. `approve` gives the draft the next id, sets `Status: accepted` and writes it into `adr/`. The ADRs it supersedes get the status `superseded` and move to `adr/archive/`, otherwise unchanged. `status` changes the status line; superseded and rejected ADRs move to the archive, accepted and promoted ones move back. `--by` names the ADR that supersedes it.

Each change appends a row to `adr/approvals.tsv`, tab-separated: id, the file's sha256, status, time in milliseconds since the Unix epoch, and note. **A file counts as an ADR only if the last row for its id has the file's current sha256.** A file without a row, or edited after its approval, is never returned by a query. `issue2pr adr check` lists such files, files over the size limit, and more than 20 active ADRs, and exits 1 when there are any.

### Querying

```
issue2pr adr query [TERM...] [--path P]... [--archive]
```

A service that allows `Bash(issue2pr adr query:*)` gives an agent the command as a tool. With neither terms nor paths it prints an index of the active ADRs (`accepted` or `promoted`): id, title, tags and paths. Otherwise it prints the full text of each active ADR whose title, tags or body contains a term, ignoring case, or with a path that overlaps a `--path` (one is a prefix of the other). `--archive` also searches the archive, and marks what comes from it.

### Query and miss logs

Each query appends a line to `adr/queries.jsonl` with `time`, `run`, `block`, `terms`, `paths`, `archive` and `ids` (the ADRs shown; the index counts as showing the ADRs it lists). Nothing is logged when there is no `adr/` folder.

When a run ends, each active ADR whose paths overlap the run's changed files, but that none of the run's queries showed, gets a line in `adr/misses.jsonl`: `time`, `run`, `id`, the overlapping `files`, and the `terms` of the run's ADR queries, which are candidates for aliases. Only committed changes are compared.

## Telemetry

Every run records what happened in its artifact folder, so runs can be analysed and compared afterwards. Nothing extra needs to be switched on.

| File | What it holds |
|---|---|
| `run.log` | Every `issue2pr:` log line of the run. |
| `events.jsonl` | One JSON object per event, written as it happens, so a stopped run keeps what it got to. Events: `graph_start` (first: the blocks that will run, in order; a subsystem emits its own, with its `scope`), `block_start`, `block_end` (time, outputs with sizes and where each goes downstream), `step` (command, exit code, time), `agent_call`, `context`, `compaction`, `feedback`, `pass`. |
| `run.json` | The summary: result, timing, inputs, model, settings, the sw-pipeline commit, the pipeline file's git hash, the target's remote and base commit, the wiki folder (`wiki`, null when off), per-agent totals, every block, and the outcome. |
| `<call>.jsonl` | Every message of one agent call, from `claude --output-format stream-json`: each tool call and result, and each request's token usage. `<call>.json` is the final result message. |
| `<call>.prompt.md`, `<call>.stdin.md`, `<call>.out.md` | What each agent call was asked, what it got on stdin, and its answer. Calls are named after the block, plus `-compactN` or `-feedbackN`. |
| `<agent>.context.md` | Exactly what an agent saw: the appended skills, the prompt and the input, with token estimates. |
| `<agent>.input.raw.md` | The agent's input before compaction (`.roundN` after a feedback round). `<agent>-compactN.out.md` is the input after each compaction. |
| `<block>.<port>.md` | The package a block sent downstream. After a feedback round, `<block>.<port>.v0.md` is the original and `.vN.md` each rewrite. |
| `<step>.stderr.txt` | A step's stderr, when there was any. |
| `outcome-tests.log` | `cargo test` output of the result (see below). |

An `agent_call` event has the call's turns, time, token usage, list-price cost (nothing is billed per token on a subscription login), permission denials and what was denied, the tools and MCP servers the session started with, tool calls by tool, failed tool results, the context of each model request (`contexts`, `first_context`, `peak_context`), and the start-of-task estimate next to the real first context (`est`, `est_vs_real`). The estimate counts the repository's own `CLAUDE.md` files and their `@` imports (`est.memory`) apart from Claude's overhead, since they differ by repository. That shows how good the context check is.

The implementer ends with a report: a `Status: done | partial | blocked` line and a `Deviations: N` line, then the PR, each plan step as done, changed or skipped, every deviation from the plan with its reason, verification results and open issues. The report is the `implement.log` package. Any agent's final answer that starts with those two lines has them recorded as `report` in its `agent_call` event, and the last one becomes `last_report` in `run.json` and the status column of `issue2pr report`.

After the run, the outcome is measured in the result before the worktree is removed: commits and diff since the base commit, the changed files, and for a Cargo project the `cargo test` pass and fail counts (`ISSUE2PR_OUTCOME_TESTS=0` turns that off, and `ISSUE2PR_OUTCOME_TEST` sets another command). When no test binary reported (the tests did not build, as a plain `cargo test` does not for a crate that builds for an embedded target), `ran` is false, and `report` shows "no run" instead of 0 passed. A PR URL in the outputs becomes `pr_url`.

`summary.wiki` in `run.json` says what the run did with the wiki; it is null when the wiki is off.

| Field | What it holds |
|---|---|
| `entries_start` | Entries in `entries.tsv` when the run started, stale ones included; null when the file could not be read |
| `pruned` | Stale entries removed by the prune at the run's start (after `entries_start` was counted); null when the prune failed |
| `entries_end` | The same when the run ended |
| `queries` | Lines of `queries.jsonl` whose `run` is this run |
| `shown` | Entries those queries showed |
| `blocks` | `queries` and `shown` for each block that queried |

`summary.adr` says the same for the ADRs (see ADRs): `queries`, the number of ADR queries the run made; `ids`, the ADRs they showed; and `misses`, the ADRs logged as missed. It is null when the wiki is off or has no `adr/` folder.

Each run also appends one line to `<runs>/runs.jsonl`. Two commands read it:

```
./target/release/issue2pr report
```
```
./target/release/issue2pr harvest
```

`report` prints a table of the last runs (`--last N`, `--json`): result, time, turns per agent, peak context, estimate-to-real ratio, permission denials, compactions and feedback rounds, wiki queries (`wiki q`; `-` when the wiki was off; `3 (-2)` is 3 queries and 2 entries pruned), diff, tests and the PR, with averages below. `harvest` asks `gh` for the current state of each run's PR and saves it as `pr.json` in the run folder: open, merged or closed, merge time, reviews, comments, commits and CI checks. Merged and closed PRs are skipped unless `--all` is given. `report` shows what `harvest` found.

### Analysis

```
./target/release/issue2pr analyze
```

`analyze` goes deeper than `report`, from the run folders themselves (`run.json`, `events.jsonl`, each agent's transcript and the context files), and runs by itself at the end of every run, so the analysis never goes stale. It writes `analysis.json` in each run folder and a cross-run `analysis.md` in the runs folder (`--stdout` prints it, `--json` prints the per-run data). Because it only reads what runs left, improving the analysis and running it again updates every old run too. It covers:

- **Time and tokens per stage and per tool call**: each call is classified as read, edit, build/test, vcs, github, scratch or other, with its time and the context tokens its result added to the next request (the growth between two requests, less the model's output, spread over that request's tool results by length).
- **Waste**: calls that were denied, failed (except expected ones, such as `gh pr view` before a PR exists), re-read a file with no edit in between, or repeated a command with no edit in between.
- **Context between agents**: what each agent was given (by source package), its starting and peak context, what it sent on, the estimated against the real starting context, and how much of the research the plan used (research `path:line` citations whose lines the plan refers to, cited files and code spans found again in the plan, and files the planner re-read).
- **Friction**: every denied or failed call with its cause (compound command, shell variable, quoting check, not allowlisted, non-zero exit).
- **Plan against outcome**: files changed but not planned and planned but not changed (a folder or glob the plan names, such as `src/chips/gen/*.rs`, plans every file under it; lines such as "no change to ..." plan nothing), the plan's steps against the implementer's report, and whether the tests the plan names appear in the diff (read from the target repository, or the factory's `repos/` copy of it). Generated files are counted apart, so that a run that regenerates code still shows which hand-written files went beyond the plan: a file is generated when its first lines say so (`@generated`, "do not edit", "generated by") or when it matches `ISSUE2PR_GENERATED`.
- **Before and after**: consecutive runs where an agent's skill, prompt or tool set changed, and repeats with the same inputs and configuration, which show the noise. With a handful of runs these are anecdotes, not statistics.

Claude Code's own OpenTelemetry export can be switched on as well: with `ISSUE2PR_OTEL_ENDPOINT` set to an OTLP collector (for example `http://localhost:4317`), every agent call sends Claude Code's metrics and events there. Each one is tagged with `issue2pr.run`, `issue2pr.block` and `issue2pr.call`, which also happens when `CLAUDE_CODE_ENABLE_TELEMETRY=1` is set by hand.

## Tests

Rust tests (validation, and end-to-end runs against stub `claude` and `gh` scripts, with no model calls):
```
cargo test
```

Browser smoke test (start `sw-server` with the stubs on `PATH` and a scratch copy of the pipeline folder first, see `web/smoke.cjs`):
```
cd web && SMOKE_URL=http://127.0.0.1:8787 node smoke.cjs
```

## Factory folder

The tool keeps what it works with and produces in a separate folder, the factory:

```
sw-factory/
  settings.toml   default values for the ISSUE2PR_* and SW_PIPELINE_* variables below
  pipelines/      pipeline files; pipelines/issue2pr.toml is the default pipeline
  library/        saved blocks
  runs/           one folder per run, and runs.jsonl
  cache/          compiled function blocks
  editor/         the desktop editor's web view data
  repos/          a good place for clones of target repositories
```

Everything a run leaves goes in its run folder: the git worktree, the agents' scratch files and Claude Code's caches (`tmp/` and `cache/`, as each agent gets `TMPDIR` and `XDG_CACHE_HOME` there), and, moved there when the run ends, Claude Code's own transcript, file-history and session-env files for the run's sessions (`claude/`). `issue2pr tidy` does the same for runs made before this. Claude Code's login and settings stay in `~/.claude`.

Settings for one target repository go in a `[repos.NAME]` table of `settings.toml`, where NAME is the repository's folder name. They apply to runs on that repository and to `wiki` and `adr` commands run in it, and win over the file's top-level settings; the environment still wins over both:

```toml
ISSUE2PR_MODEL = "sonnet"

[repos.ferrohal-stm32]
ISSUE2PR_OUTCOME_TEST = "cargo test --lib --features stm32f401re --target x86_64-unknown-linux-gnu"
ISSUE2PR_REPO_TOOLS = ["Bash(checks/run.sh:*)", "Bash(python3 -I tools/*)"]
```

In a tool pattern, `:*` matches whole words only: `Bash(python3 -I tools/:*)` allows `python3 -I tools/` followed by a space, so it never allows `python3 -I tools/check_names.py`. Use `*` for "anything here", as in `Bash(python3 -I tools/*)`. A run warns about a `:*` pattern that ends in `/`.

The factory is `SW_FACTORY`, or else a folder named `sw-factory` next to this checkout. Without one, the tool uses its own `pipelines/` and `library/` and `~/.issue2pr`. In `settings.toml`, each line is a variable, like `ISSUE2PR_MODEL = "sonnet"`; a variable set in the environment wins over the file.

## Settings

| Variable | Default | Meaning |
|---|---|---|
| `ISSUE2PR_PIPELINE` | `pipelines/issue2pr.toml` | Pipeline file (or `--pipeline`) |
| `ISSUE2PR_MODEL` | `sonnet` | Model for every agent |
| `ISSUE2PR_WINDOW` | 1000000 | Context window in tokens |
| `ISSUE2PR_RATIO` | 0.4 | Maximum share of the window occupied at the start of a task |
| `ISSUE2PR_OVERHEAD` | measured | Claude's own system prompt and tools, in tokens. Unset, it is learned per tool set from the last 20 runs under `ISSUE2PR_OUT` (median of real first-request context minus the estimated pipeline text, plus 10%), with defaults of 7000 for read-only agents and 11000 for agents with Edit, Write or Bash until a tool set has been measured. Set, it is one number for every agent. Each `agent_call` event records the value used and where it came from (`est.overhead`, `est.overhead_source`) |
| `ISSUE2PR_ROLE_BUDGET` | 150 | Maximum tokens for a job role |
| `ISSUE2PR_JOB_BUDGET` | 20000 | Maximum tokens for role plus skills |
| `ISSUE2PR_COMPACT_TRIES` | 2 | Compaction attempts before feedback |
| `ISSUE2PR_SKILLS` | `./skills` | Skill folder |
| `ISSUE2PR_OUT` | factory `runs/`, else `~/.issue2pr` | Where run artifacts go |
| `ISSUE2PR_AGENT_TIMEOUT` | 1800 | Seconds one agent call may take before it is stopped and the run fails |
| `ISSUE2PR_STEP_TIMEOUT` | 300 | Seconds one step command or function block may take |
| `ISSUE2PR_OUTCOME_TESTS` | 1 | Run the tests in the result after the run (0 turns it off) |
| `ISSUE2PR_OUTCOME_TEST` | `cargo test` (Cargo projects only) | The outcome's test command, split at whitespace, such as `cargo test --lib --features stm32f401re --target x86_64-unknown-linux-gnu` for a crate that builds for an embedded target by default. Set, it runs in any repository |
| `ISSUE2PR_BLOCK_ENV` | none | Variables for every agent, step and function block, one `NAME=value` per line (or a list in `settings.toml`), such as a checker's path that the repository's scripts read. `PATH=dir` puts `dir` in front of the PATH |
| `ISSUE2PR_REPO_TOOLS` | none | Tools added to every agent that can change files (has Edit or Write): the repository's own check commands, such as `Bash(checks/run.sh:*)`. One per line, or a list in `settings.toml` |
| `ISSUE2PR_OUTCOME_TIMEOUT` | 900 | Seconds that `cargo test` may take |
| `ISSUE2PR_GENERATED` | unset | Path patterns of generated files for `analyze` (`*` within a folder, `**` across folders), a TOML array or a space-separated list; best set per repository in `[repos.NAME]` |
| `ISSUE2PR_OTEL_ENDPOINT` | unset | OTLP endpoint for Claude Code's OpenTelemetry export |
| `ISSUE2PR_OTEL_PROTOCOL` | `grpc` | OTLP protocol (`grpc`, `http/protobuf` or `http/json`) |
| `ISSUE2PR_WIKI` | factory `wiki/<repo>/`, else off | Wiki folder; `off` or empty disables it. A relative path is relative to the current folder. A run creates the folder if it is missing. The `wiki` and `adr` commands run by hand use the same default and create nothing when only reading. With the wiki off, the `wiki` commands say so, and the `adr` commands other than `gate` fail |
| `ISSUE2PR_ADR_BYTES` | 12000 | Largest size of one ADR file or draft, in bytes (see ADRs) |
