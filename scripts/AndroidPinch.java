// Run with app_process under adb's shell UID on the dedicated smoke emulator.
import android.view.InputEvent;
import android.os.SystemClock;
import android.view.InputDevice;
import android.view.MotionEvent;
import android.view.MotionEvent.PointerCoords;
import android.view.MotionEvent.PointerProperties;

public final class AndroidPinch {
    public static void main(String[] args) throws Exception {
        android.os.Looper.prepare();
        // Use the shell input service, as adb shell input does. Instrumentation
        // targets its own window and the shell has no activity.
        Class<?> manager = Class.forName("android.hardware.input.InputManagerGlobal");
        Object input = manager.getMethod("getInstance").invoke(null);
        java.lang.reflect.Method inject = manager.getMethod("injectInputEvent", InputEvent.class, int.class);
        long start = SystemClock.uptimeMillis();
        PointerProperties[] fingers = {new PointerProperties(), new PointerProperties()};
        PointerCoords[] positions = {new PointerCoords(), new PointerCoords()};
        for (int i = 0; i < 2; i++) {
            fingers[i].id = i;
            fingers[i].toolType = MotionEvent.TOOL_TYPE_FINGER;
            positions[i].pressure = 1;
            positions[i].y = 220;
        }
        int second = 1 << MotionEvent.ACTION_POINTER_INDEX_SHIFT;
        for (int step = 0; step <= 15; step++) {
            int action = MotionEvent.ACTION_MOVE;
            if (step == 0) action = MotionEvent.ACTION_DOWN;
            if (step == 1) action = MotionEvent.ACTION_POINTER_DOWN | second;
            if (step == 14) action = MotionEvent.ACTION_POINTER_UP | second;
            if (step == 15) action = MotionEvent.ACTION_UP;
            int offset = Math.max(0, Math.min(12, step - 1)) * 10;
            positions[0].x = 300 - offset;
            positions[1].x = 420 + offset;
            MotionEvent event = MotionEvent.obtain(start, SystemClock.uptimeMillis(), action,
                step == 0 || step == 15 ? 1 : 2, fingers, positions, 0, 0, 1, 1, 0, 0,
                InputDevice.SOURCE_TOUCHSCREEN, 0);
            if (!Boolean.TRUE.equals(inject.invoke(input, event, 2))) {
                throw new IllegalStateException("input failed at step " + step);
            }
            event.recycle();
            SystemClock.sleep(120);
        }
    }
}
