# Contribute to Amper

Read the [code of conduct](CODE_OF_CONDUCT.md). Use the
[private reporting instructions](SECURITY.md) for vulnerabilities.

1. Search the [project issues](https://github.com/alaarab/amper/issues).
   Include a minimal project and exact tag or commit in a bug report.
   For a large change, start with the [RFC process](GOVERNANCE.md).
2. Install Bash and Python 3.11+ for the maintenance scripts, including
   notice collection. Follow the [setup guide](book/src/getting-started.md)
   for Git, rustup, Linux packages and the `engine` clone. Run `rustup show`
   in the checkout to install the pinned toolchain.
3. List available branches with `git ls-remote --heads origin 'release/*'`.
   Use the lead's active `release/<date>` branch, including any batch suffix.
   If the choice is unclear, ask in the issue. Replace `BRANCH` in
   `git fetch origin BRANCH` with the full branch name, then run
   `git switch -c my-change FETCH_HEAD`.
   Run the smallest loop for the affected crate.
   For example, run `cargo check -p amper_core`, then
   `cargo test -p amper_core --lib`. Append a test name to narrow the run.
   Add a regression test and check it fails before the fix.
4. Check the [API policy](docs/api-stability.md). Update the book and
   migration notes with the code. Install mdBook with `cargo install mdbook --locked` (tested on 0.5.4).
   Preview with `mdbook serve book`.
5. Run `cargo fmt --all`, then
   `cargo clippy -p amper_core --all-targets -- -D warnings` for your
   crate (add `--features dev` for amper_client). Run `scripts/precheck`
   for formatting, repository rules and shell syntax. Install the optional
   API checker with `cargo install cargo-semver-checks --locked`.
   It compares publishable libraries with their registry releases.
   Set `CARGO_NET_OFFLINE=true` to
   use cached Cargo dependencies. Cold builds can use the full ten-minute comparison budget.
   A missing registry version means no comparison was possible. The first
   publication establishes the baseline. Until then compare a crate with
   `cargo semver-checks check-release -p amper_core --baseline-rev v0.3.25`.
   Reports are advisory before 1.0. Investigate warnings before review.
6. Make focused commits with a short sentence describing the change.
   Explain the reason in the body. Create a fork and replace `FORK_URL`
   with its Git clone URL in `git remote add fork FORK_URL`. Run
   `git push -u fork HEAD` and `gh pr create --base BRANCH --fill` against
   the active release branch. Link the issue and include checks and sanitized
   visual evidence. By contributing you license your work under MIT OR Apache-2.0.

GitHub Actions runs quick checks on pushes and PRs. The lead opens the
release PR with `gh pr create --base engine --head BRANCH`. The default
branch is `engine`. Require the **gitboy/heavy** status and passing Actions
on the release head before merging. The owner then runs the Release
workflow (`gh workflow run release.yml --ref engine -f version=X.Y.Z`), which
tags `vX.Y.Z` on the verified `engine` commit and publishes its changelog section.
See the [release guide](docs/releases.md) for commands and runner setup.

For browser changes, install the target with
`rustup target add wasm32-unknown-unknown`. Build both backends with
`cargo build --locked -p amper_client --features net,webgpu --target wasm32-unknown-unknown --config .cargo/simd.toml`
and `cargo build --locked -p amper_client --features net,webgl2 --target wasm32-unknown-unknown`.
Only the WebGPU build uses SIMD.

Run `python3 scripts/roadmap` from a checkout to reproduce the roadmap.
Edit the reviewed issue #196 snapshot in `docs/roadmap-0.3.md` when plans
change. Update the section counts in the script if the scope changes.
Review the generated book diff before committing both files.
