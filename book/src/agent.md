# Let an agent run your game

`amper agent` is an MCP server on standard input and output. It lets a coding
agent start your game, play it, look at it and report what broke.

## Set it up

1. Add a development feature to your game that turns on `amper_client/agent`.
   Build with debug assertions. Without them the feature compiles to nothing.
2. Register the server with your agent, naming the game after `--`:

   ```sh
   amper agent --dir agent-runs -- ./target/debug/my-game
   ```

   The agent can only run the program you name here.
3. To run without a window, build a `Headless` client and call `run_agent`:

   ```rust
   #[cfg(all(feature = "agent", debug_assertions))]
   Headless::new(HeadlessConfig::default(), MyGame::new)?.run_agent()?;
   ```

The `practice` example does this:

```sh
cargo build -p amper_client --example practice --features agent,net
amper agent -- target/debug/examples/practice --agent
```

## What the agent can do

| Tool | Does |
|---|---|
| `start`, `stop` | Run the game in a fresh profile, held on its first frame |
| `step`, `resume` | Run a number of frames then hold, or run freely |
| `input` | Set named actions, move the cursor, type text |
| `ui`, `click` | List the visible controls, press one |
| `reload` | Take in rules or scripts that you changed, without a restart |
| `state`, `act` | Read your game's state and legal moves, play one |
| `screenshot`, `sheet` | One frame, or up to 12 frames on one picture |
| `logs`, `profile` | The last log lines, where the last frame's time went |
| `compare_replays` | The first tick where two replays' state hashes differ |
| `playtest` | Play random legal moves until every goal is reached |

Without a window, a step draws only its last few frames, so a long step costs
little more than your game's own simulation. The game's `ui` hook runs only on
drawn frames, as in a minimized window.

A picture or an input needs a frame, so `screenshot` advances the game by one.
Each run keeps its pictures, moves and report in its own folder.

## Goals for the playtester

Implement these `Game` methods. All are optional.

```rust
fn agent_state(&self) -> serde_json::Value { serde_json::json!({"round": self.round}) }
fn agent_goals(&self) -> Vec<(String, bool)> { vec![("win round 3".into(), self.round > 3)] }
fn agent_actions(&self) -> Vec<String> { self.legal_moves() }
fn agent_act(&mut self, action: &str) -> Result<(), String> { self.play(action) }
fn agent_reload(&mut self) -> Result<String, String> { self.reload_rules() }
```

`playtest` picks from `agent_actions` with a seeded generator. It reports each
goal as reached or not, and whether the game got stuck, crashed or ran out of
moves. It finds breakage. It does not judge whether the game is fun. The seed is
also in `AMPER_AGENT_SEED`; read it if your game rolls its own dice, or the same
seed will not repeat a run.

## Safety

- The link listens on this PC only, and every request carries a key made for that
  one run.
- The engine refuses connections to any server or account service that is not on
  this PC. A client your game brings itself is not covered: check
  `amper_client::debug::agent::launched()` before using it, and before purchases
  and updates.
- Settings and saves go to the run's folder when your game asks the engine for
  its folders. See `PROFILE_DIR_ENV`.
