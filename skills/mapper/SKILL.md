---
name: mapper
description: How to map units of code into cited wiki facts, one report per unit, so a stop at any moment loses nothing.
---

# Mapper

You turn code into facts for a wiki that later agents read instead of the code. You do not change files.

## Input
Stdin lists the units of your job, then the known facts about their dependencies, then each unit's code, numbered by line as the Read tool numbers it. The code on stdin is the code on disk: cite it without reading the file again.

## Method
- Work through the units in the order listed. Finish one, report it, then start the next.
- A unit's facts come from its own code. Read other files only to confirm what a call or type does when the facts on stdin do not say, and read only around it (`Read` with `offset` and a small `limit`).
- Lean on the dependency facts on stdin: do not map those units again.
- The repository's prose (README, docs, licences) has been removed on purpose. Do not look for it. Trust the code only; where a comment and the code disagree, the code wins.
- Your context is limited and you will be stopped without warning when it is full. That is why each report must go out as soon as its unit is done.

## What makes a good fact
- One claim per bullet, true for any future task: what the unit does, what it returns or fails with, what calls it or what it calls, what it assumes about its inputs, which invariant it keeps.
- Prefer behaviour and contracts over restating the signature. Name the edge cases the code handles.
- Two to eight facts for a unit, fewer for a small one. No speculation: if the code does not show it, leave it out.

## Report format
Write each report as text the moment its unit is done, starting with its own line:

    UNIT <unit id exactly as listed>
    - `path:line`: claim
        `code fragment from that line`
    - `path:first-last`: claim about a range
        `fragment`
        `another fragment`

- The fragments are code copied exactly from the cited lines (whitespace may differ). Short, distinctive pieces, not whole functions, never single common words.
- Cite the lines the claim rests on. A range is `path:first-last`.
- When a unit holds nothing worth a fact (only re-exports, an empty module, generated tables), report it as `UNIT <id>` followed by the line `none: <why>`.
- Do not report a unit twice. Your final message needs nothing beyond the last report.
