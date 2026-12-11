package app.howl.video;

import android.content.Context;
import android.graphics.Matrix;
import android.graphics.SurfaceTexture;
import android.view.Surface;
import android.view.TextureView;

/**
 * The picture of a watched share, or of the preview of this device's own
 * share: each has a screen of its own. The decoder draws into this view's
 * surface, so no picture is copied. A TextureView, not a SurfaceView: it
 * moves and clips with the page that holds it, and the line over it shows.
 */
public final class Screen extends TextureView implements TextureView.SurfaceTextureListener {
    /** The native side's hold on this view's surface, 0 for none. */
    private long held;
    /** Which screen it shows, by the native side's number. */
    private final int screen;
    private int pictureWidth, pictureHeight;

    /** Clear until its surface shows a picture, so what is under it shows. */
    public Screen(Context context, int screen) {
        super(context);
        this.screen = screen;
        setAlpha(0);
        setSurfaceTextureListener(this);
    }

    /**
     * From any thread: shows pictures of this size, fit into the view, or
     * hides the last one when the size is 0. It hides by alpha, not by
     * visibility: a TextureView that does not draw gets no new surface
     * when the app comes back from the background.
     */
    public void show(int width, int height) {
        post(() -> {
            pictureWidth = width;
            pictureHeight = height;
            setAlpha(width > 0 ? 1 : 0);
            fit();
        });
    }

    /** The texture stretches the picture to the view: undo that, then fit it whole. */
    private void fit() {
        int w = getWidth(), h = getHeight();
        if (w == 0 || h == 0 || pictureWidth == 0 || pictureHeight == 0) return;
        float s = Math.min((float) w / pictureWidth, (float) h / pictureHeight);
        Matrix m = new Matrix();
        m.setScale(pictureWidth * s / w, pictureHeight * s / h, w / 2f, h / 2f);
        setTransform(m);
    }

    @Override
    protected void onSizeChanged(int w, int h, int oldw, int oldh) {
        super.onSizeChanged(w, h, oldw, oldh);
        fit();
    }

    @Override
    public void onSurfaceTextureAvailable(SurfaceTexture texture, int width, int height) {
        Surface surface = new Surface(texture);
        held = attach(screen, surface, texture);
        if (held == 0) surface.release();
    }

    @Override
    public void onSurfaceTextureSizeChanged(SurfaceTexture texture, int width, int height) {}

    /**
     * A decoder may still draw into the texture, so the native side
     * releases it, and its surface, once none does.
     */
    @Override
    public boolean onSurfaceTextureDestroyed(SurfaceTexture texture) {
        if (held == 0) return true;
        detach(held);
        held = 0;
        return false;
    }

    @Override
    public void onSurfaceTextureUpdated(SurfaceTexture texture) {}

    /**
     * The decoders of `screen` draw into `surface` from now on. Gives the
     * native side's hold on it, which then releases the surface and
     * `texture`; 0 when it takes neither.
     */
    private native long attach(int screen, Surface surface, SurfaceTexture texture);

    /** Gives back the hold on this view's surface, which is going. */
    private native void detach(long held);
}
