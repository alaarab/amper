# Working on Amper

Use [GitHub](https://github.com/alaarab/amper) for development. Use
`gh issue list` and `gh issue view` to find context. Follow
[CONTRIBUTING](CONTRIBUTING.md) and [the release guide](docs/releases.md).

Start a feature branch from the active `release/<date>` branch. Run
`scripts/precheck`, a local `cargo check`, focused tests for the affected
crates and callers, and Clippy. Update the book and add regression tests.
Use `gh pr create --base release/<date>` with the actual branch name.
The lead opens the release PR into `engine`, the default branch. Check
GitHub Actions and run the full gate before release. No commit gets a
`gitboy/heavy` status at present, see `docs/releases.md`.

Describe Amper on its own terms. Never name another engine. Keep private
project names, host details, local paths, credentials and review evidence
out of tracked files and public logs. Run `scripts/audit-public` before
publishing. Report vulnerabilities privately as described in SECURITY.md.
