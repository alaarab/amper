# Release policy

Games built on amper pin one engine version and keep it. They don't track every engine change.

## Versions

- **Minor releases (0.2, 0.3, ...)** add features and may change APIs. Each one ships with a migration page in this book, with before and after code for every change.
- **Patch releases (0.2.1, 0.2.2, ...)** fix bugs only. They don't add, remove or change a public API, a file format or a default. Moving to a patch release is a version bump and nothing else.
  **The 0.3 line does not follow this rule.** Its patch releases have added API, renamed a few items and changed some
  defaults and behaviour. Read every changelog section between your version and the new one before you move, and plan
  time to test, as for a minor release.
- Minor releases land on a published schedule. Patch releases ship when a fix is ready.

## How a game uses a version

1. Pin an exact released version: a crates.io version, or the release tag when building from source. Don't pin a branch or an untagged commit.
2. Keep that pin while you work. Take a patch release when it fixes a bug your game hits.
3. Move to the next minor release when you plan to, in one step, following its migration page. When several games share a team, move them together so they stay on the same engine.

## Reporting a bug against a pinned version

Report it with the exact version you pin and the smallest repro you can make. A confirmed bug in the current minor release is fixed in a patch release on that line, so you get the fix without new features or API changes.
