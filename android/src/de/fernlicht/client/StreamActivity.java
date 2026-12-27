package de.fernlicht.client;

import android.app.Activity;
import android.app.AlertDialog;
import android.content.Context;
import android.content.Intent;
import android.content.SharedPreferences;
import android.graphics.Color;
import android.net.ConnectivityManager;
import android.net.wifi.WifiManager;
import android.os.Build;
import android.os.Bundle;
import android.os.Process;
import android.os.SystemClock;
import android.util.Log;
import android.view.Display;
import android.view.Gravity;
import android.view.KeyEvent;
import android.view.MotionEvent;
import android.view.PointerIcon;
import android.view.Surface;
import android.view.SurfaceHolder;
import android.view.SurfaceView;
import android.view.View;

import android.view.WindowInsets;
import android.view.WindowInsetsController;
import android.view.WindowManager;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputConnection;
import android.view.inputmethod.InputMethodManager;
import android.widget.FrameLayout;
import android.widget.TextView;

import java.util.ArrayList;
import java.util.List;

/** Shows one PC and sends touches, keys and controllers to it. */
public final class StreamActivity extends Activity implements SurfaceHolder.Callback {
    static final String SELECTION = "selection", NAME = "name", ADDRESS = "address", KEY = "key";
    static final String MESSAGE = "message";
    /** How long to look for a PC that was there a moment ago, and for how long it may be silent. */
    private static final long RETRY_MS = 60_000, SILENCE_MS = 2000;
    /** The PC takes a few seconds to give up a lost session. Busy after that, it is with another device. */
    private static final long OWN_SESSION_MS = 12_000;

    private Screen screen;
    private SurfaceView picture;
    private TextView status;
    private TextView numbers;
    private TextView menuButton;
    private TouchMouse mouse;
    private Keys keys;
    private Pads pads;
    private SharedPreferences settings;
    private final List<WifiManager.WifiLock> wifi = new ArrayList<>();
    private Refreshes refreshes;
    /** Stretch the picture to the whole screen instead of keeping its shape. */
    private boolean fill;
    private boolean keyboardOpen;
    private int keyboardHeight;
    private int videoWidth = 16, videoHeight = 9;
    /** Pictures per second this screen can show. */
    private int refresh = 60;
    /** There is a picture, so messages go on top of it. */
    private boolean playing;
    /** Asks whether to take the PC over from another device, and that has been said yes to. */
    private AlertDialog question;
    private boolean take;

    /** Guards the fields below, which the session thread shares. */
    private final Object lock = new Object();
    private Surface surface;
    private Thread session;
    private boolean running;
    private boolean leaving;

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        // Android may restore this screen without the list before it.
        Native.init(getFilesDir().getPath());
        settings = getSharedPreferences("settings", MODE_PRIVATE);
        getWindow().addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
        useFastestRefresh();
        refreshes = new Refreshes(getWindowManager().getDefaultDisplay());
        StreamMenu.apply(settings, refresh);
        if (Build.VERSION.SDK_INT >= 30) getWindow().setDecorFitsSystemWindows(false);

        screen = new Screen(this);
        picture = new SurfaceView(this);
        screen.addView(picture);
        picture.getHolder().addCallback(this);
        mouse = new TouchMouse(picture);
        keys = new Keys(this);
        pads = new Pads(this);

        status = new TextView(this);
        status.setTextColor(Color.WHITE);
        status.setTextSize(18);
        status.setGravity(Gravity.CENTER);
        screen.addView(status, new FrameLayout.LayoutParams(-1, -1));

