package de.fernlicht.client;

import android.app.Activity;
import android.app.AlertDialog;
import android.content.Intent;
import android.content.res.Configuration;
import android.graphics.drawable.GradientDrawable;
import android.os.Build;
import android.os.Bundle;
import android.text.InputType;
import android.view.Gravity;
import android.view.View;
import android.view.WindowInsets;
import android.widget.Button;
import android.widget.EditText;
import android.widget.LinearLayout;
import android.widget.PopupMenu;
import android.widget.ScrollView;
import android.widget.Switch;
import android.widget.TextView;

/** The list of PCs. */
public final class MainActivity extends Activity {
    static final int STREAM = 1;
    private static final int PERMISSION = 2;
    private static final String GREETING =
            "PCs im Netzwerk erscheinen von selbst. Antippen verbindet.";

    /** Room for the content on large screens, and for one PC in it. */
    private static final int PAGE_DP = 1080, CARD_DP = 330;

    private float dp;
    /** Larger than 1 on tablets, which are held further away. */
    private float scale;
    private int columns;
    private TextView message;
    private LinearLayout list;
    private Switch joyconSwitch;
    private TextView joyconStatus;
    private String shown;
    private Thread search;

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        Native.init(getFilesDir().getPath());
        dp = getResources().getDisplayMetrics().density;
        // Rotating or resizing the window creates the screen anew.
        Configuration window = getResources().getConfiguration();
        scale = window.smallestScreenWidthDp >= 600 ? 1.2f : 1;
        int room = Math.min(window.screenWidthDp, PAGE_DP) - 40;
        columns = Math.max(1, Math.min(3, (int) (room / (CARD_DP * scale))));

        LinearLayout page = new LinearLayout(this);
        page.setOrientation(LinearLayout.VERTICAL);
        int side = px(20 + Math.max(0, window.screenWidthDp - PAGE_DP) / 2f);
        int top = px(scale > 1 ? 56 : 20);
        page.setPadding(side, top, side, px(20));
        page.addView(text("Fernlicht", 30, R.color.text));
        message = text(GREETING, 15, R.color.dim);
        message.setPadding(0, px(4), 0, px(18));
        page.addView(message);

        list = new LinearLayout(this);
        list.setOrientation(LinearLayout.VERTICAL);
        page.addView(list);

        Button add = new Button(this, null, android.R.attr.borderlessButtonStyle);
        add.setText("PC hinzufügen");
        add.setAllCaps(false);
        add.setTextSize(16 * scale);
        add.setTextColor(getColor(R.color.beam));
        add.setOnClickListener(v -> edit("Neuer PC", "", new String[] {"", "", ""}, false));
        page.addView(add, new LinearLayout.LayoutParams(-1, px(52 * scale)));

        page.addView(joyconCard(), below(px(12)));

