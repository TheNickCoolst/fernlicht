package de.fernlicht.client;

import android.os.Handler;
import android.os.Looper;
import android.view.HapticFeedbackConstants;
import android.view.InputDevice;
import android.view.MotionEvent;
import android.view.View;

/**
 * Fingers, pens and real mice as the host's mouse.
 *
 * <p>Two ways to point: directly, where a touch means the spot under the finger, or like a
 * trackpad, where the finger moves the pointer. Both: two fingers scroll, tapping with two
 * fingers is a right click.
 */
final class TouchMouse {
    private static final int LEFT = 0, RIGHT = 1, MIDDLE = 2;
    private static final int LONG_PRESS_MS = 420, TAP_MS = 250, DOUBLE_TAP_MS = 280;
    /** Samsung's ACTION_PEN_DOWN; UP, MOVE and CANCEL follow like the standard ones. */
    private static final int PEN_DOWN = 211;
    /** How long after the pen a finger still counts as the hand holding it. */
    private static final int PALM_MS = 400;
    /** Wheel units (120 per notch) for one dp of finger movement. */
    private static final float SCROLL_PER_DP = 3f;

    private final View picture;
    private final float dp;
    private final float slop;
    private final Handler handler = new Handler(Looper.getMainLooper());
    private final Runnable longPress = this::onLongPress;
    boolean trackpad;

    private float downX, downY, lastX, lastY;
    private long downTime, lastTime, lastTapTime;
    private int fingers;
    private boolean moved, holding, spent;
    /** Height in the picture that was last pointed at, 0 to 1. */
    private float spot = 1;
    private float restX, restY, scrollX, scrollY;

    /** Positions count relative to {@code picture}, which must lie in the touched view. */
    TouchMouse(View picture) {
        this.picture = picture;
        dp = picture.getResources().getDisplayMetrics().density;
        slop = 9 * dp;
    }

    /** Where text is probably being entered, as a height in the picture. */
    float spot() {
        // Like a trackpad nobody knows; most text fields are at the bottom.
        return trackpad ? 1 : spot;
    }

    /** Let go, for example when the picture goes away. */
    void cancel() {
        handler.removeCallbacks(longPress);
        release();
        liftPen();
        spent = true;
    }

    private int penButton = -1;
    private long penTime = -PALM_MS;
    private boolean palm;

    /**
     * A pen points exactly: it presses where it touches, without waiting whether a tap or a drag
     * comes of it. Its button makes it a right click.
     */
    private boolean pen(MotionEvent e) {
        int type = e.getToolType(e.getActionIndex());
        int action = e.getActionMasked();
        // Samsung reports a pen whose button is held with actions of its own.
        boolean button = action >= PEN_DOWN && action <= PEN_DOWN + 3
                || (e.getButtonState() & (MotionEvent.BUTTON_STYLUS_PRIMARY
                        | MotionEvent.BUTTON_SECONDARY)) != 0;
        if (action >= PEN_DOWN && action <= PEN_DOWN + 3) action -= PEN_DOWN;
        else if (type != MotionEvent.TOOL_TYPE_STYLUS && type != MotionEvent.TOOL_TYPE_ERASER) {
            // The hand that holds the pen rests on the screen. What starts as
            // the hand stays one until it is lifted.
            if (action == MotionEvent.ACTION_DOWN) palm = e.getEventTime() - penTime < PALM_MS;
            return palm || penButton >= 0;
        }
        penTime = e.getEventTime();
        switch (action) {
            case MotionEvent.ACTION_DOWN:
                cancel();
                point(e.getX(), e.getY());
                penButton = button ? RIGHT : LEFT;
                Native.button(penButton, true);
                break;
            case MotionEvent.ACTION_MOVE:
                point(e.getX(), e.getY());
                break;
            case MotionEvent.ACTION_UP:
            case MotionEvent.ACTION_CANCEL:
                liftPen();
                break;
            default:
                break;
        }
        return true;
    }

    private void liftPen() {
        if (penButton >= 0) Native.button(penButton, false);
        penButton = -1;
    }

