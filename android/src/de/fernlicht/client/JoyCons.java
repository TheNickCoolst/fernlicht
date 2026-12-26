package de.fernlicht.client;

import android.Manifest;
import android.annotation.SuppressLint;
import android.bluetooth.BluetoothAdapter;
import android.bluetooth.BluetoothDevice;
import android.bluetooth.BluetoothGatt;
import android.bluetooth.BluetoothGattCallback;
import android.bluetooth.BluetoothGattCharacteristic;
import android.bluetooth.BluetoothGattDescriptor;
import android.bluetooth.BluetoothGattService;
import android.bluetooth.BluetoothManager;
import android.bluetooth.BluetoothProfile;
import android.bluetooth.le.BluetoothLeScanner;
import android.bluetooth.le.ScanCallback;
import android.bluetooth.le.ScanFilter;
import android.bluetooth.le.ScanRecord;
import android.bluetooth.le.ScanResult;
import android.bluetooth.le.ScanSettings;
import android.content.Context;
import android.content.SharedPreferences;
import android.content.pm.PackageManager;
import android.os.Build;
import android.os.Handler;
import android.os.Looper;
import android.os.SystemClock;
import android.util.Log;
import java.util.Arrays;
import java.util.Collections;
import java.util.UUID;

/**
 * Finds and connects the two Joy-Con 2, which Android itself does not support. What their
 * reports mean is decided in crates/sr-joycon. Runs while the app is on screen.
 */
@SuppressLint("MissingPermission") // checked in start()
final class JoyCons {
    private static final String TAG = "Fernlicht";
    private static final int NINTENDO = 0x0553;
    private static final UUID NOTIFY_SWITCH = UUID.fromString("00002902-0000-1000-8000-00805f9b34fb");
    /** Commands sent before the reports are switched on, the order joycon2mouse uses. */
    private static final int COMMANDS_BEFORE_REPORTS = 2;
    private static final long SETUP_TIMEOUT = 20_000, SILENCE_TIMEOUT = 15_000;
    /** Android refuses more than five searches within 30 seconds. */
    private static final long SCAN_SPACING = 7_000;
    /**
     * Bluetooth and Wi-Fi often share the antenna, so a search makes the picture stutter. While
     * a PC is on screen, it is a gentle one and ends after this time.
     */
    private static final long SEARCH = 60_000;

    private static JoyCons instance;

    static JoyCons get(Context context) {
        if (instance == null) instance = new JoyCons(context.getApplicationContext());
        return instance;
    }

    private final Context context;
    private final SharedPreferences settings;
    private final Handler main = new Handler(Looper.getMainLooper());
    private final Link[] links = new Link[2];
    private final Runnable tick = this::tick;
    private Runnable listener = () -> {};
    private int screens;
    private boolean running;
    private boolean scanning;
    private long scanStarted;
    private boolean streaming;
    private long searchUntil;
    private String problem = "";
    private volatile boolean mouse;

    private JoyCons(Context context) {
        this.context = context;
        settings = context.getSharedPreferences("settings", Context.MODE_PRIVATE);
    }

    static String[] permissions() {
        return Build.VERSION.SDK_INT >= 31
                ? new String[] {Manifest.permission.BLUETOOTH_SCAN, Manifest.permission.BLUETOOTH_CONNECT}
                : new String[] {Manifest.permission.ACCESS_FINE_LOCATION};
    }

    boolean allowed() {
        for (String p : permissions()) {
            if (context.checkSelfPermission(p) != PackageManager.PERMISSION_GRANTED) return false;
        }
        return true;
    }

    boolean enabled() {
        return settings.getBoolean("joycons", false);
    }

    void setEnabled(boolean on) {
        settings.edit().putBoolean("joycons", on).apply();
        update();
    }

    /** Called on the main thread whenever {@link #status} may have changed. */
    void onChange(Runnable listener) {
        this.listener = listener == null ? () -> {} : listener;
    }

    /** An activity became visible. */
    void enter() {
        screens++;
        main.post(this::update);
    }

    /** An activity is gone. Posted, so that changing screens does not disconnect. */
    void leave() {
        screens--;
        main.postDelayed(this::update, 1500);
    }

    /** A PC is on screen now, or not any more. */
    void streaming(boolean on) {
        streaming = on;
        // The next tick starts one of the right kind.
        stopScan();
        search();
    }

    /** Somebody may want to connect one now. */
    void search() {
        searchUntil = SystemClock.elapsedRealtime() + SEARCH;
    }

    private boolean searches() {
        return !streaming || SystemClock.elapsedRealtime() < searchUntil;
    }

    private void update() {
        boolean wanted = screens > 0 && enabled() && allowed();
        if (wanted == running) {
            listener.run();
            return;
        }
        running = wanted;
        main.removeCallbacks(tick);
        if (running) {
            tick();
        } else {
            stopScan();
            for (Link link : links) if (link != null) link.close("aus");
            listener.run();
        }
    }

