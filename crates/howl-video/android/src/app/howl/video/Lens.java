package app.howl.video;

import android.Manifest;
import android.content.Context;
import android.content.pm.PackageManager;
import android.graphics.SurfaceTexture;
import android.hardware.camera2.CameraAccessException;
import android.hardware.camera2.CameraCaptureSession;
import android.hardware.camera2.CameraCharacteristics;
import android.hardware.camera2.CameraDevice;
import android.hardware.camera2.CameraManager;
import android.hardware.camera2.CaptureRequest;
import android.hardware.camera2.params.StreamConfigurationMap;
import android.hardware.display.DisplayManager;
import android.os.Handler;
import android.util.Range;
import android.util.Size;
import android.view.Display;
import android.view.OrientationEventListener;
import android.view.Surface;
import java.util.Arrays;

/**
 * A camera that draws into an encoder's surface through a relay, upright
 * as the phone is held. Once the phone turns between portrait and
 * landscape, the shape no longer fits, and it says so once. A camera that
 * another app takes, or the system takes away, opens again a second
 * later; one the app may not use says so.
 */
public final class Lens {
    /** What `check` and `failed` say. */
    public static final int READY = 0, DENIED = 1, MISSING = 2;

    private static final long RETRY_MS = 1000;
    private static final int FPS = 30;

    private final Context context;
    private final String id;
    private final Range<Integer> fps;
    /** The native side's hold on the sink, given back with `failed` and `reshape`, on the relay's thread. */
    private final long handle;
    private final Relay relay;
    private final Handler handler;
    private final OrientationEventListener tilt;
    /** How far the phone is turned clockwise from upright: 0, 90, 180 or 270. */
    private volatile int turned;
    /**
     * The newest `turned` any lens saw, or -1: a lens that starts again
     * after the phone turned takes its shape from what the last one saw,
     * not from the display, which may not turn with the phone.
     */
    private static volatile int lastTurned = -1;
    private volatile boolean closed;
    /** It said the phone turned to the other shape. */
    private boolean told;

    /** The next open. One at most is due, as a camera may tell of one failure twice. */
    private final Runnable nextOpen = this::openCamera;

    // On the relay's thread.
    private CameraDevice device;
    private CameraCaptureSession session;

    /** Whether the camera `find` gives may open now: READY, DENIED or MISSING. */
    public static int check(Context context, boolean front) {
        if (context.checkSelfPermission(Manifest.permission.CAMERA) != PackageManager.PERMISSION_GRANTED) {
            return DENIED;
        }
        return find(context, front) == null ? MISSING : READY;
    }

    /**
     * How many cameras a share switches among: 2 where the front and the
     * back lens open different cameras, 1 where either takes the other's.
     */
    public static int count(Context context) {
        String front = find(context, true);
        if (front == null) return 0;
        return front.equals(find(context, false)) ? 1 : 2;
    }

    /**
     * Whether the camera's pictures stand upright as the phone is held now,
     * so the share is 720 by 1280 rather than 1280 by 720.
     */
    public static boolean portrait(Context context, boolean front) {
        String id = find(context, front);
        if (id == null) return false;
        int sensor = characteristic(context, id, CameraCharacteristics.SENSOR_ORIENTATION, 90);
        return turn(sensor, facesFront(context, id), turnedNow(context)) % 180 != 0;
    }

    /**
     * Starts drawing the camera `find` gives into `output`, `width` by
     * `height`, at most `rate` pictures a second, until `close`. Null when
     * it has no camera, or GL fails.
     */
    public static Lens open(Context context, boolean front, Surface output, int width, int height, int rate,
            long handle) {
        String id = find(context, front);
        if (id == null) return null;
        Lens lens = new Lens(context, id, output, width, height, rate, handle);
        if (lens.relay == null) return null;
        // Not before the relay's thread runs, which hears of a turn.
        if (lens.tilt.canDetectOrientation()) lens.tilt.enable();
        lens.handler.post(lens::openCamera);
        return lens;
    }