    /**
     * A touchpad looks like a mouse with a finger: with a button down it is dragging, without one
     * two fingers are scrolling.
     */
    private boolean touchpad(MotionEvent e) {
        if (!e.isFromSource(InputDevice.SOURCE_MOUSE)
                || e.getToolType(0) != MotionEvent.TOOL_TYPE_FINGER) {
            return false;
        }
        if (e.getButtonState() != 0) {
            point(e.getX(), e.getY());
            return true;
        }
        if (e.getActionMasked() == MotionEvent.ACTION_DOWN) {
            scrollX = scrollY = 0;
        } else if (e.getActionMasked() == MotionEvent.ACTION_MOVE) {
            scroll(e.getX() - lastX, e.getY() - lastY);
        }
        lastX = e.getX();
        lastY = e.getY();
        return true;
    }

    /** Like on a touch screen: the content follows the fingers. */
    private void scroll(float dx, float dy) {
        scrollX -= dx / dp * SCROLL_PER_DP;
        scrollY += dy / dp * SCROLL_PER_DP;
        int sx = (int) scrollX, sy = (int) scrollY;
        scrollX -= sx;
        scrollY -= sy;
        if (sx != 0 || sy != 0) Native.scroll(sx, sy);
    }

    boolean touch(MotionEvent e) {
        if (pen(e) || touchpad(e)) return true;
        if (e.getToolType(0) == MotionEvent.TOOL_TYPE_MOUSE) {
            // The buttons come as separate events, see generic().
            if (e.getActionMasked() == MotionEvent.ACTION_MOVE) point(e.getX(), e.getY());
            return true;
        }
        float x = 0, y = 0;
        boolean lifting = e.getActionMasked() == MotionEvent.ACTION_POINTER_UP;
        int n = 0;
        for (int i = 0; i < e.getPointerCount(); i++) {
            if (lifting && i == e.getActionIndex()) continue;
            x += e.getX(i);
            y += e.getY(i);
            n++;
        }
        x /= n;
        y /= n;
        switch (e.getActionMasked()) {
            case MotionEvent.ACTION_DOWN:
                downX = lastX = x;
                downY = lastY = y;
                downTime = lastTime = e.getEventTime();
                fingers = 1;
                moved = spent = false;
                restX = restY = scrollX = scrollY = 0;
                if (trackpad && downTime - lastTapTime < DOUBLE_TAP_MS) {
                    // Tap and hold: drag.
                    Native.button(LEFT, true);
                    holding = true;
                } else {
                    handler.postDelayed(longPress, LONG_PRESS_MS);
                }
                break;
            case MotionEvent.ACTION_POINTER_DOWN:
                handler.removeCallbacks(longPress);
                release();
                fingers = Math.max(fingers, e.getPointerCount());
                lastX = downX = x;
                lastY = downY = y;
                break;
            case MotionEvent.ACTION_POINTER_UP:
                // The middle of the remaining fingers is somewhere else.
                lastX = x;
                lastY = y;
                break;
            case MotionEvent.ACTION_MOVE:
                move(x, y, e.getEventTime());
                break;
            case MotionEvent.ACTION_UP:
                handler.removeCallbacks(longPress);
                boolean tap = !moved && !spent && e.getEventTime() - downTime < TAP_MS;
                if (holding) {
                    release();
                } else if (tap && fingers == 2) {
                    if (!trackpad) point(downX, downY);
                    click(RIGHT);
                } else if (tap && fingers == 3) {
                    click(MIDDLE);
                } else if (tap || (!trackpad && !moved && !spent && fingers == 1)) {
                    if (!trackpad) point(downX, downY);
                    click(LEFT);
                    lastTapTime = e.getEventTime();
                }
                break;
            case MotionEvent.ACTION_CANCEL:
                cancel();
                break;
        }
        return true;
    }

