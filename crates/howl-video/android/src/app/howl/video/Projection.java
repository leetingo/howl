package app.howl.video;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.pm.ServiceInfo;
import android.hardware.display.DisplayManager;
import android.hardware.display.VirtualDisplay;
import android.media.projection.MediaProjection;
import android.media.projection.MediaProjectionManager;
import android.os.Build;
import android.os.Handler;
import android.os.IBinder;
import android.os.Looper;
import android.util.DisplayMetrics;
import android.view.Display;
import android.view.Surface;

/**
 * The screen the user let Howl record, in a foreground service as Android
 * requires, from the user's answer until the share ends or the system ends
 * it, as it does when the screen locks. Its virtual display draws into
 * the relay of whichever encoder runs, so no picture reaches the CPU; with
 * no encoder it draws nothing.
 */
public final class Projection extends Service {
    private static final String CHANNEL_ID = "howl_share";
    // The call's service has 1.
    private static final int NOTIFICATION_ID = 2;

    private static final Handler MAIN = new Handler(Looper.getMainLooper());

    // What the next start records. Set before the service starts and read
    // on the main thread as it does.
    private static int grantCode;
    private static Intent grant;
    private static int width, height, dpi;
    // The notification's words, which the app's strings give.
    private static String channelName = "", title = "";

    // On the main thread, but for `attach` and `current`, which take the
    // lock.
    private static MediaProjection projection;
    private static VirtualDisplay display;
    private static Surface surface;
    private static Projection running;
    // A start whose service has not run yet, and whether a stop came
    // meanwhile. Android ends an app whose service, started this way,
    // stops before it is in the foreground, so a stop waits for it.
    private static boolean pending, cancelled;
    private BroadcastReceiver locked;

    /** From any thread: the running recording's projection, or null. */
    static synchronized MediaProjection current() {
        return projection;
    }

    /** The screen's size in pixels and its density: {width, height, dpi}. */
    public static int[] screen(Context context) {
        Display d = context.getSystemService(DisplayManager.class).getDisplay(Display.DEFAULT_DISPLAY);
        DisplayMetrics m = new DisplayMetrics();
        d.getRealMetrics(m);
        return new int[] {m.widthPixels, m.heightPixels, m.densityDpi};
    }

    /**
     * From any thread: records the screen as the user's answer lets, at
     * this size, once the service is in the foreground, under a
     * notification of `heading` in `channel`. The native side hears
     * whether it started, then that it stopped.
     */
    public static void start(Context context, int code, Intent data, int w, int h, int density,
            String channel, String heading) {
        MAIN.post(() -> {
            end();
            channelName = channel;
            title = heading;
            grantCode = code;
            grant = data;
            width = w;
            height = h;
            dpi = density;
            cancelled = false;
            try {
                context.startForegroundService(new Intent(context, Projection.class));
                pending = true;
            } catch (RuntimeException e) {
                grant = null;
                started(false);
            }
        });
    }

    /**
     * From any thread: the notification's words, `heading` in `channel`,
     * for the next recording, and at once for the one that runs, whose
     * notification and channel take them, as after a change of language.
     */
    public static void setNotice(String channel, String heading) {
        MAIN.post(() -> {
            channelName = channel;
            title = heading;
            Projection service = running;
            if (service == null) return;
            NotificationManager nm = service.getSystemService(NotificationManager.class);
            nm.notify(NOTIFICATION_ID, service.notification());
        });
    }

    /** From any thread: stops recording, and the service. */
    public static void stop(Context context) {
        MAIN.post(() -> {
            if (pending) {
                cancelled = true;
                return;
            }
            end();
            context.stopService(new Intent(context, Projection.class));
        });
    }

    /**
     * From any thread: the virtual display draws into `to` from now on.
     * Returns once it no longer draws into the surface before, which its
     * encoder may then release.
     */
    public static void attach(Surface to) {
        synchronized (Projection.class) {
            surface = to;
            if (display != null) display.setSurface(to);
        }
    }

