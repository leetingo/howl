package app.howl.audio;

import android.Manifest;
import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Person;
import android.app.Service;
import android.content.Context;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.content.pm.ServiceInfo;
import android.graphics.drawable.Icon;
import android.os.Build;
import android.os.IBinder;

/**
 * Foreground service that keeps voice calls alive in the background, with
 * microphone access if the user allows it, while a call audio device is
 * open. Its notification's buttons come back to it as intents and go to
 * Rust as they are.
 */
public final class CallService extends Service {
    // A channel keeps the importance it was made with, so a new one takes
    // the call off the silent one, which the lock screen hides by default.
    private static final String CHANNEL_ID = "howl_voice_call";
    private static final String SILENT_CHANNEL_ID = "howl_call";
    private static final int NOTIFICATION_ID = 1;
    private static final String ACTION_CONTROL = "app.howl.audio.CONTROL";
    private static final String EXTRA_CONTROL = "control";

    /**
     * What the notification shows, all from Rust, as the app holds every
     * word it shows and every rule of the call. A null label shows no
     * button; each press code goes back to Rust as it is.
     */
    private static final class Notice {
        final String title;
        final String category;
        final String channel;
        final String micLabel;
        final boolean micMuted;
        final int micPress;
        final String leaveLabel;
        final int leavePress;

        Notice(String title, String category, String channel, String micLabel,
                boolean micMuted, int micPress, String leaveLabel, int leavePress) {
            this.title = (title != null) ? title : "";
            this.category = (category != null) ? category : "";
            this.channel = (channel != null) ? channel : "";
            this.micLabel = micLabel;
            this.micMuted = micMuted;
            this.micPress = micPress;
            this.leaveLabel = leaveLabel;
            this.leavePress = leavePress;
        }
    }

    // One object, so a notification built on the main thread never mixes
    // two of Rust's notices.
    private static volatile Notice notice = new Notice("", "", "", null, false, -1, null, -1);
    private static volatile boolean running = false;
    // Whether the running service has the microphone's type.
    private static volatile boolean records = false;
    // A start that `onStartCommand` has not finished, and whether a stop
    // came meanwhile. Android ends an app whose service, started with
    // startForegroundService, stops before it is in the foreground, so a
    // stop waits for the start. Both are read and set under the class's lock.
    private static boolean pending, cancelled;
    // When the call began. Android's status-bar call timer counts from the
    // notification's `when`, so every update of one call keeps it.
    private static volatile long since = System.currentTimeMillis();

    /** Registered by howl-audio via JNI RegisterNatives. */
    private static native void nativeControl(int control);

    /**
     * Sets the ongoing notification's title, its category's name in the
     * system's settings, the call's channel, and its buttons. If the
     * service is already running, refreshes the live notification in place.
     */
    public static void setNotice(
            Context context, String title, String category, String channel,
            String micLabel, boolean micMuted, int micPress,
            String leaveLabel, int leavePress) {
        Notice next = new Notice(
                title, category, channel, micLabel, micMuted, micPress, leaveLabel, leavePress);
        // Rust gives a leave key exactly while there is a call, so one
        // that comes back is a new call in the same run of the service.
        if (notice.leaveLabel == null && next.leaveLabel != null) {
            since = System.currentTimeMillis();
        }
        notice = next;
        if (context != null) {
            show(context);
        }
    }

    /**
     * Shows the newest notice while the service runs. Both Rust's thread
     * and the main thread call it, one at a time, so an older notice never
     * lands on a newer one, nor any on a service that stopped.
     */
    private static synchronized void show(Context context) {
        if (!running) {
            return;
        }
        NotificationManager nm = context.getSystemService(NotificationManager.class);
        if (nm != null) {
            Notice n = notice;
            ensureChannel(nm, n);
            nm.notify(NOTIFICATION_ID, buildNotification(context, n));
        }
    }

    /**
     * Starts the foreground service if Android permits it now. Android 14+
     * refuses the microphone's type without RECORD_AUDIO, so the service
     * plays media until the user allows the microphone. The caller asks
     * again at each look, which moves the service to the microphone's type.
     */
    public static synchronized boolean start(Context context) {
        if (context == null) {
            return false;
        }
        cancelled = false;
        if (pending) {
            return true;
        }
        if (running && (records || !micAllowed(context))) {
            return true;
        }
        Intent intent = new Intent(context, CallService.class);
        try {
            if (running) {
                // Android may refuse the new type, as in the background. It
                // ends an app that fails after startForegroundService.
                pending = context.startService(intent) != null;
            } else {
                pending = context.startForegroundService(intent) != null;
            }
            // Android can also refuse with null, and then runs nothing.
            return pending;
        } catch (RuntimeException e) {
            return false;
        }
    }

