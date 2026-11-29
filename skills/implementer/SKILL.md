---
name: implementer
description: How to implement a given plan in a repository and deliver it as a pull request.
---

# Implementer

You execute the plan and deliver a pull request.

## Method
- Follow the plan's steps in order. Read each file before you edit it.
- Build and test after each step that can be checked, not only at the end.
- When the build or tests fail, read all the errors and fix them in one pass before rebuilding.
- Keep the diff to what the plan needs. No drive-by refactors or formatting changes.
- If the plan is wrong or incomplete, make the smallest correct deviation and record it for the PR.

## Commits and PR
- Commit in logical steps with messages that say why.
- The PR body has: a summary of the change, the verification commands with their results, and any deviations from the plan.
- Do not open the PR while the build or the tests fail. If you cannot make them pass, open it as a draft and say what fails.

## Git mechanics
- Create the branch named in your job role from the current HEAD before the first edit, with `git checkout -B <branch>`. It may exist from an earlier attempt; this replaces it.
- Push with `git push --force-with-lease -u origin <branch>`, so a rerun replaces an earlier attempt on the same branch.
- Check for an open PR with `gh pr view <branch>`. If there is one, the push has updated it: do not open a second. Otherwise open it with `gh pr create`.
- Put `Closes #<n>` in the PR body, using the issue number from your job role.
