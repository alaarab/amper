const demo = {
  "*": { grab: ["boolean", 1, 0], grip: ["grip"], aim: ["aim"] },
};

function sample(source, xr, space, profiles, active) {
  const pad = source.gamepad;
  const profile = source.profiles?.find(name => Object.hasOwn(profiles, name));
  const selected = profiles[profile ?? "*"] ?? {};
  const perSide = [selected.left, selected.right].some(item => item && !Array.isArray(item));
  const bindings = perSide ? selected[source.handedness] ?? {} : selected;
  const actions = Object.create(null);
  for (const [name, [type, index = 0, fallback]] of Object.entries(bindings)) {
    switch (type) {
      case "aim":
      case "grip": {
        const from = type === "aim" ? source.targetRaySpace : source.gripSpace;
        if (from) actions[name] = xr.getPose(from, space)?.transform.matrix ?? null;
        break;
      }
      case "boolean":
      case "float": {
        const button = pad?.buttons?.[index] ?? pad?.buttons?.[fallback];
        if (button) actions[name] = type === "boolean" ? button.pressed : button.value;
        break;
      }
      case "vector2": {
        const axes = pad?.axes;
        if (axes?.[index + 1] != null) actions[name] = [axes[index], axes[index + 1]];
        break;
      }
      case "haptic":
        actions[name] = async (amplitude, ms) => {
          if (!active() || !Number.isFinite(amplitude) || amplitude < 0 || amplitude > 1 ||
              !Number.isFinite(ms) || ms <= 0) return false;
          const actuator = pad?.hapticActuators?.[index];
          if (actuator?.pulse) return actuator.pulse(amplitude, ms);
          if (index === 0 && pad?.vibrationActuator?.playEffect) {
            return await pad.vibrationActuator.playEffect("dual-rumble", {
              duration: ms, weakMagnitude: amplitude, strongMagnitude: amplitude,
            }) === "complete";
          }
          return false;
        };
        break;
      default: throw new TypeError("Unknown XR action type " + type);
    }
  }
  const joints = source.hand && Array.from(source.hand.values(),
    joint => xr.getJointPose(joint, space)?.transform.matrix ?? null);
  const grip = bindings.grip?.[0] === "grip" ? actions.grip ?? null : null;
  const aim = bindings.aim?.[0] === "aim" ? actions.aim ?? null : null;
  return { actions, joints, grip, aim,
    grab: !!grip && bindings.grab?.[0] === "boolean" && actions.grab === true };
}

// Call from a user gesture. draw runs synchronously once per eye.
// Matrices are WebGL column-major. All poses are relative to space.
export async function enterVR(canvas, { update, draw, preset = "medium", onEnd, onError, onReset,
  profiles = demo, mode = "immersive-vr", optionalFeatures = ["local-floor", "hand-tracking"],
  requiredFeatures = [], referenceSpaces = ["local-floor", "local"],
}) {
  const scale = { low: 0.5, medium: 0.75, high: 1 }[preset];
  if (!scale) throw new RangeError("Unknown XR preset");
  if (!navigator.xr) throw new Error("WebXR needs a secure context and an XR browser");
  const session = await navigator.xr.requestSession(mode, {
    optionalFeatures, requiredFeatures,
  });
  let ended = false;
  const ensureActive = () => {
    if (ended) throw new Error("XR session ended during setup");
  };
  const close = async () => {
    if (!ended) {
      try { await session.end(); } catch (error) { console.error(error); }
    }
  };
  const reset = () => update({ head: null, controllers: [null, null] });
  session.addEventListener("end", () => {
    ended = true;
    try { reset(); } finally { onEnd?.(); }
  }, { once: true });
  session.addEventListener("visibilitychange", () => {
    if (session.visibilityState !== "visible") reset();
  });
  try {
    const gl = canvas.getContext("webgl2", { xrCompatible: true });
    if (!gl) throw new Error("WebGL2 unavailable");
    await gl.makeXRCompatible();
    ensureActive();
    const layer = new XRWebGLLayer(session, gl, {
      framebufferScaleFactor: scale, antialias: preset === "high",
    });
    session.updateRenderState({ baseLayer: layer });
    let space, selected, failure;
    for (const name of referenceSpaces) {
      ensureActive();
      try {
        space = await session.requestReferenceSpace(name);
        selected = name;
        break;
      } catch (error) { failure = error; }
    }
    if (!space) throw failure ?? new RangeError("No XR reference spaces");
    const floorRelative = selected === "local-floor" || selected === "bounded-floor";
    ensureActive();
    space.addEventListener?.("reset", event => {
      if (ended) return;
      reset();
      onReset?.(event.transform?.matrix ?? null);
    });
    function frame(time, xr) {
      if (ended) return;
      try {
        const pose = xr.getViewerPose(space);
        const controllers = [null, null];
        if (session.visibilityState === "visible") {
          for (const source of session.inputSources) {
            const side = ["left", "right"].indexOf(source.handedness);
            if (side < 0) continue;
            controllers[side] = sample(source, xr, space, profiles, () =>
              !ended && session.visibilityState === "visible" && Array.from(session.inputSources).includes(source));
          }
        }
        update({ time, head: pose?.transform.matrix ?? null, controllers, space, floorRelative });
        if (pose) {
          const previous = {
            read: gl.getParameter(gl.READ_FRAMEBUFFER_BINDING),
            draw: gl.getParameter(gl.DRAW_FRAMEBUFFER_BINDING),
            viewport: gl.getParameter(gl.VIEWPORT),
            scissor: gl.getParameter(gl.SCISSOR_BOX),
            enabled: gl.isEnabled(gl.SCISSOR_TEST),
            color: gl.getParameter(gl.COLOR_WRITEMASK),
            depth: gl.getParameter(gl.DEPTH_WRITEMASK),
            clear: gl.getParameter(gl.COLOR_CLEAR_VALUE),
          };
          try {
            gl.bindFramebuffer(gl.FRAMEBUFFER, layer.framebuffer);
            gl.disable(gl.SCISSOR_TEST);
            gl.colorMask(true, true, true, true);
            gl.depthMask(true);
            gl.clearColor(0, 0, 0, mode === "immersive-ar" ? 0 : 1);
            gl.clear(gl.COLOR_BUFFER_BIT | gl.DEPTH_BUFFER_BIT);
            for (const view of pose.views) {
              const vp = layer.getViewport(view);
              gl.bindFramebuffer(gl.FRAMEBUFFER, layer.framebuffer);
              gl.enable(gl.SCISSOR_TEST);
              gl.scissor(vp.x, vp.y, vp.width, vp.height);
              gl.viewport(vp.x, vp.y, vp.width, vp.height);
              draw(gl, view.eye, view.projectionMatrix, view.transform.inverse.matrix);
            }
          } finally {
            gl.bindFramebuffer(gl.READ_FRAMEBUFFER, previous.read);
            gl.bindFramebuffer(gl.DRAW_FRAMEBUFFER, previous.draw);
            gl.viewport(...previous.viewport);
            gl.scissor(...previous.scissor);
            if (previous.enabled) gl.enable(gl.SCISSOR_TEST);
            else gl.disable(gl.SCISSOR_TEST);
            gl.colorMask(...previous.color);
            gl.depthMask(previous.depth);
            gl.clearColor(...previous.clear);
          }
        }
        session.requestAnimationFrame(frame);
      } catch (error) {
        void close().then(() => (onError ?? console.error)(error));
      }
    }
    session.requestAnimationFrame(frame);
    return session;
  } catch (error) {
    await close();
    throw error;
  }
}