    private Lens(Context context, String id, Surface output, int width, int height, int rate, long handle) {
        this.context = context;
        boolean front = facesFront(context, id);
        this.id = id;
        this.handle = handle;
        int sensor = characteristic(context, id, CameraCharacteristics.SENSOR_ORIENTATION, 90);
        StreamConfigurationMap map =
                characteristic(context, id, CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP, null);
        Size size = pickSize(map == null ? new Size[0] : map.getOutputSizes(SurfaceTexture.class));
        fps = pickFps(characteristic(
                context, id, CameraCharacteristics.CONTROL_AE_AVAILABLE_TARGET_FPS_RANGES, new Range[0]));
        turned = turnedNow(context);
        boolean portrait = height > width;
        tilt = new OrientationEventListener(context) {
            @Override
            public void onOrientationChanged(int degrees) {
                if (degrees == ORIENTATION_UNKNOWN) return;
                turned = quarter(degrees, turned);
                lastTurned = turned;
                if (!told && (turn(sensor, front, turned) % 180 != 0) != portrait) {
                    told = true;
                    // `close` waits for the relay's thread, not for this
                    // one, before the native side frees the handle.
                    handler.post(() -> {
                        if (!closed) reshape(handle);
                    });
                }
            }
        };
        relay = Relay.start(output, width, height, size.getWidth(), size.getHeight(), rate,
                () -> turn(sensor, front, turned));
        handler = relay == null ? null : relay.handler;
    }

    /** From any thread: draws the last picture again, as a keyframe's. */
    public void redraw() {
        relay.redraw();
    }

    /** Stops the camera; returns once nothing draws into the encoder's surface. */
    public void close() {
        closed = true;
        tilt.disable();
        handler.post(this::shut);
        relay.close();
    }

    private void openCamera() {
        // A second open of the camera would take it from the first.
        if (closed || device != null) return;
        CameraManager manager = context.getSystemService(CameraManager.class);
        try {
            manager.openCamera(id, new CameraDevice.StateCallback() {
                @Override
                public void onOpened(CameraDevice camera) {
                    if (closed) {
                        camera.close();
                        return;
                    }
                    device = camera;
                    startSession(camera);
                }

                @Override
                public void onDisconnected(CameraDevice camera) {
                    retry(camera);
                }

                @Override
                public void onError(CameraDevice camera, int error) {
                    retry(camera);
                }
            }, handler);
        } catch (SecurityException e) {
            failed(handle, DENIED);
        } catch (CameraAccessException | RuntimeException e) {
            openLater();
        }
    }

    private void openLater() {
        handler.removeCallbacks(nextOpen);
        handler.postDelayed(nextOpen, RETRY_MS);
    }

    /** Another app, or the system, took the camera: open it again later. */
    private void retry(CameraDevice camera) {
        if (camera == device) shut();
        else camera.close();
        openLater();
    }

    private void startSession(CameraDevice camera) {
        Surface input = relay.input();
        try {
            camera.createCaptureSession(Arrays.asList(input), new CameraCaptureSession.StateCallback() {
                @Override
                public void onConfigured(CameraCaptureSession s) {
                    if (camera != device || closed) return;
                    session = s;
                    try {
                        CaptureRequest.Builder request = camera.createCaptureRequest(CameraDevice.TEMPLATE_RECORD);
                        request.addTarget(input);
                        if (fps != null) request.set(CaptureRequest.CONTROL_AE_TARGET_FPS_RANGE, fps);
                        s.setRepeatingRequest(request.build(), null, handler);
                    } catch (CameraAccessException | RuntimeException e) {
                        retry(camera);
                    }
                }

                @Override
                public void onConfigureFailed(CameraCaptureSession s) {
                    retry(camera);
                }
            }, handler);
        } catch (CameraAccessException | RuntimeException e) {
            retry(camera);
        }
    }

    private void shut() {
        if (session != null) session.close();
        session = null;
        if (device != null) device.close();
        device = null;
    }

