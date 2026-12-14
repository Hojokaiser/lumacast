package io.github.lumacast;

import android.app.Activity;
import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.RemoteInput;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.os.Build;
import android.os.Bundle;
import android.provider.Settings;
import android.widget.Toast;

import java.util.concurrent.LinkedBlockingQueue;
import java.util.concurrent.TimeUnit;

/**
 * The screen side of starting the helper without a PC (see src/self_adb.rs, which calls this).
 * Android closes its pairing-code window when you leave Settings, so the code is typed into a
 * notification instead of the app.
 */
public final class PairPrompt extends BroadcastReceiver {
    private static final String CODE = "code";
    private static final String CHANNEL = "pairing";
    private static final int ID = 1;

    private static final LinkedBlockingQueue<String> CODES = new LinkedBlockingQueue<String>();
    private static PendingResult pending;

    @Override public void onReceive(Context context, Intent intent) {
        Bundle input = RemoteInput.getResultsFromIntent(intent);
        CharSequence code = input == null ? null : input.getCharSequence(CODE);
        if (code == null) return;
        synchronized (PairPrompt.class) {
            finishPending();
            // Keeps the app running in the background until the code was tried.
            pending = goAsync();
        }
        CODES.offer(code.toString());
    }

    private static synchronized void finishPending() {
        if (pending != null) pending.finish();
        pending = null;
    }

    public static boolean isTv(Activity a) {
        return a.getPackageManager().hasSystemFeature("android.software.leanback");
    }

    public static boolean developerOptionsOn(Activity a) {
        return Settings.Global.getInt(a.getContentResolver(), Settings.Global.DEVELOPMENT_SETTINGS_ENABLED, 0) != 0;
    }

    /** True only when Android says Wireless debugging is off; some versions don't tell apps. */
    public static boolean wirelessDebuggingOff(Activity a) {
        try {
            return Settings.Global.getInt(a.getContentResolver(), "adb_wifi_enabled") == 0;
        } catch (Exception e) {
            return false;
        }
    }

    /** A message that stays readable while Settings opens on top of the app. */
    public static void toast(final Activity a, final String text) {
        a.runOnUiThread(new Runnable() {
            @Override public void run() {
                Toast.makeText(a, text, Toast.LENGTH_LONG).show();
            }
        });
    }

    public static boolean canNotify(Activity a) {
        boolean granted = Build.VERSION.SDK_INT < 33
                || a.checkSelfPermission("android.permission.POST_NOTIFICATIONS") == PackageManager.PERMISSION_GRANTED;
        return granted && a.getSystemService(NotificationManager.class).areNotificationsEnabled();
    }

    public static void askToNotify(final Activity a) {
        if (Build.VERSION.SDK_INT < 33) return;
        a.runOnUiThread(new Runnable() {
            @Override public void run() {
                a.requestPermissions(new String[] {"android.permission.POST_NOTIFICATIONS"}, ID);
            }
        });
    }

    /** Opens Developer options, or the About page where they are switched on. */
    public static void openSettings(Activity a) {
        String page = developerOptionsOn(a) ? Settings.ACTION_APPLICATION_DEVELOPMENT_SETTINGS : Settings.ACTION_DEVICE_INFO_SETTINGS;
        a.startActivity(new Intent(page).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK));
    }

    /** Shows the notification, with a field for the code when {@code input} is set. */
    public static void show(Context c, String title, String text, boolean input) {
        NotificationManager nm = c.getSystemService(NotificationManager.class);
        nm.createNotificationChannel(new NotificationChannel(CHANNEL, "Setup", NotificationManager.IMPORTANCE_HIGH));
        Notification.Builder b = new Notification.Builder(c, CHANNEL)
                .setSmallIcon(android.R.drawable.stat_sys_data_bluetooth)
                .setContentTitle(title)
                .setContentText(text)
                .setStyle(new Notification.BigTextStyle().bigText(text))
                .setOnlyAlertOnce(true)
                .setAutoCancel(!input);
        if (input) {
            int flags = PendingIntent.FLAG_UPDATE_CURRENT | (Build.VERSION.SDK_INT >= 31 ? PendingIntent.FLAG_MUTABLE : 0);
            PendingIntent reply = PendingIntent.getBroadcast(c, 0, new Intent(c, PairPrompt.class), flags);
            b.addAction(new Notification.Action.Builder(null, "Enter code", reply)
                    .addRemoteInput(new RemoteInput.Builder(CODE).setLabel("6-digit pairing code").build())
                    .build());
        }
        nm.notify(ID, b.build());
    }

    public static void forgetCodes() {
        CODES.clear();
    }

    /** The next code typed, or null when none came in time. */
    public static String waitForCode(long millis) throws InterruptedException {
        return CODES.poll(millis, TimeUnit.MILLISECONDS);
    }

    /** The code was dealt with; the app may go back to sleep. */
    public static void codeDone() {
        finishPending();
    }
}
