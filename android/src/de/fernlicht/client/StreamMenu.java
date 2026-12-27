package de.fernlicht.client;

import android.app.AlertDialog;
import android.content.Context;
import android.content.SharedPreferences;
import android.graphics.drawable.GradientDrawable;
import android.media.MediaCodecInfo;
import android.media.MediaCodecList;
import android.media.MediaFormat;
import android.os.Build;
import android.view.Gravity;
import android.widget.HorizontalScrollView;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.TextView;

import java.util.function.IntConsumer;

/** The settings that can be changed while a PC is on screen. */
final class StreamMenu {
    /** 0 leaves the choice to the PC. */
    private static final int[] HEIGHTS = {0, 1440, 1080, 720};
    /** Mbit/s, or below 0 one of the levels, as in Quality::taking of sr-viewer. */
    private static final int[] DATA = {0, -5, -4, -1, -2, -3, -6, 5, 10, 20, 40, 80};
    private static final int[] RATES = {30, 60, 90, 120};
    /** Video formats, each better than the one before for the same data. */
    private static final String[] FORMATS = {"video/avc", "video/hevc", "video/av01"};

    private final Context context;
    private final SharedPreferences settings;
    private final float dp;
    private final LinearLayout page;

    private StreamMenu(Context context, SharedPreferences settings) {
        this.context = context;
        this.settings = settings;
        dp = context.getResources().getDisplayMetrics().density;
        page = new LinearLayout(context);
        page.setOrientation(LinearLayout.VERTICAL);
        page.setPadding(px(22), px(6), px(22), px(6));
    }

    /** Tells the native side what the settings say. {@code refresh}: Hz of this screen. */
    static void apply(SharedPreferences settings, int refresh) {
        int best = settings.getInt("format", FORMATS.length - 1);
        while (best > 0 && !isQuick(FORMATS[best])) best--;
        Native.format(best);
        Native.even(!settings.getBoolean("atOnce", false));
        int rate = settings.getInt("fps", 0);
        Native.quality(settings.getInt("height", 0),
                rate == 0 ? automaticRate(refresh, FORMATS[best]) : rate,
                settings.getInt("mbit", 0));
    }

    /** Remembers a format that has turned out not to work here, whatever the device says. */
    static void rememberRefused(SharedPreferences settings) {
        int refused = Native.refused();
        if (refused > 0) settings.edit().putInt("format", refused - 1).apply();
    }

    /** As smooth as the screen, up to 120, if the video decoder keeps up. */
    private static int automaticRate(int refresh, String format) {
        int rate = Math.min(refresh, 120);
        if (rate <= 60) return Math.max(rate, 30);
        return decoder(format, rate) == null ? 60 : rate;
    }

    /** The name of this device's decoder for such a video, null if it has none. */
    private static String decoder(String format, int rate) {
        MediaFormat video = MediaFormat.createVideoFormat(format, 1920, 1080);
        video.setInteger(MediaFormat.KEY_FRAME_RATE, rate);
        if (format.equals(MediaFormat.MIMETYPE_VIDEO_AV1)) {
            // The PC counts in ten bits there, which saves data and keeps dark areas smooth.
            video.setInteger(MediaFormat.KEY_PROFILE,
                    MediaCodecInfo.CodecProfileLevel.AV1ProfileMain10);
        }
        return new MediaCodecList(MediaCodecList.REGULAR_CODECS).findDecoderForFormat(video);
    }

    /** Whether the hardware decodes this format. A program does it too, but takes its time. */
    private static boolean isQuick(String format) {
        String name = decoder(format, 60);
        if (name == null) return false;
        if (Build.VERSION.SDK_INT < 29) {
            return !name.startsWith("OMX.google.") && !name.startsWith("c2.android.");
        }
        for (MediaCodecInfo info : new MediaCodecList(MediaCodecList.REGULAR_CODECS).getCodecInfos()) {
            if (info.getName().equals(name)) return info.isHardwareAccelerated();
        }
        return false;
    }

    static void show(StreamActivity activity, SharedPreferences settings, int refresh) {
        StreamMenu menu = new StreamMenu(activity, settings);
        menu.fill(activity, refresh);
        ScrollView scroll = new ScrollView(activity);
        scroll.addView(menu.page);
        new AlertDialog.Builder(activity)
                .setTitle(activity.getIntent().getStringExtra(StreamActivity.NAME))
                .setView(scroll)
                .setPositiveButton("Fertig", null)
                .setNegativeButton("Verbindung trennen", (d, w) -> activity.disconnect())
                .setNeutralButton("Tastatur", (d, w) -> activity.showKeyboard())
                .setOnDismissListener(d -> activity.hideBars())
                .show();
    }

