# Compatibility promises

Pin a release tag or exact crate version. Upgrade all Amper crates together.
Apply tested patches promptly. Near shipment, defer minor upgrades until
you have time to run the full regression suite.
These rules cover released versions. Development branches can change daily.

## What can a game rely on?

Public API includes reachable Rust items in publishable crates, re-exports,
macros, trait contracts, Cargo features, documented defaults and observable
behaviour, and documented CLI flags and exit codes. Adding a required trait
method or a variant to an exhaustive enum can break callers too.

Private modules, hidden implementation helpers, examples, editor internals
and explicitly experimental features are outside the guarantee. Rust binary
layout is not stable. Rebuild native plugins with the engine.

## Plan an upgrade

- Patches fix bugs only. They preserve API, defaults, file formats and MSRV.
  The 0.3 line has not kept to this: its patches add API and have changed
  defaults. Its changelog names each change.
- Before 1.0, minor releases can break compatibility. Each minor ships a
  migration chapter with before and after examples. For a break from 0.2,
  create or update `book/src/migrating-0.2-to-0.3.md` in the same change.
- Starting at 1.0, minor releases add compatible functionality. Breaking
  changes require a major release and a migration guide.

Ship a replacement alongside the old API. Mark the old item with
`#[deprecated(since = "0.3.0", note = "use open_scene instead")]`
and show the replacement in rustdoc and the changelog. Keep both for at
least one full minor release. An item deprecated in 0.3 can first disappear
in 0.4. An item deprecated in 1.2 stays through 1.x and for at least the
same overlap. For changes that cannot coexist, explain why in an RFC and
supply a migration path at a breaking release.

For example, suppose a loader renames a function in 0.3. During overlap,
both calls compile. Change the call before upgrading to 0.4.

```rust,ignore
// Before (0.2)
let scene = load_scene(path)?;
// After (0.3)
let scene = open_scene(path)?;
```

Nothing enforces these rules automatically yet. `scripts/precheck` compares
publishable crates with their last registry release and only warns, and until
a first registry release there is nothing to compare with. A downstream game
is built against each release. It proves that game compiles, not that every
public item is unchanged. Behaviour and defaults rest on the test suite.

Budget time to test gameplay, rendering and exports on a project copy.

The minimum supported Rust version (MSRV) is the workspace
`rust-version` (currently 1.100). Test the locked build on that compiler.
Raise it only at a minor or major release, with advance notice in the
changelog and toolchain setup instructions. Dependency updates follow the
same rule.

## Files on disk

Documented project, scene and asset source formats are public. Compatible
releases must read earlier files in the same compatibility line without
losing data. New fields need defaults. Preserve stable ordering on save.
A breaking format change needs a version check, an upgrade tool or explicit
conversion steps, and a fixture test. Reject unsupported newer versions
before writing. Back up the project before conversion. Older editors need
not read newer files.

Regenerate import caches and export bundles. Pin matching builds for network
peers and replays. Game-defined save schemas belong to the game.

Only the current minor line receives backported fixes, including security
patches. If a safe fix requires breaking compatibility, issue an advisory
with mitigations and ship the change at a breaking release.
