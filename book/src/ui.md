# UI

Amper's UI is retained: a screen is a tree of nodes loaded from JSON, laid out by Taffy and shaped by cosmic-text.
The game writes values into a model every frame and the UI draws the tree. There is also an immediate drawing path
for custom widgets, and a separate world-space pass for health bars, numbers and markers over the 3D view.

The UI skips quad uploads when the draw list is unchanged. It can upload up to eight separate
ranges when changes are far apart, so updating two counters can leave the quads between them alone.

## A screen is JSON

The smallest program in the engine loads this screen:

```json
{"screen":"hello","layer":"hud","root":{"box":{
    "style":{"size":["100%","100%"],"justify":"center","align":"center"},
    "children":[{"text":{"text":"Hello, Amper",
        "style":{"font_size":64,"colour":[0.92,0.96,1.0,1.0]}}}]}}}
```

The top-level object names the screen, the layer it belongs to and its root node. A box with `size` of
`100%` in both directions and `justify` and `align` set to `center` centres its only child. The child is a text
node with a literal string and a style. Colours are linear RGBA. Sizes are reference pixels at a 2560 by 1440
reference viewport, scaled by
`min(window_width / 2560, window_height / 1440) × user UI scale`. That default is
`UiScale::Reference`; a game that also runs on a phone can opt into the small-screen scaling below.

The layer is one of `hud`, `menu`, `modal` or `toast`. The UI keeps one stack of screens, sorted by layer so a
modal is above the HUD. `Ui::push` adds a screen and `Ui::pop` removes the top screen of a layer.
Placement storage grows with the visible nodes. The active modal can draw up to 32,768 quads even when the screens below it use their full budget.

A screen can also contain `image`, `nine` (a nine-slice), `button`, `toggle`, `slider`, `select`, `list`
(virtualised and keyed), `scroll`, `text_input`, `progress` and `custom` nodes. Layout supports flex and grid.
Styles can come from a theme file, and a style can define hover, pressed, focused, selected and disabled states, a gradient,
a text shadow, a text outline and a transition between states.

## Styling text

Use `text_gradient` to blend two colours down each line. The blend starts again after a wrap.
It multiplies the text colour, so use white to show the two colours as written.
This style adds a glow behind a soft shadow and keeps the outline sharp.

```json
{
  "font_size": 48,
  "colour": [1, 1, 1],
  "text_gradient": { "top": [1, 1, 1], "bottom": [0.4, 0.8, 1] },
  "text_glow": { "colour": [0.1, 0.6, 1, 0.7], "radius": 8 },
  "text_shadow": { "colour": [0, 0, 0, 0.6], "offset": [0, 3], "softness": 4 },
  "text_outline": { "colour": [0, 0.1, 0.2], "width": 1 }
}
```

Glow radius and shadow softness each take 0 to 16 reference pixels. A radius of zero hides the glow.
Omit `softness` or set it to zero for a hard shadow.
An outline adds eight quads per visible glyph. All eight share the same glyph tile.
An unchanged run keeps its tiles across frames. Drawing it keeps their atlas pages in use.
When the cache fills, visible letters that do not fit share one extra page of masks. They keep their size and
position. Colour letters on this page use the text colour, and letters may look softer if the masks need to
shrink. This page gets pixels only when needed. The next three frames each empty one cache page before drawing,
stopping as soon as all letters fit. If the cache is still full, the space needed by distinct visible glyphs determines when to try
again. When they look likely to fit, rounds start 16 frames apart. The gap doubles after each unsuccessful retry
up to 256 frames. Larger sets wait the full 256 frames. Once all letters fit, the gap resets to 16 frames.

With the `dev` feature, wrap a sequence of frames in `ui.measure_glyph_pages(|ui| { ... })`. Print the returned
report to see how many shared pages the distinct tiles would need together, including effects and gaps around
tiles. It lists each font, weight and pixel size separately. The rows share space, so their page counts need
not add up to the total. The number page and tiles too large for any page are listed separately.

## Loading a screen

`hello_window` loads its font and screen from bytes, so it needs no asset directory:

```rust,ignore
cx.ui
    .load_font(&DataPath::from_bytes("Inter-Regular.ttf", FONT, 0))?;
let screen = cx.ui.load_screen(&DataPath::from_bytes(
    "hello.screen.json",
    &br#"{"screen":"hello", ...}"#[..],
    0,
))?;
cx.ui.push(screen);
```

`DataPath` can name a file under the `data` root or carry bytes with a display name. The extra integer is a reload
id: a game that reloads a screen in a development build gives it a new id and the UI swaps the tree without losing
the screen's position in the stack.

A screen loaded from disk can refer to a theme and to named fragments. The filesystem loader resolves adjacent
`theme.json` and `fragments/<name>.json` files. Reloading a screen with the same name replaces its tree and keeps
its stack position. If the screen is closing, it leaves the stack at the original exit time.

## Animating a menu

Set `enter` or `exit` on a screen or inside a widget. The screen supplies the root defaults.
Push starts entry. Pop immediately hands the layer to the screen below and keeps drawing the outgoing
screen until exit finishes. `ui.replace(next)` does both on the incoming layer. Poll
`ui.transition_done(id)` for each screen after `Ui::update`.

