package app.howl.video;

import android.app.Activity;
import android.content.Context;
import android.content.Intent;
import android.media.projection.MediaProjectionManager;
import android.os.Bundle;

/**
 * Asks the user to let Howl record the screen, once per share: Android
 * gives the answer only to an activity, and the app's own activity is
 * NSH's. It shows nothing of its own and ends with the answer.
 */
public final class Consent extends Activity {
    private boolean answered;

    /** From any thread: shows the system's question over the app. */
    public static void ask(Context context) {
        Intent intent = new Intent(context, Consent.class);
        intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_ACTIVITY_NO_ANIMATION);
        context.startActivity(intent);
    }

    @Override
    protected void onCreate(Bundle saved) {
        super.onCreate(saved);
        // A configuration change makes the activity again while the
        // question still shows; it answers the first one.
        if (saved != null) return;
        MediaProjectionManager manager = getSystemService(MediaProjectionManager.class);
        try {
            startActivityForResult(manager.createScreenCaptureIntent(), 1);
        } catch (RuntimeException e) {
            answer(RESULT_CANCELED, null);
            finish();
        }
    }

    @Override
    protected void onActivityResult(int request, int code, Intent data) {
        answer(code, data);
        finish();
        overridePendingTransition(0, 0);
    }

    @Override
    protected void onDestroy() {
        // The user may leave by other ways than the question's buttons.
        if (isFinishing()) answer(RESULT_CANCELED, null);
        super.onDestroy();
    }

    private void answer(int code, Intent data) {
        if (answered) return;
        answered = true;
        consented(code, data);
    }

    /** What the user answered: RESULT_OK with the grant, else no grant. */
    private static native void consented(int code, Intent data);
}
