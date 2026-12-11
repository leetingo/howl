package app.howl.audio;

import android.content.Context;
import android.media.AudioAttributes;
import android.media.AudioFocusRequest;
import android.media.AudioManager;
import android.os.Handler;
import android.os.Looper;

/**
 * Requests and tracks Android voice-communication audio focus for howl-audio.
 * Notifies native code on loss/gain via a registered JNI callback.
 */
public final class CallAudio implements AudioManager.OnAudioFocusChangeListener {
    private static final Object LOCK = new Object();
    private static final CallAudio LISTENER = new CallAudio();

    private static AudioFocusRequest request;
    private static boolean requested = false;
    private static volatile boolean lost = false;

    private CallAudio() {}

    /** Registered by howl-audio via JNI RegisterNatives. */
    private static native void nativeFocusChanged(boolean lost);

    /**
     * Requests audio focus for voice communication. Returns AudioManager's
     * AUDIOFOCUS_REQUEST_GRANTED (1), AUDIOFOCUS_REQUEST_DELAYED (2), or
     * AUDIOFOCUS_REQUEST_FAILED (0).
     */
    public static int requestFocus(Context context) {
        if (context == null) {
            return AudioManager.AUDIOFOCUS_REQUEST_GRANTED;
        }
        AudioManager am = context.getSystemService(AudioManager.class);
        if (am == null) {
            return AudioManager.AUDIOFOCUS_REQUEST_GRANTED;
        }
        synchronized (LOCK) {
            if (requested) {
                return lost
                        ? AudioManager.AUDIOFOCUS_REQUEST_DELAYED
                        : AudioManager.AUDIOFOCUS_REQUEST_GRANTED;
            }
            AudioAttributes attrs = new AudioAttributes.Builder()
                    .setUsage(AudioAttributes.USAGE_VOICE_COMMUNICATION)
                    .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH)
                    .build();
            AudioFocusRequest req = new AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
                    .setAudioAttributes(attrs)
                    .setAcceptsDelayedFocusGain(true)
                    .setOnAudioFocusChangeListener(LISTENER, new Handler(Looper.getMainLooper()))
                    .build();
            int result = am.requestAudioFocus(req);
            if (result == AudioManager.AUDIOFOCUS_REQUEST_GRANTED) {
                request = req;
                requested = true;
                lost = false;
            } else if (result == AudioManager.AUDIOFOCUS_REQUEST_DELAYED) {
                request = req;
                requested = true;
                lost = true;
            } else {
                request = null;
                requested = false;
                lost = true;
            }
            return result;
        }
    }

    /** Abandons the current audio focus request, if any. */
    public static void abandonFocus(Context context) {
        AudioFocusRequest toAbandon;
        synchronized (LOCK) {
            toAbandon = request;
            request = null;
            requested = false;
            lost = false;
        }
        if (toAbandon != null && context != null) {
            AudioManager am = context.getSystemService(AudioManager.class);
            if (am != null) {
                am.abandonAudioFocusRequest(toAbandon);
            }
        }
    }

    @Override
    public void onAudioFocusChange(int focusChange) {
        boolean next;
        switch (focusChange) {
            case AudioManager.AUDIOFOCUS_GAIN:
                next = false;
                break;
            case AudioManager.AUDIOFOCUS_LOSS:
            case AudioManager.AUDIOFOCUS_LOSS_TRANSIENT:
                next = true;
                break;
            default:
                // AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK and unknown values do not
                // interrupt the call.
                return;
        }
        synchronized (LOCK) {
            if (!requested) {
                return;
            }
            lost = next;
        }
        try {
            nativeFocusChanged(next);
        } catch (UnsatisfiedLinkError ignored) {
        }
    }
}
