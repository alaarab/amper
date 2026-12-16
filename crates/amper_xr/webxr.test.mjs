import test from "node:test";
import assert from "node:assert/strict";
import { enterVR } from "./webxr.mjs";

test("WebXR enters stereo, loses tracking, clears grabs and ends", async () => {
  const events = {};
  let tick, last;
  const eyes = [];
  const session = {
    visibilityState: "visible",
    inputSources: [{ handedness: "right", gripSpace: {}, gamepad: { buttons: [{ pressed: true }] } }],
    addEventListener(name, cb) { events[name] = cb; },
    requestAnimationFrame(cb) { tick = cb; },
    updateRenderState({ baseLayer }) { assert.ok(baseLayer); },
    async requestReferenceSpace(type) {
      if (type === "local-floor") throw Error();
      assert.equal(type, "local");
      return {};
    },
    async end() { events.end(); },
  };
  Object.defineProperty(navigator, "xr", { value: {
    requestSession(mode) { assert.equal(mode, "immersive-vr"); return session; },
  }});
  globalThis.XRWebGLLayer = class {
    getViewport({ eye }) { return { x: eye === "left" ? 0 : 64, y: 0, width: 64, height: 64 }; }
  };
  const gl = {
    makeXRCompatible() {}, bindFramebuffer() {}, clear() {}, clearColor() {}, disable() {},
    VIEWPORT: 1, COLOR_WRITEMASK: 2, DEPTH_WRITEMASK: 3,
    getParameter(key) {
      if (key === 1) return [7, 4, 200, 100];
      if (key === 2) return [true, false, true, false];
      if (key === 3) return false;
      return [0, 0, 0, 0];
    },
    isEnabled() { return true; },
    enable() {}, scissor() {}, colorMask(...v) { this.mask = v; }, depthMask(v) { this.depth = v; },
    viewport(x) { eyes.push(x); },
  };
  const handle = await enterVR({ getContext: () => gl }, {
    update(frame) { last = frame; }, draw(_, eye) { eyes.push(eye); },
  });
  const frame = {
    getViewerPose: () => ({
      transform: { matrix: 1 },
      views: ["left", "right"].map(eye => ({ eye, transform: { inverse: {} } })),
    }),
    getPose: space => ({ transform: { matrix: space.aim ? 3 : 2 } }),
  };
  tick(1, frame);
  assert.deepEqual(eyes, [0, "left", 64, "right", 7]);
  assert.equal(gl.depth, false);
  assert.deepEqual(gl.mask, [true, false, true, false]);
  assert.equal(last.floorRelative, false);
  assert.equal(last.controllers[1].grab, true);
  tick(2, { getViewerPose: () => null, getPose: () => null });
  assert.equal(last.controllers[1].grab, false);
  assert.equal(eyes.length, 5);
  session.visibilityState = "hidden";
  events.visibilitychange();
  assert.equal(last.controllers[1], null);
  await handle.end();
  tick(3, frame);
  assert.equal(last.head, null);
  let closed = false;
  await assert.rejects(enterVR({ getContext: () => null }, {
    update() {}, onEnd() { closed = true; },
  }), /WebGL2 unavailable/);
  assert.ok(closed);
  session.visibilityState = "visible";
  const pulses = [];
  session.inputSources = [{
    handedness: "left", profiles: ["other", "touch"], gripSpace: {}, targetRaySpace: { aim: true },
    gamepad: { buttons: [{pressed: true, value: 0.7}], axes: [0,0,0.25,-1],
      hapticActuators: [{ pulse(a, ms) { pulses.push([a, ms]); return true; } }] },
  }];
  navigator.xr.requestSession = (mode, options) => {
    assert.equal(mode, "immersive-ar");
    assert.deepEqual(options, { optionalFeatures: [], requiredFeatures: ["bounded-floor"] });
    return session;
  };
  session.requestReferenceSpace = async name => {
    assert.equal(name, "bounded-floor");
    return {};
  };
  const custom = await enterVR({getContext: () => gl}, {
    update(frame) { last = frame; }, draw() {},
    mode: "immersive-ar", optionalFeatures: [], requiredFeatures: ["bounded-floor"],
    referenceSpaces: ["bounded-floor"],
    profiles: { flat: { left: ["boolean", 0], right: ["float", 0], grip: ["float", 0], grab: ["boolean", 0], buzz: ["haptic"] }, touch: { left: { fire: ["boolean", 0], power: ["float", 0], move: ["vector2", 2],
      pointer: ["aim"], hold: ["grip"], rumble: ["haptic", 0] } } },
  });
  tick(4, frame);
  assert.equal(last.floorRelative, true);
  const { actions } = last.controllers[0];
  assert.equal(actions.fire, true);
  assert.equal(actions.power, 0.7);
  assert.deepEqual(actions.move, [0.25,-1]);
  assert.equal(actions.pointer, 3);
  assert.equal(actions.hold, 2);
  assert.equal(await actions.rumble(0.4, 50), true);
  assert.deepEqual(pulses, [[0.4, 50]]);
  session.inputSources = [{ handedness: "right", profiles: ["touch"] }];
  tick(5, frame);
  assert.equal(last.controllers[0], null);
  assert.deepEqual(Object.keys(last.controllers[1].actions), []);
  assert.equal(await actions.rumble(1, 5), false);
  session.inputSources = [{ handedness: "left", profiles: ["flat"], gamepad: {
    buttons: [{ pressed: true, value: 0.5 }],
    vibrationActuator: { playEffect(type, effect) {
      assert.equal(type, "dual-rumble");
      assert.equal(effect.duration, 40);
      return "complete";
    } },
  } }];
  tick(6, frame);
  assert.equal(last.controllers[0].actions.left, true);
  assert.equal(last.controllers[0].actions.right, 0.5);
  assert.equal(last.controllers[0].actions.grip, 0.5);
  assert.equal(last.controllers[0].grip, null);
  assert.equal(last.controllers[0].grab, false);
  assert.equal(await last.controllers[0].actions.buzz(0.5, 40), true);
  await custom.end();
  assert.equal(await actions.rumble(1, 5), false);
  navigator.xr.requestSession = async () => { throw Error("denied"); };
  await assert.rejects(enterVR({}, {}), /denied/);
});
