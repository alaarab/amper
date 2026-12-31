"""Prove sound after an interruption and typing in a running iOS sample, on the simulator.

A simulator receives no phone call. This attaches the debugger to the sample, posts the notice iOS sends
for a call, and watches whether the output stream still asks the mixer for sound. The sign-in sample also switches fields for the typing check.
Usage: xcrun python3 ci/ios-input.py UDID BUNDLE_ID OUTPUT_PREFIX   (with lldb on PYTHONPATH)
"""
from pathlib import Path
import subprocess
import sys
import time

import lldb

BEGAN, ENDED = 1, 0


def main(udid, bundle, prefix):
    def sim(command, *args):
        return subprocess.check_output(["xcrun", "simctl", command, udid, *args], text=True, timeout=60)

    def pid():
        for line in sim("spawn", "launchctl", "list").splitlines():
            fields = line.split()
            if len(fields) >= 3 and fields[0].isdigit() and bundle in fields[2]:
                return int(fields[0])
        raise RuntimeError(f"{bundle} is not running")

    debugger = lldb.SBDebugger.Create()
    # Attach synchronously, so the app is stopped when the call returns.
    debugger.SetAsync(False)
    target = debugger.CreateTarget("")
    error = lldb.SBError()
    listener = lldb.SBListener("ios-input")
    process = target.AttachToProcessWithID(listener, pid(), error)
    if error.Fail():
        raise RuntimeError(f"attach: {error.GetCString()}")
    print(f"attached, state {process.GetState()}", flush=True)
    debugger.SetAsync(True)

    def wait_for(state, seconds=60, *, after_stop=None):
        deadline = time.monotonic() + seconds
        event = lldb.SBEvent()
        while time.monotonic() < deadline:
            if process.GetState() == state and (
                    after_stop is None or process.GetStopID() != after_stop):
                return
            listener.WaitForEvent(1, event)
        raise TimeoutError(f"process state {process.GetState()}, wanted {state}")

    def run_for(seconds):
        """Takes the debugger's events meanwhile: its state only moves on as they are read."""
        deadline = time.monotonic() + seconds
        event = lldb.SBEvent()
        while (left := deadline - time.monotonic()) > 0:
            if left < 1:
                time.sleep(min(left, 0.02))
                listener.GetNextEvent(event)
            else:
                listener.WaitForEvent(1, event)

    def go():
        error = process.Continue()
        if error.Fail():
            raise RuntimeError(f"continue: {error.GetCString()}")
        wait_for(lldb.eStateRunning)

    def halt():
        error = process.Stop()
        if error.Fail():
            raise RuntimeError(f"stop: {error.GetCString()}")
        wait_for(lldb.eStateStopped)

    # An audio breakpoint can catch the main thread inside a runtime lock.
    # Enter the event loop observer before asking that thread to call the system.
    observer = target.BreakpointCreateByRegex("control_flow_main_end_handler")
    observer.SetThreadID(process.GetThreadAtIndex(0).GetThreadID())
    observer.SetEnabled(False)
    if not observer.GetNumLocations():
        raise RuntimeError("main loop observer not found")

    def stop_at_observer():
        previous = process.GetStopID()
        observer.SetEnabled(True)
        try:
            error = process.Continue()
            if error.Fail():
                raise RuntimeError(f"continue: {error.GetCString()}")
            wait_for(lldb.eStateStopped, after_stop=previous)
            main = process.GetThreadAtIndex(0)
            if (main.GetStopReason() != lldb.eStopReasonBreakpoint
                    or main.GetStopReasonDataAtIndex(0) != observer.GetID()):
                raise RuntimeError(f"unexpected stop: {main.GetStopDescription(300)}")
        finally:
            observer.SetEnabled(False)

    def call(code, *, allow_audio=False):
        """Evaluates Objective-C++ on the main thread of the stopped app."""
        options = lldb.SBExpressionOptions()
        options.SetLanguage(lldb.eLanguageTypeObjC_plus_plus)
        options.SetTimeoutInMicroSeconds(20_000_000)
        options.SetIgnoreBreakpoints(True)
        # Stopping the audio unit can wait for its render thread to finish a callback.
        if allow_audio:
            options.SetStopOthers(False)
        thread = process.GetThreadAtIndex(0)
        process.SetSelectedThread(thread)
        value = thread.GetFrameAtIndex(0).EvaluateExpression(code, options)
        # 0x1001 is lldb's "no result", what a call that returns void gives.
        if value.GetError().Fail() and value.GetError().GetError() != 0x1001:
            raise RuntimeError(f"{code}: {value.GetError().GetCString()}")
        return value.GetValueAsUnsigned()

    def notice(kind, options=None):
        """Posts the audio session's interruption notice with the values iOS sends."""
        stop_at_observer()
        number = '(id)[(id)NSClassFromString(@"NSNumber") numberWithUnsignedInteger:(unsigned long)%d]'
        extra = "" if options is None else (
            f'(void)[amper_info setObject:{number % options} forKey:@"AVAudioSessionInterruptionOptionKey"];')
        call('id amper_info = (id)[(id)NSClassFromString(@"NSMutableDictionary") dictionary];'
             f'(void)[amper_info setObject:{number % kind} forKey:@"AVAudioSessionInterruptionTypeKey"];'
             + extra +
             '(void)[(id)[(id)NSClassFromString(@"NSNotificationCenter") defaultCenter] '
             'postNotificationName:@"AVAudioSessionInterruptionNotification" '
             'object:(id)[(id)NSClassFromString(@"AVAudioSession") sharedInstance] userInfo:amper_info];',
             allow_audio=True)

    # The function the system's sound thread calls for each block. The compiler cannot inline it.
    mixer = target.BreakpointCreateByRegex(r"coreaudio.*render_callback.*input_proc")
    mixer.SetEnabled(False)
    if not mixer.GetNumLocations():
        near = [symbol.GetName() for module in target.modules for symbol in module.symbols
                if "coreaudio" in (symbol.GetName() or "") and "proc" in symbol.GetName()]
        raise RuntimeError(f"the sound callback is not in the program's symbols: {near[:20]}")
    for location in mixer:
        print(f"watching {location.GetAddress().GetSymbol().GetName()}")
    print("threads:", ", ".join(str(thread.GetName()) for thread in process))

    def sounding(seconds=3):
        """Lets the app run, then says whether the stream asks for a block of sound in time. Leaves it stopped."""
        go()
        run_for(1)
        halt()
        mixer.SetEnabled(True)
        go()
        deadline = time.monotonic() + seconds
        event = lldb.SBEvent()
        while process.GetState() != lldb.eStateStopped and time.monotonic() < deadline:
            listener.WaitForEvent(1, event)
        asked = process.GetState() == lldb.eStateStopped
        if not asked:
            halt()
        mixer.SetEnabled(False)
        return asked

    results = []

    def check(name, good, detail):
        results.append(good)
        print(f"{'pass' if good else 'FAIL'} {name}: {detail}", flush=True)

    # It returns with the first block, so only a slow simulator uses the longer wait.
    check("sound-runs", sounding(20), "the stream asks for sound")
    notice(BEGAN)
    check("sound-interrupted", not sounding(), "no sound for 3 s after the interruption began")
    # The end that asks the app to wait for the player.
    notice(ENDED, 0)
    check("sound-waits", not sounding(), "no sound for 3 s after an end that says not to resume")
    go()
    sim("launch", "com.apple.Preferences")
    run_for(5)
    sim("launch", bundle)
    run_for(4)
    halt()
    check("sound-returns", sounding(20), "the stream asks for sound once the player is back")

    # What the on-screen keyboard sends: insertText: and deleteBackward to the first responder.
    def to_field(action, text):
        return call('(BOOL)[(id)[(id)NSClassFromString(@"UIApplication") sharedApplication] '
                    f'sendAction:@selector({action}) to:(id)nil from:(id)@"{text}" forEvent:(id)nil]')

    # Keep the six keys in a single stop. Seeing the five-letter prefix
    # between keys would switch fields before the last key and delete.
    stop_at_observer()
    typed = all([to_field("insertText:", letter) for letter in "amperx"])
    go()
    run_for(2)
    halt()
    stop_at_observer()
    removed = to_field("deleteBackward", "")
    check("keyboard-text", typed and bool(removed), "a text field took six letters and one delete")
    go()
    run_for(2)
    sim("io", "screenshot", f"{prefix}-typed.png")
    halt()
    state = Path(f"{prefix}-state")
    before = state.read_text().endswith("password 5 characters, refocused")
    stop_at_observer()
    inserted = to_field("insertText:", "z")
    go()
    run_for(2)
    halt()
    after = state.read_text().endswith("password 6 characters, refocused")
    check("masked-refocus", before and bool(inserted) and after,
          "the first key after switching away and back kept the five letters")
    process.Detach()
    lldb.SBDebugger.Destroy(debugger)
    if not all(results):
        raise RuntimeError("a check failed")


main(*sys.argv[1:])
