import assert from "node:assert/strict";
import { test } from "node:test";
import { audioRecovery, idleCloseAtDeadline, hiddenInputReleased, keepaliveSpacing, resumedFrameFits, sessionLoadGate, sessionJoin, suspended } from "./measure.mjs";

test("idle close uses the first eligible match step even after a stall", () => {
  const close = { code: 6, silent_ms: 8400, previous_silent_ms: 4999 };
  assert.equal(idleCloseAtDeadline(close), true);
  assert.equal(idleCloseAtDeadline({ ...close, silent_ms: 4999 }), false);
  assert.equal(idleCloseAtDeadline({ ...close, previous_silent_ms: 5000 }), false);
  assert.equal(idleCloseAtDeadline({ ...close, code: 0 }), false);
  assert.equal(idleCloseAtDeadline(undefined), false);
});

test("held movement expires in match steps", () => {
  const released = { active_tick: 44, movement_tick: 63, tick: 400 };
  assert.equal(hiddenInputReleased(released), true);
  assert.equal(hiddenInputReleased({ ...released, movement_tick: 350 }), false);
  assert.equal(hiddenInputReleased({ ...released, movement_tick: 399 }), false);
});

test("slow callbacks preserve configured spacing but default-rate sends fail", () => {
  const slow = [0, 1250, 5050, 9000];
  assert.equal(keepaliveSpacing(slow, [[1500, 2], [1750, 2], [4000, 2], [5100, 3]], 1000), null);
  assert.equal(keepaliveSpacing([0, 250, 500, 750], [], 1000), "sent before the configured interval");
  assert.equal(keepaliveSpacing(slow, [[1500, 2], [1750, 2], [3000, 2], [3250, 2]], 1000),
    "missed a due send despite a delivered worker tick");
});

test("audio observes native suspension and budgets engine time for resume requests", () => {
  assert.equal(suspended(["suspended"]), true);
  assert.equal(suspended(["running"]), false);
  assert.equal(suspended([]), false);
  assert.equal(audioRecovery(1.9, null, false), null);
  assert.equal(audioRecovery(2, null, false), "no timely resume request");
  assert.equal(audioRecovery(2.5, 2.1, true), "no timely resume request");
  assert.equal(audioRecovery(25, 1, false), null);
  assert.equal(audioRecovery(25, 1, true), "running");
});

test("the restored frame step fits visible time even if its render was delayed", () => {
  assert.equal(resumedFrameFits({ dt_ms: 5, at_ms: 8040 }, 8000), true);
  assert.equal(resumedFrameFits({ dt_ms: 250, at_ms: 8040 }, 8000), false);
  assert.equal(resumedFrameFits({ dt_ms: 250, at_ms: 8400 }, 8000), true);
});

test("a session check waits for its own page, and only its own page errors end the wait", () => {
  const check = "keepalive-interval-wss";
  // The previous check left a page error, and the tab still shows its closed session or the new page
  // before it publishes: keep waiting (train 30 failed here with "the session is undefined").
  const earlier = ["keepalive-off-wss: log: WebSocket is already in CLOSING or CLOSED state."];
  const previous = { check: "keepalive-off-wss", state: { net: { state: "closed", close_code: 6 } } };
  assert.equal(sessionJoin(check, previous, earlier, 1), null);
  assert.equal(sessionJoin(check, { check, state: null }, earlier, 1), null);
  assert.equal(sessionJoin(check, { check, state: { net: { state: "connecting" } } }, earlier, 1), null);
  assert.equal(sessionJoin(check, { check, state: { net: { state: "live" } } }, earlier, 1), "live");
  // An error raised during this check names what had not happened yet.
  const now = [...earlier, `${check}: exception: boom`];
  assert.equal(sessionJoin(check, previous, now, 1),
    `the page for ${check} has not loaded (the tab shows the page for keepalive-off-wss); page errors since the check began: ${check}: exception: boom`);
  assert.equal(sessionJoin(check, { check, state: null }, now, 1),
    `the page has not published its state; page errors since the check began: ${check}: exception: boom`);
  // The check's own page decides without an error.
  assert.equal(sessionJoin(check, { check, state: { net: { state: "closed", close_code: 6 } } }, [], 0),
    "the session is closed (close code 6)");
  assert.equal(sessionJoin(check, { check, state: { net: null } }, [], 0), "the page has no match session");
});

test("each session needs two quiet samples and shares the backend wait budget", async () => {
  const samples = [16, 21, 15, 16, 14, 15];
  let waits = 0;
  const gate = sessionLoadGate(16, () => samples.shift() ?? 35, async (ms) => {
    assert.equal(ms, 10000);
    waits++;
  }, () => {});
  await gate();
  assert.equal(waits, 3);
  await gate();
  assert.equal(waits, 4);
  await assert.rejects(gate(), /wait budget exhausted/);
  assert.equal(waits, 60);
});