        float dp = getResources().getDisplayMetrics().density;
        numbers = new TextView(this);
        numbers.setTextColor(Color.WHITE);
        numbers.setTextSize(12);
        numbers.setBackgroundColor(0x99000000);
        numbers.setPadding(Math.round(10 * dp), Math.round(4 * dp),
                Math.round(10 * dp), Math.round(4 * dp));
        screen.addView(numbers, new FrameLayout.LayoutParams(-2, -2, Gravity.TOP | Gravity.START));
        menuButton = new TextView(this);
        menuButton.setText("☰");
        menuButton.setContentDescription("Menü");
        menuButton.setTextColor(Color.WHITE);
        menuButton.setTextSize(20);
        menuButton.setGravity(Gravity.CENTER);
        menuButton.setAlpha(0.45f);
        menuButton.setBackgroundResource(R.drawable.card);
        menuButton.setOnClickListener(v -> showMenu());
        int size = Math.round(44 * dp);
        FrameLayout.LayoutParams corner =
                new FrameLayout.LayoutParams(size, size, Gravity.TOP | Gravity.END);
        corner.setMargins(0, Math.round(10 * dp), Math.round(10 * dp), 0);
        screen.addView(menuButton, corner);

        keys.bar.setVisibility(View.GONE);
        screen.addView(keys.bar, new FrameLayout.LayoutParams(-1, -2, Gravity.BOTTOM));
        applySettings();
        setContentView(screen);
        screen.setOnApplyWindowInsetsListener((v, insets) -> {
            onInsets(insets);
            return insets;
        });

