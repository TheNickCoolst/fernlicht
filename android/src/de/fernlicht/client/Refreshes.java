package de.fernlicht.client;

import android.os.Build;
import android.os.Handler;
import android.os.Looper;
import android.view.Choreographer;
import android.view.Display;

/**
 * Tells the native side when the screen refreshes, so that it can show every picture when it
 * belongs there. In between, the refreshes are regular enough to count on.
 */
final class Refreshes {
    private static final int EVERY_MS = 250;

    private final Handler handler = new Handler(Looper.getMainLooper());
    private final Display display;
    private boolean on;

    Refreshes(Display display) {
        this.display = display;
    }

    void start() {
        on = true;
        handler.removeCallbacksAndMessages(null);
        ask();
    }

    void stop() {
        on = false;
        handler.removeCallbacksAndMessages(null);
    }

    private void ask() {
        if (Build.VERSION.SDK_INT >= 33) {
            Exactly.ask(this);
            return;
        }
        Choreographer.getInstance().postFrameCallback(time -> {
            // The screen takes a picture about now and shows it with the next refresh.
            long lasts = Math.round(1e9 / display.getRefreshRate());
            tell(time, time + lasts, lasts);
        });
    }

    /** With nonsense, pictures are shown at once. */
    private void tell(long taken, long seen, long lasts) {
        if (!on) return;
        Native.refresh(taken, seen, lasts);
        handler.postDelayed(this::ask, EVERY_MS);
    }

    /** From Android 13 on, it says so itself. A class of its own, since older ones lack the names. */
    private static final class Exactly {
        static void ask(Refreshes refreshes) {
            Choreographer.getInstance().postVsyncCallback(frame -> {
                Choreographer.FrameTimeline[] next = frame.getFrameTimelines();
                if (next.length < 2) {
                    refreshes.tell(0, 0, 0);
                    return;
                }
                long seen = next[0].getExpectedPresentationTimeNanos();
                refreshes.tell(next[0].getDeadlineNanos(), seen,
                        next[1].getExpectedPresentationTimeNanos() - seen);
            });
        }
    }
}