    private void move(float x, float y, long time) {
        float dx = x - lastX, dy = y - lastY;
        if (!moved && Math.hypot(x - downX, y - downY) < slop && !holding) return;
        if (!moved) {
            moved = true;
            handler.removeCallbacks(longPress);
            if (fingers == 1 && !trackpad && !spent) {
                // Drag from where the finger came down.
                point(downX, downY);
                Native.button(LEFT, true);
                holding = true;
            }
        }
        float ms = Math.max(1, time - lastTime);
        lastX = x;
        lastY = y;
        lastTime = time;
        if (spent && !trackpad) return;
        if (fingers >= 2) {
            scroll(dx, dy);
        } else if (trackpad) {
            float speed = (float) Math.hypot(dx, dy) / dp / ms;
            float gain = (1.1f + Math.min(speed, 3f) * 0.9f) / dp;
            restX += dx * gain;
            restY += dy * gain;
            int mx = (int) restX, my = (int) restY;
            restX -= mx;
            restY -= my;
            if (mx != 0 || my != 0) Native.moveBy(mx, my);
        } else {
            point(x, y);
        }
    }

    private void onLongPress() {
        if (moved || fingers != 1) return;
        spent = true;
        picture.performHapticFeedback(HapticFeedbackConstants.LONG_PRESS);
        if (trackpad) {
            Native.button(LEFT, true);
            holding = true;
        } else {
            point(downX, downY);
            click(RIGHT);
        }
    }

    private void release() {
        if (holding) Native.button(LEFT, false);
        holding = false;
    }

    private static void click(int button) {
        Native.button(button, true);
        Native.button(button, false);
    }

    private void point(float x, float y) {
        // getY() because the picture moves up for the keyboard.
        spot = Math.max(0, Math.min(1, (y - picture.getY()) / Math.max(1, picture.getHeight())));
        Native.moveTo((x - picture.getX()) / Math.max(1, picture.getWidth()), spot);
    }

    /** Hovering, wheel and buttons of a real mouse. */
    boolean generic(MotionEvent e) {
        if (!e.isFromSource(InputDevice.SOURCE_CLASS_POINTER)) return false;
        switch (e.getActionMasked()) {
            case MotionEvent.ACTION_HOVER_MOVE:
                if (e.getToolType(0) == MotionEvent.TOOL_TYPE_STYLUS) penTime = e.getEventTime();
                point(e.getX(), e.getY());
                return true;
            case MotionEvent.ACTION_SCROLL:
                wheel(e);
                return true;
            case MotionEvent.ACTION_BUTTON_PRESS:
            case MotionEvent.ACTION_BUTTON_RELEASE:
                mouseButton(e);
                return true;
            default:
                return false;
        }
    }

    /** Events of a mouse whose pointer is captured: only relative movement. */
    boolean captured(MotionEvent e) {
        switch (e.getActionMasked()) {
            case MotionEvent.ACTION_MOVE:
                if (e.isFromSource(InputDevice.SOURCE_MOUSE_RELATIVE)) {
                    float dx = e.getX(), dy = e.getY();
                    for (int i = 0; i < e.getHistorySize(); i++) {
                        dx += e.getHistoricalX(i);
                        dy += e.getHistoricalY(i);
                    }
                    Native.moveBy(Math.round(dx), Math.round(dy));
                }
                return true;
            case MotionEvent.ACTION_SCROLL:
                wheel(e);
                return true;
            case MotionEvent.ACTION_BUTTON_PRESS:
            case MotionEvent.ACTION_BUTTON_RELEASE:
                mouseButton(e);
                return true;
            default:
                return false;
        }
    }

    private static void wheel(MotionEvent e) {
        Native.scroll(Math.round(e.getAxisValue(MotionEvent.AXIS_HSCROLL) * 120),
                Math.round(e.getAxisValue(MotionEvent.AXIS_VSCROLL) * 120));
    }

    private static void mouseButton(MotionEvent e) {
        boolean down = e.getActionMasked() == MotionEvent.ACTION_BUTTON_PRESS;
        switch (e.getActionButton()) {
            case MotionEvent.BUTTON_PRIMARY: Native.button(LEFT, down); break;
            case MotionEvent.BUTTON_SECONDARY: Native.button(RIGHT, down); break;
            case MotionEvent.BUTTON_TERTIARY: Native.button(MIDDLE, down); break;
            case MotionEvent.BUTTON_BACK: Native.button(3, down); break;
            case MotionEvent.BUTTON_FORWARD: Native.button(4, down); break;
            default: break;
        }
    }
}