```json
{"screen":"options","layer":"menu",
 "enter":{"fade":true,"slide":"bottom","duration":0.3,"easing":"ease_out"},
 "exit":{"scale":0.9,"fade":true,"duration":0.15,"input":"allow"},
 "root":{"box":{"children":[
   {"box":{"enter":{"fade":true,"delay":0.1,"duration":0.2,"stagger":0.05},
           "children":[{"button":{"label":"Audio"}},{"button":{"label":"Video"}}]}}
 ]}}}
```

Duration is required. Delay and stagger default to zero. Times are in seconds.
Times and scale must be finite and nonnegative. Slide travels one safe area width or height toward left, right, top or bottom.
Scale uses the top left corner. Easing accepts `linear` (default), `ease_out` and `ease_in_out`.
A positive stagger applies the animation to direct children in place of the parent. A child's own animation takes
precedence and still gets the stagger delay. Any blocking animation (the default) consumes UI events
through the end of that screen's phase. A screen reader can move the focus meanwhile, but not press.
With `allow`, input follows the active stack.
Reduced motion skips delays and caps duration at 50 ms. A new phase restarts from its declared endpoint.
## Styling a focusable row

Give a theme token a base look and the fields that change in each state.

```json
{"row":{"size":[280,56],"background":[24,31,45],
 "states":{"hover":{"background":[40,54,76]},"pressed":{"background":[16,22,32]},
           "focused":{"background":[36,74,114]},"disabled":{"colour":[128,133,145]},
           "selected":{"background":[26,96,84]}},
 "transition":{"seconds":0.12,"ease":"ease_out"}}}
```

A fragment can use `{"root":{"button":{"label":"Audio","style":"$row"}}}`.
Override a single state on the instance with
`{"fragment":"audio","style":{"states":{"focused":{"colour":[255,220,96]}}}}`.
For list rows, use the same style on the item button or an interactive box.
On enabled controls in the active focus layer, pressed and hover looks take priority over
focus, which takes priority over selection via `state_bind`. Unspecified states fall through.
A change during a blend starts from the current colours. Reduced motion caps the blend at 50 ms.

## Building a tabbed menu

Each screen starts on tab 0. Activating a button with `tab` selects it and shows matching
`panel` nodes. Other panels leave layout and navigation. Panels still respect their own visibility.
Give equally sized grid cells a fixed size and set `wrap_grid` on their parent to pack rows
from left to right, wrapping as the available width changes.

```json
{"box":{"children":[
 {"box":{"style":{"flex":"row"},"children":[
   {"button":{"tab":0,"label":"Items","style":{"selected_background":[24,96,80]}}},
   {"button":{"tab":1,"label":"Details","style":{"selected_background":[24,96,80]}}}]}},
 {"scroll":{"panel":0,"momentum":true,"scrollbar":true,"style":{"size":["100%",240]},
   "children":[{"box":{"style":{"wrap_grid":true,"size":["100%","auto"],"gap":8},
   "children":[{"for":{"count":40,"nodes":[{"button":{"label":"Item {i}","style":{"size":[128,56]}}}]}}]}}]}},
 {"text":{"panel":1,"text":"Details"}}
]}}
```

Scroll and list nodes can coast after a wheel or drag gesture. Reduced motion skips coasting.
A drag uses up to 80 ms of recent pointer movement to estimate release speed.
Hold still for a frame before lifting to stop the list.
The optional scrollbar shows the visible fraction and position in the node's text colour.
Use wheel or drag on content to move it. Over a list with nothing to scroll, the wheel
moves the page around it.

`MenuActions::dispatch` replays pointer presses and releases in order, even
when several taps arrive between frames. `Input::pointer_events` exposes
their positions and touch IDs. A cancelled touch never activates a button.

On a touch screen every scroll and list node follows a finger, also one that goes down on a button. A finger that
moves more than 10 logical pixels along the list scrolls it and presses nothing, also when it comes back. One that
stays, or moves sideways, presses when it lifts. A slider in such a list keeps its value while the finger scrolls; a tap or a sideways
move sets it. This needs `MenuActions::dispatch`; a mouse still drags rows only in a list with `momentum`.

Load `amper_ui::DIALOG_SCREEN` with `DataPath::from_bytes("dialog.json", DIALOG_SCREEN, 0)`.
Push it to dim the screen and trap focus, initially on Cancel. Handle `apply` or `cancel`
and pop the modal layer. Copy `crates/amper_ui/src/dialog.json` to customize the text or actions.
Call `Ui::focus` after pushing a modal to choose a different control. The first layout scrolls it into view.
A minimal variant uses the same layer and default focus.

```json
{"screen":"notice","layer":"modal","default_focus":"ok","on_back":"dismiss",
 "root":{"box":{"style":{"size":["100%","100%"],"background":[0,0,0,0.6],"align":"center","justify":"center"},
 "children":[{"button":{"id":"ok","label":"Got it","on":{"activate":"dismiss"}}}]}}}
```
## Checking text at several window sizes

Screen rules check the result of layout without changing it. A theme or style floor raises the
font size. The screen floor reports sizes below it in logical pixels. `no_truncation` checks
the final text metrics for text box clipping and ellipsis. Both checks default to off.

```json
{"screen":"notice","layer":"menu","min_text_px":16,"no_truncation":true,
 "root":{"text":{"text":"Connection restored","style":{"size":[120,44],"overflow":"ellipsis"}}}}
```

