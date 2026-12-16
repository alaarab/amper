# Steam Input action sets and glyphs

The game's existing action-map JSON defines the context and action names. The
client runtime reads the same names through `Input::action` and switches
contexts through `Input::set_context`. Simulation and UI use the same
`ActionState` and tick latch for each controller backend.

Use the map's context names as Steam action-set keys. The highest-priority
enabled context supplies the active Steam set, with file order breaking ties.
Steam activates one set per controller. Include the controller actions needed
in each set's context, including in-game menus that take priority over the match
context. Keyboard and mouse still use the action map's per-control context
routing, including fallthrough. Steam Input applies the player's Steam layout
and analog tuning. The game's physical gamepad bindings and dead zones apply
to the gilrs and browser paths.

## Engine wiring

Enable the `amper_client/steam` feature and pass the game's assigned AppID
through `AppConfig::steam_app_id`. `amper_platform` depends on
`amper_input` for the source interface. The input crate has no Steam or
platform dependency. Each interactive input frame, the client pumps platform
callbacks, updates overlay suspension, then passes the active
`GamepadActionSet` and a fresh `GamepadActionFrame` to
`Platform::poll_gamepad_actions` via `Input::poll_gamepads_with`.

Steam initializes with explicit frame updates and calls `RunFrame` once per
input poll before looking up connected controllers and sampling actions. It
uses the first available controller and keeps it selected while connected.
The adapter resolves set, digital and analog handles by name and retries
missing handles as Steam loads the layout. Omit keyboard-only actions from the
manifest. The active context falls back to gilrs when Steam Input cannot find
a controller, a set handle or any mapped action handles. When Steam owns
controller input, its samples replace the physical gamepad stream for that
frame. Focus loss and Steam overlays neutralize gameplay input.

For a UI prompt, use `Input::gamepad_glyph(action_id)` when displaying
controller controls. `GamepadGlyph::Platform` holds the first bound Steam
origin and the local PNG path when available. A newer Steam origin may have
only a numeric ID. `GamepadGlyph::Generic` holds a stable standardized
control ID such as `South` or `LeftStick`. Resolve it using the game's
generic controller artwork. If there is no origin or generic binding, render
the action label or omit the glyph. Re-query when showing the prompt so changes
to the Steam layout, selected controller or action set appear in the UI.

## Ship the action manifest

Use [the VDF template](game_actions_APPID.vdf) and replace
`APPID` in the filename with the game's AppID. Derive the `actions` section
from the same action map the game loads. Steam's localization tokens supply
display labels. Use the action key verbatim in its set, with the VDF block
matching the map's kind. Action names are unique across all sets.

| Action map kind | VDF block |
| --- | --- |
| `button` | `Button` |
| `axis1` | `AnalogTrigger` |
| `axis2` | `StickPadGyro` with `input_mode` set to `joystick_move` for normalized stick input |

Export a default controller layout for each controller type the game ships.
Replace the template's example `configurations` entries with the exported VDF
paths, relative to the manifest. Include the manifest and layouts in the game
depot. In Steamworks, select **Custom Configuration (Bundled with game)** and
enter the manifest's install-relative path. Steam loads the bundled manifest
when launching the app. [Valve's action manifest guide](https://partner.steamgames.com/doc/features/steam_controller/action_manifest_file)

For local layout authoring with Steam Input Layout Dev Mode, copy the
`actions` and `localization` sections into an `In Game Actions` file in Steam's
`controller_config/game_actions_<appid>.vdf`. Use the game AppID when
configuring and launching the game.
[Valve's in-game actions guide](https://partner.steamgames.com/doc/features/steam_controller/iga_file)

## Desktop and Deck verification

Launch the game under its AppID with its exported layouts. Verify menu and
match controls, including both stick directions, switch contexts while a
control is held, and remap a control through Steam. Confirm that the action and
prompt follow the new binding and that the prompt matches the device. Open and
close the overlay, disconnect the selected controller, and confirm that held
actions release and that another controller or the native fallback takes over.
Repeat with Steam Input disabled to exercise the game's physical bindings and
generic glyphs.
