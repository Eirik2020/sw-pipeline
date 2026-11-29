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
| `crates/desktop` | `sw-pipeline`: a window around the web editor, plus system file dialogs. Optional: not built by a plain `cargo build`. |
| `web/` | React Flow editor. It talks only to the server's API, so it can be replaced. |
| `skills/` | Skills that agent blocks load. |
| `library/` | Saved blocks for reuse, one package folder per entry, written by the editor. |

## Model

- **Blocks:** `start`, `step` (a command), `agent` (job role + skills), `function` (Rust or Python code), `subsystem` (another pipeline), `service` (grants tools), `pass`, `fail`.
- **Ports:** name + direction (`in`/`out`) + type: `context` (data), `error` (failure) or `transaction` (request/response).
- **Lines** run from an `out` port to an `in` port of the same type.
- **An agent's tools** are exactly the tools of the services its transaction ports are wired to.
- **A valid pipeline** has at least one start, a pass and a fail. Every port is wired (a start block may be left unwired when only placeholders use it), the types match, a transaction has one responder, every pass is reachable from a start, and every `{name}` placeholder names an input.

## A pipeline is a function

A pipeline is called like a function or a program. Each `start` block is a named input, and each `pass` block a named output. Reaching the `fail` block is an error: the run exits with code 1 and the message on stderr.

- The shipped pipeline is `issue2pr(issue) -> pr`. `issue2pr signature` prints a pipeline's signature.
- Step commands and agent job roles can use the inputs as `{name}` placeholders, like `gh issue view {issue}`. A placeholder that is not an input fails validation.
- Function blocks get the inputs as environment variables: input `issue` is `PIPELINE_INPUT_ISSUE`.
- A subsystem block is a call of its inner pipeline, with the same contract: its input ports feed the inner start blocks, and placeholders inside use the inner pipeline's own inputs.
- The editor's run form asks for one value per start block.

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

Inputs can be given by position (`issue2pr run 123`) or by name (`--issue 123` or `--issue=123`). `--repo DIR` sets the folder the blocks run in (default: the current folder). One output prints as it is, several print under `## name` headings, and `--json` prints them as one JSON object. Artifacts go to `~/.issue2pr/<repo>-<pipeline>-<time>/` (or under `ISSUE2PR_OUT`).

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
| `ISSUE2PR_AGENT_TIMEOUT` | 1800 | Seconds one agent call may take before it is stopped and the run fails |
| `ISSUE2PR_STEP_TIMEOUT` | 300 | Seconds one step command or function block may take |
