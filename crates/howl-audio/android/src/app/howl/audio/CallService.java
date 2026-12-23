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
import android.os.Bundle;
import android.os.IBinder;
import android.provider.Settings;

/**
 * Foreground service that keeps voice calls alive in the background with
 * microphone access while a call audio device is open. Its notification's
 * buttons come back to it as intents and go to Rust as they are.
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
        final String server;
        final String micLabel;
        final boolean micMuted;
        final int micPress;
        final String leaveLabel;
        final int leavePress;

        Notice(String title, String category, String channel, String server, String micLabel,
                boolean micMuted, int micPress, String leaveLabel, int leavePress) {
            this.title = (title != null) ? title : "";
            this.category = (category != null) ? category : "";
            this.channel = (channel != null) ? channel : "";
            this.server = (server != null) ? server : "";
            this.micLabel = micLabel;
            this.micMuted = micMuted;
            this.micPress = micPress;
            this.leaveLabel = leaveLabel;
            this.leavePress = leavePress;
        }
    }

    // One object, so a notification built on the main thread never mixes
    // two of Rust's notices.
    private static volatile Notice notice = new Notice("", "", "", "", null, false, -1, null, -1);
    private static volatile boolean running = false;
    // When the call began. Android's status-bar call timer counts from the
    // notification's `when`, so every update of one call keeps it.
    private static volatile long since = System.currentTimeMillis();

    /** Registered by howl-audio via JNI RegisterNatives. */
    private static native void nativeControl(int control);

    /**
     * Sets the ongoing notification's title, its category's name in the
     * system's settings, the call's channel and server, its start and its
     * buttons. If the service is already running, refreshes the live
     * notification in place. A non-positive `sinceMs` falls back to this
     * process's own start time.
     */
    public static void setNotice(
            Context context, String title, String category, String channel, String server,
            String micLabel, boolean micMuted, int micPress,
            String leaveLabel, int leavePress, long sinceMs) {
        Notice next = new Notice(
                title, category, channel, server, micLabel, micMuted, micPress,
                leaveLabel, leavePress);
        // Rust gives a leave key exactly while there is a call, so one
        // that comes back is a new call in the same run of the service.
        if (next.leaveLabel != null && sinceMs > 0) {
            since = sinceMs;
        } else if (notice.leaveLabel == null && next.leaveLabel != null) {
            since = System.currentTimeMillis();
        }
        notice = next;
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
        // A run of the service is one open microphone: a new call. A notice
        // already naming a call has its start from Rust.
        if (!running && notice.leaveLabel == null) {
            since = System.currentTimeMillis();
        }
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
        nm.deleteNotificationChannel(SILENT_CHANNEL_ID);
        NotificationChannel ch = new NotificationChannel(
                CHANNEL_ID, notice.category, NotificationManager.IMPORTANCE_DEFAULT);
        ch.setSound(null, null);
        ch.enableVibration(false);
        ch.setShowBadge(false);
        nm.createNotificationChannel(ch);
    }

    private static Notification buildNotification(Context context) {
        Notice n = notice;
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
        Notification.Action micAction = null;
        Notification.Action leaveAction = null;
        if (n.micLabel != null) {
            // The ordinary notification keeps Android's own icon set;
            // CallIcons is only for the Super Island's own surfaces.
            int icon = n.micMuted
                    ? android.R.drawable.stat_notify_call_mute
                    : android.R.drawable.ic_btn_speak_now;
            micAction = action(
                    context, Icon.createWithResource(context, icon), n.micLabel, n.micPress);
            builder.addAction(micAction);
        }
        if (n.leaveLabel != null) {
            PendingIntent leave = control(context, n.leavePress);
            leaveAction = action(
                    context,
                    Icon.createWithResource(
                            context, android.R.drawable.ic_menu_close_clear_cancel),
                    n.leaveLabel, n.leavePress);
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
                builder.addAction(leaveAction);
            }
        }
        // The voice settings' level meter opens the audio device without a
        // call: it has a title but no leave action. Only a real call (one
        // with a leave control) gets an island.
        if (focusProtocolVersion(context) >= 3 && n.leaveLabel != null) {
            String heading = n.channel.isEmpty() ? n.title : n.channel;
            if (!heading.isEmpty()) {
                addIsland(builder, context, n, heading);
            }
        }
        return builder.build();
    }

    /** Ordinary notifications before HyperOS 3, the island's protocol is 3. */
    private static int focusProtocolVersion(Context context) {
        try {
            return Settings.System.getInt(
                    context.getContentResolver(), "notification_focus_protocol", 0);
        } catch (RuntimeException e) {
            return 0;
        }
    }

    /**
     * Adds the Super Island payload to an ordinary call notification. The
     * action and picture keys in the JSON name the entries in these bundles.
     */
    private static void addIsland(
            Notification.Builder builder, Context context, Notice n, String heading) {
        Bundle extras = new Bundle();
        extras.putString(
                CallIsland.PARAM,
                CallIsland.param(
                        heading, n.server, n.micLabel, n.leaveLabel));
        Bundle actions = new Bundle();
        // textButton references these Notification.Actions by key alone:
        // Xiaomi takes their icon, title and PendingIntent. The icons here
        // are the island's versions, separate from the ordinary
        // notification's system icons.
        if (n.micLabel != null) {
            actions.putParcelable(
                    CallIsland.ACTION_MIC,
                    action(context, CallIcons.keyMic(n.micMuted),
                            n.micLabel, n.micPress));
        }
        actions.putParcelable(
                CallIsland.ACTION_LEAVE,
                action(context, CallIcons.hangup(), n.leaveLabel, n.leavePress));
        extras.putBundle(CallIsland.ACTIONS, actions);
        Bundle pics = new Bundle();
        // The pictures named by the JSON: dark-palette state symbol for the
        // capsule/small island, white state symbol for the system-material
        // card, the mic key's icon and the hang-up handset on the light pills.
        pics.putParcelable(CallIsland.PIC_MIC, CallIcons.stateMic(n.micMuted));
        pics.putParcelable(CallIsland.PIC_CARD_MIC, CallIcons.cardStateMic(n.micMuted));
        pics.putParcelable(CallIsland.PIC_KEY_MIC, CallIcons.keyMic(n.micMuted));
        pics.putParcelable(CallIsland.PIC_HANGUP, CallIcons.hangup());
        extras.putBundle(CallIsland.PICS, pics);
        builder.addExtras(extras);
    }

    private static Notification.Action action(
            Context context, Icon icon, String label, int press) {
        return new Notification.Action.Builder(icon, label, control(context, press))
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