```sh
amper ui-check notice.json 1280x720 390x844 --auto --font body=Body.ttf
```

The native command composes every size at display scale 1 without a GPU. It defaults to reference
scaling and the test Inter face. Use `--auto` for automatic scaling and repeat `--font [ROLE=]FILE`
for production fonts. Supply scalar bindings with `--model sample.json`, for example
`{"title":"Settings","ready":true,"level":2,"volume":0.5}`. Screens needing custom widgets or list
data can use `ui.text_violations()` after composition in their host. Only placed text is checked.
Each failure includes the file, JSON pointer, expansion context and row when applicable.
The command exits unsuccessfully after reporting all failures. Dev builds log a node when
its failure flags change.
## Exploring the UI gallery

Run `cargo run -p amper_client --example ui_gallery` for an interactive sampler.
Use the pointer, Tab and Enter. Hover Replay motion for a tooltip, edit the mix name,
scroll the keyed list, cycle Stereo, adjust Output and toggle effects. The example uses
sample data and draws a waveform with a custom widget. It plays no audio.

`crates/amper_client/examples/ui_gallery/gallery.json` holds one screen. Its compact class
stacks the queue and mixer below 1150 logical pixels. Its wide class places them side by side.
The cover and track icons are generated at startup. The format badge uses a nine-slice.
The title combines a gradient and shadow, the status glows, the badge has outlined
lettering and the timer uses tabular digits. The effect controls share a parameterized
fragment. Two repeated level bars, a progress track and a radial meter show numeric bindings.

With the layout kit, state styles and screen transitions installed, append `-- --kit` to
switch between Queue and Grid, scroll with momentum, open the confirmation dialog with
Shuffle, and replay a slide, fade, scale and stagger. The base example uses a node tween
for Replay motion. To save both settled frames on a machine with a graphics adapter, run

```sh
cargo run -p amper_client --example ui_gallery -- --capture .scratch --kit
```

Omit `--kit` to capture the base controls. The files are `gallery-1280x720.png` and
`gallery-390x844.png`.

## Working on a HUD live

