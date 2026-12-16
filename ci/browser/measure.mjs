// The match evaluates idle on steps. A starved loop can pass the deadline between two steps.
export const idleCloseAtDeadline = (decision) => decision?.code === 6 &&
  decision.previous_silent_ms < 5000 && decision.silent_ms >= 5000;

// A hidden client stops sampling held input. Measure motion from the last active input on the
// match's tick clock. Five seconds of simulation at 60 Hz is 300 steps. The last 30 ticks
// of the observation must be stationary so a sample between bursts cannot look like release.
export const hiddenInputReleased = (last) => last.movement_tick - last.active_tick < 300 &&
  last.tick - last.movement_tick >= 30;

// A packet cannot be due before its interval. The first hidden send may have been queued
// while visible, so exclude the first pair. Check the late side only where the keepalive
// worker actually delivered callbacks, with all observations on the page clock.
export const keepaliveSpacing = (sends, wakes, intervalMs) => {
  if (sends.length < 3) return "fewer than three hidden sends were observed";
  if (sends.slice(2).some((at, offset) => at - sends[offset + 1] < intervalMs - 1)) {
    return "sent before the configured interval";
  }
  let observed = 0;
  let quietSince = null;
  let due = false;
  for (const [at, sent] of wakes) {
    if (sent < 2) continue;
    if (sent !== observed) {
      // This callback can establish the transport's quiet time after a send. A later
      // callback gives us a conservative timestamp after that callback had run.
      observed = sent;
      quietSince = null;
      due = false;
      continue;
    }
    if (due) return "missed a due send despite a delivered worker tick";
    quietSince ??= at;
    due = at - quietSince >= intervalMs + 1;
    // A further callback must see the result. The current worker event only wakes
    // the async sender, and polling the page can occur before it has run.
  }
  return null;
};

export const suspended = (states) => states.length > 0 && states.every((state) => state === "suspended");

// Frame publication follows clock sampling. Both timestamps use the page's monotonic clock;
// allow 1 ms for timestamp quantization and visibility listener dispatch in the same turn.
export const resumedFrameFits = (frame, shownAt) => Number.isFinite(shownAt) &&
  Number.isFinite(frame.at_ms) && frame.dt_ms >= 0 && frame.dt_ms <= frame.at_ms - shownAt + 1;

// Time available for the engine to ask for a resume. Native completion may be delayed by the
// audio thread and is checked separately.
export const audioRecovery = (elapsed, requestDelay, running) => {
  if (requestDelay > 2 || (requestDelay === null && elapsed >= 2)) return "no timely resume request";
  if (requestDelay !== null && running) return "running";
  return null;
};

// Where a session check's join stands after one read of the page: null while it may still go live,
// "live", or why it cannot. `page` is the check's own read ({ check, state }): the `check` parameter
// of the document in the tab and the state that document published. Only a page error raised since
// this check began (`errors` from index `errorsAtStart` on) ends the wait early, and a read of another
// check's page, or of one that has published no state yet, is reported as that missing precondition.
export const sessionJoin = (check, page, errors, errorsAtStart) => {
  const raised = errors.slice(errorsAtStart);
  const unless = (missing) => (raised.length ? `${missing}; page errors since the check began: ${raised.slice(-2).join(" | ")}` : null);
  if (page?.check !== check) return unless(`the page for ${check} has not loaded (the tab shows ${page?.check ? `the page for ${page.check}` : "another page"})`);
  if (!page.state) return unless("the page has not published its state");
  if (!page.state.net) return "the page has no match session";
  const { state, close_code: code } = page.state.net;
  if (state === "live") return "live";
  if (state === "closed" || state === "ended") return `the session is ${state} (close code ${code})`;
  return unless(`the session is still ${state}`);
};

// Wait before opening a seat, never during an observation. A single dip in
// one-minute load can still coincide with a stalled browser on the WSL host.
// Share ten minutes of waiting across the sessions on each backend.
export const sessionLoadGate = (limit, readLoad, sleep, log) => {
  let remaining = 600;
  return async () => {
    let quiet = false;
    for (;;) {
      const load = readLoad();
      if (quiet && load <= limit) {
        log(`Starting browser session at one-minute load ${load}`);
        return;
      }
      quiet = load <= limit;
      if (remaining === 0) throw new Error(`no sustained quiet window (load ${load}, limit ${limit}), wait budget exhausted`);
      if (remaining % 60 === 0) log(`Waiting for host load <= ${limit} (now ${load}, ${remaining}s left)`);
      await sleep(10000);
      remaining -= 10;
    }
  };
};
