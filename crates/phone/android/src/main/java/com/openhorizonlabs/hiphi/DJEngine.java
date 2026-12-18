package com.openhorizonlabs.hiphi;

import android.content.Context;
import android.os.Looper;
import android.system.ErrnoException;
import android.system.Os;
import java.io.File;
import java.util.Objects;

/** One engine per app process. Requests and replies use the same JSON as the C ABI. */
public final class DJEngine {
    private static volatile boolean ready;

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
        ready = true;
    }

    /** Use worker threads. Keep changes and cue/end independent of slow reads and writes. */
    public static String call(String json) {
        if (!ready) throw new IllegalStateException("Initialize DJEngine first");
        if (Looper.myLooper() == Looper.getMainLooper()) {
            throw new IllegalStateException("Run DJEngine calls off the UI thread");
        }
        return request(Objects.requireNonNull(json));
    }

    private static native void init(Context application);
    private static native String request(String json);
}