    /**
     * How far clockwise the sensor's picture turns to stand upright, with
     * the phone turned `turned` degrees clockwise (Camera2's JPEG rule).
     */
    static int turn(int sensor, boolean front, int turned) {
        return (sensor + (front ? -turned : turned) + 360) % 360;
    }

    private static int turnedNow(Context context) {
        int seen = lastTurned;
        return seen >= 0 ? seen : (360 - upright(context)) % 360;
    }

    /** How far the display is turned counterclockwise, as a phone turned clockwise shows. */
    private static int upright(Context context) {
        Display d = context.getSystemService(DisplayManager.class).getDisplay(Display.DEFAULT_DISPLAY);
        return d == null ? 0 : d.getRotation() * 90;
    }

    /**
     * The camera facing this way, else one that does not face the other
     * way, else any: a phone with one camera, or a tablet with only a USB
     * one, still shares it, and a front and a USB camera each get a lens.
     */
    private static String find(Context context, boolean front) {
        CameraManager manager = context.getSystemService(CameraManager.class);
        int want = front ? CameraCharacteristics.LENS_FACING_FRONT : CameraCharacteristics.LENS_FACING_BACK;
        int opposite = front ? CameraCharacteristics.LENS_FACING_BACK : CameraCharacteristics.LENS_FACING_FRONT;
        String aside = null;
        String any = null;
        try {
            for (String id : manager.getCameraIdList()) {
                Integer facing = manager.getCameraCharacteristics(id).get(CameraCharacteristics.LENS_FACING);
                if (facing != null && facing == want) return id;
                if (aside == null && (facing == null || facing != opposite)) aside = id;
                if (any == null) any = id;
            }
        } catch (CameraAccessException | RuntimeException e) {
            return null;
        }
        return aside != null ? aside : any;
    }

    /** Whether camera `id` faces the user, so its pictures turn the other way. */
    private static boolean facesFront(Context context, String id) {
        Integer facing = characteristic(context, id, CameraCharacteristics.LENS_FACING, null);
        return facing != null && facing == CameraCharacteristics.LENS_FACING_FRONT;
    }

    private static <T> T characteristic(Context context, String id, CameraCharacteristics.Key<T> key, T otherwise) {
        try {
            T value = context.getSystemService(CameraManager.class).getCameraCharacteristics(id).get(key);
            return value == null ? otherwise : value;
        } catch (CameraAccessException | RuntimeException e) {
            return otherwise;
        }
    }

    /** 1280 by 720 where the camera gives it, else the nearest 16:9 at least that wide, else its largest up to 1920. */
    static Size pickSize(Size[] sizes) {
        Size wide = null, any = null;
        for (Size s : sizes) {
            if (s.getWidth() == 1280 && s.getHeight() == 720) return s;
            if (s.getWidth() * 9 == s.getHeight() * 16 && s.getWidth() >= 1280
                    && (wide == null || s.getWidth() < wide.getWidth())) {
                wide = s;
            }
            if (s.getWidth() <= 1920
                    && (any == null || s.getWidth() * s.getHeight() > any.getWidth() * any.getHeight())) {
                any = s;
            }
        }
        if (wide != null) return wide;
        return any != null ? any : new Size(1280, 720);
    }

    /** A steady 30 fps where the camera offers it, else the range up to 30 that starts highest. */
    static Range<Integer> pickFps(Range<Integer>[] ranges) {
        Range<Integer> best = null;
        for (Range<Integer> r : ranges) {
            if (r.getUpper() != FPS) continue;
            if (best == null || r.getLower() > best.getLower()) best = r;
        }
        return best;
    }

    /**
     * The native rule of how the phone is held: `turned` once its sensor
     * says `degrees`, from the `turned` before.
     */
    private static native int quarter(int degrees, int turned);

    /** The lens cannot go on: DENIED. */
    private native void failed(long handle, int why);

    /** The phone turned between portrait and landscape: the share needs the other shape. */
    private native void reshape(long handle);
}
