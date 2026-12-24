package app.howl.video;

import android.graphics.SurfaceTexture;
import android.opengl.EGL14;
import android.opengl.EGLConfig;
import android.opengl.EGLContext;
import android.opengl.EGLDisplay;
import android.opengl.EGLExt;
import android.opengl.EGLSurface;
import android.opengl.GLES11Ext;
import android.opengl.GLES20;
import android.os.Handler;
import android.os.HandlerThread;
import android.view.Surface;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.nio.FloatBuffer;
import java.util.concurrent.CountDownLatch;

/**
 * Takes pictures in a surface of its own and draws each into an encoder's
 * surface on the GPU, turned and cropped as asked, so no picture reaches
 * the CPU, at most the share's frame rate: the screen and the camera give
 * pictures at their own. It keeps the last one, and draws it again when a
 * keyframe is asked for: a still screen gives no new picture, and an
 * encoder repeats an old one only a few times.
 */
public final class Relay {
    /** How far clockwise to turn each picture, as its producer wrote it: 0, 90, 180 or 270. */
    public interface Turn {
        int degrees();
    }

    private static final Turn UPRIGHT = () -> 0;
    private static final FloatBuffer QUAD = floats(-1, -1, 1, -1, -1, 1, 1, 1);
    private static final FloatBuffer UV = floats(0, 0, 1, 0, 0, 1, 1, 1);

    private final Surface output;
    private final int width, height, inWidth, inHeight, fps;
    private final Turn turn;
    private final HandlerThread thread = new HandlerThread("howl-relay");
    final Handler handler;

    // On the relay's thread.
    private SurfaceTexture texture;
    private Surface input;
    private boolean drawn;
    /** The last drawn picture's time, by the source's clock, and when it was drawn, by `nanoTime`. */
    private long last, lastAt;
    /** When the next picture is due, for `pace`; negative before the first. */
    private long due = -1;
    /** When the picture that came too early goes out, by the source's clock. */
    private long goes;
    /**
     * Draws that picture, which `texture` still holds. A newer one takes
     * its place; after a source's last one, such as of a screen that now
     * stands still, none comes.
     */
    private final Runnable owed = () -> paced(goes);
    private EGLDisplay egl = EGL14.EGL_NO_DISPLAY;
    private EGLContext gl = EGL14.EGL_NO_CONTEXT;
    private EGLSurface target = EGL14.EGL_NO_SURFACE;
    private int program, textureId;
    private final float[] st = new float[16];
    private final float[] mvp = new float[16];

    /**
     * A relay for the screen, recorded `inWidth` by `inHeight`, whose
     * pictures stand as they are, scaled to `width` by `height`, at most
     * `fps` a second.
     */
    public static Relay start(Surface output, int width, int height, int inWidth, int inHeight, int fps) {
        return start(output, width, height, inWidth, inHeight, fps, UPRIGHT);
    }

    /**
     * A relay of pictures `inWidth` by `inHeight` into `output`, `width` by
     * `height`, at most `fps` a second; null when GL fails. Returns once
     * its surface is ready.
     */
    static Relay start(Surface output, int width, int height, int inWidth, int inHeight, int fps,
            Turn turn) {
        Relay relay = new Relay(output, width, height, inWidth, inHeight, fps, turn);
        boolean[] ready = new boolean[1];
        CountDownLatch set = new CountDownLatch(1);
        relay.handler.post(() -> {
            try {
                relay.setUp();
                ready[0] = true;
            } catch (RuntimeException e) {
                relay.release();
            }
            set.countDown();
        });
        await(set);
        if (ready[0]) return relay;
        relay.thread.quitSafely();
        return null;
    }

    private Relay(Surface output, int width, int height, int inWidth, int inHeight, int fps, Turn turn) {
        this.output = output;
        this.width = width;
        this.height = height;
        this.inWidth = inWidth;
        this.inHeight = inHeight;
        this.fps = fps;
        this.turn = turn;
        thread.start();
        handler = new Handler(thread.getLooper());
    }

    /** Where the pictures go in. */
    public Surface input() {
        return input;
    }

