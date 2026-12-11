package app.howl.audio;

import android.Manifest;
import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.Context;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.content.pm.ServiceInfo;
import android.os.Build;
import android.os.IBinder;

/**
 * Foreground service that keeps voice calls alive in the background with
 * microphone access while a call audio device is open.
 */
public final class CallService extends Service {
    private static final String CHANNEL_ID = "howl_call";
    private static final int NOTIFICATION_ID = 1;

    // The words come from Rust, as the app holds every word it shows.
    private static volatile String title = "";
    private static volatile String category = "";
    private static volatile String channel = "";
    private static volatile boolean running = false;

    /**
     * Sets the ongoing notification's title, its category's name in the
     * system's settings, and the call's channel. If the service is already
     * running, refreshes the live notification in place.
     */
    public static void setNotice(
            Context context, String newTitle, String newCategory, String newChannel) {
        title = (newTitle != null) ? newTitle : "";
        category = (newCategory != null) ? newCategory : "";
        channel = (newChannel != null) ? newChannel : "";
        if (running && context != null) {
            NotificationManager nm = context.getSystemService(NotificationManager.class);
            if (nm != null) {
                ensureChannel(nm);
                nm.notify(NOTIFICATION_ID, buildNotification(context));
            }
        }
    }

    /**
     * Starts the foreground service if Android permits it now. On Android 14+
     * a microphone foreground service requires RECORD_AUDIO; returns false
     * until granted so the caller retries after permission is granted.
     */
    public static boolean start(Context context) {
        if (context == null) {
            return false;
        }
        if (running) {
            return true;
        }
        if (Build.VERSION.SDK_INT >= 34
                && context.checkSelfPermission(Manifest.permission.RECORD_AUDIO)
                        != PackageManager.PERMISSION_GRANTED) {
            return false;
        }
        try {
            context.startForegroundService(new Intent(context, CallService.class));
            return true;
        } catch (RuntimeException e) {
            return false;
        }
    }

    /** Stops the foreground service and clears the ongoing notification. */
    public static void stop(Context context) {
        running = false;
        if (context == null) {
            return;
        }
        try {
            context.stopService(new Intent(context, CallService.class));
        } catch (RuntimeException ignored) {
        }
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        NotificationManager nm = getSystemService(NotificationManager.class);
        if (nm != null) {
            ensureChannel(nm);
        }
        Notification notification = buildNotification(this);
        try {
            if (Build.VERSION.SDK_INT >= 30) {
                startForeground(
                        NOTIFICATION_ID,
                        notification,
                        ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE);
            } else {
                startForeground(NOTIFICATION_ID, notification);
            }
            running = true;
        } catch (RuntimeException e) {
            running = false;
            stopSelf();
        }
        return START_NOT_STICKY;
    }

    @Override
    public void onDestroy() {
        running = false;
        stopForeground(STOP_FOREGROUND_REMOVE);
        super.onDestroy();
    }

    private static void ensureChannel(NotificationManager nm) {
        NotificationChannel ch = new NotificationChannel(
                CHANNEL_ID, category, NotificationManager.IMPORTANCE_LOW);
        ch.setShowBadge(false);
        nm.createNotificationChannel(ch);
    }

    private static Notification buildNotification(Context context) {
        Notification.Builder builder = new Notification.Builder(context, CHANNEL_ID)
                .setContentTitle(title)
                .setOngoing(true)
                .setCategory(Notification.CATEGORY_CALL)
                .setSmallIcon(android.R.drawable.ic_btn_speak_now);
        String current = channel;
        if (!current.isEmpty()) {
            builder.setContentText(current);
        }
        Intent launch = context.getPackageManager()
                .getLaunchIntentForPackage(context.getPackageName());
        if (launch != null) {
            launch.addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP | Intent.FLAG_ACTIVITY_REORDER_TO_FRONT);
            PendingIntent pending = PendingIntent.getActivity(
                    context,
                    0,
                    launch,
                    PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_IMMUTABLE);
            builder.setContentIntent(pending);
        }
        return builder.build();
    }
}
