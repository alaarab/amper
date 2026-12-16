# Using built-in help

1. Open a scene in the desktop editor. Press **F1**.
2. Type `Transform`. Exact names come first. Try `amper_edit::Transform` to narrow the results. Search for a phrase to find book pages and API descriptions together.
3. Click a result or use the up and down arrows. Scroll over the article or use Page Up and Page Down. Click a field or method to read its entry. Click its path to return to its type. Press Left to go back or Delete to clear the search.
4. Press Escape to return to the scene. Hover over a property label for half a second to read its description. Press F1 while hovering to open an indexed field. Write a `///` comment above an editable Rust field to supply that text.

## Open a web copy

1. Publish the mdBook output under `book/` and the Rust documentation under `doc/` on your site.
2. Set `AMPER_DOCS_URL` to the root URL before starting the editor.
3. Select a result and click **Open in online docs** or press Enter. API links use Rust documentation paths and member anchors. The local reference works offline without this setting.

## Check coverage

1. Add a public declaration and describe it with a `///` comment.
2. Run `cargo test -p amper_tools --lib editor::help::tests::coverage -- --nocapture`. The report lists declarations without descriptions. It checks source declarations across feature flags, including public members in internal modules. It recognizes the UI and client identifier macros and the footprint query macro. Other macro expansions and chained re-exports may be missing. Internal items may lack a public online page.
3. Remove entries from `crates/amper_tools/undocumented.txt` as you document existing items. CI rejects new omissions and stale entries.

## Script commands

1. Search for `Script::emit` to read the command signature and description. The editor bundles the command reference even in builds without scripting.
2. Check that your build includes the script editor before trying commands in a scene. In builds with scripting, the command list comes from the script crate.
3. If an API entry has no description, use its signature and follow the parent path. The coverage report lists missing descriptions. Online destinations require a matching build of the book and API reference.
