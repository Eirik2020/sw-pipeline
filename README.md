# sw-pipeline

A proof of concept for an agentic software pipeline: a GitHub issue goes in, and a pull request comes out.

`issue2pr` runs `research → plan → implement` as fresh `claude -p` agents. Each agent gets a job role, its skills, and a context budget. See [docs/design.md](docs/design.md) for the decisions behind it.

## Run

```
cargo build --release
```
```
cd /path/to/target-repo && /path/to/sw-pipeline/target/release/issue2pr 123
```

`issue2pr --graph` prints the pipeline as a Mermaid flowchart.

## Settings

| Variable | Default | Meaning |
|---|---|---|
| `ISSUE2PR_MODEL` | `sonnet` | Model for every agent |
| `ISSUE2PR_WINDOW` | 1000000 | Context window in tokens |
| `ISSUE2PR_RATIO` | 0.4 | Maximum share of the window occupied at the start of a task |
| `ISSUE2PR_OVERHEAD` | 50000 | Claude's system prompt and tools |
| `ISSUE2PR_ROLE_BUDGET` | 150 | Maximum tokens for a job role |
| `ISSUE2PR_JOB_BUDGET` | 20000 | Maximum tokens for role plus skills |
| `ISSUE2PR_COMPACT_TRIES` | 2 | Compaction attempts before feedback |
| `ISSUE2PR_SKILLS` | `./skills` | Skill folder |
| `ISSUE2PR_OUT` | `~/.issue2pr` | Where run artifacts go |