    /** From any thread: draws the last picture again, as a keyframe's. */
    public void redraw() {
        // Its time goes on by the source's clock: a camera's pictures carry
        // the time their exposure began, so by `nanoTime` the next ones
        // would come before it.
        handler.post(() -> {
            if (drawn) draw(last + System.nanoTime() - lastAt);
        });
    }

    /** Draws nothing more; returns once nothing draws into `output`. */
    public void close() {
        CountDownLatch done = new CountDownLatch(1);
        handler.post(() -> {
            release();
            done.countDown();
        });
        await(done);
        thread.quitSafely();
    }

    private static void await(CountDownLatch latch) {
        try {
            latch.await();
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
        }
    }

    private void setUp() {
        egl = EGL14.eglGetDisplay(EGL14.EGL_DEFAULT_DISPLAY);
        int[] version = new int[2];
        if (!EGL14.eglInitialize(egl, version, 0, version, 1)) throw new IllegalStateException("egl");
        int[] attributes = {
            EGL14.EGL_RED_SIZE, 8, EGL14.EGL_GREEN_SIZE, 8, EGL14.EGL_BLUE_SIZE, 8,
            EGL14.EGL_RENDERABLE_TYPE, EGL14.EGL_OPENGL_ES2_BIT,
            // EGL_RECORDABLE_ANDROID: an encoder's surface takes it.
            0x3142, 1,
            EGL14.EGL_NONE
        };
        EGLConfig[] configs = new EGLConfig[1];
        int[] count = new int[1];
        if (!EGL14.eglChooseConfig(egl, attributes, 0, configs, 0, 1, count, 0) || count[0] == 0) {
            throw new IllegalStateException("egl config");
        }
        gl = EGL14.eglCreateContext(egl, configs[0], EGL14.EGL_NO_CONTEXT,
                new int[] {EGL14.EGL_CONTEXT_CLIENT_VERSION, 2, EGL14.EGL_NONE}, 0);
        if (gl == EGL14.EGL_NO_CONTEXT) throw new IllegalStateException("egl context");
        target = EGL14.eglCreateWindowSurface(egl, configs[0], output, new int[] {EGL14.EGL_NONE}, 0);
        if (target == EGL14.EGL_NO_SURFACE) throw new IllegalStateException("egl surface");
        EGL14.eglMakeCurrent(egl, target, target, gl);
        program = link(
                "uniform mat4 mvp; uniform mat4 st; attribute vec4 at; attribute vec4 uv; varying vec2 t;"
                        + "void main() { gl_Position = mvp * at; t = (st * uv).xy; }",
                "#extension GL_OES_EGL_image_external : require\n"
                        + "precision mediump float; uniform samplerExternalOES pic; varying vec2 t;"
                        + "void main() { gl_FragColor = texture2D(pic, t); }");
        int[] ids = new int[1];
        GLES20.glGenTextures(1, ids, 0);
        textureId = ids[0];
        int oes = GLES11Ext.GL_TEXTURE_EXTERNAL_OES;
        GLES20.glBindTexture(oes, textureId);
        GLES20.glTexParameteri(oes, GLES20.GL_TEXTURE_MIN_FILTER, GLES20.GL_LINEAR);
        GLES20.glTexParameteri(oes, GLES20.GL_TEXTURE_MAG_FILTER, GLES20.GL_LINEAR);
        GLES20.glTexParameteri(oes, GLES20.GL_TEXTURE_WRAP_S, GLES20.GL_CLAMP_TO_EDGE);
        GLES20.glTexParameteri(oes, GLES20.GL_TEXTURE_WRAP_T, GLES20.GL_CLAMP_TO_EDGE);
        texture = new SurfaceTexture(textureId);
        texture.setDefaultBufferSize(inWidth, inHeight);
        texture.setOnFrameAvailableListener(t -> fresh(), handler);
        input = new Surface(texture);
    }