        ScrollView scroll = new ScrollView(this);
        scroll.setFillViewport(true);
        scroll.addView(page);
        scroll.setClipToPadding(false);
        scroll.setOnApplyWindowInsetsListener((v, insets) -> {
            if (Build.VERSION.SDK_INT >= 30) {
                android.graphics.Insets bars = insets.getInsets(
                        WindowInsets.Type.systemBars() | WindowInsets.Type.displayCutout());
                v.setPadding(bars.left, bars.top, bars.right, bars.bottom);
            } else {
                v.setPadding(insets.getSystemWindowInsetLeft(), insets.getSystemWindowInsetTop(),
                        insets.getSystemWindowInsetRight(), insets.getSystemWindowInsetBottom());
            }
            return insets;
        });
        setContentView(scroll);
    }

    private int px(float dps) {
        return Math.round(dps * dp);
    }

    private TextView text(String value, int size, int color) {
        TextView v = new TextView(this);
        v.setText(value);
        v.setTextSize(size * scale);
        v.setTextColor(getColor(color));
        return v;
    }

    private static LinearLayout.LayoutParams below(int gap) {
        LinearLayout.LayoutParams p = new LinearLayout.LayoutParams(-1, -2);
        p.topMargin = gap;
        return p;
    }

    // ---------- Joy-Con ----------

    private View joyconCard() {
        LinearLayout card = new LinearLayout(this);
        card.setGravity(Gravity.CENTER_VERTICAL);
        card.setBackgroundResource(R.drawable.card);
        card.setPadding(px(18 * scale), px(14 * scale), px(18 * scale), px(14 * scale));
        LinearLayout words = new LinearLayout(this);
        words.setOrientation(LinearLayout.VERTICAL);
        words.addView(text("Joy-Con 2 als Controller", 17, R.color.text));
        joyconStatus = text("", 14, R.color.dim);
        words.addView(joyconStatus);
        card.addView(words, new LinearLayout.LayoutParams(0, -2, 1));
        joyconSwitch = new Switch(this);
        joyconSwitch.setContentDescription("Joy-Con 2 als Controller");
        card.addView(joyconSwitch);
        card.setOnClickListener(v -> joyconSwitch.toggle());
        joyconSwitch.setOnCheckedChangeListener((v, on) -> {
            JoyCons joycons = JoyCons.get(this);
            if (on == joycons.enabled()) return;
            joycons.setEnabled(on);
            if (on && !joycons.allowed()) requestPermissions(JoyCons.permissions(), PERMISSION);
        });
        return card;
    }

    private void showJoycons() {
        JoyCons joycons = JoyCons.get(this);
        joyconSwitch.setChecked(joycons.enabled());
        joyconStatus.setText(joycons.status());
    }

    @Override
    public void onRequestPermissionsResult(int request, String[] permissions, int[] results) {
        JoyCons joycons = JoyCons.get(this);
        // Left on, it would never do anything.
        joycons.setEnabled(joycons.allowed());
        if (!joycons.allowed()) {
            message.setText("Ohne die Bluetooth-Erlaubnis findet Fernlicht keine Joy-Con. "
                    + "Sie lässt sich in den Android-Einstellungen erteilen.");
        }
    }

    // ---------- list ----------

    @Override
    protected void onStart() {
        super.onStart();
        JoyCons joycons = JoyCons.get(this);
        joycons.onChange(this::showJoycons);
        joycons.enter();
        showJoycons();
        shown = null;
        search = new Thread(() -> {
            Thread self = Thread.currentThread();
            show(self, Native.hosts(false));
            while (search == self) {
                show(self, Native.hosts(true));
                try {
                    Thread.sleep(1500);
                } catch (InterruptedException e) {
                    return;
                }
            }
        }, "fernlicht-search");
        search.start();
    }

    @Override
    protected void onStop() {
        super.onStop();
        Thread old = search;
        search = null;
        if (old != null) old.interrupt();
        JoyCons joycons = JoyCons.get(this);
        joycons.onChange(null);
        joycons.leave();
    }

    private void show(Thread from, String table) {
        runOnUiThread(() -> {
            if (search != from || table.equals(shown)) return;
            shown = table;
            list.removeAllViews();
            LinearLayout line = null;
            for (String entry : table.split("\n")) {
                String[] host = entry.split("\t", -1);
                if (host.length != 3) continue;
                if (line == null || line.getChildCount() == columns) {
                    line = new LinearLayout(this);
                    line.setWeightSum(columns);
                    list.addView(line, below(px(12)));
                }
                LinearLayout.LayoutParams cell = new LinearLayout.LayoutParams(0, -1, 1);
                if (line.getChildCount() > 0) cell.setMarginStart(px(12));
                line.addView(row(host), cell);
            }
        });
    }

    private View row(String[] host) {
        String selection = host[0] + "\t" + host[1];
        boolean saved = !host[2].equals("neu gefunden");
        LinearLayout card = new LinearLayout(this);
        card.setGravity(Gravity.CENTER_VERTICAL);
        card.setBackgroundResource(R.drawable.card);
        card.setPadding(px(18 * scale), px(12 * scale), px(6), px(12 * scale));

        View dot = new View(this);
        GradientDrawable circle = new GradientDrawable();
        circle.setShape(GradientDrawable.OVAL);
        circle.setColor(getColor(!saved ? R.color.found
                : host[2].equals("online") ? R.color.online
                : host[2].equals("besetzt") ? R.color.busy : R.color.offline));
        dot.setBackground(circle);
        LinearLayout.LayoutParams dotSize = new LinearLayout.LayoutParams(px(10), px(10));
        dotSize.rightMargin = px(16);
        card.addView(dot, dotSize);

        LinearLayout words = new LinearLayout(this);
        words.setOrientation(LinearLayout.VERTICAL);
        words.addView(text(host[0], 18, R.color.text));
        words.addView(text(host[1] + " · " + host[2], 14, R.color.dim));
        card.addView(words, new LinearLayout.LayoutParams(0, -2, 1));

        TextView more = text("⋮", 24, R.color.dim);
        more.setGravity(Gravity.CENTER);
        more.setContentDescription("Mehr zu " + host[0]);
        more.setOnClickListener(v -> menu(v, selection, host));
        card.addView(more, new LinearLayout.LayoutParams(px(48), px(48)));
        card.setOnClickListener(v -> connect(selection, host));
        card.setOnLongClickListener(v -> {
            menu(more, selection, host);
            return true;
        });
        return card;
    }

    private void menu(View at, String selection, String[] host) {
        boolean saved = !host[2].equals("neu gefunden");
        PopupMenu menu = new PopupMenu(this, at);
        menu.getMenu().add(0, 1, 0, saved ? "Bearbeiten" : "Speichern");
        if (saved) menu.getMenu().add(0, 2, 1, "Entfernen");
        menu.setOnMenuItemClickListener(item -> {
            if (item.getItemId() == 1) {
                edit("PC bearbeiten", selection,
                        new String[] {host[0], host[1], Native.hostKey(selection)}, false);
            } else {
                new AlertDialog.Builder(this)
                        .setMessage("\"" + host[0] + "\" aus der Liste entfernen?")
                        .setPositiveButton("Entfernen", (d, w) -> {
                            Native.removeHost(selection);
                            reload();
                        })
                        .setNegativeButton("Abbrechen", null)
                        .show();
            }
            return true;
        });
        menu.show();
    }

    private void reload() {
        show(search, Native.hosts(false));
    }

    private void connect(String selection, String[] host) {
        String key = Native.hostKey(selection);
        if (key.isEmpty()) {
            // A PC seen for the first time needs its key once.
            edit("Schlüssel aus dem Host-Fenster eingeben", selection,
                    new String[] {host[0], host[1], ""}, true);
            return;
        }
        open(selection, host[0], host[1], key);
    }

    private void open(String selection, String name, String address, String key) {
        message.setText(GREETING);
        StreamActivity.open(this, selection, name, address, key);
    }

    private EditText field(LinearLayout form, String hint, String value, int type) {
        TextView label = text(hint, 13, R.color.dim);
        label.setPadding(px(4), px(10), 0, 0);
        form.addView(label);
        EditText field = new EditText(this);
        field.setText(value);
        field.setInputType(type);
        field.setSingleLine(true);
        field.setContentDescription(hint);
        form.addView(field);
        return field;
    }

    /** Name, address and key of one PC, then store them or connect. */
    private void edit(String title, String selection, String[] values, boolean connect) {
        LinearLayout form = new LinearLayout(this);
        form.setOrientation(LinearLayout.VERTICAL);
        form.setPadding(px(22), px(4), px(22), 0);
        int plain = InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS;
        EditText name = field(form, "Name", values[0],
                InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_FLAG_CAP_WORDS);
        EditText address = field(form, "Adresse (steht im Host-Fenster)", values[1],
                plain | InputType.TYPE_TEXT_VARIATION_URI);
        EditText key = field(form, "Schlüssel (steht im Host-Fenster)", values[2],
                plain | InputType.TYPE_TEXT_VARIATION_VISIBLE_PASSWORD);
        if (connect) key.requestFocus();
        ScrollView scroll = new ScrollView(this);
        scroll.addView(form);
        AlertDialog dialog = new AlertDialog.Builder(this)
                .setTitle(title)
                .setView(scroll)
                .setPositiveButton(connect ? "Verbinden" : "Speichern", null)
                .setNegativeButton("Abbrechen", null)
                .show();
        // Set afterwards, so that a missing value does not close the form.
        dialog.getButton(AlertDialog.BUTTON_POSITIVE).setOnClickListener(v -> {
            String at = address.getText().toString().trim();
            String secret = key.getText().toString().trim();
            if (at.isEmpty()) {
                missing(address, "Adresse fehlt");
                return;
            }
            if (connect && secret.isEmpty()) {
                missing(key, "Schlüssel fehlt");
                return;
            }
            String called = name.getText().toString().trim();
            if (called.isEmpty()) called = at;
            dialog.dismiss();
            if (connect) {
                open(selection, called, at, secret);
            } else {
                Native.saveHost(selection, called, at, secret);
                reload();
            }
        });
    }

    private static void missing(EditText field, String text) {
        field.setError(text);
        field.requestFocus();
    }

    @Override
    protected void onActivityResult(int request, int result, Intent data) {
        String reason = data == null ? null : data.getStringExtra(StreamActivity.MESSAGE);
        if (request == STREAM && reason != null && !reason.isEmpty()) message.setText(reason);
    }
}
