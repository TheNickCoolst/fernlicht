package de.fernlicht.client;

import android.content.Context;
import android.graphics.Color;
import android.graphics.drawable.GradientDrawable;
import android.text.InputType;
import android.util.SparseIntArray;
import android.view.Gravity;
import android.view.KeyEvent;
import android.view.View;
import android.view.inputmethod.BaseInputConnection;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputConnection;
import android.widget.HorizontalScrollView;
import android.widget.LinearLayout;
import android.widget.TextView;
import java.util.ArrayList;
import java.util.List;
import java.util.Locale;

/** Keyboards: real ones, the one on the screen and a row of keys the latter lacks. */
final class Keys {
    private static final int ENTER = 0x28, ESCAPE = 0x29, BACKSPACE = 0x2A, TAB = 0x2B, SPACE = 0x2C;
    private static final int CTRL = 0xE0, SHIFT = 0xE1, ALT = 0xE2, WIN = 0xE3;

    /** Row of special keys. Ctrl, Alt, Shift and Win stay down until the next key. */
    final HorizontalScrollView bar;
    private final List<Integer> armed = new ArrayList<>();
    /** Keys that are down, with what was sent for them. */
    private final SparseIntArray held = new SparseIntArray();
    private final List<TextView> modifiers = new ArrayList<>();

    Keys(Context context) {
        bar = new HorizontalScrollView(context);
        bar.setHorizontalScrollBarEnabled(false);
        bar.setBackgroundColor(0xE60A1030);
        LinearLayout row = new LinearLayout(context);
        int pad = Math.round(4 * context.getResources().getDisplayMetrics().density);
        row.setPadding(pad, pad, pad, pad);
        // In the middle where there is room for all of them.
        bar.setFillViewport(true);
        row.setGravity(Gravity.CENTER);
        bar.addView(row);
        add(row, "Esc", ESCAPE);
        add(row, "Tab", TAB);
        add(row, "Strg", CTRL);
        add(row, "Alt", ALT);
        add(row, "Win", WIN);
        add(row, "⇧", SHIFT);
        add(row, "←", 0x50);
        add(row, "↓", 0x51);
        add(row, "↑", 0x52);
        add(row, "→", 0x4F);
        add(row, "Entf", 0x4C);
        add(row, "Pos1", 0x4A);
        add(row, "Ende", 0x4D);
        add(row, "Bild↑", 0x4B);
        add(row, "Bild↓", 0x4E);
        add(row, "Druck", 0x46);
        for (int i = 1; i <= 12; i++) add(row, "F" + i, 0x3A + i - 1);
    }

    private void add(LinearLayout row, String label, int hid) {
        Context context = row.getContext();
        float dp = context.getResources().getDisplayMetrics().density;
        TextView key = new TextView(context);
        key.setText(label);
        key.setTextColor(Color.WHITE);
        key.setTextSize(15);
        key.setGravity(Gravity.CENTER);
        key.setMinWidth(Math.round(46 * dp));
        int side = Math.round(12 * dp);
        key.setPadding(side, 0, side, 0);
        paint(key, false);
        LinearLayout.LayoutParams size =
                new LinearLayout.LayoutParams(LinearLayout.LayoutParams.WRAP_CONTENT, Math.round(40 * dp));
        size.setMargins(Math.round(3 * dp), 0, Math.round(3 * dp), 0);
        row.addView(key, size);
        if (hid >= CTRL) {
            key.setTag(hid);
            modifiers.add(key);
            key.setOnClickListener(v -> toggle(key, hid));
        } else {
            key.setOnClickListener(v -> tap(hid));
        }
    }

    private static void paint(TextView key, boolean on) {
        GradientDrawable shape = new GradientDrawable();
        shape.setColor(on ? 0xFF2B4BC9 : 0xFF17204A);
        shape.setCornerRadius(10 * key.getResources().getDisplayMetrics().density);
        key.setBackground(shape);
    }

    private void toggle(TextView key, int hid) {
        boolean on = !armed.contains(hid);
        if (on) armed.add(hid);
        else armed.remove((Integer) hid);
        Native.key(hid, on);
        paint(key, on);
    }

    /** Let go of Ctrl and friends. */
    void disarm() {
        for (int hid : armed) Native.key(hid, false);
        armed.clear();
        for (TextView key : modifiers) paint(key, false);
    }

    void tap(int hid) {
        Native.key(hid, true);
        Native.key(hid, false);
        disarm();
    }

    /** Send text; while Ctrl or the like is down the keys themselves. */
    void type(CharSequence text) {
        StringBuilder plain = new StringBuilder();
        for (int i = 0; i < text.length(); i++) {
            char c = text.charAt(i);
            int hid = c == '\n' ? ENTER : c == '\t' ? TAB : armed.isEmpty() ? 0 : hidOf(c);
            if (hid == 0) {
                plain.append(c);
                continue;
            }
            Native.text(plain.toString());
            plain.setLength(0);
            tap(hid);
        }
        Native.text(plain.toString());
    }

    /** The key a letter or digit is on. */
    private static int hidOf(char c) {
        c = Character.toLowerCase(c);
        if (Locale.getDefault().getLanguage().equals("de")) {
            // The host sees positions, and on a German keyboard these are swapped.
            if (c == 'z') c = 'y';
            else if (c == 'y') c = 'z';
        }
        if (c >= 'a' && c <= 'z') return 0x04 + c - 'a';
        if (c >= '1' && c <= '9') return 0x1E + c - '1';
        if (c == '0') return 0x27;
        return c == ' ' ? SPACE : 0;
    }