    /**
     * From any thread: the virtual display draws into nothing, if it drew
     * into `from`. A new encoder may attach before the old one detaches.
     */
    public static void detach(Surface from) {
        synchronized (Projection.class) {
            if (surface == from) attach(null);
        }
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        Intent data = grant;
        grant = null;
        pending = false;
        // Another start of the running service.
        if (running != null || data == null) return START_NOT_STICKY;
        try {
            // Android 14 lets the projection start only once its service is
            // in the foreground with this type.
            if (Build.VERSION.SDK_INT >= 29) {
                startForeground(NOTIFICATION_ID, notification(), ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION);
            } else {
                startForeground(NOTIFICATION_ID, notification());
            }
            MediaProjectionManager manager = getSystemService(MediaProjectionManager.class);
            MediaProjection p = manager.getMediaProjection(grantCode, data);
            if (p == null) throw new IllegalStateException("no projection");
            // Android 14 wants the callback before the display.
            p.registerCallback(new MediaProjection.Callback() {
                @Override
                public void onStop() {
                    if (projection != p) return;
                    end();
                    stopped();
                    stopSelf();
                }
            }, MAIN);
            synchronized (Projection.class) {
                projection = p;
                display = p.createVirtualDisplay("Howl", width, height, dpi,
                        DisplayManager.VIRTUAL_DISPLAY_FLAG_AUTO_MIRROR, surface, null, MAIN);
            }
        } catch (RuntimeException e) {
            end();
            stopSelf();
            started(false);
            return START_NOT_STICKY;
        }
        running = this;
        // Android ends a projection as the screen locks from Android 14 on;
        // earlier ones get the same rule here, so a phone in a pocket never
        // shares.
        locked = new BroadcastReceiver() {
            @Override
            public void onReceive(Context context, Intent intent) {
                MediaProjection p = projection;
                if (p != null) p.stop();
            }
        };
        registerReceiver(locked, new IntentFilter(Intent.ACTION_SCREEN_OFF));
        if (cancelled) {
            end();
            stopSelf();
        } else {
            started(true);
        }
        return START_NOT_STICKY;
    }

    @Override
    public void onDestroy() {
        end();
        super.onDestroy();
    }

    /** Lets go of the projection, on the main thread; once is enough. */
    private static void end() {
        MediaProjection p;
        synchronized (Projection.class) {
            p = projection;
            projection = null;
            if (display != null) display.release();
            display = null;
            // The next recording draws into nothing until an encoder of
            // its own attaches: this one's may be gone by then.
            surface = null;
        }
        Projection service = running;
        running = null;
        if (service != null) {
            if (service.locked != null) service.unregisterReceiver(service.locked);
            service.locked = null;
            service.stopForeground(STOP_FOREGROUND_REMOVE);
        }
        if (p != null) p.stop();
    }

    /** The notification in the words set last; the channel takes its name. */
    private Notification notification() {
        NotificationManager nm = getSystemService(NotificationManager.class);
        NotificationChannel channel =
                new NotificationChannel(CHANNEL_ID, channelName, NotificationManager.IMPORTANCE_LOW);
        channel.setShowBadge(false);
        nm.createNotificationChannel(channel);
        Notification.Builder builder = new Notification.Builder(this, CHANNEL_ID)
                .setContentTitle(title)
                .setOngoing(true)
                .setSmallIcon(android.R.drawable.ic_menu_slideshow);
        Intent launch = getPackageManager().getLaunchIntentForPackage(getPackageName());
        if (launch != null) {
            launch.addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP | Intent.FLAG_ACTIVITY_REORDER_TO_FRONT);
            builder.setContentIntent(PendingIntent.getActivity(
                    this, 0, launch, PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_IMMUTABLE));
        }
        return builder.build();
    }

    /** Whether the projection started, after `start`. */
    private static native void started(boolean ok);

    /** The system ended the projection, or the screen locked. */
    private static native void stopped();
}
