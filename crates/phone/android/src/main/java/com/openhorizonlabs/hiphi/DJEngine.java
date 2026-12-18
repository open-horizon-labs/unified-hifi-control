package com.openhorizonlabs.hiphi;

import android.content.Context;
import android.net.wifi.WifiManager;
import android.os.Looper;
import android.system.ErrnoException;
import android.system.Os;
import java.io.File;
import org.json.JSONException;
import org.json.JSONObject;

/** One engine per app process. Requests and replies use the same JSON as the C ABI. */
public final class DJEngine {
    private static volatile boolean ready;
    private static WifiManager wifi;
    private static WifiManager.MulticastLock discovery;

    private DJEngine() {}

    /** Call once from Application.onCreate, before running any player requests. */
    public static synchronized void initialize(Context context) throws ErrnoException {
        if (ready) return;
        Context app = context.getApplicationContext();
        File dir = new File(app.getNoBackupFilesDir(), "hiphidj");
        if (!dir.mkdirs() && !dir.isDirectory()) {
            throw new IllegalStateException("Can't create the private player directory");
        }
        Os.setenv("UHC_CONFIG_DIR", dir.getAbsolutePath(), true);
        Os.setenv("UHC_DATA_DIR", dir.getAbsolutePath(), true);
        System.loadLibrary("uhc_phone");
        init(app);
        wifi = app.getSystemService(WifiManager.class);
        ready = true;
    }

    /** Use worker threads. Keep changes and cue/end independent of slow reads and writes. */
    public static JSONObject call(JSONObject operation) throws JSONException {
        if (!ready) throw new IllegalStateException("Initialize DJEngine first");
        if (Looper.myLooper() == Looper.getMainLooper()) {
            throw new IllegalStateException("Run DJEngine calls off the UI thread");
        }
        String op = operation.getString("op");
        if (op.equals("start") || op.equals("stop")) return lifecycle(op, operation);
        return new JSONObject(request(operation.toString()));
    }

    // Serialize only lifecycle calls. Device mDNS and SSDP need multicast on
    // Wi-Fi; Roon's unicast discovery and explicit hosts do not.
    private static synchronized JSONObject lifecycle(String op, JSONObject operation) throws JSONException {
        if (op.equals("stop")) {
            try {
                return new JSONObject(request(operation.toString()));
            } finally {
                if (discovery != null) {
                    discovery.release();
                    discovery = null;
                }
            }
        }
        JSONObject config = operation.getJSONObject("config");
        WifiManager.MulticastLock pending = null;
        if (wifi != null && discovery == null && (config.optBoolean("devices")
                || config.optBoolean("openhome") || config.optBoolean("upnp"))) {
            pending = wifi.createMulticastLock("HiPhi DJ");
            pending.acquire();
        }
        try {
            JSONObject result = new JSONObject(request(operation.toString()));
            if (pending != null && result.has("data")) {
                discovery = pending;
                pending = null;
            }
            return result;
        } finally {
            if (pending != null) pending.release();
        }
    }

    private static native void init(Context application);
    private static native String request(String json);
}