    /** Returns whether the key was sent to the host. */
    boolean key(KeyEvent e) {
        switch (e.getKeyCode()) {
            // These belong to the device in the user's hands.
            case KeyEvent.KEYCODE_VOLUME_UP:
            case KeyEvent.KEYCODE_VOLUME_DOWN:
            case KeyEvent.KEYCODE_VOLUME_MUTE:
            case KeyEvent.KEYCODE_POWER:
            case KeyEvent.KEYCODE_HOME:
            case KeyEvent.KEYCODE_APP_SWITCH:
            case KeyEvent.KEYCODE_BACK:
                return false;
            default:
                break;
        }
        boolean down = e.getAction() == KeyEvent.ACTION_DOWN;
        if (e.getAction() == KeyEvent.ACTION_UP) {
            // What went down goes up again, even if Ctrl was let go before.
            int sent = held.get(e.getKeyCode());
            if (sent != 0) {
                held.delete(e.getKeyCode());
                Native.key(sent, false);
                disarm();
                return true;
            }
        }
        int hid = e.getScanCode() == 0 ? 0 : Native.hidOf(e.getScanCode());
        if (hid == 0) hid = hidOfKeyCode(e.getKeyCode());
        if (hid == 0 && (e.isCtrlPressed() || e.isAltPressed() || e.isMetaPressed())) {
            // A shortcut, not text.
            hid = hidOf(e.getDisplayLabel());
        }
        if (hid != 0) {
            Native.key(hid, down);
            if (down) held.put(e.getKeyCode(), hid);
            else disarm();
            return true;
        }
        if (e.getAction() == KeyEvent.ACTION_MULTIPLE && e.getCharacters() != null) {
            type(e.getCharacters());
            return true;
        }
        int c = e.getUnicodeChar();
        if (c == 0 || Character.isISOControl(c)) return false;
        if (down) type(new String(Character.toChars(c)));
        return true;
    }

    /** Keys without a scan code, as sent by keyboards on the screen. */
    private static int hidOfKeyCode(int code) {
        switch (code) {
            case KeyEvent.KEYCODE_ENTER: return ENTER;
            case KeyEvent.KEYCODE_ESCAPE: return ESCAPE;
            case KeyEvent.KEYCODE_DEL: return BACKSPACE;
            case KeyEvent.KEYCODE_FORWARD_DEL: return 0x4C;
            case KeyEvent.KEYCODE_TAB: return TAB;
            case KeyEvent.KEYCODE_DPAD_UP: return 0x52;
            case KeyEvent.KEYCODE_DPAD_DOWN: return 0x51;
            case KeyEvent.KEYCODE_DPAD_LEFT: return 0x50;
            case KeyEvent.KEYCODE_DPAD_RIGHT: return 0x4F;
            case KeyEvent.KEYCODE_MOVE_HOME: return 0x4A;
            case KeyEvent.KEYCODE_MOVE_END: return 0x4D;
            case KeyEvent.KEYCODE_PAGE_UP: return 0x4B;
            case KeyEvent.KEYCODE_PAGE_DOWN: return 0x4E;
            case KeyEvent.KEYCODE_CTRL_LEFT: return CTRL;
            case KeyEvent.KEYCODE_SHIFT_LEFT: return SHIFT;
            case KeyEvent.KEYCODE_ALT_LEFT: return ALT;
            case KeyEvent.KEYCODE_META_LEFT: return WIN;
            case KeyEvent.KEYCODE_CTRL_RIGHT: return CTRL + 4;
            case KeyEvent.KEYCODE_SHIFT_RIGHT: return SHIFT + 4;
            case KeyEvent.KEYCODE_ALT_RIGHT: return ALT + 4;
            case KeyEvent.KEYCODE_META_RIGHT: return WIN + 4;
            case KeyEvent.KEYCODE_INSERT: return 0x49;
            default: break;
        }
        if (code >= KeyEvent.KEYCODE_F1 && code <= KeyEvent.KEYCODE_F12) {
            return 0x3A + code - KeyEvent.KEYCODE_F1;
        }
        return 0;
    }

    /** Connects a keyboard on the screen to the host instead of a text field. */
    InputConnection connect(View view, EditorInfo info) {
        // Asks for plain characters without suggestions and corrections.
        info.inputType = InputType.TYPE_CLASS_TEXT
                | InputType.TYPE_TEXT_VARIATION_VISIBLE_PASSWORD
                | InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS;
        info.imeOptions = EditorInfo.IME_FLAG_NO_FULLSCREEN | EditorInfo.IME_FLAG_NO_EXTRACT_UI
                | EditorInfo.IME_ACTION_NONE;
        return new BaseInputConnection(view, false) {
            /** Word in progress that the host has already seen. */
            private String composing = "";

            private void replace(String text) {
                int same = 0;
                int most = Math.min(text.length(), composing.length());
                while (same < most && text.charAt(same) == composing.charAt(same)) same++;
                for (int i = composing.codePointCount(same, composing.length()); i > 0; i--) tap(BACKSPACE);
                type(text.substring(same));
            }

            @Override
            public boolean setComposingText(CharSequence text, int cursor) {
                replace(text.toString());
                composing = text.toString();
                return true;
            }

            @Override
            public boolean commitText(CharSequence text, int cursor) {
                replace(text.toString());
                composing = "";
                return true;
            }

            @Override
            public boolean finishComposingText() {
                composing = "";
                return true;
            }

            @Override
            public boolean deleteSurroundingText(int before, int after) {
                for (int i = 0; i < before; i++) tap(BACKSPACE);
                for (int i = 0; i < after; i++) tap(0x4C);
                return true;
            }

            @Override
            public boolean sendKeyEvent(KeyEvent event) {
                return key(event);
            }

            @Override
            public boolean performEditorAction(int action) {
                tap(ENTER);
                return true;
            }
        };
    }
}