A development build (`amper_client`'s `dev` feature) has two tools for HUD work. Neither exists in a shipping or
web release build.

Live reload rebuilds a screen when its file, a fragment it uses, its theme or its strings are saved. Turn it on
before loading the screens, with the directory their files are in:

```rust,ignore
cx.watch_ui("data/ui")?;
let hud = cx.ui.load_screen(&DataPath::new("data/ui/screens/hud.json"))?;
```

The screen is rebuilt in place and keeps what the player would notice: model values, the chosen tab, focus, scroll
offsets, the text being typed and what the game set in code, matched by node `id`. Node references the game holds
stay valid for nodes whose `id` is still there. A save that does not parse or validate leaves the screen as it was and shows
the error in a red notice until every file it reads is good again; while something is broken, saving any `.json`
file (`.JSON` too) tries again. A broken theme, strings or fragment file the game handed to the UI with
`Ui::screen_assets` shows in the notice as `(ui assets)`. Changes are read once a file has been still for a tenth of
a second, so an editor's half-written file never shows. Renaming a screen in its file loads it as a new screen and
leaves the old one alone, but renaming it to a screen another file provides is refused with an error, and both
screens stay as they were. A screen whose first load fails is not watched: load it again once it is fixed. Live
reload runs natively; a browser build reloads the page.

The inspector shows what a node is made of. The engine binds no key to it, so a game binds its own:

```rust,ignore
if cx.input.state().get(inspect_key).edges.pressed > 0 {
    let on = !cx.ui.inspector();
    cx.ui.set_inspector(on);
}
```

While it is on, the node under the pointer is outlined as drawn, rotation included, and a panel lists its `id`,
widget, screen and size class, file and place in that file, the `for` pass or fragment it came from, rectangle,
rotation, clip, mask, resolved style values, binds with their current values, actions and parents. Labels and
images can be picked too. A click pins a node, and a click on a parent's line in the panel pins the parent. The
inspector takes every click: none reaches a button or the game, and `Ui::pointer_captured` and
`Ui::captures_pointer` are true while it is on. Pointer moves inspect instead of hovering buttons but are reported
as they would be without it, so a game's keys and hover behave as before. The wheel, keys and pads still reach the
UI. The `ui_live` example does both (`cargo run -p amper_client --features dev
--example ui_live`), and `docs/specs/client.md` section 6.9 has the details.

## Fix a clipped HUD title in the inspector

Run `cargo run -p amper_client --features dev --example ui_live` on desktop.
Press F2, then click the shortened **Expedition status** heading. The pinned panel
reports **Text truncated**. Click **size**, type `[696,80]` and press Enter.
The title now fits and the warning disappears. Escape cancels an unfinished field.

Click **Save**. Only the width on the heading placement in
`examples/assets/ui_live.screen.json` changes, from 240 to 696.

```json
{"fragment": "heading", "style": {"size": [696, 80]}}
```

Try **Undo** and **Redo** after the watcher reloads. They preview changes on
this screen. Save again to persist the result. The shared heading template
stays intact. You can also enter `12` for padding, `top_left` for anchor,
`48` for font_size, plain text for text or `$colours.text` for colour.
Use a named screen widget or the root of a placed fragment. Repeated rows
and fragment children have no individual placement override.

### Enable editing in a game

Enable the client's `dev` feature, call `cx.watch_ui(&dir)?` before loading
the file-backed screen, and toggle `Ui::set_inspector` as above. Dispatch
`MenuActions` with pointer, Accept and Back bound. The client routes typing
to the active field. Keep stable node ids for focus and inspector selection.

For a custom panel, the same operation is
`ui.edit_hud(title, "size", serde_json::json!([696, 80]))?`.
Let the next layout run before querying geometry. Pass the screen id to
`save_hud`, `undo_hud` or `redo_hud`. A successful reload of externally
changed screen bytes starts a new history and replaces unsaved previews.
When the active size class overrides a field, the edit targets that class.
Save checks disk contents again just before renaming the temporary file. Avoid
simultaneous writers during the brief interval between that check and the rename.

## Fragments, arguments and repeated blocks

A fragment is a piece of screen written once and placed many times. It declares parameters, and each placement
passes arguments that fill `{name}` placeholders in its ids, binds, action names, text and style values:

```json
{ "params": { "slot": null, "width": 160 },
  "root": { "button": { "id": "buy_{slot}", "bind": "shop.price_{slot}",
                        "on": { "activate": "buy_{slot}" }, "style": { "size": ["{width}", 64] } } } }
```

```json
{ "fragment": "buy", "args": { "slot": 2 }, "style": { "background": [0.6, 0.1, 0.1] } }
```

A parameter whose default is `null` must be given. Any other key on the reference overrides the fragment root's
own property; a style override, written out or as a `$token`, changes only the fields it names, and `null`
removes one. A missing argument, an unknown one or a placeholder nothing fills stops the load with an error that
names the file and the node.

A `for` block stamps nodes once per index while the screen loads, so a shop of five cards is written once:

```json
{ "for": { "index": "slot", "count": "shop_slots", "nodes": [
  { "fragment": "buy", "args": { "slot": "{slot}" } } ] } }
```

`count` is a number or a name the game sets before loading with `ScreenAssets::set_count`, so the screen follows
the game's constant. `{slot}` counts from zero (or from `from`), and `{slot+1}` from one. Unlike the `repeat`
widget, which follows a list's length every frame, a `for` block is expanded once and costs nothing at run time.

A theme style can be a variation of another. `extends` names the theme styles to start from, and the style gives
only what differs:

```json
{ "button": { "base":   { "size": [160, 48], "background": "$colours.ink" },
              "danger": { "extends": "$button.base", "background": "$colours.red" } } }
```

A node then takes `"style": "$button.danger"`, or `{"extends": "$button.danger", "size": [240, 48]}` to change one
more field. `extends` can list several tokens, each laid over the one before; objects such as `states` merge
field by field and `null` removes a field. `extends` is reserved in every object of the theme, because the whole
theme resolves when a screen loads: an `extends` that is not a `$token` anywhere in it stops every screen from
loading, and so do tokens that name themselves. The full rules, with the limits a screen can reach, are in
`docs/specs/client.md` section 6.6.

## Phones and small screens

The reference scale leaves a phone tiny: a 390 by 844 window reports a scale of about 0.15, so a 22-unit font
arrives three physical pixels tall. A game that also runs in a mobile browser opts into `UiScale::Auto` once, at
startup:

```rust,ignore
cx.ui.set_scale_policy(UiScale::Auto);
```

Auto keeps the reference scale where it is already at least one layout unit per logical pixel, and on a small
dense screen it raises the scale so the layout is never narrower than `AUTO_MIN_LOGICAL_WIDTH` (400 units) and a
unit is about one logical pixel wide (the width limit wins where the two disagree). A 390 by 844 phone at a
device pixel ratio of 3 therefore lays out 400 units wide, and a `MIN_TOUCH_TARGET` of 44 units is a
44-pixel-wide target. Desktop games leave the policy at its default, `UiScale::Reference`, and lay out exactly as
before.

The client hands the UI the window's device pixel ratio and its safe-area insets every frame. Insets come from the
browser's four CSS `env(safe-area-inset-*)` values, read when the page loads and again on every resize (which
covers a rotation) and clipped to the canvas, so a canvas that sits below a heading is not inset for a notch it
never reaches; a desktop window and a native build report zero. A page needs `viewport-fit=cover` in its viewport
meta for those values to be non-zero:

```html
<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">
```

Screens lay out inside the rectangle that is left, so a HUD stays clear of a notch and a home indicator without
any per-node work. A node placed past that rectangle still shows, and can be pressed, up to the window's edge, so a
backdrop can cover the whole screen. `Ui::safe_area` and `Ui::safe_rect` report the same rectangle for custom drawing, and
`PresentCx::safe_area` makes it available in the render pass. `Ui::orientation` is `Portrait` when the window is
taller than wide, and `Ui::orientation_changed` is true on the frame a rotation lands, so a layout can switch
between its portrait and landscape arrangements.

A screen can make that switch itself. Its `size_classes` name window shapes by logical width and height, aspect
ratio or orientation, and a node restyles or hides itself per class:

```json
"size_classes": [ { "name": "desk", "min_width": 600, "min_height": 600 },
                  { "name": "tall", "max_aspect": 1.0 },
                  { "name": "wide" } ],
```

```json
{ "box": { "id": "scores", "style": { "anchor": "top_left", "size": [480, 96] },
           "size_classes": { "tall": { "style": { "anchor": "top_center", "size": [360, 120] } },
                             "wide": { "visible": false } } } }
```

