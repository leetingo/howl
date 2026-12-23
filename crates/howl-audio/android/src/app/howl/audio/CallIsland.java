package app.howl.audio;

import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

/**
 * The call's Xiaomi HyperOS 3 Super Island payload. The phone builds the
 * ordinary ongoing call notification and puts this JSON and the matching
 * pictures and actions in its extras. HyperOS draws the island only when the
 * app has the Super Island service; every other device keeps the ordinary
 * notification.
 *
 * The expanded island, lock screen and notification card use template 17
 * (new image-text + recognition graphic 1 + button component 4):
 * iconTextInfo + textButton. That gives the small state mic, the channel and
 * server, and two labelled pills - the iOS call card's arrangement. Template
 * 17 is OS3-only, which is why the caller attaches this only on protocol 3
 * and later. The big and small summary use summary template 2: the state
 * mic in the left area and the channel title in the right text area, with
 * no timer. That reads like the iOS compact island (mic left, channel
 * right).
 *
 * Background and title/server colours are left to HyperOS: without bgInfo
 * the lockscreen card takes the system's own frosted material, like the
 * other notifications on the same wallpaper; the expanded island uses the
 * system's dark material. Because those two materials differ, the two
 * lines use the system's automatic contrast colour instead of one fixed
 * dark/light value. The pills are light translucent glass so they read on
 * both materials. Voice calls do not need a running timer, so none is sent.
 */
final class CallIsland {
    static final String PARAM = "miui.focus.param";
    static final String ACTIONS = "miui.focus.actions";
    static final String PICS = "miui.focus.pics";

    static final String ACTION_MIC = "miui.focus.action_mic";
    static final String ACTION_LEAVE = "miui.focus.action_leave";
    static final String PIC_MIC = "miui.focus.pic_mic";
    static final String PIC_CARD_MIC = "miui.focus.pic_card_mic";
    static final String PIC_KEY_MIC = "miui.focus.pic_key_mic";
    static final String PIC_HANGUP = "miui.focus.pic_hangup";

    // Light glass pills: surface-window.light at 80% opacity for the neutral
    // pill and danger-soft.light at 80% for the leave pill. Their inks are
    // text-primary.light and danger.light, readable on either material even
    // if HyperOS treats the alpha as opaque. The capsule/small island use
    // dark-theme icons from CallIcons because they sit on a black ground.
    private static final String MUTE_BUTTON_COLOR = "#CCFFFFFF";
    private static final String MUTE_BUTTON_TEXT = "#14161A";   // text-primary.light
    private static final String LEAVE_BUTTON_COLOR = "#CCF8E9EA";
    private static final String LEAVE_BUTTON_TEXT = "#B42328";  // danger.light

    // Seconds. The island's default is one hour, but a call may run longer;
    // Xiaomi's admission rules allow a service to last up to twelve hours.
    private static final int ISLAND_TIMEOUT_SECONDS = 12 * 60 * 60;

    private CallIsland() {}

    /**
     * Builds the JSON for "miui.focus.param".
     *
     * @param heading the channel's name, or the call title before the room names it
     * @param server the server's name, possibly empty
     * @param micLabel the microphone button's label, or null for no button
     * @param leaveLabel the leave button's label, or null for no button
     */
    static String param(
            String heading, String server, String micLabel, String leaveLabel) {
        try {
            JSONObject pic = new JSONObject()
                    .put("type", 1)
                    .put("pic", PIC_MIC)
                    .put("picDark", PIC_MIC);

            JSONObject left = new JSONObject()
                    .put("type", 1)
                    .put("picInfo", pic);
            JSONObject island = new JSONObject()
                    .put("islandProperty", 2)
                    .put("islandTimeout", ISLAND_TIMEOUT_SECONDS)
                    .put("dismissIsland", false)
                    .put("bigIslandArea", new JSONObject()
                            .put("imageTextInfoLeft", left)
                            .put("textInfo", new JSONObject()
                                    .put("title", heading)
                                    .put("narrowFont", true)
                                    .put("showHighlightColor", false)))
                    .put("smallIslandArea", new JSONObject().put("picInfo", pic));

            JSONObject text = new JSONObject()
                    .put("animIconInfo", new JSONObject()
                            .put("type", 0)
                            .put("src", PIC_CARD_MIC)
                            .put("srcDark", PIC_CARD_MIC))
                    .put("title", heading);
            if (!server.isEmpty()) {
                text.put("content", server);
            }

            // Button component 4: text buttons with their own icon, label
            // and fill colour, replacing the icon-only action row.
            JSONArray buttons = new JSONArray();
            if (micLabel != null && !micLabel.isEmpty()) {
                buttons.put(button(
                        micLabel, PIC_KEY_MIC, MUTE_BUTTON_COLOR, MUTE_BUTTON_TEXT,
                        ACTION_MIC));
            }
            if (leaveLabel != null && !leaveLabel.isEmpty()) {
                buttons.put(button(
                        leaveLabel, PIC_HANGUP, LEAVE_BUTTON_COLOR, LEAVE_BUTTON_TEXT,
                        ACTION_LEAVE));
            }

            JSONObject param = new JSONObject()
                    .put("protocol", 1)
                    .put("business", "voip")
                    .put("updatable", true)
                    // Start in the summary and keep updates from opening the
                    // island by themselves, as a Live Activity updates quietly.
                    .put("islandFirstFloat", false)
                    .put("enableFloat", false)
                    // Without the Super Island grant, keep the ordinary call
                    // notification rather than hiding it.
                    .put("filterWhenNoPermission", false)
                    .put("reopen", "reopen")
                    .put("timeout", 720)
                    .put("ticker", heading)
                    .put("aodTitle", heading)
                    .put("aodPic", PIC_MIC)
                    .put("tickerPic", PIC_MIC)
                    .put("iconTextInfo", text)
                    .put("param_island", island);

            if (buttons.length() > 0) {
                param.put("textButton", buttons);
            }
            return new JSONObject().put("param_v2", param).toString();
        } catch (JSONException e) {
            // Every key and value put above is a string, number or boolean.
            throw new AssertionError(e);
        }
    }

    private static JSONObject button(
            String label, String icon, String background, String foreground,
            String action) throws JSONException {
        return new JSONObject()
                .put("type", 1)
                .put("actionTitle", label)
                .put("actionIcon", icon)
                .put("actionIconDark", icon)
                .put("actionBgColor", background)
                .put("actionBgColorDark", background)
                .put("actionTitleColor", foreground)
                .put("actionTitleColorDark", foreground)
                // Only the action reference: Xiaomi takes the icon, title and
                // PendingIntent from the Notification.Action in
                // miui.focus.actions. actionIntent must not be a key - it
                // belongs to the URI-based custom action path.
                .put("action", action);
    }
}