    String status() {
        if (!enabled()) return "Aus";
        if (!allowed()) return "Bluetooth ist nicht erlaubt.";
        if (!problem.isEmpty()) return problem;
        boolean left = ready(0), right = ready(1);
        String as = mouse ? " – als Maus (C-Taste wechselt)" : "";
        if (left && right) return "Links und rechts verbunden" + as;
        if (left || right) {
            return (left ? "Links" : "Rechts") + " verbunden" + as
                    + (searches() ? ", sucht den anderen …" : "");
        }
        for (Link link : links) if (link != null) return "Verbindet …";
        return searches() ? "Sucht … Sync-Taste am Joy-Con drücken." : "Nicht verbunden";
    }

    private boolean ready(int side) {
        return links[side] != null && links[side].ready;
    }

    /** Once a second: search if one is missing, give up on silent ones. */
    private void tick() {
        if (!running) return;
        main.postDelayed(tick, 1000);
        BluetoothManager manager = context.getSystemService(BluetoothManager.class);
        BluetoothAdapter adapter = manager == null ? null : manager.getAdapter();
        if (adapter == null || !adapter.isEnabled()) {
            scanning = false;
            for (Link link : links) if (link != null) link.close("Bluetooth aus");
            say(adapter == null ? "Dieses Gerät hat kein Bluetooth." : "Bluetooth ist ausgeschaltet.");
            return;
        }
        boolean connecting = false;
        long now = SystemClock.elapsedRealtime();
        for (Link link : links) {
            if (link == null) continue;
            connecting |= !link.ready;
            if (now - link.alive > (link.ready ? SILENCE_TIMEOUT : SETUP_TIMEOUT)) {
                link.close("keine Daten");
            }
        }
        boolean missing = links[0] == null || links[1] == null;
        // Searching while connecting makes many phones fail at both.
        if (missing && !connecting && searches()) startScan(adapter, now);
        else stopScan();
        say(problem.startsWith("Bluetooth") ? "" : problem);
    }

    private void say(String problem) {
        this.problem = problem;
        listener.run();
    }

    private void startScan(BluetoothAdapter adapter, long now) {
        if (scanning || now - scanStarted < SCAN_SPACING) return;
        BluetoothLeScanner scanner = adapter.getBluetoothLeScanner();
        if (scanner == null) return;
        ScanFilter filter = new ScanFilter.Builder()
                .setManufacturerData(NINTENDO, new byte[] {1, 0, 3, 0x7E}, new byte[] {-1, -1, -1, -1})
                .build();
        ScanSettings how = new ScanSettings.Builder()
                .setScanMode(streaming ? ScanSettings.SCAN_MODE_LOW_POWER
                        : ScanSettings.SCAN_MODE_LOW_LATENCY).build();
        scanStarted = now;
        scanning = true;
        scanner.startScan(Collections.singletonList(filter), how, found);
    }

    private void stopScan() {
        if (!scanning) return;
        scanning = false;
        BluetoothManager manager = context.getSystemService(BluetoothManager.class);
        BluetoothLeScanner scanner = manager.getAdapter().getBluetoothLeScanner();
        if (scanner != null) scanner.stopScan(found);
    }

    private final ScanCallback found = new ScanCallback() {
        @Override
        public void onScanResult(int type, ScanResult result) {
            main.post(() -> onFound(result));
        }

        @Override
        public void onScanFailed(int error) {
            main.post(() -> {
                scanning = false;
                say("Bluetooth-Suche geht nicht (Fehler " + error + ").");
            });
        }
    };

    private void onFound(ScanResult result) {
        ScanRecord record = result.getScanRecord();
        byte[] data = record == null ? null : record.getManufacturerSpecificData(NINTENDO);
        if (!running || !scanning || data == null) return;
        String name = record.getDeviceName();
        if (name == null) name = result.getDevice().getName();
        int side = Native.joyconSide(name == null ? "" : name, data);
        if (side < 0 || links[side] != null) return;
        stopScan();
        Log.i(TAG, "Joy-Con " + side + " found");
        links[side] = new Link(side);
        links[side].connect(result.getDevice());
        listener.run();
    }

    /** One connected Joy-Con. The callbacks come from a Bluetooth thread, one at a time. */
    private final class Link extends BluetoothGattCallback {
        private final int side;
        private BluetoothGatt gatt;
        private BluetoothGattCharacteristic input, command;
        private int step;
        private boolean discovering;
        private boolean closed;
        volatile boolean ready;
        volatile long alive = SystemClock.elapsedRealtime();

        Link(int side) {
            this.side = side;
        }

        void connect(BluetoothDevice device) {
            gatt = device.connectGatt(context, false, this, BluetoothDevice.TRANSPORT_LE);
            if (gatt == null) close("connectGatt");
        }

