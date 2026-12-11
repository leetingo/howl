package app.howl.video;

import android.media.AudioAttributes;
import android.media.AudioFormat;
import android.media.AudioPlaybackCaptureConfiguration;
import android.media.AudioRecord;
import android.media.projection.MediaProjection;
import android.os.Build;
import android.os.Process;

/**
 * The sound the phone plays while its screen records, as Android lets the
 * app that records the screen hear it from Android 10 on: what other apps
 * play as media, as a game or of no kind, but none that an app keeps to
 * itself. This app's own sound, the call's voices among it, stays out.
 */
public final class Playback {
    private static final int RATE = 48000;
    /** 10 ms of stereo. */
    private static final int CHUNK = RATE / 100 * 2;

    private final AudioRecord record;
    private final Thread thread;
    private volatile boolean running = true;

    private Playback(AudioRecord record, long ear) {
        this.record = record;
        thread = new Thread(() -> {
            float[] pcm = new float[CHUNK];
            while (running) {
                int n = record.read(pcm, 0, CHUNK, AudioRecord.READ_BLOCKING);
                if (n < 0) break;
                if (n > 0) heard(ear, pcm, n);
            }
        }, "howl-playback");
    }

    public static boolean supported() {
        return Build.VERSION.SDK_INT >= 29;
    }

    /**
     * From any thread: hears what the phone plays while the screen
     * records, 48 kHz stereo float, and gives it to `ear` on a thread of
     * its own. Null where it cannot: before Android 10, with no recording,
     * or without RECORD_AUDIO.
     */
    public static Playback start(long ear) {
        if (!supported()) return null;
        MediaProjection projection = Projection.current();
        if (projection == null) return null;
        AudioRecord record = null;
        try {
            AudioPlaybackCaptureConfiguration config =
                    new AudioPlaybackCaptureConfiguration.Builder(projection)
                            .addMatchingUsage(AudioAttributes.USAGE_MEDIA)
                            .addMatchingUsage(AudioAttributes.USAGE_GAME)
                            .addMatchingUsage(AudioAttributes.USAGE_UNKNOWN)
                            .excludeUid(Process.myUid())
                            .build();
            AudioFormat format = new AudioFormat.Builder()
                    .setEncoding(AudioFormat.ENCODING_PCM_FLOAT)
                    .setSampleRate(RATE)
                    .setChannelMask(AudioFormat.CHANNEL_IN_STEREO)
                    .build();
            int least = AudioRecord.getMinBufferSize(
                    RATE, AudioFormat.CHANNEL_IN_STEREO, AudioFormat.ENCODING_PCM_FLOAT);
            record = new AudioRecord.Builder()
                    .setAudioFormat(format)
                    .setBufferSizeInBytes(Math.max(least, CHUNK * 4 * 4))
                    .setAudioPlaybackCaptureConfig(config)
                    .build();
            if (record.getState() != AudioRecord.STATE_INITIALIZED) {
                record.release();
                return null;
            }
            record.startRecording();
            if (record.getRecordingState() != AudioRecord.RECORDSTATE_RECORDING) {
                record.release();
                return null;
            }
            Playback playback = new Playback(record, ear);
            playback.thread.start();
            return playback;
        } catch (RuntimeException e) {
            if (record != null) record.release();
            return null;
        }
    }

    /** From any thread: stops, and returns once `ear` gets nothing more. */
    public void stop() {
        running = false;
        try {
            // Ends a read that waits.
            record.stop();
        } catch (IllegalStateException e) {
            // It stopped already.
        }
        boolean interrupted = false;
        while (true) {
            try {
                thread.join();
                break;
            } catch (InterruptedException e) {
                interrupted = true;
            }
        }
        record.release();
        if (interrupted) Thread.currentThread().interrupt();
    }

    /** `count` samples of `pcm`, left and right interleaved. */
    private static native void heard(long ear, float[] pcm, int count);
}
