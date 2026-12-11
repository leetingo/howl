package app.howl.audio;

import android.content.Context;
import android.media.AudioDeviceInfo;
import android.media.AudioManager;
import android.os.Build;
import java.util.Arrays;
import java.util.List;

/**
 * Lists the devices a call can use and routes calls to one, for howl-audio,
 * which reads the list and names the devices.
 */
public final class CallRoute {
    private CallRoute() {}

    /**
     * "c" when the outputs are the communication devices (Android 12+), else
     * "e"; then a line per device: "o" or "i", id, type, "1" if calls use it
     * now, address, and product name, split by tabs. A product name that is
     * the phone's model is left empty.
     */
    public static String list(Context context) {
        AudioManager am = context.getSystemService(AudioManager.class);
        boolean communication = Build.VERSION.SDK_INT >= 31;
        StringBuilder out = new StringBuilder(communication ? "c" : "e");
        if (am == null) {
            return out.toString();
        }
        int current = -1;
        List<AudioDeviceInfo> outputs;
        if (communication) {
            AudioDeviceInfo used = am.getCommunicationDevice();
            current = used == null ? -1 : used.getId();
            outputs = am.getAvailableCommunicationDevices();
        } else {
            outputs = Arrays.asList(am.getDevices(AudioManager.GET_DEVICES_OUTPUTS));
        }
        for (AudioDeviceInfo device : outputs) {
            append(out, "o", device, device.getId() == current);
        }
        for (AudioDeviceInfo device : am.getDevices(AudioManager.GET_DEVICES_INPUTS)) {
            append(out, "i", device, false);
        }
        return out.toString();
    }

    private static void append(StringBuilder out, String direction, AudioDeviceInfo device,
            boolean current) {
        String address = Build.VERSION.SDK_INT >= 28 ? device.getAddress() : "";
        CharSequence product = device.getProductName();
        String name = product == null ? "" : product.toString();
        if (name.equals(Build.MODEL)) {
            name = "";
        }
        out.append('\n').append(direction)
                .append('\t').append(device.getId())
                .append('\t').append(device.getType())
                .append('\t').append(current ? '1' : '0')
                .append('\t').append(clean(address))
                .append('\t').append(clean(name));
    }

    private static String clean(String text) {
        return text == null ? "" : text.replace('\t', ' ').replace('\n', ' ');
    }

    /**
     * Routes calls to the communication device with this id, or to the
     * system's pick when the id is negative. Does nothing below Android 12.
     * A device that fails to connect shows in the streams the call opens.
     */
    public static void route(Context context, int id) {
        if (Build.VERSION.SDK_INT < 31) {
            return;
        }
        AudioManager am = context.getSystemService(AudioManager.class);
        if (am == null) {
            return;
        }
        if (id < 0) {
            am.clearCommunicationDevice();
            return;
        }
        for (AudioDeviceInfo device : am.getAvailableCommunicationDevices()) {
            if (device.getId() == id) {
                am.setCommunicationDevice(device);
                return;
            }
        }
    }
}