        void close(String why) {
            main.post(() -> {
                if (closed) return;
                closed = true;
                Log.i(TAG, "Joy-Con " + side + " closed: " + why);
                if (gatt != null) {
                    gatt.disconnect();
                    gatt.close();
                }
                if (links[side] == this) links[side] = null;
                if (ready) search();
                Native.joyconGone(side);
                listener.run();
            });
        }

        @Override
        public void onConnectionStateChange(BluetoothGatt gatt, int status, int state) {
            if (state == BluetoothProfile.STATE_CONNECTED && status == BluetoothGatt.GATT_SUCCESS) {
                gatt.requestConnectionPriority(BluetoothGatt.CONNECTION_PRIORITY_HIGH);
                // Reports are longer than the 20 bytes that fit by default.
                if (!gatt.requestMtu(185)) discover(gatt);
            } else {
                close("status " + status);
            }
        }

        @Override
        public void onMtuChanged(BluetoothGatt gatt, int mtu, int status) {
            discover(gatt);
        }

        private void discover(BluetoothGatt gatt) {
            if (discovering) return;
            discovering = true;
            if (!gatt.discoverServices()) close("discoverServices");
        }

        @Override
        public void onServicesDiscovered(BluetoothGatt gatt, int status) {
            UUID inputId = UUID.fromString(Native.joyconUuid(false));
            UUID commandId = UUID.fromString(Native.joyconUuid(true));
            for (BluetoothGattService service : gatt.getServices()) {
                if (service.getCharacteristic(inputId) != null) input = service.getCharacteristic(inputId);
                if (service.getCharacteristic(commandId) != null) command = service.getCharacteristic(commandId);
            }
            if (input == null || command == null) close("services missing");
            else next();
        }

        /** The next step of the setup; each one's callback leads to the one after. */
        private void next() {
            int step = this.step++;
            if (step == COMMANDS_BEFORE_REPORTS) {
                enableReports();
                return;
            }
            byte[] packet = Native.joyconCommand(step < COMMANDS_BEFORE_REPORTS ? step : step - 1);
            if (packet == null) return;
            int pause = (packet[0] & 0xFF) | (packet[1] & 0xFF) << 8;
            byte[] data = Arrays.copyOfRange(packet, 2, packet.length);
            main.postDelayed(() -> {
                if (!closed && !write(data)) {
                    // Only light, vibration or mouse sensor: go on without.
                    Log.w(TAG, "Joy-Con " + side + ": command " + step + " not sent");
                    next();
                }
            }, pause);
        }

        private void enableReports() {
            gatt.setCharacteristicNotification(input, true);
            BluetoothGattDescriptor d = input.getDescriptor(NOTIFY_SWITCH);
            boolean sent = d != null;
            if (d != null && Build.VERSION.SDK_INT >= 33) {
                sent = gatt.writeDescriptor(d, BluetoothGattDescriptor.ENABLE_NOTIFICATION_VALUE) == 0;
            } else if (d != null) {
                d.setValue(BluetoothGattDescriptor.ENABLE_NOTIFICATION_VALUE);
                sent = gatt.writeDescriptor(d);
            }
            if (!sent) close("no reports");
        }

        private boolean write(byte[] data) {
            boolean confirmed = (command.getProperties() & BluetoothGattCharacteristic.PROPERTY_WRITE) != 0;
            int type = confirmed
                    ? BluetoothGattCharacteristic.WRITE_TYPE_DEFAULT
                    : BluetoothGattCharacteristic.WRITE_TYPE_NO_RESPONSE;
            if (Build.VERSION.SDK_INT >= 33) return gatt.writeCharacteristic(command, data, type) == 0;
            command.setWriteType(type);
            command.setValue(data);
            return gatt.writeCharacteristic(command);
        }

        @Override
        public void onCharacteristicWrite(BluetoothGatt gatt, BluetoothGattCharacteristic c, int status) {
            next();
        }

        @Override
        public void onDescriptorWrite(BluetoothGatt gatt, BluetoothGattDescriptor d, int status) {
            if (status == BluetoothGatt.GATT_SUCCESS) next();
            else close("no reports, status " + status);
        }

        @Override
        public void onCharacteristicChanged(BluetoothGatt gatt, BluetoothGattCharacteristic c, byte[] value) {
            alive = SystemClock.elapsedRealtime();
            boolean asMouse = Native.joycon(side, value);
            if (!ready || asMouse != mouse) {
                ready = true;
                mouse = asMouse;
                main.post(listener);
            }
        }

        @Override
        @SuppressWarnings("deprecation") // the only one before Android 13
        public void onCharacteristicChanged(BluetoothGatt gatt, BluetoothGattCharacteristic c) {
            if (Build.VERSION.SDK_INT < 33) onCharacteristicChanged(gatt, c, c.getValue());
        }
    }
}
