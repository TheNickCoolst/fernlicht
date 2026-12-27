package de.fernlicht.client;

import android.view.Surface;

/** The Rust side, see crates/sr-android/src/bridge.rs. */
final class Native {
    static {
        System.loadLibrary("fernlicht");
    }

    /** Bits of a controller's buttons, as in sr_core::GamepadButton. */
    static final int PAD_SOUTH = 1, PAD_EAST = 1 << 1, PAD_WEST = 1 << 2, PAD_NORTH = 1 << 3,
            PAD_L1 = 1 << 4, PAD_R1 = 1 << 5, PAD_L2 = 1 << 6, PAD_R2 = 1 << 7,
            PAD_BACK = 1 << 8, PAD_START = 1 << 9, PAD_GUIDE = 1 << 10,
            PAD_L3 = 1 << 11, PAD_R3 = 1 << 12,
            PAD_UP = 1 << 13, PAD_DOWN = 1 << 14, PAD_LEFT = 1 << 15, PAD_RIGHT = 1 << 16;

    static native void init(String dir);

    /** Lines of name, address and status, separated by tabs. A scan takes a second. */
    static native String hosts(boolean scan);

    static native String hostKey(String selection);

    static native void saveHost(String selection, String name, String address, String key);

    static native void removeHost(String selection);

    /**
     * Blocks for up to eight seconds. With take, also if another device is connected. Returns an
     * error message or "".
     */
    static native String connect(String name, String address, String key, boolean take);

    /** Whether connect() just failed because another device is connected. */
    static native boolean busy();

    static native void abandon();

    /** Whether what connect() or run() just reported may be over in a moment. */
    static native boolean lost();

    /**
     * The wanted picture, 0 where the PC may choose. Below that, mbit is a level of how much data
     * to take. Also changes a running session.
     */
    static native void quality(int height, int fps, int mbit);

    /**
     * What the data costs that this device takes: 0 nothing, 1 there is only so much of it, 2 the
     * user wants to save it. Also changes a running session.
     */
    static native void cost(int cost);

    /**
     * The best video format this device decodes: 0 H.264, 1 HEVC, 2 AV1. Also changes a running
     * session.
     */
    static native void format(int best);

    /** The format that has not worked since that call, so that the one before took its place, or 0. */
    static native int refused();

    /** Whether pictures are shown in the rhythm they were made in, or each one at once. */
    static native void even(boolean on);

    /**
     * One of the screen's refreshes, by System.nanoTime(): until when it takes a picture, when
     * that can be seen, and how long it lasts.
     */
    static native void refresh(long taken, long seen, long lasts);

    /** Milliseconds of silence, a tab, numbers to show. "" without a session. */
    static native String health();

    /** Blocks until the session ends. Returns the reason, "" after stop(). */
    static native String run(Surface surface, StreamActivity listener);

    static native void stop();

    static native void moveTo(float x, float y);

    static native void moveBy(int dx, int dy);

    static native void button(int button, boolean down);

    static native void scroll(int dx, int dy);

    static native int hidOf(int scanCode);

    static native void key(int hid, boolean down);

    static native void text(String text);

    static native void releaseAll();

    static native void pad(int device, int buttons, int lx, int ly, int rx, int ry, int lt, int rt);

    static native void padGone(int device);

    /** 0 left, 1 right, -1 no Joy-Con 2. */
    static native int joyconSide(String name, byte[] manufacturerData);

    static native String joyconUuid(boolean command);

    /** Two bytes of pause in ms, then what to write; null after the last one. */
    static native byte[] joyconCommand(int index);

    static native boolean joycon(int side, byte[] report);

    static native void joyconGone(int side);

    private Native() {}
}
