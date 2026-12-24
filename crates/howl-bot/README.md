# howl-bot

`howl-bot` runs a plugin as an extension of a Howl server.
A plugin is a program in any language.
It reads one JSON object per line on stdin and writes one JSON object per line on stdout.
Its stderr is its log: the runner copies each line to its own stderr as `plugin: <line>`, and shows bytes that are not UTF-8 as `�`.

`examples/dice` is a complete plugin: it answers `/roll 2d20` with the rolls and their sum, and each message that mentions it with a roll of a die.
`examples/presence-webhook` forwards who comes online, goes offline, joins or leaves voice and changes channel to a webhook: see [The presence-webhook example](#the-presence-webhook-example).

## Run a plugin

The release archive needs no install. Run these commands in its top folder as `./howl-bot` (on Windows, `.\howl-bot.exe`), for example `./howl-bot run examples/dice --link -`.

1. An admin makes an extension link in the server's settings and gives it to you.
2. Register the plugin: `howl-bot run <plugin dir> --link -`, then paste the link and press Enter.
   `--link -` reads the link from stdin, so it stays out of the shell history and the process list.
   `--link 'howl://...'` also works, but other users of the machine can read the link in the process list until the runner ends.
   The bot connects at once with no scopes, so it is not in the online list yet.
3. An admin approves the scopes it asks for. The plugin gets `granted`.
   The runner prints the key's fingerprint, such as `3f2a 9c01 77de 0b45`, and the extension's page shows the same one: the admin checks that they match.
4. Later runs need no link: `howl-bot run <plugin dir>`.

`--state <dir>` holds the extension's key, which is its identity, and its server.
The default is `<plugin dir>/.howl-bot`. Keep it private: whoever has the key is the bot.
On Unix the runner writes a new key with mode 0600, and refuses to start when the key's mode lets other users read or write it.
On Windows it checks nothing: keep the state directory where only your account can read it.

The plugin runs under the runner's OS account, so it can read every file that account can read.
Run plugins that do not trust each other under separate OS accounts.
A state directory must not be readable by plugins of other owners.
The default state directory sits inside the plugin directory, which the plugin can read.

`howl-bot dev <plugin dir>` runs the plugin on a server of its own, in memory on loopback, with every scope of the manifest granted.
Each line you type is a chat message of a member named `dev`, and `@<name>` in it mentions the bot.
A line that starts with `/` and a command's name invokes that command.
Other users' messages print as `name: text`.

`--trace` logs each line to the plugin as `-> <line>` and each line from it as `<- <line>`, on stderr.
It works with `run` and `dev`.

## plugin.json

```json
{"api": 1, "name": "骰子", "version": "0.2.0", "run": ["python3", "dice.py"],
 "about": "掷骰子，结果发在频道里",
 "commands": [{"name": "roll", "args": "[NdM]", "about": "掷骰子，默认 1d6"}],
 "scopes": ["presence", "chat.mentions", "chat.commands", "chat.write"], "gates": []}
```

- `api`: the plugin API version. This runner supports 1 and refuses to start any other.
- `name`: the bot's name, at most 32 characters, on one line.
  The server refuses a name that a member or another extension has, in any case or width, or that holds `#` and four hex digits, as people's suffixes do; the runner then exits.
  A name changed after an admin approved the bot waits for an admin: until then the bot keeps the approved name.
- `version`: the plugin's own version, as admins see it.
- `run`: the program and its arguments. The runner starts it in the plugin directory.
  A program with a slash in it, such as `./bot`, is a path from that directory. One without is looked up in `PATH`.
  On Windows, `python3` is often only the Microsoft Store shortcut, which prints "Python was not found" and exits. The runner then restarts the plugin again and again, and the bot never answers. Install Python from the Microsoft Store, or set `run` to `["py", "dice.py"]` for the python.org installer.
- `about`: optional. What the bot does, at most 60 characters, on one line. Members see it.
- `commands`: optional. At most 16 commands that members type as `/name`, such as `/roll 2d20`.
  - `name`: 1 to 24 of `a-z`, `0-9`, `_` and `-`. Each command of the bot has its own.
  - `args`: optional. What the arguments look like, at most 32 characters, on one line.
  - `about`: optional. What the command does, at most 30 characters, on one line.

  `about` and every command's `name`, `args` and `about` take at most 3072 bytes of UTF-8 in all.
  The runner refuses to start when one of these limits is broken, and names the field.
  `about` and `commands` change without an admin's approval. Only a new name waits for one.
- `scopes`: what the plugin asks the server for. Admins grant some or all of them.
- `gates`: must be empty in api 1.

## Scopes

| Scope | Lets the bot |
|---|---|
| `presence` | show online, in the apps' list of bots, and `move` between channels |
| `chat.mentions` | hear each chat message that mentions it |
| `chat.read` | hear every chat message in every channel |
| `chat.write` | `say` in any channel |
| `chat.commands` | hear each chat message that invokes one of its commands |
| `presence.read` | see who is in voice: `voice` on each user, and the `voice` event |

Without a scope the bot still gets `hello`, `joined`, `left`, `moved`, `renamed` and `server`.
An action without its scope gets `denied` with `why` `no_scope`.
A bot never hears a message that a bot said, its own included.

## Lines

Rules for both directions:

1. Each line is one JSON object in UTF-8, ended by `\n`, at most 64 KiB. `t` is its type.
2. A user id is 64 hex digits. A channel id and a `seq` are numbers. Go by ids, never by names.
3. Ignore a `t` and a field you do not know. Within api 1, later runners only add types and fields.

### Events (runner to plugin)

`hello` comes first, and again after each reconnect, each restart of the plugin, and each `granted`.
It holds the whole state: drop what you kept before it.
`me.name` is the bot's name in `users`. A bot without `presence` is not in `users`: it gets the `name` of its `plugin.json`, even while a changed one waits for an admin.
`scopes` are the scopes granted now.

```json
{"t":"hello","api":1,"me":{"id":"9f2c…","name":"骰子"},"scopes":["presence","chat.mentions","chat.write"],"gates":[],"server":{"name":"自习室","channels":[{"id":1,"name":"Lobby"}]},"users":[{"id":"41ab…","name":"阿青","channel":1,"bot":false}]}
```

`chat`: a message the bot may hear. Its `text` is empty for a picture, a file or a sticker alone, and nothing tells which. `mentions_me` is true when a mention names the bot. `start` and `end` count bytes of the UTF-8 text.

```json
{"t":"chat","channel":1,"seq":1766000000123,"at":1766000000123,"from":{"id":"41ab…","name":"阿青","bot":false},"text":"@骰子 来一个","mentions":[{"user":"9f2c…","start":0,"end":7}],"mentions_me":true}
```

`command`: a message that invokes one of the bot's commands, with `chat.commands`.
It comes in place of `chat`, once, even when the bot also has `chat.read`.
`args` is the text after `/name`, without white space at either end.
Everyone in the channel sees the message.

```json
{"t":"command","channel":1,"seq":1766000000125,"at":1766000000125,"from":{"id":"41ab…","name":"阿青","bot":false},"name":"roll","args":"2d20"}
```

The online list and the server:

```json
{"t":"joined","user":{"id":"41ab…","name":"阿青","channel":1,"bot":false},"at":1766000000200}
{"t":"left","id":"41ab…","channel":2,"at":1766000000300}
{"t":"moved","id":"41ab…","channel":2,"from":1,"at":1766000000250}
{"t":"renamed","id":"41ab…","name":"青"}
{"t":"server","name":"自习室","channels":[{"id":1,"name":"Lobby"},{"id":2,"name":"Games"}]}
```

1. `at` is the server's time of the change, in ms since the Unix epoch.
2. `left` names the channel the user left. `moved` names the channel the user came `from`.
3. A server of Howl 0.1.6 or older sends no `at`, no `channel` in `left` and no `from`.
4. A user whose link drops, goes silent, or is closed by the server as too slow or for a bad message stays online to the bot for 30 s, in `hello` too. If the user connects again within that time, the bot gets no `left` and no `joined`. If not, `left` comes after 30 s, and its `at` is the time the link dropped. A bot's own link counts as dropped when its runner stops.
5. A user who disconnects on purpose makes `left` at once. So does a user the server refuses: kicked, removed, banned, or a bot an admin disabled.
6. A server of Howl 0.1.6 or older has no 30 s wait: `left` comes as soon as the link ends.
7. A server that restarts forgets who was online. Its `hello` holds only the users who are back already, and each other one makes `joined` as they connect again, often with no `left` before it.

`voice`: a user joined (`on` true) or left the voice of `channel`, and stays in the channel. Only with `presence.read`.
With `presence.read`, each user in `hello` and `joined` also has `voice`: true when the user is in the voice of their channel. A bot is never in voice.
A user who changes channel and voice at once, as when they connect again, makes `moved`, then `voice` in the new channel, with the same `at`.
A server of Howl 0.1.6 or older never sends `voice`.

```json
{"t":"voice","id":"41ab…","channel":1,"on":false,"at":1766000000400}
```

`granted`: an admin changed the scopes. A new `hello` follows, with what the new scopes show, such as `voice` after `presence.read` comes.
A server of Howl 0.1.6 or older sends no new `hello`.

```json
{"t":"granted","scopes":["presence","chat.mentions"]}
```

When a grant adds `presence`, a `joined` of the bot itself follows; when it takes `presence` away, a `left` of the bot itself follows.

`done` and `denied` answer an action that had a `re`. `seq` names the message a `say` stored.
`why` is `no_scope`, `no_channel` or another reason in snake case.
`invalid` means the runner did not send the action: the log says why.

```json
{"t":"done","re":1,"seq":1766000000124}
{"t":"denied","re":2,"why":"no_scope"}
```

### Actions (plugin to runner)

`say`: a chat message in `channel`. `re` and `mentions` are optional.
The text is 1 to 2000 characters and holds a character other than white space. Its only control character is `\n`.
Each mention spans `@` and a name in the text, in order, at most 8.

```json
{"t":"say","re":1,"channel":1,"text":"@阿青 🎲 4","mentions":[{"user":"41ab…","start":0,"end":7}]}
```

`move`: moves the bot to another channel. `re` is optional.

```json
{"t":"move","re":2,"channel":2}
```

A line that is not JSON, or an action of a known `t` that the server would refuse, is logged and skipped.

## The presence-webhook example

`examples/presence-webhook` (动态播报) POSTs each presence change to a webhook, such as a group chat robot.
It needs Python 3 and nothing else.
It asks only for `presence.read`. The admin sees 读取成员上下线和语音状态 ("Read who is online and in voice") on its page before approving.
It has no `presence` scope, so it never shows in a channel or the online list. It has no chat scopes: it reads no message and says nothing.

1. Set `url` in `examples/presence-webhook/config.json` to your webhook, and `format` to the robot it is, as in [Formats](#formats).
2. Run it as any plugin: `./howl-bot run examples/presence-webhook --link -`, and paste the extension link.
3. An admin approves `presence.read`. Until then the bot gets no `voice` events: it sends `online`, `offline` and `moved` only, and shows no one in voice.
   The approval brings the plugin a new `hello` with who is in voice, and from then on it sends changes of voice too.

`config.json`:

```json
{"url": "https://hooks.example.com/howl", "format": "json", "events": ["online", "offline", "voice_on", "voice_off", "moved"], "channels": [], "merge_seconds": 10}
```

- `url`: the webhook, `http://` or `https://`. Required.
- `format`: the body each POST has, as in [Formats](#formats). Left out: `json`.
- `events`: which changes to send. `online`, `offline`, `voice_on`, `voice_off` and `moved`. Empty or left out: all of them.
  Coming online into voice is one change, `online`, and quitting from voice is `offline`. Where `events` leaves that one out, the change is `voice_on` or `voice_off`.
- `channels`: channel names or ids. A change is sent when its channel is one of them; a move also when the channel it left is. Empty or left out: all channels.
- `merge_seconds`: changes within this many seconds of the first one go out together. Left out: `10`. `0` sends each change at once.

The plugin reads `config.json` when it starts. A bad one stops it with the reason in the log, and the runner starts it again as after a crash.

### Formats

A chat robot gets `text` below as a plain text message, one line per change.
`json` sends the whole POST, so it needs a receiver of your own.

A text longer than the robot takes goes in several messages, cut at line ends, in order.
A line too long alone is cut and ends in `…`.
The limits: 2048 bytes of UTF-8 (企业微信), 4096 characters (Telegram), 40 000 characters (Slack), and 20 000 bytes of JSON body (飞书, 钉钉).
The messages keep to each service's rate: one every 3 s (企业微信, 钉钉, Telegram), every 0.6 s (飞书), and every 1 s (Slack).

A name cannot mention anyone in the group.
Slack gets `&`, `<` and `>` as `&amp;`, `&lt;` and `&gt;`, and `"mrkdwn": false`, so that `<!channel>` is plain text.
The other robots get `<`, `>`, `&` and `@` in their full-width forms `＜`, `＞`, `＆` and `＠`, so that `<at user_id="all">` (飞书) and `<@id>` (企业微信) are plain text too.

| `format` | Robot | `url` to paste | Other keys |
|---|---|---|---|
| `json` | your own receiver | its URL | |
| `wecom` | 企业微信群机器人 | `https://qyapi.weixin.qq.com/cgi-bin/webhook/send?key=…` | |
| `feishu` | 飞书自定义机器人 | `https://open.feishu.cn/open-apis/bot/v2/hook/…` | |
| `dingtalk` | 钉钉自定义机器人 | `https://oapi.dingtalk.com/robot/send?access_token=…` | `secret` |
| `telegram` | Telegram bot | `https://api.telegram.org/bot<token>/sendMessage` | `chat_id` |
| `slack` | Slack incoming webhook | `https://hooks.slack.com/services/…` | |

1. Copy the robot's webhook address from the group's robot settings into `url`.
2. 钉钉 wants one security setting on each robot. Pick 加签 and put the `SEC…` string it shows in `secret`; the plugin signs each try. An IP allowlist also works, with no `secret`. Custom keywords do not suit: the lines hold no fixed word.
3. 飞书's security settings are optional. A keyword refuses lines without it, and the plugin does not make 签名校验's signature: leave both off, or use an IP allowlist.
4. Telegram: `chat_id` is the group's id, such as `-1001234567890`, or `@name` for a public channel. Add the bot to the group first.

A robot that answers 2xx with an error in the body counts as a failed POST, as any status but 2xx does: a nonzero `errcode` (企业微信, 钉钉), a nonzero `code` (飞书), or `"ok": false` (Telegram).
The log shows the status and the first 200 characters of the reply.
A redirect fails too: the plugin follows none. Put the address the redirect names in `url`.

### The POST

Each POST in `json` is a JSON object in UTF-8, the whole of a window however long:

```json
{"server": "开黑群", "at": 1766325490000, "text": "阿青、老陈 上线 · 大厅\n阿岚 从 大厅 移至 游戏",
 "events": [
  {"channel": "大厅", "event": "online", "user": {"id": "41ab…", "name": "阿青"}, "at": 1766325480000, "text": "阿青 上线 · 大厅"},
  {"channel": "大厅", "event": "online", "user": {"id": "52cd…", "name": "老陈"}, "at": 1766325485000, "text": "老陈 上线 · 大厅"},
  {"channel": "游戏", "event": "moved", "user": {"id": "63ef…", "name": "阿岚"}, "at": 1766325490000, "from": "大厅", "text": "阿岚 从 大厅 移至 游戏"}
 ]}
```

1. `server`: the server's name, or `null` when it has none. `at`: the time of the last change, in ms since the Unix epoch.
2. `text`: ready to show, one line per channel and phrase. People with the same phrase in the same channel share a line, as `阿青、老陈 上线`. More than three show as `阿青、老陈、小林等 5 人 上线`.
3. `events`: one entry per change, users in the order they first changed.
   - `event`: one of the names in `events` above. `channel`: the channel's name. `from`: the channel a `moved` user left.
   - `user`: the user's id and name. `at`: the time of the user's last change. `text`: the user's own line.
   - A user who changed channel and voice has two entries, `moved` and then `voice_on` or `voice_off`, with one line: 阿青 从 大厅 移至 游戏 并加入语音. With only one of the two in `events`, only that one shows.

Channels show by the name they had at the change, so a channel deleted or renamed after it still shows as it was.

The phrases are: 上线, 上线并加入语音, 下线, 加入语音, 离开语音, and 从 {channel} 移至 {channel}.
Within one window each user shows once, by their net change: their state before the first change and after the last one.

1. The two differ: the change from one to the other, as offline to in voice: 上线并加入语音. A change of channel and one of voice show both, joined by 并.
2. They are the same, and the user changed in between: the first change and the way back, joined by 后, as 上线后下线 or 下线后上线.

A user whose link drops shows offline only after 30 s, and not at all if they connect again within that time: the server holds `left` back.
Events while the bot's link is down are lost: the next `hello` holds the new state, and the plugin sends no change for it.
A server that restarts says `hello` before its members are back. The plugin keeps the state of each user the `hello` lacks for 60 s: one who connects again within that time shows only what changed, and nothing when nothing did.

A try of a POST ends after 5 s, from looking up the host to the last byte of the answer. A failed POST is tried again after 1, 2 and 4 s, and then dropped with a line in the log. Of a window in several messages, only the failed one goes again.
At most 64 windows wait for the webhook. Later ones are dropped and logged, so a slow webhook never stops the plugin from reading events.

`python3 examples/presence-webhook/test_forward.py` runs the plugin on sample events against a webhook on 127.0.0.1 and checks what it sends. It takes about 80 s.

## Failure rules

1. **Crash.** When the plugin ends, the runner starts it again after 1 s, then 2 s, 4 s, and so on up to 60 s. A run that lasts 60 s resets the wait to 1 s. The bot stays online meanwhile. Events meanwhile are lost: the new run gets `hello`.
2. **Hang.** The runner holds at most 256 lines that the plugin has not read. At the next line it kills the plugin and starts it again as after a crash.
   A plugin that closes its stdin and keeps running is killed and started again the same way.
3. **Flood.** The runner sends at most one action every 100 ms and one `move` every 2.5 s, within what the server reads. It drops no action: it reads the plugin's stdout only as fast as it sends, so a plugin that writes faster waits on its own stdout.
4. **Lost link.** The runner reconnects after 0.5 s, then 1, 2, 4, 8, 15 and 30 s, and then every 30 s. A link that held 30 s resets the wait. It sends again each action that the server had not answered. Events from while the link was down are lost: the next `hello` holds the state.
   The server keeps the `say` ids of the bot's last 256 messages while it runs, so a `say` sent again posts once. A server that restarted meanwhile may post it twice.
   The server lets one key link at most 20 times a minute and refuses more with `TooOften`. The runner then waits and tries again.
5. **Disabled.** An admin disabled the extension: the runner tries again every 60 s.
6. **Removed or unknown key.** The runner exits with a non-zero status and says why. A removed extension registers again only with a new extension link.
   The runner also exits so when the link is used up or expired, another runner logs in with the same key, an admin bans the IP address the runner connects from, the server is too old for extensions, or the program in `run` does not exist.