The first class that holds for the current window wins. When the window is resized or the phone turns, the screen
swaps to the looks it compiled at load and lays out once; frames in between cost nothing extra.
`Ui::size_class(screen)` tells the game which class is active, for example to choose its UI scale.

### One screen instead of three

A game that keeps one screen file per shape (`hud.json`, `hud_tall.json`, `hud_wide.json`) and pushes the one that
matches can merge them:

1. Write the shapes as `size_classes` in the order the game tested them, and keep one file as the base.
2. For each node whose style differs in another file, add `size_classes.<shape>.style` with only the fields that
   differ; `null` removes a field the base has.
3. A node that exists in one shape only gets `"visible": false` in the others (or `"visible": false` on the node
   and `"visible": true` under its class). A node that sits under a different parent in another shape is written
   in both places, each hidden with `"visible": false` where it does not belong. The copies can share an id:
   `Ui::node` returns the copy the window's class shows, and `default_focus` goes to it. A `NodeRef` names one
   copy, so a game that keeps one asks `Ui::node` again when `Ui::size_class` changes, and after the first frame
   for one it took in init, before the window size was known. Text inputs with the same id and binding carry
   the current edit across the switch. If one copy masks a password, all copies of that field mask it.
4. Load the one screen, push it once, and drop the code that popped and pushed per shape.

A game that expanded its own templates in code before `load_screen` can move them into the screen: each template
becomes a fragment with `params` (or stays inline in a `for` block), each count becomes a
`ScreenAssets::set_count` call, and `{name}` placeholders keep their spelling. An offset index such as a one-based
key becomes `{name+1}`.

## Fonts

The engine bundles no fonts. A game loads the files it has a licence for:

- `Ui::load_font(path)` registers a face by its family name, such as `"Inter"`. A style selects it with
  `"font": "Inter"`. A weight suffix such as `"Inter Bold"` selects another loaded file of the same family.
- `Ui::load_font_as(name, path)` registers a role, such as `"display"` or `"body"`. A style names the role and the
  game decides which file plays it. If the role's file lacks a requested `weight`, a loaded variable face of the
  same family, width and style can supply it. This also applies to `[b]` in rich text.

The first font loaded is the default face. A style with no `font`, or with a name that no loaded font answers to,
uses it. If a glyph is missing from the selected face, the UI tries another loaded font that has it, which is how
mixed-script text works without a fallback chain to the system.

Register aliases before loading a theme that uses them. This theme gives a counter tabular figures,
chooses where to look for missing glyphs and uses the counter style for floating numbers.

```json
{
  "font_fallbacks": { "display": ["body", "symbols"] },
  "counter": {
    "font": "display", "font_size": 48, "weight": 600,
    "colour": [255, 215, 96], "features": { "tnum": 1 },
    "text_outline": { "width": 2, "colour": [24, 20, 16] },
    "text_shadow": { "offset": [1, 2], "colour": [0, 0, 0, 128] }
  },
  "number_style": "counter"
}
```

If `display` lacks a glyph, the UI tries `body`, then `symbols`, then automatic fallback.
Every name in the chain must be registered. The order only applies to text using that alias.

On screen text, use `"features": {"smcp": 1, "kern": 0}` to request small capitals and turn off
kerning. Tags must be registered OpenType features and values must fit an unsigned 32-bit integer.
The font supplies the actual alternates. A nonempty map shapes the whole string, including digits.
For counters that only need steady widths, leave features out to keep the numeric fast path.

Floating numbers take their face, size, weight, colour and effects from the named token.
They follow the submitted scale and fade. The digits are made in steps of 1.25 and the quads shrink to the size
in between. Letter spacing follows the requested scale even when the font stays at its minimum size. If the
combined scale or spacing overflows, spacing and effects use the scale of the clamped font instead. If the
spacing still overflows, the digits use their usual advance without extra spacing.
Calling `WorldUi::set_number_style` takes priority and selects just the family, keeping the usual 42-pixel size
and submitted colour.

`hello_window` includes Inter with the example and ships its SIL Open Font License next to it. A game needs a
font file before any text can be laid out; that is why the constructor loads one first.

### Stop a screen growing in a large window

Every screen grows with the window, so a side panel takes the same share of a 4K window as of a small one.
Set `max_scale` at the top of a screen to stop that. It is the most logical pixels one layout unit takes:

```json
{"screen":"library","layer":"menu","max_scale":0.75,
 "root":{"box":{"style":{"size":["100%","100%"],"flex":"row"},"children":[
   {"box":{"id":"friends","style":{"size":[600,"100%"]}}},
   {"box":{"id":"games","style":{"size":["auto","100%"],"grow":1}}}]}}}
```

The friends panel never gets wider than 450 logical pixels, its text and buttons stop growing with it, and
the games take the rest. The player's own UI scale still applies on top. The value goes from 0.1 to 16.
Convert sizes on such a screen with `ui.screen_scale(screen)`, not `ui.layout_scale()`.

### Keep text readable on small screens

At 1280×720 the default layout scale halves a 22-unit font to 11 physical pixels. Set
`"min_text_px": 16` at the top of the theme to keep text at least 16 logical pixels tall.
On a display with a scale factor of 2, that floor is 32 physical pixels. The UI applies the floor
after layout and user scaling, so a label can wrap onto more lines. The theme's `min_font_size`
still sets the minimum in reference units.

