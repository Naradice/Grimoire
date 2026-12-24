@AGENTS.md

## Claude Code

Claude Code reads `CLAUDE.md`, not `AGENTS.md`, so this file imports the shared project instructions above. Keep Claude-specific notes here only when they do not belong in the shared agent contract.

Nested `CLAUDE.md` files should follow the same pattern: import the nearest path-specific `AGENTS.md` and avoid duplicating shared instructions.

### Pull request reviews

A new pull request is reviewed as it is opened: post no review request comment for it, or it is reviewed twice. Put what to check in its description. After pushing changes, post a re-review request comment without asking first. This applies in every repository the project uses, and covers that comment only; merging, deploying and paid agent runs still need a person's approval.