    private void release() {
        if (texture != null) texture.release();
        texture = null;
        if (input != null) input.release();
        input = null;
        drawn = false;
        if (egl != EGL14.EGL_NO_DISPLAY) {
            EGL14.eglMakeCurrent(egl, EGL14.EGL_NO_SURFACE, EGL14.EGL_NO_SURFACE, EGL14.EGL_NO_CONTEXT);
            if (target != EGL14.EGL_NO_SURFACE) EGL14.eglDestroySurface(egl, target);
            if (gl != EGL14.EGL_NO_CONTEXT) EGL14.eglDestroyContext(egl, gl);
            EGL14.eglReleaseThread();
            EGL14.eglTerminate(egl);
        }
        egl = EGL14.EGL_NO_DISPLAY;
        gl = EGL14.EGL_NO_CONTEXT;
        target = EGL14.EGL_NO_SURFACE;
    }

    private void fresh() {
        if (texture == null) return;
        texture.updateTexImage();
        texture.getTransformMatrix(st);
        drawn = true;
        paced(texture.getTimestamp());
    }

    /** Draws the picture that `texture` holds, from `time`, now or once its wait is over. */
    private void paced(long time) {
        long next = pace(fps, due, time);
        handler.removeCallbacks(owed);
        if (next < 0) {
            goes = time - next;
            handler.postDelayed(owed, -next / 1_000_000);
            return;
        }
        due = next;
        draw(time);
    }

    private void draw(long time) {
        if (texture == null) return;
        // The encoder counts in microseconds, and drops a picture whose
        // time does not pass the one before.
        time = Math.max(time, last + 1_000);
        place(st, inWidth, inHeight, width, height, turn.degrees(), mvp);
        GLES20.glViewport(0, 0, width, height);
        GLES20.glClearColor(0, 0, 0, 1);
        GLES20.glClear(GLES20.GL_COLOR_BUFFER_BIT);
        GLES20.glUseProgram(program);
        GLES20.glUniformMatrix4fv(GLES20.glGetUniformLocation(program, "mvp"), 1, false, mvp, 0);
        GLES20.glUniformMatrix4fv(GLES20.glGetUniformLocation(program, "st"), 1, false, st, 0);
        int at = GLES20.glGetAttribLocation(program, "at");
        int uv = GLES20.glGetAttribLocation(program, "uv");
        GLES20.glEnableVertexAttribArray(at);
        GLES20.glVertexAttribPointer(at, 2, GLES20.GL_FLOAT, false, 0, QUAD);
        GLES20.glEnableVertexAttribArray(uv);
        GLES20.glVertexAttribPointer(uv, 2, GLES20.GL_FLOAT, false, 0, UV);
        GLES20.glActiveTexture(GLES20.GL_TEXTURE0);
        GLES20.glBindTexture(GLES11Ext.GL_TEXTURE_EXTERNAL_OES, textureId);
        GLES20.glDrawArrays(GLES20.GL_TRIANGLE_STRIP, 0, 4);
        EGLExt.eglPresentationTimeANDROID(egl, target, time);
        EGL14.eglSwapBuffers(egl, target);
        last = time;
        lastAt = System.nanoTime();
    }

    /**
     * The native pacer, which every platform's share keeps to: when the
     * picture after the one from `time` is due, or, when this one comes too
     * early, how long it waits for a newer one, as a negative number.
     */
    private static native long pace(int fps, long due, long time);

    /**
     * The native placement into `mvp`, for the relay's quad: the buffer
     * `st` samples, `inWidth` by `inHeight`, as its producer wrote it,
     * turned `degrees` clockwise, scaled to cover the `width` by `height`
     * output and cropped to it.
     */
    private static native void place(float[] st, int inWidth, int inHeight, int width, int height, int degrees,
            float[] mvp);

    private static int link(String vertex, String fragment) {
        int program = GLES20.glCreateProgram();
        GLES20.glAttachShader(program, shader(GLES20.GL_VERTEX_SHADER, vertex));
        GLES20.glAttachShader(program, shader(GLES20.GL_FRAGMENT_SHADER, fragment));
        GLES20.glLinkProgram(program);
        return program;
    }

    private static int shader(int type, String source) {
        int shader = GLES20.glCreateShader(type);
        GLES20.glShaderSource(shader, source);
        GLES20.glCompileShader(shader);
        return shader;
    }

    private static FloatBuffer floats(float... values) {
        FloatBuffer buffer = ByteBuffer.allocateDirect(values.length * 4)
                .order(ByteOrder.nativeOrder())
                .asFloatBuffer();
        buffer.put(values).position(0);
        return buffer;
    }
}