A text with `wrap` breaks its lines at its width in units or percent, or at the width a column with
`"align":"stretch"` gives it. Without any of these it breaks them at the width of the window. So give a text beside
others in a row, or in a grid, a width in units.

A style can set its own floor from 0 to 256. Zero turns off the theme floor for that node.
`Ui::set_letter_spacing` sets the gap between glyphs in reference units and follows the font of the current size class.
Use `line_height` to set the distance between baselines as a multiple of the font size.
It defaults to 1.2 and accepts values from 0.5 to 4.

```json
{"text":{"text":"Open settings","style":{"min_text_px":18,"line_height":1.5,"wrap":true}}}
```

After the frame draws, call `ui.text_metrics(node)` to read the drawn `font_size` and compare
the `measured` and `available` dimensions in logical pixels. Check `truncated` to see whether
the label was clipped or shortened. The dev inspector shows the drawn size as `drawn_px`.

## Binding values

Declare each slot before loading the screen in your constructor. Keep the
returned `amper_client::ui::SlotId` on the game and update it in `Game::ui`.

```rust,ignore
// In the constructor, before load_screen:
use amper_client::ui::Kind;
let gold = cx.ui.model().declare("hud.gold", Kind::Int);

// In Game::ui, after storing gold as self.gold:
cx.ui.model().set_i64(self.gold, match_view.gold());
```

A screen binds to the slot by name:

```json
{ "text": { "bind": "hud.gold", "style": {"font_size": 48} } }
```

For a formatted label, declare `Kind::Text` and call
`cx.ui.model().set_text(self.label, "3 / 8 pearls")`. See the shared
[game HUD](local-games.md) for a complete example.

Text, numbers, bars, colours, visibility and list lengths all have typed slots. A name that is not declared fails
when the screen loads, not in the middle of a frame. A string beginning with `@` is a localization key resolved
from the loaded string table.

The model sets the list length and supplies fields for each row. Within a row, a field declared with
`Ui::declare_item_field` takes precedence over a root slot of the same name. Dotted names such as
`hud.ready` always refer to root slots. When a nested `repeat` reads the root list `friends`, declare
its fields on `friends`. Use `groups.friends` only when each group supplies its own list.

A `list` with a fixed `row_height`
scrolls through the full model and retains at most 2,048 rows at once, including nearby rows just
outside the viewport. A plain `repeat` or a list without `row_height` displays the first 2,048 items.
Give each row a unique key with `set_key`. If rows move between layout and input, actions
carry the row's index at dispatch. Removed rows cannot write to bound values or emit actions. A custom widget declares
the fields it reads, and the loader validates them.

`state_bind` names a Boolean slot that switches a node into its style's selected look while true. A style can
blend between states over a short transition, and `reduce_motion` caps that transition when the user asks for less
motion.

## Actions and input

Interactive nodes emit named actions. A button carries an action name, and a game resolves the name once at
startup and compares ids afterwards:

```rust,ignore
let play = cx.ui.intern_action("play");
// later, in the ui hook:
cx.ui.clear_actions();
cx.ui.input(UiInput::Pointer(position));
cx.ui.input(UiInput::Press);
for action in cx.ui.actions() {
    if action.name == play {
        // start the game
    }
}
```

The UI's own navigation comes from the input action map's `menu` context: `ui_up`, `ui_down`, `ui_left`,
`ui_right`, `ui_accept`, `ui_back`, `ui_tab_next` and `ui_tab_prev`. Keyboard, gamepad and platform controller
actions therefore drive menus the same way. Focus is spatial by default: for a direction, the UI picks the nearest
candidate whose centre lies ahead, with per-node overrides and a default focus per screen. When an override
points to a hidden or disabled control, the fallback skips sliders that offer no way out with the arrow keys.
Left and Right stay on a focused slider even at its limits. A modal traps focus in its own scope.
During a match the HUD stays non-modal and pointer events pass through to the game except over interactive
HUD widgets.

Text fields use the same focus and input path. On native, an IME bridge handles dead keys, composition, the system
clipboard and cursor movement by grapheme cluster. In a browser, one hidden `<input>` takes the keyboard and the
field mirrors it. `hello_window` has no text field, but the `browser_check` example exercises the browser path.

## Images and render targets

`Ui::register_image(name, size, rgba)` registers an RGBA8 image by name. Each dimension must be between 1 and 2046,
because the same limit holds on every backend including WebGL2. An image node can be tinted, and a `nine` node
stretches it as a nine-slice with a fixed corner size. A game can also register a render target with
`Ui::register_target_image`, which is how a character preview or a minimap drawn by the renderer appears inside a
screen. The `preview` example renders a mesh into a target and shows it with an image node.

All images share a sheet of up to eight pages of 2048 by 2048 texels, four in a browser. A page takes 16 MiB of
graphics memory. When the sheet is full, images that are not drawn leave it, the longest unused first, and return when
they are drawn again. If a single frame draws more than the sheet can hold, some of its images are drawn at half their
size or less until there is room. The engine looks for it about once a second.

### Load pictures when they are needed

`Ui::register_image_on_demand(name, image)` names a picture without loading it. It costs nothing until it is first drawn,
and may leave memory about 600 frames after it was last drawn:

