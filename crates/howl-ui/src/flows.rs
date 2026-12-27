//! The user flows of the apps, by id. Each app's UI tests must name every
//! id, or the workspace gate fails; the phone's name those marked desktop
//! only as its exceptions.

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
    /// 断开连接 in the server menu disconnects; 加入 comes back.
    LEAVE = "leave",
    /// 离开语音 leaves the voice and stays connected: the chat reads and
    /// takes messages, and the user shows under 不在语音. 查看消息 shows a
    /// channel's chat, and opening a channel joins its voice. 加入语音
    /// brings the voice back in the channel shown.
    VOICE_OFF = "voice_off",
    /// 在线, 暂离 or 请勿打扰, and 状态文字: others see the dot and the text,
    /// and 请勿打扰 shows no message notifications on this device.
    STATUS = "status",
    /// The Steam game a person plays shows under their name in the channel
    /// tree and in their status line, and on the desktop on their card on
    /// the stage and in the card a press opens. On the desktop,
    /// 显示正在玩的游戏 in 个人资料, off by default, shows this user's where
    /// Howl can read it.
    NOW_PLAYING = "now_playing",
    /// 按键说话: the mode, then talking while the key or the button is held.
    PUSH_TO_TALK = "push_to_talk",
    /// Join a members-only server with an invite link, and see refusal copy.
    /// A member who opens a link that no longer works stays in and hears so.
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
    /// (the phone: on a page with the channel's chat, which goes back to
    /// its tile on the room page), and 停止观看 goes back to the call. On
    /// the phone 全屏 turns the page the way the picture lies.
    WATCH = "watch",
    /// The tile of a share this user does not watch shows its newest
    /// picture and the game its sharer plays.
    SHARE_PICTURE = "share_picture",
    /// 移除服务器, confirmed, forgets a saved server on this device; the next
    /// saved server shows, or with none the card that adds one.
    REMOVE_SERVER = "remove_server",
    /// A picture goes to the chat (the picker; the desktop also takes a paste
    /// and a drop), shows there, and opens whole.
    PICTURE = "picture",
    /// 个人资料: this user's avatar, chosen with the picker, shows as their face.
    AVATAR = "avatar",
    /// While sharing, the quality menu offers 原始 and each size that would
    /// shrink the source; a choice restarts the share at that size, and the
    /// sharer sees who watches. Desktop only.
    SHARE_QUALITY = "share_quality",
    /// 在新窗口中打开 moves a watched share to a window of its own, which
    /// has 总在最前; closing it puts the share back in the main area. Desktop
    /// only.
    POP_OUT = "pop_out",
    /// While watching, 共享音量 sets how loud the share plays, and 只对我静音,
    /// or 关闭共享声音 on the desktop's bar, silences it.
    SHARE_VOLUME = "share_volume",
    /// 共享声音, in the share key's popover on the desktop and its menu on
    /// the phone, turns the sound of this user's share off and on, before or
    /// during a share; it shows only where the device carries that sound.
    SHARE_SOUND = "share_sound",
    /// Data a later build wrote: the app says 数据来自更新版本的 Howl and
    /// 请更新 Howl, starts no core, and leaves the data as it is. 打开发布页
    /// opens the newest release in the browser.
    NEWER_DATA = "newer_data",
    /// Data that does not open, as a damaged file: the app says 无法打开
    /// Howl 的数据 and what to do, and leaves the data as it is. On the
    /// desktop closing that window ends the app.
    UNREADABLE_DATA = "unreadable_data",
    /// The core died while the app ran: in place of all it showed, the app
    /// says Howl 出错，通话和消息已停止 and 请重新启动 Howl. The desktop
    /// opens its window for it, and closing that ends the app.
    CORE_DIED = "core_died",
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
    /// A member who is no admin opens 成员 from the server menu: the
    /// members online, with no admin action.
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
    /// 试音, beside the meter out of voice: it starts, its label turns to
    /// 停止试音, and a press or closing the page ends it. On an output
    /// whose type does not say where it plays, a press asks first. In
    /// voice, or on the loudspeaker, it is off and says why.
    MIC_TEST = "mic_test",
    /// The menu of the macOS menu bar icon or the Windows tray icon: where
    /// the call is, 闭麦 and 关闭声音 as the call bar does them, 断开连接 of
    /// the call's server, or out of voice of the server in view, 打开
    /// Howl, 设置… and 退出 Howl. In a call the icon is a microphone, red
    /// while muted, or a red speaker with the sound off. Desktop only.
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
    /// The server marks a bot: 机器人 beside its name in the channel tree,
    /// which lists the bots in a group of their own after the people, and
    /// on its chat messages; its coming and going plays no cue and shows
    /// no notice.
    BOT_MARK = "bot_mark",
    /// `@` in the message field lists who is online: the people in the
    /// chat's channel, then the others, then the bots, filtered as the
    /// user types. A pick writes the mention, which reaches the one
    /// picked.
    MENTION_LIST = "mention_list",
    /// 添加扩展 in the server settings' 扩展 page, an admin's only: makes and
    /// copies a link that registers one extension, once, within 1 day.
    ADD_EXTENSION = "add_extension",
    /// Every member sees the extensions apart from the members, each with
    /// its state and permissions; an admin opens one to 批准 the
    /// permissions it asks for with a switch each, 停用 or 启用 it, or
    /// 移除扩展 once confirmed.
    APPROVE_EXTENSION = "approve_extension",
    /// 个人资料: 导出身份… seals this user's key with a passphrase typed twice
    /// into a file the user keeps; 导入身份… opens one with its passphrase
    /// and, once confirmed, makes this device that user, which signs out
    /// the other device. The identity in use already changes nothing.
    IDENTITY_FILE = "identity_file",
    /// The room's title, with the signal by it, opens 网络: the latency
    /// now, its trend over 10 分钟 or 1 小时 with the loss, and the span's
    /// numbers; and that voice cannot reach the server, while it cannot.
    NETWORK = "network",
    /// `/` at the start of the message field lists the commands of the
    /// bots that hear them, filtered as the user types; a name two bots
    /// declare is a row of each. A pick writes the command and sends the
    /// message to that bot, and the command shows as a chip in the chat.
    COMMAND_LIST = "command_list",
    /// A press on a bot, in the channel tree, the chat, the notifications
    /// or a member's extension list, opens its card: what it does, its
    /// commands, what it may do and who added it. A command opens the
    /// chat with `/name ` in the field and sends nothing; an online admin
    /// goes on with 管理扩展. A bot takes no voice card and opens no
    /// volume.
    BOT_CARD = "bot_card",
    /// A message's menu, from a right click, the keys over it or a long
    /// press: 回复 puts a line over the field that says what the draft
    /// answers, until it is sent, dropped or its original is recalled. A
    /// reply shows what it answers, and a press there goes to it, also to
    /// one older than those shown.
    REPLY = "reply",
    /// 撤回 in this user's own message's menu, or an admin's 删除 in
    /// another's, takes it from everyone: a gray line stands in its place,
    /// and a reply to it says its original was recalled.
    RECALL = "recall",
    /// The key in the field opens the server's stickers, and a press on one
    /// sends it at once and closes them. A text and a reply under way: the
    /// text stays, the reply goes with the sticker.
    STICKER_SEND = "sticker_send",
    /// 添加到我的表情 in the menu of another's sticker puts it under 我的, and
    /// the menu offers it no more. Its 删除表情 there takes it out.
    STICKER_KEEP = "sticker_keep",
    /// An admin adds several images to the server's set at once on its
    /// settings page, which says how many are left, and removes one.
    STICKER_SET = "sticker_set",
}
