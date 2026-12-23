package app.howl.audio;

import android.content.Context;
import android.media.AudioAttributes;
import android.media.AudioFocusRequest;
import android.media.AudioManager;
import android.os.Handler;
import android.os.Looper;

/**
 * Asks Android for voice-communication audio focus and hands each change of
 * it to howl-audio, which decides what the change means for the call.
 */
public final class CallAudio implements AudioManager.OnAudioFocusChangeListener {
    private static final CallAudio LISTENER = new CallAudio();

    // The request to give back.
    private static AudioFocusRequest request;

    private CallAudio() {}

    /** Registered by howl-audio via JNI RegisterNatives. */
    private static native void nativeFocusChanged(int change);

    /**
     * Requests audio focus for voice communication. Returns AudioManager's
     * AUDIOFOCUS_REQUEST_GRANTED (1), AUDIOFOCUS_REQUEST_DELAYED (2), or
     * AUDIOFOCUS_REQUEST_FAILED (0).
     */
    public static synchronized int requestFocus(Context context) {
        AudioManager am = context.getSystemService(AudioManager.class);
        if (am == null) {
            return AudioManager.AUDIOFOCUS_REQUEST_GRANTED;
        }
        AudioAttributes attrs = new AudioAttributes.Builder()
                .setUsage(AudioAttributes.USAGE_VOICE_COMMUNICATION)
                .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH)
                .build();
        request = new AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
                .setAudioAttributes(attrs)
                .setAcceptsDelayedFocusGain(true)
                .setOnAudioFocusChangeListener(LISTENER, new Handler(Looper.getMainLooper()))
                .build();
        return am.requestAudioFocus(request);
    }

    /** Abandons the current audio focus request, if any. */
    public static synchronized void abandonFocus(Context context) {
        AudioManager am = context.getSystemService(AudioManager.class);
        if (am != null && request != null) {
            am.abandonAudioFocusRequest(request);
        }
        request = null;
    }

    /** Whether the phone rings or is in a phone call. */
    public static boolean inPhoneCall(Context context) {
        AudioManager am = context.getSystemService(AudioManager.class);
        int mode = am == null ? AudioManager.MODE_NORMAL : am.getMode();
        return mode == AudioManager.MODE_RINGTONE || mode == AudioManager.MODE_IN_CALL;
    }

    @Override
    public void onAudioFocusChange(int focusChange) {
        try {
            nativeFocusChanged(focusChange);
        } catch (UnsatisfiedLinkError ignored) {
        }
    }
}