```rust,ignore
let image = OnDemandImage::in_strips([1920, 1080], 64, move |strip| read_strip(strip))
    .preview([32, 18], small_pixels);
cx.ui.register_image_on_demand("menu/sky", image)?;
```

- The source supplies the picture in strips of rows, here 64, from the top. The engine reads one strip or more in a
  frame and stops after 2 ms of elapsed time or 1 MiB, whichever comes first. Keep the work for one strip under
  a millisecond, for example by storing each strip as a file of its own. `OnDemandImage::new` takes a source that returns
  the whole picture at once.
- A source may return `None` while a download is under way. The engine asks again in a later frame.
- The preview is a small copy that stays in memory. It is drawn, stretched, until the picture is there. Without one, the
  picture loads completely in the frame that first draws it, so prefetch it.
- `Ui::prefetch_image(name)` loads a picture ahead and returns true once there is nothing to wait for. Call it for each
  picture in every frame of a loading screen.
- If the source fails, what is shown of the picture stays, and the engine asks again after 600 frames.
- After the graphics device is lost, the engine asks the sources again.

### Pixels in normal memory

The engine keeps a copy of the pixels given to `register_image`, for the day the graphics device is lost. It compresses
the copy, a little in each idle frame, once the image has not changed for 60 frames. Images under 8 KiB stay as they are. For a picture on demand it keeps only the
preview. For a large picture that must always be ready use
`Ui::register_image_from(name, size, source)`, where `source` is a function that returns the pixels. The engine
drops its copy once the graphics card has the picture. It calls `source` again when it makes a new renderer, or when
the picture had to leave a full sheet and is drawn again, so `source` must stay able to supply them.

The client releases replaced image and glyph atlases after submitting the frame.
If you submit your own commands, call `ui.frame_submitted()` after submitting every draw
from that upload, including previews and captures. Skip the call if a draw is still pending.

## World UI

`WorldUi` is a separate pass that draws over the 3D view. A game submits world positions and the pass projects
them through the current camera:

```rust,ignore
cx.world_ui.bar(position, &Bar {
    fill: health / max_health,
    trail: previous_fill,
    shield: 0.0,
    color: [0.20, 0.75, 0.35],
});
cx.world_ui.number(position + Vec3::Y, &Number {
    value: 42,
    color: [1.0, 0.9, 0.4],
    scale: 1.0,
});
```

Bars, numbers, labels and markers are instanced quads. A bar carries the fill, a damage trail, a shield overlay,
segment ticks and colours. Numbers use an SDF digit atlas so damage numbers can scale and pop. Both default to
drawing through geometry or behind it depending on the kind; the `_with` variants and the options structs let the
game choose. Bars can avoid overlapping each other with a plate-layout helper. Screen UI composites over world UI.

## Scalable icons

Register a top-down linear RGBA8 distance field with `ui.register_msdf("star", [64, 64], &pixels, 4.0)?`.
The last argument is the full encoded distance range in source texels. Supply RGB distances with positive
inside and the contour at 0.5. Alpha is ignored for drawing. Keep padding around the contour and preserve
the aspect ratio. Use an ordinary image node and set its style `tint` for colour and opacity.
The shader recovers coverage at the laid-out pixel size. For a raster fallback register ordinary RGBA
under the same name first. Failed MSDF registration preserves it and a later `register_image` restores
raster drawing.
## Unit nameplates

Register a name with `WorldUi::register_text` and a style with `register_label_style` once.
Each frame submit `world.nameplate(head, &bar, name, style, camera_position, 12.0..30.0)`.
The anchor is the top centre of the health bar. The name sits below it. Both use scene depth.
Alpha falls linearly from full at 12 world units to zero at 30. Off-screen anchors are skipped
before layout. Plates share the world UI atlas draw. If any part touches a screen UI quad the
whole plate is suppressed. Bounds are conservative, including transparent areas of images.
The UI skips the overlap scan when the plate covers only empty cells of a 32 by 18 screen grid.
Ordinary `bar` and `label` submissions keep their original compositing behaviour.

## Sprite sheets and nine-slice frames

Use a registered atlas image with equal cells in row-major order for `image`, `icon` or `nine`.
Supply a positive finite `fps` and between one and `columns * rows` frames. Both axes must divide evenly
or drawing skips the image. This example plays six frames forward and backward.

```json
{"nine":{"image":"pulse","style":{"size":[160,48],"slice":6,
  "sheet":{"columns":3,"rows":2,"frames":6,"fps":12,"loop":true,"ping_pong":true}}}}
```

The first animated paint after a screen push starts the shared clock. Both flags default to false.
One pass holds the last frame, or the first after returning in ping-pong mode. Turns do not repeat
endpoints. Use `image` for a single stretched quad. With `nine`, `slice` is the source corner
size in texels and the destination corner size in reference pixels, capped at half the smaller
dimension. Omit `sheet` for a static frame. Tiling and sheet playback are exclusive.

## Custom widgets

When a node needs something the built-in widgets cannot draw, a game implements the `Widget` trait: measure,
draw and input for one node. The `custom` node names the registered widget, and the widget can use `Draw2d` through
`Ui::immediate`. This is the escape hatch for cooldown sweeps, minimaps and other game-specific shapes. The UI still
owns the node's layout and input routing; the game owns the pixels.

