//! Every word the apps show, in Chinese and in English, so each platform
//! says the same thing and the apps hold no copy. A word is a `Word`: a
//! view given one shows it in the language shown now (`language`) and
//! follows a change. A formatter reads the language as it runs, so one
//! called in a view, an effect or a `computed` follows it too. Words that
//! depend on the core's state live with their rule in `scene`.

use howl_client::DEFAULT_PORT;

use crate::language::{Lang, Language, Word, shown};

/// The words in both languages: `NAME: "中文", "English";`, each a
/// `Word`. Comments and docs stay with their word.
macro_rules! words {
    ($($(#[$doc:meta])* $name:ident: $zh:literal, $en:literal;)*) => {
        $($(#[$doc])* pub const $name: Word = Word::new($zh, $en);)*

        /// Every word, by name: what the tests read in both languages.
        #[cfg(test)]
        pub(crate) const ALL: &[(&str, Word)] = &[$((stringify!($name), $name)),*];
    };
}

// The same in every language.
pub const APP_NAME: &str = "Howl";
/// A number the stats have not measured yet.
pub const NOT_KNOWN: &str = "—";
/// The units of the network panel's numbers.
pub const MS: &str = "ms";
pub const PERCENT: &str = "%";
/// The language choices name themselves, in their own language.
pub const CHINESE: &str = "中文";
pub const ENGLISH: &str = "English";

words! {
    // The voice controls: what pressing does, so a screen reader says it.
    MUTE: "闭麦", "Mute";
    UNMUTE: "取消闭麦", "Unmute";
    SOUND_OFF: "关闭声音", "Deafen";
    SOUND_ON: "打开声音", "Undeafen";
    // A person's state, as a screen reader says it after their name.
    SPEAKING: "正在说话", "Speaking";
    MIC_OFF: "已闭麦", "Muted";
    SOUND_IS_OFF: "已关闭声音", "Deafened";
    /// An admin muted them for everyone; only an admin lifts it.
    SILENCED: "已被管理员禁麦", "Muted by an admin";
    JOIN: "加入", "Join";
    LEAVE: "离开", "Leave";

    CHANNELS: "频道", "Channels";

    ADD_SERVER: "添加服务器", "Add server";
    /// The phone's rail of saved servers.
    SERVERS: "服务器", "Servers";
    /// The chat panel or page and the key that shows it.
    CHAT: "聊天", "Chat";
    SHOW_CHAT: "显示聊天", "Show chat";
    HIDE_CHAT: "隐藏聊天", "Hide chat";
    /// The call bar: its keys and audio settings.
    CALL: "通话", "Call";
    /// The call bar's audio key or handle: noise suppression, echo
    /// cancellation and the devices.
    AUDIO_SETTINGS: "音频设置", "Audio settings";
    /// Opens the settings window on 语音.
    VOICE_SETTINGS: "语音设置…", "Voice settings…";
    SEND_IMAGE: "发送图片", "Send image";
    /// The menu under the server's name.
    SERVER_MENU: "服务器菜单", "Server menu";
    /// Puts the shown server's invite link on the clipboard.
    COPY_INVITE: "复制邀请链接", "Copy invite link";
    COPY_ADMIN_INVITE: "复制管理员邀请链接", "Copy admin invite link";
    INVITE_COPIED: "已复制邀请链接", "Invite link copied";
    /// Opens the list of invite links still open, which a member revokes.
    OPEN_INVITES: "邀请链接…", "Invite links…";
    INVITE_LINKS: "邀请链接", "Invite links";
    NO_INVITES: "没有有效的邀请链接", "No open invite links";
    MEMBER_INVITE: "成员邀请", "Member invite";
    ADMIN_INVITE: "管理员邀请", "Admin invite";
    /// Who made an invite that the server's operator asked for.
    MADE_BY_SERVER: "服务器", "Server";
    NEVER_EXPIRES: "永不过期", "Never expires";
    REVOKE: "撤销", "Revoke";
    SERVER_SETTINGS: "服务器设置…", "Server settings…";
    SERVER_SETTINGS_TITLE: "服务器设置", "Server settings";
    SERVER_NAME: "服务器名称", "Server name";
    /// The server settings page of the server's name, icon and relay.
    OVERVIEW: "概览", "Overview";
    OFFLINE: "离线", "Offline";
    ADMIN: "管理员", "Admin";
    GRANT_ADMIN: "设为管理员", "Make admin";
    REVOKE_ADMIN: "取消管理员", "Remove admin";
    REMOVE_MEMBER: "移出服务器", "Remove from server";
    /// Mutes the person for everyone, until an admin lifts it.
    SILENCE: "禁麦", "Mute for everyone";
    UNSILENCE: "解除禁麦", "Unmute for everyone";
    /// Ends their call; they stay a member and may join again.
    KICK: "移出通话", "Remove from call";
    CANCEL: "取消", "Cancel";
    CONFIRM_REMOVE_DESC: "对方仍可凭有效的邀请链接再次加入。如需阻止，请使用封禁。",
        "They can join again with a valid invite link. To keep them out, ban them.";
    /// The removal's line on a server anyone with the address joins.
    CONFIRM_REMOVE_OPEN_DESC: "此服务器允许凭地址加入，移出后对方仍可凭服务器地址再次加入。",
        "This server allows joining by address. They can join again with the server address.";
    /// Forgets a saved server on this device.
    REMOVE_SERVER: "移除服务器", "Remove server";
    CONFIRM_REMOVE_SERVER_DESC: "此设备将不再保存它。再次加入需要邀请链接或服务器地址。",
        "This device will no longer keep it. To join again, you need an invite link or the server address.";
    SETTINGS: "设置", "Settings";
    ONLINE: "在线", "Online";
    // What a person tells others of whether to reach them. 暂离, not 离开,
    // which leaves a call.
    AWAY: "暂离", "Away";
    BUSY: "请勿打扰", "Do not disturb";
    /// What 请勿打扰 does on this device.
    BUSY_NOTE: "不显示消息通知", "No message notifications";
    /// The availability's row and page.
    STATUS: "状态", "Status";
    /// The line a person shows with their availability.
    STATUS_TEXT: "状态文字", "Status text";
    /// Opens the field for the status text.
    SET_STATUS_TEXT: "设置状态文字…", "Set status text…";
    /// Over the name of the game a person plays.
    NOW_PLAYING: "正在玩", "Playing";
    SHARE_GAME: "显示正在玩的游戏", "Show the game I'm playing";
    /// Who sees the game, and which games Howl knows.
    SHARE_GAME_NOTE: "所有服务器的成员都能看到。仅支持 Steam 游戏。",
        "Members of all your servers can see it. Steam games only.";
    /// Leaves the voice and stays connected, to read and write the chat.
    LEAVE_VOICE: "离开语音", "Leave voice";
    JOIN_VOICE: "加入语音", "Join voice";
    /// Shows a channel's chat without moving the voice there.
    VIEW_CHAT: "查看消息", "View messages";
    /// Ends the link to a server, which stays saved; 加入 comes back.
    DISCONNECT: "断开连接", "Disconnect";
    /// Opens `PROFILE`.
    PROFILE_MENU: "个人资料…", "Profile…";
    /// The people online on the server who are in no voice.
    NOT_IN_VOICE: "不在语音", "Not in voice";
    /// The server's bots, a group of the channel tree and of the `@` list.
    BOTS: "机器人", "Bots";
    MEMBERS: "成员", "Members";
    // The call's state, then the channel.
    CONNECTED: "已连接", "Connected";
    /// The first connection, on its way.
    CONNECTING: "正在连接", "Connecting";
    /// The link failed and the core tries again: the signal and the call
    /// panel say it with one word, apart from the first connection's.
    RECONNECTING: "正在重连", "Reconnecting";
    RETRY_NOW: "立即重试", "Retry now";
    // Why the last try failed, before the wait to the next.
    FAILED_UNREACHABLE: "连不上服务器", "Server unreachable";
    FAILED_TIMEOUT: "连接超时", "Timed out";
    FAILED_DROPPED: "连接断开", "Connection lost";
    FAILED_PROTOCOL: "协议出错", "Protocol error";
    FAILED_TOO_SLOW: "网络太慢", "Network too slow";
    /// Off: the user left, or it never connected.
    NOT_CONNECTED: "未连接", "Not connected";
    /// The signal before the first round trip.
    MEASURING: "延迟测量中", "Measuring latency";
    /// Online, but the server's UDP port does not answer: the signal's
    /// word, in voice or out of it, and the network panel's grade.
    NO_VOICE: "语音不通", "No voice";
    /// It holds for either way: the probe tells only that no answer came.
    VOICE_BLOCKED: "无法与服务器传输语音数据", "No voice data to or from the server";

    // The room's notice: what someone did, after their name.
    ENTERED: "进入了频道", "joined the channel";
    LEFT: "离开了频道", "left the channel";
    REMOVED_FROM_SERVER: "被移出了服务器", "was removed from the server";
    STOPPED_SHARING: "已停止共享", "stopped sharing";
    /// After the admin's name, in the channel the admin moved this user to.
    MOVED_YOU: "将你移至此频道", "moved you to this channel";

    // A person's presence row in the chat: what they did, after their name.
    // `{}` stands for a channel's name, which shows apart from the words.
    WENT_ONLINE: "上线", "came online";
    JOINED_VOICE: "加入语音", "joined voice";
    LEFT_VOICE: "离开语音", "left voice";
    WENT_OFFLINE: "下线", "went offline";
    MOVED_IN_FROM: "从 {} 移入", "moved in from {}";
    MOVED_OUT_TO: "移至 {}", "moved to {}";
    // A recalled message's row, after its author's name.
    RECALLED: "撤回了一条消息", "recalled a message";
    /// An admin took it away: the row names no admin.
    RECALLED_BY_ADMIN: "的消息已被管理员删除", "had a message removed";
    /// Folds the rows an open fold shows; closed, it says `presence_more`.
    SHOW_LESS: "收起", "Show less";
    /// A channel a presence row names that this device does not know,
    /// such as one deleted since.
    OTHER_CHANNEL: "其他频道", "another channel";

    WELCOME: "欢迎来到 Howl", "Welcome to Howl";
    WELCOME_VOICE: "和朋友语音聊天、发消息、共享屏幕。", "Talk, chat and share your screen with friends.";
    WELCOME_INVITE: "确认名字，加入朋友的语音频道。", "Check your name before joining voice chat.";
    HIDE_KEYBOARD: "收起键盘", "Hide keyboard";
    WELCOME_ADDRESS: "邀请链接或服务器地址", "Invite link or address";
    DISPLAY_NAME: "朋友怎么称呼你？", "What should we call you?";
    JOIN_MUTED: "加入时闭麦", "Join muted";
    GUIDE_NAME: "先取个名字", "Pick a name";
    GUIDE_NAME_DETAIL: "队友在语音频道里会看到这个名字。", "This is how your teammates will see you.";
    GUIDE_INVITE: "粘贴朋友的邀请", "Paste your invite";
    GUIDE_INVITE_DETAIL: "点「粘贴」，也可以直接输入服务器地址。", "Select Paste or type a server address.";
    GUIDE_KEY: "核对服务器密钥", "Check the server key";
    GUIDE_KEY_DETAIL: "请向发邀请的朋友确认密钥。", "Ask your friend to confirm the key.";
    GUIDE_MUTE: "想先听听？", "Want to listen first?";
    GUIDE_MUTE_DETAIL: "打开「加入时闭麦」，准备好再开口。", "Turn on Join muted. Unmute when you’re ready.";
    GUIDE_KEEP_MIC: "保持麦克风打开", "Keep mic on";
    GUIDE_JOIN: "加入语音频道", "Join voice chat";
    GUIDE_MUTED: "你已闭麦。点「加入」就能听到队友了。", "Your mic is muted. Select Join to hear your team.";
    GUIDE_LIVE: "你选择了打开麦克风加入。", "You’ll join with your mic on.";
    SKIP_GUIDE: "跳过引导", "Skip guide";
    SKIP: "跳过", "Skip";
    GUIDE_CONTINUE: "下一步", "Continue";
    GUIDE_NEXT: "下一项", "Next";
    GUIDE_SETTINGS: "点齿轮，打开设置", "Click the gear";
    GUIDE_GEAR: "点齿轮，打开设置", "Tap the gear";
    GUIDE_SETTINGS_ENTRY: "已经加入了！来看看语音和通知怎么调。", "You’re in! Let’s set up voice and notifications.";
    GUIDE_OPEN_VOICE: "先点「语音」", "Tap Voice";
    GUIDE_VOICE_ENTRY: "这里可以选发言方式，调整降噪。", "Choose how to talk and adjust noise suppression here.";
    GUIDE_VOICE_TITLE: "选择发言方式", "Choose how to talk";
    GUIDE_VOICE: "说话时自动打开麦克风，或设一个键按住说话。",
        "Use voice activity or set a push-to-talk key.";
    GUIDE_PHONE_VOICE: "说话时自动打开麦克风，或在通话中按住说话。",
        "Use voice activity or hold to talk during calls.";
    GUIDE_PERMISSION_TITLE: "允许使用麦克风", "Allow microphone access";
    GUIDE_PERMISSION: "想说话时，在系统设置中允许 Howl 使用麦克风。只想听就点「下一项」。",
        "Allow microphone access in system settings to speak. To listen only, tap Next.";
    GUIDE_NOTIFICATIONS: "消息通知和通话提示音可以单独开关。",
        "Set message notifications and call sounds separately.";
    GUIDE_LOOK: "选一个喜欢的主题，或跟随系统切换明暗。",
        "Pick a theme or match your system’s light and dark modes.";
    GUIDE_IDENTITY: "可以为每个服务器单独设置名字和头像。",
        "Edit your name or choose a different name and picture for each server.";
    GUIDE_GENERAL: "切换语言、检查更新，或调整后台运行设置。",
        "Change the language, check for updates or choose when Howl runs in the background.";
    GUIDE_LANGUAGE: "选择中文、英文，或跟随系统语言。",
        "Choose Chinese, English or your system language.";
    GUIDE_UPDATE: "在这里查看当前版本，检查有没有新版本。",
        "Find your version here and check for updates.";
    INVITE_HELP: "没有邀请链接？", "Need an invite?";
    ASK_FOR_INVITE: "请向服务器成员索取邀请链接。如果服务器允许凭地址加入，你也可以直接输入服务器地址。",
        "Ask a server member for an invite link. If the server is open, you can enter its address instead.";
    NO_PASTE: "剪贴板中没有文字", "No text on the clipboard";
    // This user's card outside a room.
    NAME: "名字", "Name";
    SERVER_ADDRESS: "邀请链接或服务器地址", "Invite link or server address";
    SERVER_KEY: "服务器密钥（选填）", "Server key (optional)";
    PASTE_INVITE: "粘贴邀请链接", "Paste invite link";
    /// The title over the fields that add a server.
    JOIN_SERVER: "加入服务器", "Join server";
    NEED_NAME: "请填写名字", "Enter a name";
    NEED_ADDRESS: "请填写地址", "Enter an address";
    BAD_KEY: "密钥无效", "Invalid key";
    BAD_ADDRESS: "地址无效", "Invalid address";
    BAD_LINK: "邀请链接无效", "Invalid invite link";
    WRONG_SERVER_LINK: "此邀请链接属于其他服务器", "This invite link is for another server";
    /// Why a server added by its address alone was not saved.
    ADD_UNREACHABLE: "无法连接到此地址", "Cannot connect to this address";
    ADD_NOT_HOWL: "此地址不是 Howl 服务器", "This address is not a Howl server";

    // Membership refusal and denial copy.
    REFUSED_REPLACED: "已在别处登录", "Signed in somewhere else";
    REFUSED_BAD_NAME: "名字不可用", "Name not available";
    REFUSED_FULL: "服务器已满", "Server is full";
    REFUSED_NOT_MEMBER: "此服务器仅限受邀加入", "This server is invite only";
    REFUSED_BAD_INVITE: "邀请链接无效或已过期", "Invite link is not valid or has expired";
    REFUSED_REMOVED: "你已被移出此服务器", "You were removed from this server";
    REFUSED_KICKED: "管理员已将你移出通话", "An admin removed you from the call";
    REFUSED_BANNED: "已被封禁", "Banned";
    /// The server answers with another key than the one this device trusts.
    REFUSED_KEY_CHANGED: "服务器身份已变化，可能不是原来的服务器",
        "The server's identity changed. It may be another server.";
    /// Forgets the server and trusts the key it has now.
    TRUST_AGAIN: "重新信任", "Trust again";
    CONFIRM_TRUST_AGAIN_DESC: "只在确认服务器更换了密钥时继续。此设备将移除它的聊天记录，再按新密钥加入。",
        "Continue only if you know the server changed its key. This device will delete its chat history, then join with the new key.";
    DENIED_NOT_ADMIN: "需要管理员权限", "Admin rights needed";
    DENIED_LAST_ADMIN: "无法撤销最后一位管理员", "Cannot remove the last admin";
    DENIED_NOT_MEMBER: "该用户不是服务器成员", "This user is not a member of the server";
    DENIED_TOO_MANY_INVITES: "邀请链接数量已达上限", "Too many invite links";
    /// The server refused an image the core named; only a defect sends one.
    DENIED_NO_IMAGE: "图片不可用", "Image not available";
    DENIED_RELAY_BUSY: "服务器转发已满，无法提高中转上限",
        "The server relay is full. Cannot raise the relay limit.";
    DENIED_YOURSELF: "不能封禁自己或自己的地址", "You cannot ban yourself or your own address";
    DENIED_NO_ADDRESS: "此服务器运行后未见过该用户的地址",
        "The server has not seen this user's address since it started";
    DENIED_TOO_MANY_BANS: "封禁数量已达上限", "Too many bans";
    DENIED_NO_CHANNEL: "频道不存在", "Channel does not exist";
    DENIED_LAST_CHANNEL: "无法删除最后一个频道", "Cannot delete the last channel";
    DENIED_TOO_MANY_CHANNELS: "频道数量已达上限", "Too many channels";
    DENIED_TOO_MANY_STICKERS: "表情数量已达上限", "Too many stickers";
    DENIED_CHANNEL_TAKEN: "频道名称已被使用", "Channel name is in use";
    DENIED_NOT_ONLINE: "该用户不在线", "This user is not online";
    DENIED_BUSY: "服务器繁忙，请稍后重试", "The server is busy. Try again later.";
    /// A member opened an invite the server no longer holds. It may have
    /// been a member's or an admin's: the server cannot tell. The desktop's
    /// toast cuts a longer line.
    INVITE_GONE: "邀请链接已失效，成员身份不变", "Link no longer works. Membership unchanged.";
    /// What the user asked of a server as its link dropped did not reach
    /// it in the hold of the drop.
    NOT_DONE: "连接断开，操作未完成", "Connection lost. Request not sent.";

    // Admission and bans, for admins.
    /// Anyone with the address joins as a member, without an invite.
    OPEN_SERVER: "允许凭地址加入", "Allow joining by address";
    BAN: "封禁", "Ban";
    /// Also refuses new connections from the address the person last used.
    BAN_ADDRESS: "同时封禁其 IP 地址", "Also ban their IP address";
    UNBAN: "解除封禁", "Unban";
    BANS: "封禁列表", "Ban list";
    NO_BANS: "没有封禁", "No bans";
    CONFIRM_BAN_DESC: "对方将被移出服务器，解除封禁前无法再次加入。",
        "They will be removed from the server and cannot join again until you unban them.";
    /// The member menu's item: it asks first, with the address as an option.
    BAN_ITEM: "封禁…", "Ban…";
    /// Under 允许凭地址加入.
    OPEN_SERVER_DESC: "开启后，知道服务器地址的人无需邀请即可加入。",
        "When on, anyone who knows the server address can join without an invite.";
    /// A ban list row's line under the name: the address it refuses.
    BANNED_ADDRESS: "IP 地址", "IP address";

    // Channel admin and moves, for admins.
    /// The member menu's submenu of channels to move the person to.
    MOVE_TO: "移动到", "Move to";
    NEW_CHANNEL: "新建频道", "New channel";
    CHANNEL_NAME: "频道名称", "Channel name";
    RENAME: "重命名", "Rename";
    DELETE_CHANNEL: "删除频道", "Delete channel";
    CONFIRM_DELETE_CHANNEL_DESC: "频道里的人将移到第一个频道，频道的聊天记录将被删除。",
        "The people in the channel move to the first channel. The channel's chat history will be deleted.";
    MOVE_UP: "上移", "Move up";
    MOVE_DOWN: "下移", "Move down";
    CREATE: "创建", "Create";
    EDIT: "编辑", "Edit";
    DONE: "完成", "Done";

    // Chat.
    MESSAGE: "消息", "Messages";
    SENDING: "发送中", "Sending";
    NOT_SENT: "未发送", "Not sent";
    /// The day over its first message, as `jiff`'s `strftime` writes it.
    DAY_FORMAT: "%Y年%-m月%-d日", "%b %-d, %Y";
    // A message's menu.
    REPLY: "回复", "Reply";
    /// The author takes their message back for everyone.
    RECALL: "撤回", "Recall";
    RESEND: "重新发送", "Resend";
    /// Forgets this user's failed message, or an admin takes another's away.
    DELETE: "删除", "Delete";
    /// The line over a reply whose original was recalled.
    ORIGINAL_RECALLED: "原消息已撤回", "Original message recalled";
    /// What a press on that line does, for a screen reader.
    GO_TO_ORIGINAL: "跳到原消息", "Go to the original";
    CANCEL_REPLY: "取消回复", "Cancel reply";
    /// The message field, as a screen reader names it on every app.
    WRITE: "发消息", "Message";
    SEND: "发送", "Send";
    /// The list over the field while the user writes an `@`, as a screen
    /// reader names it, and its groups.
    MENTION: "提到", "Mention";
    MENTION_HERE: "这个频道", "This channel";
    MENTION_ONLINE: "其他在线", "Online";
    /// Puts a message's text on the clipboard.
    COPY: "复制", "Copy";
    /// Under a message the server did not take, only on the desktop; a
    /// click sends it again. 点按 is the Mac's own word for a click.
    SEND_FAILED: "发送失败，点按重试", "Not sent. Click to try again.";
    /// Why the core kept no message: the user left the channel, or is on
    /// the way to another.
    NOT_HERE: "未发送：你已不在这个频道", "Not sent: you are no longer in this channel";
    MESSAGE_EMPTY: "消息不能为空", "Messages cannot be empty";
    /// `MAX_CHAT_CHARS`, which a test in `drafts` holds to this.
    MESSAGE_TOO_LONG: "消息不能超过 2000 字", "Messages can be 2000 characters at most";

    // Images.
    /// A message's picture, as a screen reader says it.
    IMAGE: "图片", "Image";
    /// The server let go of the picture.
    IMAGE_EXPIRED: "图片已过期", "Image expired";
    /// Opens a picture in the chat whole.
    OPEN_IMAGE: "查看图片", "View image";
    CHOOSE_AVATAR: "更换头像…", "Change avatar…";
    REMOVE_AVATAR: "移除头像", "Remove avatar";
    SERVER_ICON: "服务器图标", "Server icon";
    CHANNEL_ICON: "频道图标", "Channel icon";
    CHOOSE_ICON: "更换图标…", "Change icon…";
    /// Each channel's voice quality, as an admin sets it.
    VOICE_QUALITY: "音质", "Voice quality";
    VOICE_STANDARD: "标准", "Standard";
    VOICE_HIGH: "高", "High";
    VOICE_HIGHEST: "最高", "Highest";
    /// The bound of each share the server relays, as an admin sets it.
    RELAY_LIMIT: "中转上限", "Relay limit";
    REMOVE_ICON: "移除图标", "Remove icon";
    IMAGE_UNREADABLE: "无法读取这张图片", "Cannot read this image";
    IMAGE_TOO_LARGE: "图片太大，无法使用", "This image is too large";
    IMAGE_NOT_SAVED: "无法保存这张图片", "Cannot save this image";

    // Stickers.
    /// A sticker, as a screen reader and a quote say it; the key that opens
    /// the picker, and the server settings page of the set.
    STICKER: "表情", "Sticker";
    STICKERS: "表情", "Stickers";
    /// The picker's tabs: the server's set and this user's own.
    SERVER_STICKERS: "服务器", "Server";
    MY_STICKERS: "我的", "Mine";
    ADD_STICKERS: "添加表情", "Add stickers";
    /// Keeps the sticker of a message in this user's own set.
    KEEP_STICKER: "添加到我的表情", "Add to my stickers";
    REMOVE_STICKER: "删除表情", "Remove sticker";
    NO_STICKERS: "没有表情", "No stickers";
    /// The server let go of the sticker.
    STICKER_EXPIRED: "表情已过期", "Sticker expired";
    /// Its file did not come to this device yet.
    STICKER_NOT_HERE: "表情尚未下载", "Sticker not downloaded yet";
    /// The key that brings the keyboard back in place of the picker, on a
    /// phone.
    KEYBOARD: "键盘", "Keyboard";

    // Older messages, above the oldest one shown.
    /// Asks for them (the desktop; a phone asks as the user scrolls up).
    OLDER_MESSAGES: "加载更早的消息", "Load older messages";
    OLDER_LOADING: "正在加载", "Loading";
    CHAT_START: "没有更早的消息", "No older messages";

    // Files.
    /// Picks files to send, each as a message of its own.
    SEND_FILE: "发送文件", "Send file";
    /// Saves a file of the chat where the user chooses (the desktop).
    SAVE_FILE: "保存文件", "Save file";
    /// Opens a file of the chat in another app (a phone).
    OPEN_FILE: "打开文件", "Open file";
    FILE_LOADING: "正在下载", "Downloading";
    /// The server let go of the file.
    FILE_EXPIRED: "文件已过期", "File expired";
    FILE_EMPTY: "无法发送空文件", "Cannot send an empty file";
    /// A name of dots and spaces alone, which no device saves under.
    FILE_BAD_NAME: "无法使用这个文件名", "Cannot use this file name";
    FILE_UNREADABLE: "无法读取这个文件", "Cannot read this file";
    FILE_NOT_SAVED: "无法保存这个文件", "Cannot save this file";
    FILE_NOT_OPENED: "没有可以打开这个文件的应用", "No app can open this file";

    // One person's popover.
    MUTE_FOR_ME: "只对我静音", "Mute for me";

    // Screen sharing: the call bar's share key, the badge on a sharer's row,
    // and the watched share in the main area.
    SHARE_SCREEN: "共享屏幕", "Share screen";
    STOP_SHARE: "停止共享", "Stop sharing";
    /// The phone's call bar button, and its choices.
    SHARE: "共享", "Share";
    SCREEN: "屏幕", "Screen";
    /// The desktop picker's sections: 屏幕 and 窗口.
    WINDOW: "窗口", "Window";
    CAMERA: "摄像头", "Camera";
    SWITCH_LENS: "切换镜头", "Switch camera";
    /// The watched share's camera stopped for a while.
    PAUSED: "已暂停", "Paused";
    /// The badge on the row of a person who shares.
    LIVE: "直播", "Sharing";
    /// The popover of this user's own share, from the call bar's share key.
    MY_LIVE: "我的直播", "My share";
    STOP_WATCHING: "停止观看", "Stop watching";
    // The watch's keys over its picture, and where it plays.
    PLAY: "播放", "Play";
    PAUSE: "暂停", "Pause";
    BACK_10: "后退 10 秒", "Back 10 seconds";
    FORWARD_10: "前进 10 秒", "Forward 10 seconds";
    /// A watch that plays what comes as it comes.
    AT_LIVE: "直播", "Live";
    /// Takes a watch that plays behind back to what comes.
    BACK_TO_LIVE: "回到直播", "Back to live";
    // Why a share or a watch ended or never began.
    SHARE_TOO_MANY_SHARES: "频道内的共享已满", "Too many shares in this channel";
    SHARE_TOO_MANY_WATCHERS: "观看人数已满", "Too many viewers";
    SHARE_NOT_SHARING: "对方未在共享", "They are not sharing";
    SHARE_UNREACHABLE: "无法连接到对方", "Cannot connect to them";
    /// No direct path reached the sharer, and the server relays no more.
    SHARE_RELAY_FULL: "直连失败，服务器转发已满",
        "No direct connection, and the server relay is full";
    /// The watcher's network stayed too slow for the share.
    SHARE_TOO_SLOW: "网络太慢", "Network too slow";
    SHARE_NO_PERMISSION: "没有屏幕录制权限", "No screen recording permission";
    SHARE_NO_CAMERA: "没有摄像头权限", "No camera permission";
    SHARE_NO_WINDOW: "共享的窗口已关闭", "The shared window closed";
    SHARE_NO_SCREEN: "共享的屏幕已断开", "The shared screen disconnected";
    SHARE_NO_CHANNEL: "共享所在的频道已删除", "The shared channel was deleted";
    SHARE_UNSUPPORTED: "此设备不支持屏幕共享", "This device cannot share its screen";
    SHARE_NEEDS_WINDOWS_11: "需要 Windows 11", "Needs Windows 11";
    SHARE_STOPPED: "共享已在系统中停止", "The system stopped the share";
    /// A screen or a camera share failed.
    SHARE_FAILED: "共享失败", "Share failed";
    /// The share's largest picture, chosen by the sharer.
    QUALITY: "画质", "Quality";
    /// The source's own size.
    ORIGINAL: "原始", "Original";
    P1080: "1080p", "1080p";
    P720: "720p", "720p";
    /// No one watches this user's share.
    NO_WATCHERS: "无人观看", "No viewers";
    /// Opens the watched share in a window of its own.
    POP_OUT: "在新窗口中打开", "Open in new window";
    /// The share's own window stays above every other window.
    ON_TOP: "总在最前", "Always on top";
    /// The stage's bar while the share plays in its own window.
    POPPED: "在独立窗口中观看", "Watching in another window";
    /// Brings the share from its own window back above the chat.
    POP_IN: "收回", "Bring back";
    /// The pictures a second a share sends, chosen by the sharer.
    FRAME_RATE: "帧率", "Frame rate";
    /// The most bits a second a share sends, chosen by the sharer.
    BITRATE: "码率", "Bitrate";
    /// A share's bitrate, or a watched share's layer, as the path allows.
    AUTO: "自动", "Auto";
    /// The layer of a watched share this user sees, chosen by the watcher.
    WATCH_QUALITY: "观看画质", "Viewing quality";
    /// Shows or hides the share's live numbers.
    STATS: "统计信息", "Stats";
    RESOLUTION: "分辨率", "Resolution";
    /// Of what the sharer sent, what never came.
    LOSS: "丢包率", "Packet loss";
    ROUND_TRIP: "往返延迟", "Round trip";
    /// The path a share takes: straight between the two ends over IPv6.
    VIA_V6: "IPv6 直连", "IPv6 direct";
    /// The path a share takes: straight within one local network.
    VIA_LAN: "局域网", "LAN";
    /// The path a share takes: through both ends' IPv4 NATs.
    VIA_V4: "IPv4 打洞", "IPv4 punch";
    /// The path a share takes: through the server.
    VIA_RELAY: "服务器转发", "Server relay";
    /// A layer no watcher gets.
    LAYER_PAUSED: "已暂停", "Paused";
    /// How a share reaches the other end: which straight path, or the
    /// server.
    PATH: "连接", "Connection";
    /// How many people watch this user's share.
    WATCHER_COUNT: "观看人数", "Viewers";
    /// Whether this user's share carries the sound of what it shows.
    SHARE_SOUND: "共享声音", "Share sound";
    /// This user's own share, as its top layer goes out.
    PREVIEW: "预览", "Preview";
    /// Why the preview may look worse than the screen, and better than a
    /// viewer's: it is the top layer as it goes out, and a viewer on a
    /// slow path gets a lower one.
    PREVIEW_NOTE: "预览显示最高画质，观看者收到的画质可能更低", "The preview shows the top quality. Viewers may get less.";
    /// The ⋯ key over a big picture or on a row, which opens its menu.
    MORE: "更多", "More";
    /// How loud a watched share's sound plays, for this user only.
    SHARE_VOLUME: "共享音量", "Share volume";
    /// The progress line of a watch.
    WATCH_PLACE: "回放位置", "Playback position";
    /// The mute key of the watched share, on the desktop's bar.
    MUTE_SHARE: "关闭共享声音", "Mute share";
    UNMUTE_SHARE: "打开共享声音", "Unmute share";
    /// The watch's picture over the whole screen; the phone turns the way
    /// the picture lies.
    FULLSCREEN: "全屏", "Full screen";
    EXIT_FULLSCREEN: "退出全屏", "Exit full screen";
    /// Before the sharer, for a watch without its page.
    WATCHING: "正在观看", "Watching";

    // The settings window.
    VOICE: "语音", "Voice";
    LOOK: "外观", "Appearance";
    // The themes; 跟随系统 is `FOLLOW_SYSTEM`.
    THEME_LIGHT: "清透", "Light";
    THEME_DARK: "夜间", "Dark";
    THEME_WARM: "暖纸", "Warm";
    /// The page of this user's name and avatar.
    PROFILE: "个人资料", "Profile";
    // 个人资料's identity file, which carries this user to another device.
    IDENTITY_FILE: "身份文件", "Identity file";
    EXPORT_IDENTITY: "导出身份…", "Export identity…";
    IMPORT_IDENTITY: "导入身份…", "Import identity…";
    /// In the desktop's export form, and under the phone's rows.
    ONE_DEVICE_ONLINE: "同一身份同时只能在一台设备上在线，另一台设备会被登出。",
        "An identity can be online on one device at a time. The other device is signed out.";
    /// In the export form: what the file and its passphrase are worth.
    KEEP_IDENTITY_SAFE: "任何人拿到文件和密码，都能以你的身份登录。",
        "Anyone with the file and its passphrase can sign in as you.";
    PASSPHRASE: "密码", "Passphrase";
    PASSPHRASE_AGAIN: "再次输入密码", "Passphrase again";
    EXPORT: "导出", "Export";
    IMPORT: "导入", "Import";
    /// The file the save dialog offers and the share sheet sends.
    IDENTITY_FILE_NAME: "Howl 身份.howlid", "Howl identity.howlid";
    /// Names `MIN_PASSPHRASE`, which a test checks.
    PASSPHRASE_TOO_SHORT: "密码至少需要 8 个字符", "Use at least 8 characters";
    PASSPHRASE_MISMATCH: "两次输入的密码不一致", "The passphrases do not match";
    NOT_IDENTITY_FILE: "这不是 Howl 身份文件", "This is not a Howl identity file";
    NEWER_IDENTITY_FILE: "此文件来自更新版本的 Howl", "This file is from a newer Howl";
    WRONG_PASSPHRASE: "密码错误，或文件已损坏", "Wrong passphrase, or the file is damaged";
    IDENTITY_NOT_SAVED: "无法保存身份文件", "Could not save the identity file";
    IDENTITY_NOT_REPLACED: "无法替换身份，当前身份未变", "Could not replace the identity. It did not change.";
    IDENTITY_WORKING: "请稍候…", "Please wait…";
    IDENTITY_EXPORTED: "已导出身份", "Identity exported";
    /// Android tells only the app the user chose, not whether it kept the
    /// file.
    IDENTITY_SHARED: "已交给所选应用，请在该应用中确认已保存",
        "Handed to the chosen app. Check that it saved the file.";
    IDENTITY_IMPORTED: "已导入身份，正在重新连接", "Identity imported. Reconnecting.";
    IDENTITY_SAME: "这台设备已在使用此身份", "This device already uses this identity";
    CONFIRM_IMPORT_TITLE: "替换这台设备的身份？", "Replace this device's identity?";
    CONFIRM_IMPORT_DESC: "这台设备会以导入的身份重新连接各服务器，正在使用该身份的另一台设备会被登出。当前身份若未导出，将无法找回。",
        "This device reconnects to each server with the imported identity. Another device that uses it is signed out. The current identity is lost unless you exported it.";
    REPLACE_IDENTITY: "替换身份", "Replace identity";
    INPUT_DEVICE: "输入设备", "Input device";
    OUTPUT_DEVICE: "输出设备", "Output device";
    /// The one choice where the output chosen carries the microphone too.
    AUDIO_DEVICE: "音频设备", "Audio device";
    FOLLOW_SYSTEM: "跟随系统", "System";
    /// The language the apps speak: 跟随系统, `CHINESE` or `ENGLISH`.
    LANGUAGE: "语言", "Language";
    DEVICE_MISSING: "原设备已断开", "The device disconnected";
    // A device a phone's system names by what it is.
    DEVICE_SPEAKER: "扬声器", "Speaker";
    DEVICE_RECEIVER: "听筒", "Earpiece";
    DEVICE_MICROPHONE: "内置麦克风", "Built-in microphone";
    DEVICE_WIRED: "有线耳机", "Wired headphones";
    DEVICE_BLUETOOTH: "蓝牙", "Bluetooth";
    DEVICE_USB: "USB 音频", "USB audio";
    DEVICE_CAR: "车载", "Car audio";
    DEVICE_HEARING_AID: "助听器", "Hearing aid";
    DEVICE_OTHER: "其他设备", "Other device";
    AUDIO_NO_VOICE_PROCESSING: "当前系统不支持语音处理",
        "This system does not support voice processing";
    AUDIO_NO_INPUT: "未找到输入设备", "No input device found";
    AUDIO_NO_OUTPUT: "未找到输出设备", "No output device found";
    AUDIO_NO_DEVICE: "未找到音频设备", "No audio device found";
    AUDIO_FAILED: "音频设备启动失败", "The audio device did not start";
    AUDIO_MIC_FAILED: "麦克风启动失败", "The microphone did not start";
    /// A phone call or Siri holds the audio; voice comes back after it.
    AUDIO_INTERRUPTED: "系统正在使用音频", "The system is using the audio";
    MIC_DENIED: "未允许使用麦克风", "Microphone access is not allowed";
    /// Opens the system's settings where the user allows what Howl lacks,
    /// such as the microphone.
    OPEN_SYSTEM_SETTINGS: "打开系统设置", "Open System Settings";
    /// The system did not open its settings.
    SYSTEM_SETTINGS_UNOPENED: "无法打开系统设置", "Cannot open System Settings";

    // The desktop's menu bar or tray icon, and how Howl runs in the
    // background.
    /// The icon's menu without a call.
    NOT_IN_CALL: "未在通话", "Not in a call";
    OPEN_APP: "打开 Howl", "Open Howl";
    SETTINGS_MENU: "设置…", "Settings…";
    QUIT_APP: "退出 Howl", "Quit Howl";
    /// The settings page of how Howl starts and stays running, its language
    /// and its updates.
    GENERAL: "通用", "General";
    LAUNCH_AT_LOGIN: "开机时启动", "Open at login";
    /// Off: closing the main window quits Howl.
    KEEP_RUNNING: "关闭窗口后继续在后台运行", "Keep running after the window closes";
    /// The login item waits for the user's approval in the system's settings.
    LOGIN_ITEM_APPROVAL: "请在系统设置中允许 Howl 开机时启动",
        "Allow Howl to open at login in System Settings";
    /// The system refused the change, or this build has no login item.
    LOGIN_ITEM_FAILED: "无法更改开机时启动", "Cannot change Open at login";
    NAME_ON_SERVERS: "在各服务器显示为", "Name on each server";
    SAME_AS_GLOBAL: "与全局相同", "Same as global";

    // The call as the system shows it, Android's ongoing call
    // notification and iOS's Live Activity: its title, and the category of
    // Android's in the system's settings.
    CALL_TITLE: "Howl 语音通话中", "In a Howl voice call";
    CALL_CATEGORY: "语音通话", "Voice calls";
    /// The notification while a phone records its screen for a share.
    SHARE_NOTICE_TITLE: "Howl 正在共享屏幕", "Howl is sharing your screen";
    SHARE_NOTICE_CATEGORY: "屏幕共享", "Screen sharing";

    // The phone: its pages and sheets.
    CLOSE: "关闭", "Close";
    /// A server or a channel with a message this user has not read.
    NEW_MESSAGES: "有新消息", "New messages";
    /// The handle that moves a bottom sheet between its heights.
    SHEET_HEIGHT: "面板高度", "Panel height";
    INVITE_LINK: "邀请链接", "Invite link";
    /// The phone's one field that takes an invite link or an address.
    ADDRESS: "地址", "Address";
    PASTE: "粘贴", "Paste";
    AVATAR: "头像", "Avatar";
    NOISE_SUPPRESSION: "降噪", "Noise suppression";
    ECHO_CANCELLATION: "回声消除", "Echo cancellation";
    /// Beside the meter: the user hears their own voice as a call sends it.
    MIC_TEST: "试音", "Test mic";
    STOP_MIC_TEST: "停止试音", "Stop test";
    /// Why 试音 is off: the user is in voice, which has the microphone.
    MIC_TEST_IN_VOICE: "语音中无法试音", "Not available in voice";
    /// Why 试音 is off: the speaker would play the voice back to the
    /// microphone.
    MIC_TEST_HEADPHONES: "请戴上耳机再试音", "Use headphones to test";
    /// Why 试音 is off: the audio device failed, or the microphone is not
    /// allowed.
    MIC_TEST_NO_DEVICE: "音频设备不可用，无法试音", "Not available without an audio device";
    /// Asked before 试音 starts on an output whose type does not say
    /// whether the microphone hears it.
    CONFIRM_MIC_TEST_TITLE: "请先戴上耳机", "Put on headphones first";
    CONFIRM_MIC_TEST_DESC: "试音会播放你的声音。用扬声器播放可能产生啸叫。",
        "The test plays your voice. Speakers can cause feedback.";
    START_MIC_TEST: "开始试音", "Start test";
    /// The settings that tell the user of what happens: sounds and
    /// notifications.
    NOTIFICATIONS: "通知", "Notifications";
    /// Short sounds that mark what happens in a call.
    CUES: "提示音", "Sound cues";
    /// A system notification for each new message the user does not see.
    NOTIFY: "消息通知", "Message notifications";
    NOTIFY_REFUSED: "请在系统设置中允许通知", "Allow notifications in System Settings";
    /// Under 消息通知 when this build or platform shows no notifications.
    NOTIFY_UNAVAILABLE: "此版本无法显示通知", "This version cannot show notifications";
    VOLUME: "音量", "Volume";
    /// Puts a person's level, or a share's, back to 0 dB.
    RESET_VOLUME: "恢复 0 dB", "Reset to 0 dB";
    /// The admin actions on a person in their popover.
    MANAGE: "管理", "Manage";
    /// The phone's page of this user, from the dock.
    ME: "我", "Me";
    ATTACH_PHOTOS: "照片", "Photos";
    ATTACH_FILE: "文件", "File";
    /// The dock's call, pressed: the window shows the call's server.
    BACK_TO_CALL: "回到通话", "Back to call";

    // Push to talk: the two modes, the hotkey rows, and why a key does not
    // act.
    INPUT_MODE: "输入模式", "Input mode";
    VOICE_ACTIVITY: "语音激活", "Voice activity";
    /// How loud speech must be for 语音激活 to send: a mark on the meter.
    VOICE_THRESHOLD: "激活阈值", "Activation level";
    /// Speech at any level that RNNoise hears and Silero verifies.
    THRESHOLD_AUTO: "自动", "Auto";
    PUSH_TO_TALK: "按键说话", "Push to talk";
    TALK_KEY: "说话按键", "Talk key";
    /// Each press mutes or unmutes, in any app.
    MUTE_KEY: "闭麦快捷键", "Mute shortcut";
    /// Each press turns the sound off or on, in any app.
    DEAFEN_KEY: "关闭声音快捷键", "Deafen shortcut";
    NO_KEY: "未设置", "Not set";
    /// Unbinds a row's key.
    CLEAR_KEY: "清除", "Clear";
    /// While a capture waits; Escape binds nothing.
    PRESS_A_KEY: "请按下按键，Esc 取消", "Press a key. Esc cancels.";
    /// While secure input hides every other key.
    PRESS_A_MODIFIER: "请按下修饰键或鼠标键，Esc 取消",
        "Press a modifier key or a mouse button. Esc cancels.";
    /// Asks the system for the access the line names.
    ALLOW: "允许", "Allow";
    HOLD_TO_TALK: "按住说话", "Hold to talk";
    NEED_TALK_KEY: "请设置说话按键", "Set a talk key";
    KEYS_UNSUPPORTED: "此系统不支持全局按键", "This system does not support global keys";
    KEYS_BUSY: "按键监听已被占用", "Another app holds the key listener";
    KEYS_UNDETERMINED: "需要输入监控权限", "Input Monitoring access is needed";
    KEYS_DENIED: "请在系统设置的“隐私与安全性 > 输入监控”中允许 Howl",
        "Allow Howl in System Settings > Privacy & Security > Input Monitoring";
    KEYS_FAILED: "无法读取按键", "Cannot read keys";
    KEY_UNSEEN: "本机无法识别此按键", "This device cannot read this key";
    KEYS_HIDDEN: "其他应用开启了安全输入，此按键暂不可用",
        "Another app turned on secure input. This key does not work now.";
    KEYS_HIDDEN_CAPTURE: "其他应用开启了安全输入，只能识别修饰键和鼠标键",
        "Another app turned on secure input. Only modifier keys and mouse buttons work.";
    /// On the call's line for what failed: the settings say why.
    KEY_UNAVAILABLE: "说话按键不可用", "Talk key not available";
    MOUSE_MIDDLE: "鼠标中键", "Middle mouse button";

    /// Follows this user's own name wherever it shows.
    YOU: "（你）", " (you)";
    /// The tag after this user's name.
    YOU_TAG: "你", "You";

    // The app's one page while no core runs.
    /// A later build wrote the data, which this one leaves as it is.
    NEWER_DATA: "数据来自更新版本的 Howl", "A newer version of Howl wrote this data";
    UPDATE_HOWL: "请更新 Howl", "Update Howl";
    /// The data does not open, as with a full disk or a damaged file.
    UNREADABLE_DATA: "无法打开 Howl 的数据", "Howl can't open its data";
    CHECK_STORAGE: "请检查存储空间，然后重新启动 Howl",
        "Check your storage space, then restart Howl";
    /// The part of the app that holds the calls and the chat died.
    CORE_DIED: "Howl 出错，通话和消息已停止", "An error in Howl stopped calls and messages";
    RESTART_HOWL: "请重新启动 Howl", "Restart Howl";

    // The inbox and its notes.
    TODAY: "今天", "Today";
    YESTERDAY: "昨天", "Yesterday";
    /// After a share that stopped, in its notification.
    ENDED: "已结束", "Ended";
    MENTIONED_YOU: "提到了你", "mentioned you";
    REPLIED_TO_YOU: "回复了你", "replied to you";
    STARTED_SHARING: "开始共享屏幕", "started sharing their screen";
    STARTED_WINDOW: "开始共享窗口", "started sharing a window";
    STARTED_CAMERA: "开始共享摄像头", "started sharing their camera";
    READ_ALL: "全部已读", "Read all";
    NO_NOTIFICATIONS: "暂无通知", "No notifications";
    UNREAD: "未读", "Unread";
    /// A server this user left: off by their own choice.
    SERVER_LEFT: "已离开", "Left";
    BACK: "返回", "Back";
    WATCH: "观看", "Watch";

    // Checking for and installing updates.
    UPDATE: "软件更新", "Software update";
    CURRENT_VERSION: "当前版本", "Current version";
    CHECK_UPDATE: "检查更新", "Check for updates";
    CHECKING_UPDATE: "正在检查更新…", "Checking for updates…";
    UP_TO_DATE: "已是最新版本", "You're up to date";
    UPDATE_NOW: "立即更新", "Update now";
    DOWNLOAD_UPDATE: "前往下载", "Download";
    RELEASE_NOTES: "更新日志", "Release notes";
    OPEN_RELEASE_PAGE: "打开发布页", "Open release page";
    INSTALLING_UPDATE: "正在安装更新…", "Installing update…";
    INSTALLER_OPENED: "已打开安装程序，请按提示完成更新",
        "Installer opened. Follow the prompts to finish updating.";
    UPDATE_LATER: "稍后", "Later";
    UPDATE_ERR_NETWORK: "检查更新失败，请检查网络连接",
        "Couldn't check for updates. Check your connection.";
    UPDATE_ERR_VERIFY: "更新校验失败，已取消安装",
        "Update verification failed. Installation cancelled.";
    UPDATE_ERR_DOWNLOAD: "下载更新失败，请稍后重试",
        "Download failed. Please try again.";
    UPDATE_ERR_INSTALL: "安装更新失败，请前往发布页手动下载",
        "Couldn't install the update. Download it from the release page.";

    // Extensions: programs an admin lets in, which show as bots.
    /// After a bot's name, in the lists and the chat.
    BOT: "机器人", "Bot";
    /// What a screen reader offers on a bot's entry in 通知.
    OPEN_BOT_CARD: "打开机器人卡片", "Open bot card";
    /// The server settings page of extensions, and the members page's
    /// group of them.
    EXTENSIONS: "扩展", "Extensions";
    NO_EXTENSIONS: "没有扩展", "No extensions";
    /// Makes a link that lets one extension register.
    ADD_EXTENSION: "添加扩展", "Add extension";
    EXTENSION_LINK: "扩展链接", "Extension link";
    /// Under the link 添加扩展 made.
    EXTENSION_LINK_NOTE: "在运行扩展的设备上使用。链接仅可使用一次，1 天内有效。",
        "Use it where the extension runs. The link works once and expires in 1 day.";
    // Where an extension stands.
    /// No admin approved it yet.
    PENDING_APPROVAL: "待批准", "Pending approval";
    /// Its program asks for more than it did when an admin last decided;
    /// it runs on the grant.
    WANTS_NEW_SCOPES: "请求新权限", "Requests new permissions";
    /// Its program brings a name an admin has not approved.
    WANTS_NEW_NAME: "请求改名", "Requests a new name";
    EXTENSION_ACTIVE: "已启用", "Active";
    EXTENSION_DISABLED: "已停用", "Disabled";
    // What an extension may do, as an admin grants it.
    PERMISSIONS: "权限", "Permissions";
    SCOPE_PRESENCE: "显示在机器人列表", "Appear in the bot list";
    SCOPE_CHAT_COMMANDS: "接收发给它的命令", "Receive its commands";
    SCOPE_CHAT_MENTIONS: "读取提到它的消息", "Read messages that mention it";
    SCOPE_CHAT_READ: "读取所有消息", "Read all messages";
    SCOPE_CHAT_WRITE: "发消息", "Send messages";
    SCOPE_PRESENCE_READ: "读取成员上下线和语音状态", "Read who is online and in voice";
    /// On a permission asked for since an admin last approved.
    NEW_REQUEST: "新请求", "New request";
    /// Before the name an extension's program asks for, which an admin
    /// approves with its permissions.
    NEW_NAME: "新名称", "New name";
    /// Before the short form of an extension's key, which its runner
    /// prints, so an admin can tell two programs apart.
    KEY_FINGERPRINT: "密钥指纹", "Key fingerprint";
    COPY_KEY: "复制完整密钥", "Copy full key";
    APPROVE: "批准", "Approve";
    /// Keeps the extension's permissions and refuses its connection.
    DISABLE: "停用", "Disable";
    ENABLE: "启用", "Enable";
    REMOVE_EXTENSION: "移除扩展", "Remove extension";
    CONFIRM_REMOVE_EXTENSION_DESC: "它的权限将被删除。再次添加需要新的扩展链接。",
        "Its permissions are deleted. To add it again, you need a new extension link.";
    // A bot's card, which every place that shows a bot opens.
    /// The card's list of what to write to the bot, and the `/` list over
    /// the field, as a screen reader names it.
    COMMANDS: "命令", "Commands";
    /// Opens the admin's page of the bot's extension.
    MANAGE_EXTENSION: "管理扩展", "Manage extension";
    // The network panel: the link to one server.
    NETWORK: "网络", "Network";
    /// The title with the signal, which opens the network panel.
    NETWORK_DETAILS: "网络详情", "Network details";
    LATENCY: "延迟", "Latency";
    /// The chart's span choices and their group.
    TEN_MINUTES: "10 分钟", "10 min";
    ONE_HOUR: "1 小时", "1 hour";
    TIME_RANGE: "时间范围", "Time range";
    /// A band on the chart where the link was down.
    RECONNECT_GAP: "重连", "Reconnect";
    /// A point on the chart where the link was down.
    GAP_POINT: "重连中", "Reconnecting";
    /// The voice packets that never came, under the latency.
    PACKET_LOSS: "丢包", "Loss";
    AVG_LATENCY: "平均延迟", "Avg latency";
    JITTER: "抖动", "Jitter";
    RECONNECTS: "重连", "Reconnects";
    /// The panel's last line: where the server is.
    LINK_SERVER: "服务器", "Server";
    LINK_GOOD: "良好", "Good";
    LINK_POOR: "较差", "Poor";
    /// The chart's right end.
    NOW: "现在", "Now";
    /// Online for less than a minute.
    JUST_CONNECTED: "刚刚连接", "Just connected";

    // The bot commands.
    /// A command in a message whose bot the server no longer lists.
    COMMAND: "命令", "Command";
}

/// `zh` in Chinese, `en` in English: a formatter's two forms.
fn by<T>(zh: impl FnOnce() -> T, en: impl FnOnce() -> T) -> T {
    match shown() {
        Lang::Zh => zh(),
        Lang::En => en(),
    }
}

/// A language choice's name: 中文 and English in their own words, so each
/// reader finds theirs; 跟随系统 in the language shown.
pub fn language_name(language: Language) -> Word {
    match language {
        Language::System => FOLLOW_SYSTEM,
        Language::Chinese => Word::new(CHINESE, CHINESE),
        Language::English => Word::new(ENGLISH, ENGLISH),
    }
}

/// A file's size as people read it: bytes, then KB and MB of 1024, with
/// one decimal below 10.
pub fn file_size(bytes: u64) -> String {
    const UNITS: [&str; 2] = ["KB", "MB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut size = bytes as f64 / 1024.0;
    let mut unit = 0;
    while size >= 1024.0 && unit + 1 < UNITS.len() {
        size /= 1024.0;
        unit += 1;
    }
    let shown = if size < 10.0 {
        format!("{:.1}", (size * 10.0).floor() / 10.0)
    } else {
        format!("{}", size.floor())
    };
    format!("{} {}", shown.trim_end_matches(".0"), UNITS[unit])
}

/// A file in the chat, as a screen reader says it.
pub fn file_of(name: &str, detail: &str) -> String {
    spoken(&[name, detail])
}

/// One label for a screen reader from its parts, in reading order. A part
/// with no words, such as what a bot without a description does, adds none.
pub fn spoken(parts: &[&str]) -> String {
    let said: Vec<&str> = parts.iter().copied().filter(|p| !p.is_empty()).collect();
    said.join(by(|| "，", || ", "))
}

/// Names in a run: `a、b、c` in Chinese, `a, b and c` in English.
fn listed(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [one] => (*one).to_owned(),
        [rest @ .., last] => by(
            || names.join("、"),
            || format!("{} and {last}", rest.join(", ")),
        ),
    }
}

/// A closed fold of presence rows: how many more people came or went.
pub fn presence_more(people: usize) -> String {
    by(|| format!("另有 {people} 人"), || format!("{people} more"))
}

/// How many of the images chosen for a set have not joined it yet.
pub fn adding_stickers(left: usize) -> String {
    by(
        || format!("正在添加表情，剩余 {left} 个"),
        || format!("Adding stickers, {left} left"),
    )
}

/// How many stickers a set holds, of `most`.
pub fn stickers_of(held: usize, most: usize) -> String {
    format!("{held} / {most}")
}

/// Where the call is: the channel, then the server; only the server
/// before the room names a channel.
pub fn call_place(channel: &str, server: &str) -> String {
    if channel.is_empty() {
        server.to_owned()
    } else {
        format!("{channel} / {server}")
    }
}

/// Who, then what they did.
pub fn did(name: &str, what: &str) -> String {
    format!("{name} {what}")
}

macro_rules! formatters {
    ($(
        $(#[$doc:meta])*
        $name:ident($($arg:ident: $ty:ty => $sample:expr),*) => $zh:literal, $en:literal;
    )*) => {
        $(
            $(#[$doc])*
            pub fn $name($($arg: $ty),*) -> String {
                by(|| format!($zh), || format!($en))
            }
        )*

        #[cfg(test)]
        fn macro_formatters() -> Vec<(&'static str, String)> {
            vec![$((stringify!($name), $name($($sample),*)),)*]
        }
    };
}

formatters! {
    /// A message: who said it, then what.
    said(who: &str => "Ann", what: &str => "hi") => "{who}：{what}", "{who}: {what}";
    /// Whom a message answers, as a screen reader says it.
    reply_to(name: &str => "Ann") => "回复 {name}", "Reply to {name}";
    /// The line over the field while the user writes a reply, as a screen
    /// reader says it.
    replying_to(name: &str => "Ann") => "正在回复 {name}", "Replying to {name}";
    /// Who answered whom, in a notification.
    replied_to(who: &str => "Ann", name: &str => "Bob") => "{who} 回复 {name}", "{who} replied to {name}";
    /// A bot's name where no tag can follow it, as in a notification.
    bot_name(name: &str => "Dice") => "{name}（机器人）", "{name} (Bot)";
    /// The server needs a newer build than this one.
    refused_client_too_old(need: impl std::fmt::Display => "0.3.0") => "需要 Howl {need} 或更新", "Needs Howl {need} or later";
    /// The server is older than any build this one talks to.
    refused_server_too_old(server: impl std::fmt::Display => "0.1.0") => "服务器版本 {server} 过旧", "Server version {server} is too old";
    invite_channel(channel: &str => "Lobby") => "语音频道 · {channel}", "Voice channel · {channel}";
    /// Where this device reaches a saved server, in the server menu.
    server_address(addr: &str => "10.0.0.2:7878") => "地址 {addr}", "Address {addr}";
    /// The server's build, as its hello told it: the server menu's last item
    /// and the server settings' last line.
    server_version(version: impl std::fmt::Display => "0.2.0") => "服务器版本 {version}", "Server version {version}";
    /// The signal's round trip.
    latency(ms: u32 => 42) => "延迟 {ms} ms", "Latency {ms} ms";
    speaking(name: &str => "Ann") => "{name} 正在说话", "{name} is speaking";
    /// What a press on the phone's floating window does.
    open_room(place: &str => "Lobby") => "打开语音房间：{place}", "Open voice room: {place}";
    unread_n(n: &str => "3") => "{n} 条未读", "{n} unread";
    volume_of(name: &str => "Ann") => "{name}的音量", "Volume of {name}";
    /// What a sharer's badge does, for a screen reader, by the share's
    /// title.
    watch_of(title: &str => "Screen") => "观看{title}", "Watch {title}";
    /// The watched share's title.
    screen_of(name: &str => "Ann") => "{name}的屏幕", "Screen of {name}";
    /// The watched window share's title.
    window_of(name: &str => "Ann") => "{name}的窗口", "Window of {name}";
    /// The watched camera share's title.
    camera_of(name: &str => "Ann") => "{name}的摄像头", "Camera of {name}";
    /// A screen in the app's picker of what to share, by its place from 1.
    screen_number(n: usize => 2) => "屏幕 {n}", "Screen {n}";
    /// Servers where this user has a name or an avatar of their own.
    names_differ(n: usize => 2) => "{n} 个不同", "{n} different";
    name_on(server: &str => "Hangzhou") => "{server}的名字", "Name on {server}";
    avatar_on(server: &str => "Hangzhou") => "{server}的头像", "Avatar on {server}";
    /// A channel's icon, as a screen reader says it.
    icon_of(channel: &str => "Lobby") => "{channel}的图标", "Icon of {channel}";
    /// A channel's voice quality, as a screen reader says it.
    voice_quality_of(channel: &str => "Lobby") => "{channel}的{VOICE_QUALITY}", "{VOICE_QUALITY} of {channel}";
    /// A channel's voice quality, as its row shows it.
    voice_quality_is(level: &str => VOICE_HIGH.get()) => "{VOICE_QUALITY}：{level}", "{VOICE_QUALITY}: {level}";
    /// 跟随系统, and the device the system picks now.
    follow_system_device(name: &str => "USB") => "{FOLLOW_SYSTEM}（{name}）", "{FOLLOW_SYSTEM} ({name})";
    /// The saved device is gone, and the one that runs instead.
    device_fallback(active: &str => "MacBook") => "{DEVICE_MISSING}（当前：{active}）", "{DEVICE_MISSING} (now: {active})";
    /// Under this user's name in the key mode.
    hold_to_talk(key: &str => "F1") => "按住 {key} 说话", "Hold {key} to talk";
    mouse_button(number: u8 => 4) => "鼠标 {number}", "Mouse {number}";
    keypad(cap: &str => "1") => "小键盘 {cap}", "Keypad {cap}";
    /// A key with no name on its cap that the tables know.
    unnamed_key(usage: u16 => 0x64) => "按键 {usage:#04X}", "Key {usage:#04X}";
    confirm_remove_title(name: &str => "Ann") => "移出 {name}？", "Remove {name}?";
    confirm_remove_server_title(server: &str => "Hangzhou") => "移除服务器“{server}”？", "Remove server “{server}”?";
    confirm_ban_title(name: &str => "Ann") => "封禁 {name}？", "Ban {name}?";
    confirm_delete_channel_title(channel: &str => "Lobby") => "删除频道“{channel}”？", "Delete channel “{channel}”?";
    confirm_trust_again_title(server: &str => "Hangzhou") => "重新信任“{server}”？", "Trust “{server}” again?";
    confirm_remove_extension_title(name: &str => "Dice") => "移除扩展“{name}”？", "Remove extension “{name}”?";
    /// An offline member's status: when they were last online.
    last_seen(when: &str => "14:05") => "最后在线：{when}", "Last seen: {when}";
    /// Why a file went nowhere: it is over `max`, as `file_size` gives the
    /// most the server takes.
    file_too_large(max: &str => "100 MB") => "文件不能超过 {max}", "Files can be {max} at most";
    /// A pick, a paste or a drop held more than it may.
    only_first(most: usize => 10) => "一次最多 {most} 个，只取前 {most} 个", "{most} at most at once: only the first {most} were taken";
    /// Several of the images chosen for a set of stickers did not join it, and
    /// why the last one did not.
    not_added(failed: usize => 3, why: &str => IMAGE_TOO_LARGE.get()) => "{failed} 个表情未添加：{why}", "{failed} stickers not added: {why}";
    /// A sticker of a set, as a screen reader says it, by its place from 1.
    sticker_at(place: usize => 3) => "{STICKER} {place}", "{STICKER} {place}";
    /// The key that takes it out of the set, so.
    remove_sticker_at(place: usize => 3) => "{REMOVE_STICKER} {place}", "{REMOVE_STICKER} {place}";
    /// The line beside 正在重连: the wait to the next try.
    retry_in(left: &str => "3 s") => "{left} 后重试", "Retry in {left}";
    shares_screen(name: &str => "Ann") => "{name} 正在共享屏幕", "{name} is sharing their screen";
    shares_window(name: &str => "Ann") => "{name} 正在共享窗口", "{name} is sharing a window";
    shares_camera(name: &str => "Ann") => "{name} 正在共享摄像头", "{name} is sharing their camera";
    /// How far behind live a watch plays, for a screen reader.
    behind_live(seconds: u32 => 20) => "比直播晚 {seconds} 秒", "{seconds} seconds behind live";
    live_of(name: &str => "Ann") => "{name}的直播", "Share of {name}";
    in_channel(channel: &str => "Lobby") => "你在{channel}", "You are in {channel}";
    update_available(version: impl std::fmt::Display => "0.3.0") => "发现新版本 {version}", "Version {version} is available";
    new_version_badge(version: impl std::fmt::Display => "0.3.0") => "新版本 {version}", "v{version} available";
    /// An x label of the network chart.
    minutes_ago(n: u64 => 5) => "{n} 分钟前", "{n} min ago";
    /// An x label of the network chart.
    hours_ago(n: u64 => 1) => "{n} 小时前", "{n} h ago";
    /// The hover value of an hour's point: the mean of its round trips.
    mean_round_trip(ms: u32 => 28) => "平均 {ms} ms", "Avg {ms} ms";
    /// A loss: a point's on its tip, `—` when no voice came, or the
    /// signal's when the loss makes the link poor.
    loss_of(loss: &str => "1.2%") => "丢包 {loss}", "Loss {loss}";
    /// The admin who last approved a bot, at the foot of its card.
    added_by(name: &str => "Ann") => "由 {name} 添加", "Added by {name}";
    /// A command row of a bot's card, which writes it into the message
    /// field and sends nothing.
    fill_command(usage: &str => "/roll") => "填入 {usage}", "Insert {usage}";
}

/// Version string prefixed with `v`.
pub fn version_tag(version: impl std::fmt::Display) -> String {
    format!("v{version}")
}

/// Download progress label.
pub fn downloading_update(received: u64, total: u64) -> String {
    let pct = (received.saturating_mul(100) / total.max(1)).min(100);
    by(
        || format!("正在下载 {pct}%"),
        || format!("Downloading {pct}%"),
    )
}

/// What the phone's address field shows while empty: an address in the
/// form it takes.
pub fn address_example() -> String {
    format!("192.168.1.10:{DEFAULT_PORT}")
}

/// Where the call is, for the phone's floating window and the desktop's
/// tray: the channel, then the server.
pub fn bar_place(channel: &str, server: &str) -> String {
    if channel.is_empty() {
        server.to_owned()
    } else {
        format!("{channel} · {server}")
    }
}

/// A badge's count; past 99 only "99+".
pub fn count(n: usize) -> String {
    if n > 99 {
        "99+".to_owned()
    } else {
        n.to_string()
    }
}

pub fn write_to(channel: &str) -> String {
    if channel.is_empty() {
        WRITE.get().to_owned()
    } else {
        by(
            || format!("发消息到 {channel}"),
            || format!("Message {channel}"),
        )
    }
}

/// When an invite link expires, `ms` from now: in days, then in hours,
/// each rounded up, then within the hour.
pub fn expires_in(ms: u64) -> String {
    const HOUR: u64 = 60 * 60 * 1000;
    const DAY: u64 = 24 * HOUR;
    match ms {
        ms if ms > DAY => {
            let n = ms.div_ceil(DAY);
            by(
                || format!("{n} 天后过期"),
                || format!("Expires in {n} days"),
            )
        }
        ms if ms > HOUR => {
            let n = ms.div_ceil(HOUR);
            by(
                || format!("{n} 小时后过期"),
                || format!("Expires in {n} hours"),
            )
        }
        _ => by(
            || "1 小时内过期".to_owned(),
            || "Expires within an hour".to_owned(),
        ),
    }
}

/// A screen in the app's picker among several: its name, 主屏 for the
/// main one, and its size in pixels, which tell two of a model apart.
pub fn screen_among(name: &str, main: bool, (width, height): (u32, u32)) -> String {
    let main = if main {
        by(|| " · 主屏", || " · Main")
    } else {
        ""
    };
    format!("{name}{main} · {width}×{height}")
}

/// The call's line while this user watches a share on a server
/// out of view.
pub fn watching(name: &str) -> String {
    format!("{WATCHING} {name}")
}

/// Who watches this user's share, before `watch_verb`: two names at
/// most, then how many.
pub fn who_watches(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [a, b] => listed(&[a, b]),
        [a, b, ..] => {
            let more = names.len() - 2;
            by(
                || format!("{a}、{b} 等 {} 人", names.len()),
                || match more {
                    1 => format!("{a}, {b} and 1 other"),
                    _ => format!("{a}, {b} and {more} others"),
                },
            )
        }
    }
}

/// What `n` watchers do, after `who_watches`.
pub fn watch_verb(n: usize) -> &'static str {
    by(
        || "正在观看",
        || {
            if n == 1 {
                "is watching"
            } else {
                "are watching"
            }
        },
    )
}

/// Who watches this user's share, as one line.
pub fn watched_by(names: &[String]) -> String {
    let verb = watch_verb(names.len());
    match names {
        [] => NO_WATCHERS.get().to_owned(),
        // A count ends in 人, which takes the verb without a space.
        [_, _, _, ..] => by(
            || format!("{}{verb}", who_watches(names)),
            || format!("{} {verb}", who_watches(names)),
        ),
        _ => format!("{} {verb}", who_watches(names)),
    }
}

/// Who watches this user's share, every name, for a screen reader.
pub fn watched_by_all(names: &[String]) -> String {
    if names.is_empty() {
        return NO_WATCHERS.get().to_owned();
    }
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    format!("{} {}", listed(&names), watch_verb(names.len()))
}

/// A share option's button, 画质 or 帧率 or 码率, for a screen reader.
pub fn option_of(option: &str, choice: &str) -> String {
    spoken(&[option, choice])
}

/// A rate in megabits a second, with no needless decimals.
pub fn mbps(mbps: f64) -> String {
    format!("{} Mbps", (mbps * 10.0).round() / 10.0)
}

/// Pictures a second.
pub fn fps(fps: u32) -> String {
    format!("{fps} fps")
}

/// A picture's size in pixels.
pub fn resolution(width: u32, height: u32) -> String {
    format!("{width}×{height}")
}

/// A round trip in milliseconds.
pub fn round_trip(ms: u32) -> String {
    format!("{ms} ms")
}

/// Words with an aside after them: `a（b）` in Chinese, `a (b)` in
/// English.
fn aside(main: &str, aside: &str) -> String {
    by(
        || format!("{main}（{aside}）"),
        || format!("{main} ({aside})"),
    )
}

/// 自动 in the 观看画质 menu, with the layer that comes.
pub fn auto_getting(layer: &str) -> String {
    aside(AUTO.get(), layer)
}

/// A running layer of this user's share in the stats.
pub fn layer_rate(fps: &str, rate: &str) -> String {
    format!("{fps} · {rate}")
}

/// A share per thousand, as a percent with one decimal.
pub fn permille(permille: u32) -> String {
    format!("{}%", f64::from(permille) / 10.0)
}

/// A share per thousand as a percent's number, always with one decimal.
pub fn tenths(permille: u32) -> String {
    format!("{:.1}", f64::from(permille) / 10.0)
}

/// A loss as the panel and the signal write it: a percent with one
/// decimal.
pub fn percent(permille: u32) -> String {
    format!("{}{PERCENT}", tenths(permille))
}

/// What the stats row writes after a count of reconnects.
pub fn times(n: u32) -> String {
    by(
        || "次".to_owned(),
        || if n == 1 { "time" } else { "times" }.to_owned(),
    )
}

/// How long the session has been online: minutes, then hours and
/// minutes from the first hour.
pub fn connected_for(ms: u64) -> String {
    const MINUTE: u64 = 60 * 1000;
    let minutes = ms / MINUTE;
    let (h, m) = (minutes / 60, minutes % 60);
    match (h, m) {
        (0, 0) => JUST_CONNECTED.get().to_owned(),
        (0, m) => by(
            || format!("已连接 {m} 分钟"),
            || format!("Connected for {m} min"),
        ),
        (h, 0) => by(
            || format!("已连接 {h} 小时"),
            || format!("Connected for {h} h"),
        ),
        (h, m) => by(
            || format!("已连接 {h} 小时 {m} 分钟"),
            || format!("Connected for {h} h {m} min"),
        ),
    }
}

/// The network chart for a screen reader: the span's numbers, each
/// already written, with its unit.
pub fn link_summary(avg: &str, peak: &str, loss: &str, reconnects: u32) -> String {
    by(
        || format!("近期：平均延迟 {avg}，最高 {peak}，平均丢包 {loss}，重连 {reconnects} 次"),
        || {
            let times = if reconnects == 1 {
                "reconnect"
            } else {
                "reconnects"
            };
            format!(
                "Recent: average latency {avg}, peak {peak}, average loss {loss}, {reconnects} {times}"
            )
        },
    )
}

/// A relay bitrate and the largest picture a share through the relay
/// sends at it.
pub fn relay_choice(rate: &str, picture: &str) -> String {
    aside(rate, picture)
}

/// A modifier, by the side of the keyboard it is on.
pub fn side(left: bool, key: &str) -> String {
    let side = match (left, shown()) {
        (true, Lang::Zh) => "左",
        (false, Lang::Zh) => "右",
        (true, Lang::En) => "Left",
        (false, Lang::En) => "Right",
    };
    format!("{side} {key}")
}

/// The retry for a screen reader: what happens, why the last try failed,
/// then the wait.
pub fn reconnecting(why: Option<Word>, left: Option<&str>) -> String {
    let parts = [Some(RECONNECTING.get()), why.map(Word::get), left];
    spoken(&parts.into_iter().flatten().collect::<Vec<_>>())
}

/// Parts of one line, apart by a middle dot.
pub fn dotted(parts: &[&str]) -> String {
    let parts: Vec<&str> = parts.iter().copied().filter(|p| !p.is_empty()).collect();
    parts.join(" · ")
}

/// What a person plays, by the name `scene::game_name` gives it.
pub fn playing(game: &str) -> String {
    by(|| format!("正在玩 {game}"), || format!("Playing {game}"))
}

/// Whose a command in a message is, on a hover or a long press: its bot's
/// name, while the server lists the bot.
pub fn command_of(bot: Option<&str>) -> String {
    match bot {
        Some(bot) => by(|| format!("{bot}的命令"), || format!("{bot}'s command")),
        None => COMMAND.get().to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::language::speak_alone;

    /// Han characters and the full-width marks Chinese text uses.
    fn chinese(text: &str) -> bool {
        text.chars()
            .any(|c| matches!(c, '\u{2e80}'..='\u{9fff}' | '\u{ff00}'..='\u{ffef}'))
    }

    fn custom_formatters() -> Vec<(&'static str, String)> {
        let names = ["阿岚".to_owned(), "Bob".to_owned(), "Cy".to_owned()];
        vec![
            (
                "language_name",
                language_name(Language::System).get().to_owned(),
            ),
            ("file_size", file_size(3 * 1024 * 1024)),
            ("file_of", file_of("a.txt", "3 KB")),
            ("spoken", spoken(&["a", "b"])),
            ("call_place", call_place("Lobby", "Hangzhou")),
            ("did", did("Ann", ENTERED.get())),
            ("presence_more", presence_more(3)),
            ("adding_stickers", adding_stickers(3)),
            ("stickers_of", stickers_of(9, 200)),
            ("address_example", address_example()),
            ("bar_place", bar_place("Lobby", "Hangzhou")),
            ("count", count(120)),
            ("write_to", write_to("Lobby")),
            ("expires_in", expires_in(3 * 24 * 60 * 60 * 1000)),
            ("screen_among", screen_among("Studio", true, (1920, 1080))),
            ("watching", watching("Ann")),
            ("who_watches", who_watches(&names)),
            ("watch_verb", watch_verb(2).to_owned()),
            ("watched_by", watched_by(&names[1..])),
            ("watched_by_all", watched_by_all(&names[1..])),
            ("option_of", option_of(QUALITY.get(), "1080p")),
            ("mbps", mbps(2.5)),
            ("fps", fps(30)),
            ("resolution", resolution(1920, 1080)),
            ("round_trip", round_trip(12)),
            ("auto_getting", auto_getting("720p")),
            ("layer_rate", layer_rate("30 fps", "2 Mbps")),
            ("permille", permille(15)),
            ("tenths", tenths(50)),
            ("percent", percent(62)),
            ("times", times(2)),
            ("connected_for", connected_for(62 * 60 * 1000)),
            ("link_summary", link_summary("28 ms", "80 ms", "0.8%", 1)),
            ("relay_choice", relay_choice("8 Mbps", "1080p")),
            ("side", side(true, "Shift")),
            (
                "reconnecting",
                reconnecting(Some(FAILED_TIMEOUT), Some("3 s")),
            ),
            ("dotted", dotted(&["a", "", "b"])),
            ("playing", playing("Hades")),
            ("command_of", command_of(Some("Dice"))),
            ("version_tag", version_tag("0.3.0")),
            (
                "downloading_update",
                downloading_update(512 * 1024, 1024 * 1024),
            ),
        ]
    }

    fn formatters() -> Vec<(&'static str, String)> {
        let mut all = macro_formatters();
        all.extend(custom_formatters());
        all
    }

    #[test]
    fn every_word_reads_in_both_languages() {
        for (name, word) in ALL {
            let (zh, en) = (word.of(Lang::Zh), word.of(Lang::En));
            assert!(!zh.is_empty() && !en.trim().is_empty(), "{name}");
            assert!(!chinese(en), "{name}: Chinese in the English set: {en}");
            if name.ends_with("_FORMAT") {
                continue;
            }
            assert!(
                chinese(zh) || zh == en,
                "{name}: no Chinese in the Chinese set: {zh}"
            );
        }
        for neutral in [APP_NAME, NOT_KNOWN, ENGLISH] {
            assert!(!chinese(neutral), "{neutral}");
        }
    }

    #[test]
    fn every_formatter_writes_both_languages() {
        speak_alone(Lang::Zh);
        let zh = formatters();
        speak_alone(Lang::En);
        let en = formatters();
        speak_alone(Lang::Zh);
        for ((name, zh), (_, en)) in zh.iter().zip(&en) {
            assert!(!zh.is_empty() && !en.is_empty(), "{name}");
            // The sample names are the only Chinese an English line has.
            assert!(!chinese(&en.replace("阿岚", "")), "{name}: {en}");
        }
        let zh: std::collections::HashMap<_, _> = zh.into_iter().collect();
        assert_eq!(zh["speaking"], "Ann 正在说话");
        assert_eq!(zh["who_watches"], "阿岚、Bob 等 3 人");
        assert_eq!(zh["watched_by"], "Bob、Cy 正在观看");
        assert_eq!(zh["presence_more"], "另有 3 人");
        assert_eq!(zh["tenths"], "5.0");
        assert_eq!(zh["percent"], "6.2%");
        assert_eq!(zh["connected_for"], "已连接 1 小时 2 分钟");
        assert_eq!(
            zh["link_summary"],
            "近期：平均延迟 28 ms，最高 80 ms，平均丢包 0.8%，重连 1 次"
        );
    }

    #[test]
    fn the_time_online_reads_in_minutes_then_hours() {
        let minute = 60 * 1000;
        let read = |ms| connected_for(ms);
        assert_eq!(read(59_999), "刚刚连接");
        assert_eq!(read(42 * minute), "已连接 42 分钟");
        assert_eq!(read(120 * minute), "已连接 2 小时");
        speak_alone(Lang::En);
        let en = [read(42 * minute), read(135 * minute)];
        speak_alone(Lang::Zh);
        assert_eq!(en, ["Connected for 42 min", "Connected for 2 h 15 min"]);
    }

    #[test]
    fn every_formatter_is_listed() {
        let source = include_str!("strings.rs");
        let public: std::collections::BTreeSet<&str> = (source.lines())
            .take_while(|l| !l.starts_with("#[cfg(test)]"))
            .filter_map(|l| l.strip_prefix("pub fn "))
            .filter_map(|l| l.split(['(', '<']).next())
            .collect();
        let listed: std::collections::BTreeSet<&str> =
            custom_formatters().into_iter().map(|(n, _)| n).collect();
        assert_eq!(public, listed, "each formatter is tested in both languages");
    }

    #[test]
    fn english_counts_take_their_plural() {
        speak_alone(Lang::En);
        let names = |n: usize| -> Vec<String> { (0..n).map(|i| format!("m{i}")).collect() };
        let lines: Vec<String> = (0..5).map(|n| watched_by(&names(n))).collect();
        let all = watched_by_all(&names(3));
        speak_alone(Lang::Zh);
        assert_eq!(
            lines,
            [
                "No viewers",
                "m0 is watching",
                "m0 and m1 are watching",
                "m0, m1 and 1 other are watching",
                "m0, m1 and 2 others are watching",
            ]
        );
        assert_eq!(all, "m0, m1 and m2 are watching");
    }
}
