//! The user flows every app must have, by id. Each app's UI tests name
//! each id they drive, so a flow one app lacks fails the workspace gate.

macro_rules! define_flows {
    ($( $(#[$meta:meta])* $name:ident = $value:literal ),* $(,)?) => {
        $(
            $(#[$meta])*
            pub const $name: &str = $value;
        )*

        pub const FLOWS: &[&str] = &[
            $( $name ),*
        ];
    };
}

define_flows! {
    JOIN = "join",
    MUTE = "mute",
    SOUND_OFF = "sound_off",
    CHAT_SEND = "chat_send",
    PERSON_VOLUME = "person_volume",
    SERVER_SWITCH = "server_switch",
    /// No server yet: the name and the server, then the first room.
    FIRST_LAUNCH = "first_launch",
    /// 离开 disconnects; 加入 comes back.
    LEAVE = "leave",
    /// 按键说话: the mode, then talking while the key or the button is held.
    PUSH_TO_TALK = "push_to_talk",
    /// Join a members-only server with an invite link, and see refusal copy.
    INVITE_JOIN = "invite_join",
    /// The invite key copies a link valid for 14 days. 邀请链接… lists the
    /// invite links still open that this user sees, a member's own and an
    /// admin's every one, with who made each and when it expires; 撤销 ends
    /// one, which then lets no one in.
    INVITE_LINKS = "invite_links",
    /// A `howl:` link opened outside the app, at its launch or while it runs,
    /// opens the card that adds a server with the link in its field; 加入
    /// stays the user's.
    OPEN_LINK = "open_link",
    /// Admin grants/revokes admin, removes a member, or changes server
    /// settings.
    ADMIN_MANAGE = "admin_manage",
    /// The call bar's share key and its 共享, a pick in the picker, the 直播
    /// badge on this user's row, and 停止共享 in 我的直播. The phone's 共享屏幕
    /// key in the room page's call bar offers its screen or its camera, which
    /// pauses in the background.
    SHARE = "share",
    /// A press on a sharer's 直播 badge shows their screen in the main area
    /// (the phone: its tile on the room page, which a tap fills the page
    /// with), and 停止观看 goes back to the call.
    WATCH = "watch",
    /// 移除服务器, confirmed, forgets a saved server on this device; the next
    /// saved server shows, or with none the card that adds one.
    REMOVE_SERVER = "remove_server",
    /// A picture goes to the chat (the picker; the desktop also takes a paste
    /// and a drop), shows there, and opens whole.
    PICTURE = "picture",
    /// 身份: this user's avatar, chosen with the picker, shows as their face.
    AVATAR = "avatar",
    /// While sharing, the quality menu offers 原始 and each size that would
    /// shrink the source; a choice restarts the share at that size, and the
    /// sharer sees who watches. Desktop only.
    SHARE_QUALITY = "share_quality",
    /// 在新窗口中打开 moves a watched share to a window of its own, which
    /// has 总在最前; closing it puts the share back in the main area. Desktop
    /// only.
    POP_OUT = "pop_out",
    /// While watching, 共享音量 sets how loud the share plays, and 只对我静音
    /// silences it.
    SHARE_VOLUME = "share_volume",
    /// 共享声音, in the share key's popover on the desktop and its menu on
    /// the phone, turns the sound of this user's share off and on, before or
    /// during a share; it shows only where the device carries that sound.
    SHARE_SOUND = "share_sound",
    /// Data a later build wrote: the app says 数据来自更新版本的 Howl and
    /// 请更新 Howl, starts no core, and leaves the data as it is.
    NEWER_DATA = "newer_data",
    /// Scrolled up near its top, the chat asks for older messages, the top
    /// line says so, and the message in view stays in place as they come;
    /// at the first message the line says there are no more.
    OLDER_MESSAGES = "older_messages",
    /// An admin creates, renames, reorders and deletes (confirmed) channels
    /// in the server settings, and from a channel's menu; a refusal shows
    /// its notice.
    CHANNEL_ADMIN = "channel_admin",
    /// An admin moves someone online to another channel from the menu on
    /// their row or card (移动到).
    MOVE_USER = "move_user",
    /// An admin bans a member from their menu (封禁…), the address too if
    /// they chose it; the ban list shows the ban, and 解除封禁 lifts it.
    BAN = "ban",
    /// An admin mutes someone for everyone from their menu (禁麦): every
    /// member sees it on their row, and the server sends none of their voice
    /// until 解除禁麦. 移出通话 ends someone's call; they stay a member and
    /// join again.
    MODERATE = "moderate",
    /// A member who is no admin opens 成员 from the server menu: every
    /// member, offline ones too, with no admin action.
    MEMBER_LIST = "member_list",
    /// An admin's 允许凭地址加入 switch in the server settings; with it on,
    /// someone joins by the server's address alone, and a refusal shows on
    /// the server's card.
    OPEN_SERVER = "open_server",
    /// A saved server whose key changed offers 重新信任, which, once
    /// confirmed, joins the server at its address under its new key; the
    /// card stays until the address answers.
    TRUST_AGAIN = "trust_again",
    /// 帧率 and 码率 among the share's options, the current choice checked;
    /// a choice during a share starts it again at the new values.
    SHARE_OPTIONS = "share_options",
    /// While watching a share of more than one layer, 观看画质 offers 自动
    /// and each layer; 自动 names the layer that comes.
    WATCH_QUALITY = "watch_quality",
    /// 统计信息 shows a plate of numbers and charts over the watched share
    /// and over the preview, and hides it again.
    STATS = "stats",
    /// While sharing, this user's own card or tile shows the preview, which
    /// opens large beside any watched share.
    PREVIEW = "preview",
    /// In 语音激活, 激活阈值's meter follows the microphone, and a drag on
    /// its mark sets the threshold and turns 自动 off.
    VOICE_THRESHOLD = "voice_threshold",
    /// The menu of the macOS menu bar icon or the Windows tray icon: where
    /// the call is, 闭麦, 关闭声音 and 离开 as the call bar does them, 打开
    /// Howl, 设置… and 退出 Howl. In a call the icon is a microphone, red
    /// while muted or with the sound off. Desktop only.
    TRAY_MENU = "tray_menu",
    /// 关闭窗口后继续在后台运行, on by default: closing the main window keeps
    /// Howl and its call running, and the icon or the Dock shows it again;
    /// off, closing it quits. Desktop only.
    KEEP_RUNNING = "keep_running",
    /// 开机时启动 reads and changes the system's login item; a launch at
    /// login opens no window. Desktop only.
    LAUNCH_AT_LOGIN = "launch_at_login",
    /// 语言 in the settings: 跟随系统 speaks the system's language, Chinese
    /// for any Chinese one and English for any other; 中文 or English holds
    /// whatever the system speaks. A pick changes every word shown at once
    /// and holds for the next start.
    LANGUAGE = "language",
    /// 检查更新 in settings and the new-version banner: checks signed release
    /// metadata, downloads with SHA-256 verification, and starts install.
    CHECK_UPDATE = "check_update",
}