A widget that starts a drag on `UiInput::Press` ends it on `UiInput::Release` and on `UiInput::PointerLeft`. The
second arrives when the pointer lifts elsewhere, the list around the widget scrolls, or a dialog opens.

The UI crate is documented in `crates/amper_ui/src/lib.rs`, and the full list of style keys is in
`docs/specs/client.md` section 6.6. The examples in `crates/amper_client/examples/` are the shortest way to see a
screen, a model binding and an action together.

## Online menus

Load a font, set `UiScale::Auto` and call `online::Screens::load(ui, online::DUSK)`.
For a light theme use `online::CLAY` or supply your own JSON using the same keys.
Start with `ui.push(screens.screen(online::Page::Welcome))`. For the next menu,
call `ui.replace(screens.screen(page))`. Call `screens.reset_focus(ui, page)`
after layout on each entry and `screens.tick(ui, page, elapsed_seconds)` each
frame while waiting. The screens emit actions. Your code sends requests and
chooses the next page.

| Action or event | What to do |
| --- | --- |
| `online.sign_in` | Show `Credentials`. On `online.submit`, read the `username` and `password` slots, submit them, clear the password and show `SigningIn`. |
| `online.guest` | Show `Guest` while authenticating. Both login paths normally lead to `Hub`. A pending invite can lead directly to `Joining`. |
| Party update | Pass member names and capacity to `screens.party`. Write leadership changes to `notice`. An empty seat shows + and emits `online.party_slot` with its index. |
| Invitation | Set `invitation` and push `Invite` above the hub. Pop the modal after `online.accept` or `online.decline`. Wait for confirmation before changing the roster. |
| `online.queue` | Show `Queue` and pass elapsed seconds to `queue_time`. Forward `online.cancel` to the matchmaker. |
| `online.enter` | Clear `code` and show `EnterCode`. On `online.paste`, read the platform clipboard. Validate pasted and typed codes with `amper_net::flow::Code::parse`. |
| Lobby update | Pass `LobbyRow` values and local permissions to `screens.lobby`. Team and faction actions carry a slot index. Only the host sees Fill and Start. Update `timer` with the countdown. |
| `online.share` | Set `can_share` only when a code is available. Show `ShareCode` and copy the code on `online.copy`. |
| Ready check | Show `ReadyCheck` and pass remaining seconds to `ready_time`. Switch to `Accepted` after acceptance. |
| Connection and loading | Call `screens.progress` for `Connecting` and `screens.loading` with one `LoadRow` per player for `Loading`. The `Match` page emits `online.play`. |
| Interrupted match | Offer `Reconnect` while the match is running. For `Error`, set `message` and `recovery` and handle `online.recover` according to the failure advice. |

### Running the party example

From the repository root, run `cargo run -p amper_client --features net-server --example online_flow`.
It starts an ephemeral loopback listener and prints both clients' paths into a match.
Pass `-- .scratch/flow` to also save the offscreen gallery. Capturing needs a GPU.
The example shares the existing two-seat rules and uses the repository's sample assets.
Its single-room protocol is a test fixture. Production hosts must authorize players
and allocate unique codes across concurrent rooms.
Party and lobby snapshots are fixtures. The example uses the engine for the
handshake, authoritative snapshots and two asset loads per player.

## Menu sounds

Set `sounds` on a screen or widget. The widget wins for each event it defines.
Supported events are `hover`, `press`, `focus_move`, `open`, `close`, `error` and
`value_tick`. Omitted events are silent. A pop queues `close` once when the exit starts, before a replacement queues `open`.

```json
{"sounds":{"press":{"sound":"click","volume":0.4,"pitch_jitter":0.1,"min_interval":0.05}}}
```

Call `ui.drain_sounds(now, play)` with unscaled seconds. The callback receives
the sound name, linear volume (nonnegative, default 1), pitch multiplier and
variant seed. Here the pitch ranges from 0.9 to 1.1 and repeats within 50 ms
are suppressed. Jitter must be at least zero and less than one. The minimum
interval is nonnegative. Both default to zero.

## HUD feedback

All three effects are optional and require a positive duration in seconds.
Use a scale of at least 1 for `pop`, a nonnegative delay for `drain` and a
nonnegative displacement for `shake`.

Declare `score` as an integer and `hp` as a float in the model. These nodes
can go in a screen's `children` array.

```json
[
  {"text":{"bind":"score","pop":{"scale":1.3,"seconds":0.2,"flash":[1,0.8,0.1,1]}}},
  {"bar":{"id":"health","bind":"hp",
    "drain":{"delay":0.1,"seconds":0.3,"colour":[1,0.6,0,1]},
    "shake":{"pixels":6,"seconds":0.2}}}
]
```

The initial value is quiet. A changed number enlarges around its centre and
flashes, then returns to the normal scale and colour. A falling bar or progress
value leaves a coloured segment behind. After the delay it shrinks linearly.
Another decrease starts from its current edge. Healing clears the segment.

Shake follows binding changes or an explicit `ui.shake(node)` call. It moves
the node and its children by at most two screen pixels for up to 150 ms.
[Screen shake](video-options.md) halves that distance on Low and removes it
on Off. Times use the UI clock in seconds
and colours are linear RGBA. Reduced motion suppresses all three effects.
The feedback state is stored per instance. Warm the font and numeric glyphs
before measuring allocations.
