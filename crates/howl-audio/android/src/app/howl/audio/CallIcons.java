package app.howl.audio;

import android.graphics.Bitmap;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.Paint;
import android.graphics.Path;
import android.graphics.PorterDuff;
import android.graphics.PorterDuffXfermode;
import android.graphics.RectF;
import android.graphics.drawable.Icon;

/**
 * The island's pictures, drawn here instead of using the platform's legacy
 * notification drawables. The capsule and small island sit on HyperOS's
 * dark ground and use the dark-theme tokens; the card is drawn by HyperOS
 * with its own material (dark when expanded, frosted over the wallpaper on
 * the lock screen), so its state symbol is white and the light pills use
 * the light-theme ink tokens.
 *
 * The microphone and hang-up geometry follows crates/howl-ui/icons
 * (Lucide-derived; see that directory's LICENSE). Each icon is a 256 px
 * bitmap on transparent ground, so it scales cleanly to the island slots.
 */
final class CallIcons {
    private static final int SIZE = 256;
    private static final float UNIT = SIZE / 24f;

    // tokens.json, dark theme: the capsule and small island.
    private static final int ACCENT = Color.rgb(61, 220, 151);        // accent.dark
    private static final int DANGER = Color.rgb(255, 112, 116);       // danger.dark

    // tokens.json, light theme: the light pills and their ink.
    private static final int LIGHT_DANGER = Color.rgb(180, 35, 40);      // danger.light
    private static final int LIGHT_TEXT_PRIMARY = Color.rgb(20, 22, 26); // text-primary.light
    private static final int CARD_INK = Color.rgb(255, 255, 255);        // text-on-accent

    private static final Icon[] STATE_MIC = new Icon[2];
    private static final Icon[] CARD_STATE_MIC = new Icon[2];
    private static final Icon[] KEY_MIC = new Icon[2];
    private static Icon hangup;

    private CallIcons() {}

    /**
     * The call-state symbol: green when the microphone is open, coral when
     * muted. Used at the left of the cards and in the capsule.
     */
    static synchronized Icon stateMic(boolean muted) {
        int state = muted ? 1 : 0;
        Icon icon = STATE_MIC[state];
        if (icon == null) {
            STATE_MIC[state] = icon = Icon.createWithBitmap(
                    drawMic(muted, muted ? DANGER : ACCENT));
        }
        return icon;
    }

    /**
     * The card's state symbol: white, readable both on HyperOS's dark
     * expanded material and on the translucent lockscreen material; the
     * slash still carries the muted state.
     */
    static synchronized Icon cardStateMic(boolean muted) {
        int state = muted ? 1 : 0;
        Icon icon = CARD_STATE_MIC[state];
        if (icon == null) {
            CARD_STATE_MIC[state] = icon = Icon.createWithBitmap(drawMic(muted, CARD_INK));
        }
        return icon;
    }

    /**
     * The microphone key's symbol, following the iOS keys: the call-state
     * accent is on the left, while this key uses primary ink when open and
     * danger when muted.
     */
    static synchronized Icon keyMic(boolean muted) {
        int state = muted ? 1 : 0;
        Icon icon = KEY_MIC[state];
        if (icon == null) {
            KEY_MIC[state] = icon = Icon.createWithBitmap(
                    drawMic(false, muted ? LIGHT_DANGER : LIGHT_TEXT_PRIMARY));
        }
        return icon;
    }

    /** The Lucide hang-up handset in the light-theme danger colour. */
    static synchronized Icon hangup() {
        Icon icon = hangup;
        if (icon == null) {
            hangup = icon = Icon.createWithBitmap(drawHangup(LIGHT_DANGER));
        }
        return icon;
    }

    private static Paint fill(int color) {
        Paint p = new Paint(Paint.ANTI_ALIAS_FLAG);
        p.setColor(color);
        p.setStyle(Paint.Style.FILL);
        return p;
    }

    private static Paint stroke(int color, float width) {
        Paint p = fill(color);
        p.setStyle(Paint.Style.STROKE);
        p.setStrokeWidth(width);
        p.setStrokeCap(Paint.Cap.ROUND);
        p.setStrokeJoin(Paint.Join.ROUND);
        return p;
    }

    private static Bitmap blank() {
        return Bitmap.createBitmap(SIZE, SIZE, Bitmap.Config.ARGB_8888);
    }

    /**
     * mic-fill from crates/howl-ui/icons: a filled capsule, a round cradle
     * and a stem. When muted the same glyph gets a transparent gap crossed
     * by a narrower solid slash, so the slash reads on every background.
     */
    private static Bitmap drawMic(boolean muted, int color) {
        Bitmap bitmap = blank();
        Canvas canvas = new Canvas(bitmap);
        canvas.drawRoundRect(
                new RectF(9 * UNIT, 2 * UNIT, 15 * UNIT, 14 * UNIT),
                3 * UNIT, 3 * UNIT, fill(color));
        Paint line = stroke(color, 2 * UNIT);
        canvas.drawArc(
                new RectF(5 * UNIT, 5 * UNIT, 19 * UNIT, 19 * UNIT),
                0, 180, false, line);
        canvas.drawLine(19 * UNIT, 10 * UNIT, 19 * UNIT, 12 * UNIT, line);
        canvas.drawLine(5 * UNIT, 10 * UNIT, 5 * UNIT, 12 * UNIT, line);
        canvas.drawLine(12 * UNIT, 19 * UNIT, 12 * UNIT, 22 * UNIT, line);
        if (muted) {
            float x1 = 4.6f * UNIT, y1 = 3.5f * UNIT;
            float x2 = 19.4f * UNIT, y2 = 20.3f * UNIT;
            Paint cut = stroke(Color.TRANSPARENT, 2.8f * UNIT);
            cut.setXfermode(new PorterDuffXfermode(PorterDuff.Mode.CLEAR));
            canvas.drawLine(x1, y1, x2, y2, cut);
            canvas.drawLine(x1, y1, x2, y2, stroke(color, 1.15f * UNIT));
        }
        return bitmap;
    }

    /** hang-up from crates/howl-ui/icons, scaled to the full 256 px canvas. */
    private static Bitmap drawHangup(int color) {
        Bitmap bitmap = blank();
        Canvas canvas = new Canvas(bitmap);
        canvas.translate(0, -36);
        Path path = new Path();
        path.moveTo(32.00f, 160.00f);
        path.cubicTo(85.33f, 109.87f, 170.67f, 109.87f, 224.00f, 160.00f);
        path.lineTo(206.93f, 187.73f);
        path.cubicTo(204.15f, 192.54f, 198.07f, 194.41f, 193.07f, 192.00f);
        path.lineTo(161.07f, 178.13f);
        path.cubicTo(156.88f, 176.32f, 154.29f, 172.02f, 154.67f, 167.47f);
        path.lineTo(154.67f, 144.00f);
        path.cubicTo(137.09f, 140.26f, 118.91f, 140.26f, 101.33f, 144.00f);
        path.lineTo(101.33f, 167.47f);
        path.cubicTo(101.71f, 172.02f, 99.12f, 176.32f, 94.93f, 178.13f);
        path.lineTo(62.93f, 192.00f);
        path.cubicTo(57.93f, 194.41f, 51.85f, 192.54f, 49.07f, 187.73f);
        path.lineTo(32.00f, 160.00f);
        path.close();
        canvas.drawPath(path, stroke(color, 2 * UNIT));
        return bitmap;
    }
}
