# Contributing to ookcite-mcp

Thank you for contributing to **ookcite-mcp** (part of **TurtleTech ehf**).
All repositories follow the canonical [TurtleTech Developer Standards](https://github.com/TurtleTech-ehf/ttech-dev-standards).

## Branching & Commit Conventions

1. Branch from `develop` using a descriptive topic branch (`feat/<slug>`, `fix/<slug>`, `docs/<slug>`, `security/<slug>`).
2. Write every commit message using **Conventional Commits** (`feat:`, `fix:`, `security:`, `perf:`, `refactor:`, `docs:`, `test:`, `build:`, `ci:`, `chore:`, `style:`).
3. Verify your commits locally before opening a pull request:

```bash
cog check --from-latest-tag --ignore-merge-commits
```

4. Releases merge `develop -> main` (`--no-ff`) and cut annotated SemVer tags (`vX.Y.Z`) via `cog bump --auto`.

## Pull Request Checklist

Before requesting review, self-review your full `git diff` against our five technical review axes:
- **Complexity:** Is accidental scaffolding removed?
- **Comprehensibility:** Can another engineer understand the code directly without guesswork?
- **Risk & Reversibility:** Are migrations, schema changes, and rollback steps documented?
- **Robustness:** Are bounds, errors, and failure modes handled cleanly?
- **Verifiability:** Do tests verify real invariants (not tautological assertions), and did formatters/linters/tests pass?

## Security

Never commit secrets, credentials, or live tokens. See `SECURITY.md` for coordinated vulnerability reporting.