    private void fill(StreamActivity activity, int refresh) {
        choice("Berühren", new String[] {"Antippen", "Wie ein Touchpad"},
                settings.getBoolean("trackpad", false) ? 1 : 0, which -> {
                    settings.edit().putBoolean("trackpad", which == 1).apply();
                    activity.applySettings();
                });
        choice("Bild", new String[] {"Ganz zeigen", "Ausfüllen"},
                settings.getBoolean("fill", false) ? 1 : 0, which -> {
                    settings.edit().putBoolean("fill", which == 1).apply();
                    activity.applySettings();
                });

        int count = 1;
        while (count <= RATES.length && RATES[count - 1] <= Math.max(refresh, 60) + 1) count++;
        int[] rates = new int[count];
        System.arraycopy(RATES, 0, rates, 1, count - 1);
        number("Bilder pro Sekunde", "fps", rates, "Automatisch", "", refresh);
        number("Auflösung", "height", HEIGHTS, "Wie am PC", "p", refresh);
        number("Datenverbrauch", "mbit", DATA, "Automatisch", " Mbit/s", refresh);
        // For when the automatic choice is a bad one on some device.
        int best = FORMATS.length - 1;
        choice("Videoformat", new String[] {"Automatisch", "HEVC", "H.264"},
                best - settings.getInt("format", best), which -> {
                    settings.edit().putInt("format", best - which).apply();
                    apply(settings, refresh);
                });
        choice("Bildlauf", new String[] {"Gleichmäßig", "Sofort"},
                settings.getBoolean("atOnce", false) ? 1 : 0, which -> {
                    settings.edit().putBoolean("atOnce", which == 1).apply();
                    apply(settings, refresh);
                });

        choice("Messwerte im Bild", new String[] {"Aus", "An"},
                settings.getBoolean("stats", false) ? 1 : 0, which -> {
                    settings.edit().putBoolean("stats", which == 1).apply();
                    activity.applySettings();
                });

        JoyCons joycons = JoyCons.get(context);
        joycons.search();
        if (joycons.allowed()) {
            TextView title = choice("", new String[] {"Aus", "An"}, joycons.enabled() ? 1 : 0,
                    which -> joycons.setEnabled(which == 1));
            title.setText("Joy-Con 2: " + joycons.status());
        } else {
            // Permission is asked for in the list of PCs.
            title("Joy-Con 2: in der PC-Liste einschalten");
        }
    }

    private int px(float dps) {
        return Math.round(dps * dp);
    }

    private TextView title(String text) {
        TextView title = new TextView(context);
        title.setText(text);
        title.setTextSize(14);
        title.setTextColor(context.getColor(R.color.dim));
        title.setPadding(0, px(12), 0, px(6));
        page.addView(title);
        return title;
    }

    /** One of several numbers, stored under {@code key}. */
    private void number(String title, String key, int[] values, String automatic, String unit,
            int refresh) {
        String[] names = new String[values.length];
        int current = 0;
        for (int i = 0; i < values.length; i++) {
            names[i] = values[i] == 0 ? automatic
                    : values[i] < 0 ? level(values[i]) : values[i] + unit;
            if (values[i] == settings.getInt(key, 0)) current = i;
        }
        choice(title, names, current, which -> {
            settings.edit().putInt(key, values[which]).apply();
            apply(settings, refresh);
        });
    }

    /** The name of one of the numbers below 0 in {@link #DATA}. */
    private static String level(int number) {
        switch (number) {
            case -1: return "Sparsam";
            case -2: return "Ultrasparsam";
            case -3: return "Extrem sparsam";
            case -4: return "Ausgewogen";
            case -6: return "VPN-Sparmodus (bis 360p, 8 Hz)";
            default: return "Qualität";
        }
    }

    /** A line of buttons of which one is chosen. */
    private TextView choice(String title, String[] names, int current, IntConsumer chosen) {
        TextView heading = title(title);
        LinearLayout line = new LinearLayout(context);
        TextView[] buttons = new TextView[names.length];
        for (int i = 0; i < names.length; i++) {
            int which = i;
            TextView button = new TextView(context);
            button.setText(names[i]);
            button.setTextSize(15);
            button.setGravity(Gravity.CENTER);
            button.setMinWidth(px(56));
            button.setMinHeight(px(44));
            button.setPadding(px(16), 0, px(16), 0);
            button.setFocusable(true);
            button.setOnClickListener(v -> {
                mark(buttons, which);
                chosen.accept(which);
            });
            LinearLayout.LayoutParams size = new LinearLayout.LayoutParams(-2, -2);
            if (i > 0) size.setMarginStart(px(8));
            line.addView(button, size);
            buttons[i] = button;
        }
        mark(buttons, current);
        HorizontalScrollView scroll = new HorizontalScrollView(context);
        scroll.setHorizontalScrollBarEnabled(false);
        scroll.addView(line);
        page.addView(scroll);
        // The chosen one may be too far to the right to be seen.
        scroll.post(() -> scroll.scrollTo(buttons[current].getLeft() - px(40), 0));
        return heading;
    }

    private void mark(TextView[] buttons, int chosen) {
        for (int i = 0; i < buttons.length; i++) {
            boolean on = i == chosen;
            GradientDrawable shape = new GradientDrawable();
            shape.setCornerRadius(px(12));
            shape.setColor(context.getColor(on ? R.color.beam : R.color.night));
            buttons[i].setBackground(shape);
            buttons[i].setTextColor(context.getColor(on ? R.color.night : R.color.text));
            buttons[i].setSelected(on);
        }
    }
}