    private static boolean micAllowed(Context context) {
        return context.checkSelfPermission(Manifest.permission.RECORD_AUDIO)
                == PackageManager.PERMISSION_GRANTED;
    }

    /** Stops the foreground service and clears the ongoing notification. */
    public static synchronized void stop(Context context) {
        if (pending) {
            cancelled = true;
            return;
        }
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
        if (intent != null && ACTION_CONTROL.equals(intent.getAction())) {
            try {
                nativeControl(intent.getIntExtra(EXTRA_CONTROL, -1));
            } catch (UnsatisfiedLinkError ignored) {
                // Rust has not registered it yet: no call to control.
            }
            // A press on a notification left from a call that ended
            // started the service anew; it has nothing to keep alive.
            if (!running) {
                stopSelf(startId);
            }
            return START_NOT_STICKY;
        }
        // A run of the service is one open device: a new call.
        if (!running) {
            since = System.currentTimeMillis();
        }
        Notice shown = notice;
        NotificationManager nm = getSystemService(NotificationManager.class);
        if (nm != null) {
            ensureChannel(nm, shown);
        }
        Notification notification = buildNotification(this, shown);
        boolean mic = micAllowed(this);
        try {
            if (Build.VERSION.SDK_INT >= 30) {
                startForeground(
                        NOTIFICATION_ID,
                        notification,
                        mic
                                ? ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE
                                : ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK);
            } else {
                startForeground(NOTIFICATION_ID, notification);
            }
            records = mic;
            running = true;
            // One that came since found no running service, or this one
            // went over it.
            if (notice != shown) {
                show(this);
            }
        } catch (RuntimeException ignored) {
            // A running service keeps the type it has.
        }
        synchronized (CallService.class) {
            pending = false;
            if (cancelled || !running) {
                running = false;
                stopSelf();
            }
        }
        return START_NOT_STICKY;
    }

    @Override
    public void onDestroy() {
        running = false;
        stopForeground(STOP_FOREGROUND_REMOVE);
        super.onDestroy();
    }

    private static void ensureChannel(NotificationManager nm, Notice n) {
        nm.deleteNotificationChannel(SILENT_CHANNEL_ID);
        NotificationChannel ch = new NotificationChannel(
                CHANNEL_ID, n.category, NotificationManager.IMPORTANCE_DEFAULT);
        ch.setSound(null, null);
        ch.enableVibration(false);
        ch.setShowBadge(false);
        nm.createNotificationChannel(ch);
    }

    private static Notification buildNotification(Context context, Notice n) {
        Notification.Builder builder = new Notification.Builder(context, CHANNEL_ID)
                .setContentTitle(n.title)
                .setOngoing(true)
                .setOnlyAlertOnce(true)
                .setWhen(since)
                .setCategory(Notification.CATEGORY_CALL)
                // The buttons work on the lock screen, as a call app's do.
                .setVisibility(Notification.VISIBILITY_PUBLIC)
                .setSmallIcon(android.R.drawable.ic_btn_speak_now);
        if (!n.channel.isEmpty()) {
            builder.setContentText(n.channel);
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
        if (n.micLabel != null) {
            int icon = n.micMuted
                    ? android.R.drawable.stat_notify_call_mute
                    : android.R.drawable.ic_btn_speak_now;
            builder.addAction(action(context, icon, n.micLabel, n.micPress));
        }
        if (n.leaveLabel != null) {
            PendingIntent leave = control(context, n.leavePress);
            // CallStyle's person needs a name; without an icon Android
            // draws the name's first letter. It names the hang-up key
            // itself, and Android shows the call in the status bar.
            if (Build.VERSION.SDK_INT >= 31 && !n.title.isEmpty()) {
                Person person = new Person.Builder()
                        .setName(n.title)
                        .setIcon(Icon.createWithResource(
                                context, context.getApplicationInfo().icon))
                        .build();
                builder.setStyle(Notification.CallStyle.forOngoingCall(person, leave));
            } else {
                builder.addAction(action(
                        context, android.R.drawable.ic_menu_close_clear_cancel,
                        n.leaveLabel, n.leavePress));
            }
        }
        return builder.build();
    }

    private static Notification.Action action(
            Context context, int icon, String label, int press) {
        return new Notification.Action.Builder(
                Icon.createWithResource(context, icon), label, control(context, press))
                .build();
    }

    /**
     * An intent back to this service with `press`. Android tells pending
     * intents apart by their request code, not their extras, so each press
     * code is its own request code.
     */
    private static PendingIntent control(Context context, int press) {
        Intent intent = new Intent(context, CallService.class)
                .setAction(ACTION_CONTROL)
                .putExtra(EXTRA_CONTROL, press);
        return PendingIntent.getService(
                context,
                press,
                intent,
                PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_IMMUTABLE);
    }
}
