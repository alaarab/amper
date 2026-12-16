# Check a release from source

1. Install the build prerequisites in the repository README and Python 3.11 or newer.
2. From the repository root run `scripts/check-clone-build`. It clones the last commit,
   builds with the locked dependencies and runs the fast tests. Allow downloads
   from index.crates.io and static.crates.io.
3. To repeat one test suite, run `scripts/check-clone-build --step test -p amper_core`.
4. Before shipping a game, follow “Shipping a binary” in `docs/third-party.md`.
   Include the notices alongside your executable.
