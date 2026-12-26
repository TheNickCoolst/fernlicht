package de.fernlicht.client;

import android.content.Context;
import android.hardware.input.InputManager;
import android.util.SparseArray;
import android.view.InputDevice;
import android.view.KeyEvent;
import android.view.MotionEvent;

/** Controllers that Android knows itself: Xbox, PlayStation, Switch and so on. */
final class Pads implements InputManager.InputDeviceListener {
    private static final class State {
        int buttons;
        final int[] axes = new int[6];
        /** Directions from the hat axis, kept apart from real buttons. */
        int hat;
        int triggers;
    }

    private final InputManager manager;
    private final SparseArray<State> pads = new SparseArray<>();

    Pads(Context context) {
        manager = (InputManager) context.getSystemService(Context.INPUT_SERVICE);
    }

    void start() {
        manager.registerInputDeviceListener(this, null);
    }

    void stop() {
        manager.unregisterInputDeviceListener(this);
        for (int i = 0; i < pads.size(); i++) Native.padGone(pads.keyAt(i));
        pads.clear();
    }

    private static boolean isPad(InputDevice device) {
        if (device == null) return false;
        int sources = device.getSources();
        return (sources & InputDevice.SOURCE_GAMEPAD) == InputDevice.SOURCE_GAMEPAD
                || (sources & InputDevice.SOURCE_JOYSTICK) == InputDevice.SOURCE_JOYSTICK;
    }

    private static int bit(int keyCode) {
        switch (keyCode) {
            case KeyEvent.KEYCODE_BUTTON_A: return Native.PAD_SOUTH;
            case KeyEvent.KEYCODE_BUTTON_B: return Native.PAD_EAST;
            case KeyEvent.KEYCODE_BUTTON_X: return Native.PAD_WEST;
            case KeyEvent.KEYCODE_BUTTON_Y: return Native.PAD_NORTH;
            case KeyEvent.KEYCODE_BUTTON_L1: return Native.PAD_L1;
            case KeyEvent.KEYCODE_BUTTON_R1: return Native.PAD_R1;
            case KeyEvent.KEYCODE_BUTTON_L2: return Native.PAD_L2;
            case KeyEvent.KEYCODE_BUTTON_R2: return Native.PAD_R2;
            // Some controllers call their back button like the system's.
            case KeyEvent.KEYCODE_BACK:
            case KeyEvent.KEYCODE_BUTTON_SELECT: return Native.PAD_BACK;
            case KeyEvent.KEYCODE_MENU:
            case KeyEvent.KEYCODE_BUTTON_START: return Native.PAD_START;
            case KeyEvent.KEYCODE_BUTTON_MODE: return Native.PAD_GUIDE;
            case KeyEvent.KEYCODE_BUTTON_THUMBL: return Native.PAD_L3;
            case KeyEvent.KEYCODE_BUTTON_THUMBR: return Native.PAD_R3;
            case KeyEvent.KEYCODE_DPAD_UP: return Native.PAD_UP;
            case KeyEvent.KEYCODE_DPAD_DOWN: return Native.PAD_DOWN;
            case KeyEvent.KEYCODE_DPAD_LEFT: return Native.PAD_LEFT;
            case KeyEvent.KEYCODE_DPAD_RIGHT: return Native.PAD_RIGHT;
            default: return 0;
        }
    }

    /** Returns whether the key belonged to a controller. */
    boolean key(KeyEvent event) {
        int bit = bit(event.getKeyCode());
        if (bit == 0 || !isPad(event.getDevice())) return false;
        if (event.getRepeatCount() > 0) return true;
        State s = state(event.getDeviceId());
        if (event.getAction() == KeyEvent.ACTION_DOWN) s.buttons |= bit;
        else s.buttons &= ~bit;
        send(event.getDeviceId(), s);
        return true;
    }

    boolean motion(MotionEvent event) {
        InputDevice device = event.getDevice();
        if (!event.isFromSource(InputDevice.SOURCE_JOYSTICK)
                || event.getAction() != MotionEvent.ACTION_MOVE || device == null) {
            return false;
        }
        State s = state(event.getDeviceId());
        s.axes[0] = stick(event, device, MotionEvent.AXIS_X);
        s.axes[1] = stick(event, device, MotionEvent.AXIS_Y);
        // The right stick is Z/RZ; a few controllers use RX/RY and put the
        // triggers on Z/RZ.
        boolean rotated = device.getMotionRange(MotionEvent.AXIS_RX) != null
                && device.getMotionRange(MotionEvent.AXIS_RY) != null
                && device.getMotionRange(MotionEvent.AXIS_LTRIGGER) == null
                && device.getMotionRange(MotionEvent.AXIS_BRAKE) == null;
        s.axes[2] = stick(event, device, rotated ? MotionEvent.AXIS_RX : MotionEvent.AXIS_Z);
        s.axes[3] = stick(event, device, rotated ? MotionEvent.AXIS_RY : MotionEvent.AXIS_RZ);
        s.axes[4] = trigger(event, device,
                rotated ? new int[] {MotionEvent.AXIS_Z}
                        : new int[] {MotionEvent.AXIS_LTRIGGER, MotionEvent.AXIS_BRAKE});
        s.axes[5] = trigger(event, device,
                rotated ? new int[] {MotionEvent.AXIS_RZ}
                        : new int[] {MotionEvent.AXIS_RTRIGGER, MotionEvent.AXIS_GAS});
        s.triggers = (s.axes[4] > 8000 ? Native.PAD_L2 : 0) | (s.axes[5] > 8000 ? Native.PAD_R2 : 0);
        float hx = event.getAxisValue(MotionEvent.AXIS_HAT_X);
        float hy = event.getAxisValue(MotionEvent.AXIS_HAT_Y);
        s.hat = (hx < -0.5f ? Native.PAD_LEFT : 0) | (hx > 0.5f ? Native.PAD_RIGHT : 0)
                | (hy < -0.5f ? Native.PAD_UP : 0) | (hy > 0.5f ? Native.PAD_DOWN : 0);
        send(event.getDeviceId(), s);
        return true;
    }

    private static int stick(MotionEvent event, InputDevice device, int axis) {
        InputDevice.MotionRange range = device.getMotionRange(axis, event.getSource());
        if (range == null) return 0;
        float v = event.getAxisValue(axis);
        // Play around the centre, as the device reports it.
        return Math.abs(v) <= range.getFlat() ? 0 : Math.round(v * 32767);
    }

    private static int trigger(MotionEvent event, InputDevice device, int[] axes) {
        float most = 0;
        for (int axis : axes) {
            InputDevice.MotionRange range = device.getMotionRange(axis, event.getSource());
            if (range == null || range.getRange() <= 0) continue;
            float v = (event.getAxisValue(axis) - range.getMin()) / range.getRange();
            most = Math.max(most, v);
        }
        return Math.round(most * 32767);
    }

    private State state(int device) {
        State s = pads.get(device);
        if (s == null) pads.put(device, s = new State());
        return s;
    }

    private static void send(int device, State s) {
        int[] a = s.axes;
        Native.pad(device, s.buttons | s.hat | s.triggers, a[0], a[1], a[2], a[3], a[4], a[5]);
    }

    @Override
    public void onInputDeviceAdded(int device) {}

    @Override
    public void onInputDeviceChanged(int device) {}

    @Override
    public void onInputDeviceRemoved(int device) {
        if (pads.get(device) == null) return;
        pads.remove(device);
        Native.padGone(device);
    }
}