        if (Build.VERSION.SDK_INT >= 29) keepWifiAwake(WifiManager.WIFI_MODE_FULL_LOW_LATENCY);
        // From Android 14 on, that is the same as the one above.
        if (Build.VERSION.SDK_INT < 34) keepWifiAwake(WifiManager.WIFI_MODE_FULL_HIGH_PERF);
    }

    private void keepWifiAwake(int mode) {
        WifiManager manager = getApplicationContext().getSystemService(WifiManager.class);
        if (manager == null) return;
        WifiManager.WifiLock lock = manager.createWifiLock(mode, "fernlicht " + mode);
        lock.setReferenceCounted(false);
        wifi.add(lock);
    }

    /** A 120 Hz screen shows even a 60 fps picture sooner. */
    private void useFastestRefresh() {
        Display display = getWindowManager().getDefaultDisplay();
        Display.Mode best = display.getMode();
        for (Display.Mode mode : display.getSupportedModes()) {
            if (mode.getPhysicalWidth() == best.getPhysicalWidth()
                    && mode.getPhysicalHeight() == best.getPhysicalHeight()
                    && mode.getRefreshRate() > best.getRefreshRate()) {
                best = mode;
            }
        }
        WindowManager.LayoutParams window = getWindow().getAttributes();
        window.preferredDisplayModeId = best.getModeId();
        getWindow().setAttributes(window);
        refresh = Math.round(best.getRefreshRate());
    }

    /** Takes over what the menu may have changed. */
    void applySettings() {
        fill = settings.getBoolean("fill", false);
        mouse.trackpad = settings.getBoolean("trackpad", false);
        if (!mouse.trackpad) screen.releasePointerCapture();
        numbers.setText("");
        numbers.setVisibility(settings.getBoolean("stats", false) ? View.VISIBLE : View.GONE);
        screen.requestLayout();
    }

    /** Shows a message in the middle, or takes it away again with "". */
    private void say(String message) {
        if (message.contentEquals(status.getText())) return;
        status.setText(message);
        status.setBackgroundColor(playing ? 0x99000000 : Color.TRANSPARENT);
        status.setVisibility(message.isEmpty() ? View.GONE : View.VISIBLE);
    }

    /** Tells the native side what data costs, for as long as there is a network at all. */
    private void tellCost() {
        ConnectivityManager network = getSystemService(ConnectivityManager.class);
        if (network == null || network.getActiveNetwork() == null) return;
        boolean save = network.getRestrictBackgroundStatus()
                == ConnectivityManager.RESTRICT_BACKGROUND_STATUS_ENABLED;
        // Mobile data, or the hotspot of another phone.
        Native.cost(!network.isActiveNetworkMetered() ? 0 : save ? 2 : 1);
    }

    /** Once a second: the network, the numbers, and whether the PC is still there. */
    private final Runnable watch = new Runnable() {
        @Override
        public void run() {
            screen.postDelayed(this, 1000);
            tellCost();
            StreamMenu.rememberRefused(settings);
            String[] health = Native.health().split("\t", 2);
            if (health.length < 2 || !playing) return;
            numbers.setText(health[1]);
            say(Long.parseLong(health[0]) < SILENCE_MS ? "" : "Verbindung hakt …");
        }
    };

    @Override
    protected void onStart() {
        super.onStart();
        JoyCons.get(this).enter();
        JoyCons.get(this).streaming(true);
        pads.start();
        for (WifiManager.WifiLock lock : wifi) {
            try {
                lock.acquire();
            } catch (SecurityException e) {
                // A few Samsung devices refuse, although the app is allowed to.
                Log.w("Fernlicht", "Wi-Fi may doze: " + e);
            }
        }
        refreshes.start();
        screen.post(watch);
    }

    @Override
    protected void onStop() {
        super.onStop();
        screen.removeCallbacks(watch);
        refreshes.stop();
        pads.stop();
        JoyCons.get(this).streaming(false);
        JoyCons.get(this).leave();
        for (WifiManager.WifiLock lock : wifi) if (lock.isHeld()) lock.release();
    }

    // ---------- session ----------

    @Override
    public void surfaceCreated(SurfaceHolder holder) {
        // Or Android may slow the screen down to the rate of the video.
        if (Build.VERSION.SDK_INT >= 30) {
            holder.getSurface().setFrameRate(refresh, Surface.FRAME_RATE_COMPATIBILITY_DEFAULT);
        }
        synchronized (lock) {
            surface = holder.getSurface();
        }
        if (question == null || !question.isShowing()) begin();
    }

    private void begin() {
        synchronized (lock) {
            if (session != null) return; // still connecting, and it will find the surface
            session = new Thread(this::play, "fernlicht-session");
            session.start();
        }
        playing = false;
        say("Verbinde mit " + getIntent().getStringExtra(NAME) + " …");
    }

    /** Only one device at a time can have a PC. */
    private void ask(String busy) {
        if (isFinishing() || isDestroyed()) return;
        say("");
        question = new AlertDialog.Builder(this)
                .setMessage(busy + " Hier weitermachen?")
                .setPositiveButton("Übernehmen", (d, w) -> {
                    take = true;
                    begin();
                })
                .setNegativeButton("Abbrechen", (d, w) -> leave(""))
                .setOnCancelListener(d -> leave(""))
                .show();
    }

    @Override
    public void surfaceChanged(SurfaceHolder holder, int format, int width, int height) {}

    @Override
    public void surfaceDestroyed(SurfaceHolder holder) {
        mouse.cancel();
        Thread wait;
        synchronized (lock) {
            surface = null;
            wait = running ? session : null;
        }
        if (wait == null) return;
        // Nobody may draw on the surface once this method has returned.
        Native.stop();
        try {
            wait.join(2000);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
        }
    }

    /** The session thread. */
    private void play() {
        // Also for the threads it starts: a packet that has to wait here looks like a slow network.
        Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_DISPLAY);
        Intent host = getIntent();
        String name = host.getStringExtra(NAME);
        String address = host.getStringExtra(ADDRESS), key = host.getStringExtra(KEY);
        boolean known = false;
        long lostAt = 0;
        while (true) {
            tellCost();
            String message = Native.connect(name, address, key, take);
            take = false;
            if (message.isEmpty()) {
                // Now the key is known to be right.
                if (!known) Native.saveHost(host.getStringExtra(SELECTION), name, address, key);
                known = true;
                lostAt = 0;
                Surface target;
                synchronized (lock) {
                    target = surface;
                    running = target != null;
                }
                if (target == null) Native.abandon();
                else message = Native.run(target, this);
            }
            long now = SystemClock.elapsedRealtime();
            if (lostAt == 0) lostAt = now;
            boolean busy = Native.busy();
            // The Wi-Fi may only have dropped out for a moment.
            boolean retry = known && !message.isEmpty() && Native.lost()
                    && now - lostAt < (busy ? OWN_SESSION_MS : RETRY_MS);
            boolean again, ask;
            synchronized (lock) {
                running = false;
                retry &= surface != null && !leaving;
                ask = busy && !known && !leaving;
                // In the background the surface goes away and comes back later.
                again = surface == null && (message.isEmpty() || Native.lost());
                if (!retry) session = null;
            }
            if (!retry) {
                String reason = message;
                if (!again) runOnUiThread(() -> {
                    if (ask) ask(reason);
                    else leave(reason);
                });
                return;
            }
            runOnUiThread(() -> {
                say("Verbindung zu " + name + " verloren. Verbinde neu …");
                playing = false;
            });
            // Without a network the next try fails at once.
            SystemClock.sleep(500);
        }
    }

    private void leave(String message) {
        setResult(RESULT_OK, new Intent().putExtra(MESSAGE, message));
        finish();
    }

    /** Called by the native side on the session thread. */
    @SuppressWarnings("unused")
    void onVideoSize(int width, int height) {
        runOnUiThread(() -> {
            videoWidth = width;
            videoHeight = height;
            playing = true;
            say("");
            screen.requestLayout();
        });
    }

    // ---------- menu ----------

    @Override
    public void onBackPressed() {
        showMenu();
    }

    private void showMenu() {
        StreamMenu.show(this, settings, refresh);
    }

    void disconnect() {
        synchronized (lock) {
            leaving = true;
            if (running) {
                Native.stop();
                return;
            }
        }
        leave("");
    }

    void showKeyboard() {
        screen.requestFocus();
        // The dialog has to be gone, or the keyboard goes with it.
        screen.postDelayed(() -> getSystemService(InputMethodManager.class).showSoftInput(screen, 0), 150);
    }

    private void onInsets(WindowInsets insets) {
        boolean open;
        int bottom;
        if (Build.VERSION.SDK_INT >= 30) {
            open = insets.isVisible(WindowInsets.Type.ime());
            bottom = insets.getInsets(WindowInsets.Type.ime()).bottom;
        } else {
            bottom = insets.getSystemWindowInsetBottom();
            open = bottom > screen.getHeight() / 5;
        }
        if (!open) keys.disarm();
        keys.bar.setVisibility(open ? View.VISIBLE : View.GONE);
        keys.bar.setTranslationY(-bottom);
        if (open != keyboardOpen || bottom != keyboardHeight) {
            keyboardOpen = open;
            keyboardHeight = bottom;
            screen.post(this::liftPicture);
        }
    }

    /** Moves the picture up so that the keyboard does not cover the place typed at. */
    private void liftPicture() {
        float lift = 0;
        if (keyboardOpen) {
            float visible = screen.getHeight() - keyboardHeight - keys.bar.getHeight();
            float hidden = picture.getBottom() - visible;
            float spot = picture.getTop() + mouse.spot() * picture.getHeight();
            lift = Math.max(0, Math.min(hidden, spot - visible / 2));
        }
        picture.setTranslationY(-lift);
    }

    @Override
    public void onWindowFocusChanged(boolean focused) {
        super.onWindowFocusChanged(focused);
        if (focused) hideBars();
        else Native.releaseAll();
    }

    @SuppressWarnings("deprecation") // the only way before Android 11
    void hideBars() {
        if (Build.VERSION.SDK_INT >= 30) {
            WindowInsetsController bars = getWindow().getInsetsController();
            if (bars == null) return;
            bars.setSystemBarsBehavior(WindowInsetsController.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE);
            bars.hide(WindowInsets.Type.systemBars());
        } else {
            getWindow().getDecorView().setSystemUiVisibility(View.SYSTEM_UI_FLAG_IMMERSIVE_STICKY
                    | View.SYSTEM_UI_FLAG_FULLSCREEN | View.SYSTEM_UI_FLAG_HIDE_NAVIGATION
                    | View.SYSTEM_UI_FLAG_LAYOUT_STABLE | View.SYSTEM_UI_FLAG_LAYOUT_FULLSCREEN
                    | View.SYSTEM_UI_FLAG_LAYOUT_HIDE_NAVIGATION);
        }
    }

    // ---------- input ----------

    @Override
    public boolean dispatchKeyEvent(KeyEvent event) {
        return pads.key(event) || keys.key(event) || super.dispatchKeyEvent(event);
    }

    @Override
    public boolean dispatchGenericMotionEvent(MotionEvent event) {
        return pads.motion(event) || super.dispatchGenericMotionEvent(event);
    }

    /** The whole screen: the picture in the middle, touches anywhere. */
    private final class Screen extends FrameLayout {
        Screen(Context context) {
            super(context);
            setBackgroundColor(Color.BLACK);
            setFocusable(true);
            setFocusableInTouchMode(true);
            setDefaultFocusHighlightEnabled(false);
            // The host draws its own pointer into the picture.
            setPointerIcon(PointerIcon.getSystemIcon(context, PointerIcon.TYPE_NULL));
        }

        @Override
        protected void onLayout(boolean changed, int l, int t, int r, int b) {
            super.onLayout(changed, l, t, r, b);
            int w = r - l, h = b - t;
            int fitW = fill ? w : Math.min(w, Math.round((float) h * videoWidth / videoHeight));
            int fitH = fill ? h : Math.min(h, Math.round((float) w * videoHeight / videoWidth));
            int x = (w - fitW) / 2, y = (h - fitH) / 2;
            picture.layout(x, y, x + fitW, y + fitH);
            post(StreamActivity.this::liftPicture);
        }

        @Override
        protected void measureChildWithMargins(View child, int wSpec, int wUsed, int hSpec, int hUsed) {
            if (child != picture) {
                super.measureChildWithMargins(child, wSpec, wUsed, hSpec, hUsed);
                return;
            }
            int w = MeasureSpec.getSize(wSpec), h = MeasureSpec.getSize(hSpec);
            int fitW = fill ? w : Math.min(w, Math.round((float) h * videoWidth / videoHeight));
            int fitH = fill ? h : Math.min(h, Math.round((float) w * videoHeight / videoWidth));
            child.measure(MeasureSpec.makeMeasureSpec(fitW, MeasureSpec.EXACTLY),
                    MeasureSpec.makeMeasureSpec(fitH, MeasureSpec.EXACTLY));
        }

        @Override
        public boolean onTouchEvent(MotionEvent event) {
            return mouse.touch(event);
        }

        @Override
        public boolean onGenericMotionEvent(MotionEvent event) {
            if (mouse.trackpad && event.isFromSource(android.view.InputDevice.SOURCE_MOUSE)
                    && event.getToolType(0) == MotionEvent.TOOL_TYPE_MOUSE && !hasPointerCapture()) {
                requestPointerCapture();
                return true;
            }
            return mouse.generic(event);
        }

        @Override
        public boolean onCapturedPointerEvent(MotionEvent event) {
            return mouse.captured(event);
        }

        @Override
        public boolean onCheckIsTextEditor() {
            return true;
        }

        @Override
        public InputConnection onCreateInputConnection(EditorInfo info) {
            return keys.connect(this, info);
        }
    }

    /** Opens the stream of a PC; the reason for its end comes back as a result. */
    static void open(Activity from, String selection, String name, String address, String key) {
        Intent intent = new Intent(from, StreamActivity.class)
                .putExtra(SELECTION, selection)
                .putExtra(NAME, name)
                .putExtra(ADDRESS, address)
                .putExtra(KEY, key);
        from.startActivityForResult(intent, MainActivity.STREAM);
    }
}
