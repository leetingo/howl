# Forwards who comes online, goes offline, joins or leaves voice and
# changes channel to the webhook in config.json. Events within
# `merge_seconds` go out together, each user's net change once.
import base64
import hashlib
import hmac
import http.client
import json
import queue
import socket
import sys
import threading
import time
import urllib.parse

EVENTS = ("online", "offline", "voice_on", "voice_off", "moved")
# `json` is the whole POST, for a receiver of your own. The others are chat
# robots, which get the ready text as a plain text message.
FORMATS = ("json", "wecom", "feishu", "dingtalk", "telegram", "slack")
# One try of a POST, from looking up the host to the reply's last byte,
# ends after this long.
TIMEOUT = 5
# Waits before the second, third and fourth try. Then the POST is dropped.
RETRY_WAITS = (1, 2, 4)
# Windows that wait for the webhook. More are dropped, so a dead webhook
# never stops the plugin from reading its events.
BACKLOG = 64
# The most of a reply the plugin reads. Telegram's answer repeats the
# message, up to about 25 KB.
MAX_REPLY = 64 * 1024
# What each robot's limit counts, and the limit: the text's UTF-8 bytes
# (企业微信), its UTF-16 units, which are its characters or more
# (Telegram, Slack), or the whole JSON body's bytes (飞书, 钉钉).
LIMITS = {
    "wecom": ("bytes", 2048),
    "telegram": ("units", 4096),
    "slack": ("units", 40000),
    "feishu": ("body", 20000),
    "dingtalk": ("body", 20000),
}
# Seconds from one POST to the next, within each service's rate: 20 a
# minute for 企业微信, 钉钉 and a Telegram group; 5 a second and 100 a
# minute for 飞书; 1 a second for Slack.
SPACING = {"json": 0, "wecom": 3, "dingtalk": 3, "telegram": 3, "feishu": 0.6, "slack": 1}
# A server that restarts says `hello` before its members are back. One who
# connects again within this many seconds of it counts as never gone: an
# app waits up to 30 s between its tries.
RETURN_WAIT = 60
# A name holds what it likes: these marks would mention people in the
# robots that parse them, as `<at user_id="all">` in 飞书, `<@id>` in
# 企业微信 and `@name` in Telegram. Their full-width forms read the same
# and mention no one.
FULL_WIDTH = str.maketrans({"<": "＜", ">": "＞", "&": "＆", "@": "＠"})


def log(text):
    print(text, file=sys.stderr, flush=True)


class Target:
    """Where and how the POSTs go."""

    def __init__(self, config):
        self.url = config.get("url", "")
        if not self.url.startswith(("http://", "https://")):
            raise ValueError("url must start with http:// or https://")
        if not urllib.parse.urlsplit(self.url).hostname:
            raise ValueError("url has no host")
        self.format = config.get("format", "json")
        if self.format not in FORMATS:
            raise ValueError("unknown format %r: use %s" % (self.format, ", ".join(FORMATS)))
        self.chat_id = config.get("chat_id")
        if self.format == "telegram" and self.chat_id is None:
            raise ValueError("format telegram needs chat_id")
        if self.format != "telegram" and self.chat_id is not None:
            raise ValueError("chat_id goes with format telegram only")
        self.secret = config.get("secret")
        if self.secret is not None and self.format != "dingtalk":
            raise ValueError("secret goes with format dingtalk only")

    def message(self, text):
        """The robot's plain text message of `text`."""
        if self.format == "slack":
            # Slack's own escapes, the only ones it decodes. Plain
            # "@channel" mentions no one without `link_names`.
            text = text.replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;")
            return {"text": text, "mrkdwn": False}
        text = text.translate(FULL_WIDTH)
        if self.format in ("wecom", "dingtalk"):
            return {"msgtype": "text", "text": {"content": text}}
        if self.format == "feishu":
            return {"msg_type": "text", "content": {"text": text}}
        return {"chat_id": self.chat_id, "text": text}

    def fits(self, text):
        """Whether `text` goes in one message of the robot."""
        measure, limit = LIMITS[self.format]
        message = self.message(text)
        if measure == "body":
            return len(encode(message)) <= limit
        sent = message["text"]["content"] if self.format == "wecom" else message["text"]
        if measure == "bytes":
            return len(sent.encode("utf-8")) <= limit
        return len(sent.encode("utf-16-le")) // 2 <= limit

    def requests(self, body):
        """The bodies of the POSTs that carry `body`: the whole of it for
        `json`, else its text in messages that each fit the robot, cut at
        line ends, in order."""
        if self.format == "json":
            return [encode(body)]
        pieces = []
        for line in body["text"].split("\n"):
            line = self.shortened(line)
            if pieces and self.fits(pieces[-1] + "\n" + line):
                pieces[-1] += "\n" + line
            else:
                pieces.append(line)
        return [encode(self.message(piece)) for piece in pieces]

    def shortened(self, line):
        """`line`, or as much of it as fits with "…" after it."""
        if self.fits(line):
            return line
        # A start of `short` characters fits; one of `long` does not.
        short, long = 0, len(line)
        while long - short > 1:
            mid = (short + long) // 2
            if self.fits(line[:mid] + "…"):
                short = mid
            else:
                long = mid
        return line[:short] + "…"


def load_config():
    with open("config.json", encoding="utf-8") as f:
        config = json.load(f)
    target = Target(config)
    events = config.get("events") or list(EVENTS)
    unknown = [e for e in events if e not in EVENTS]
    if unknown:
        raise ValueError("unknown events %s: use %s" % (unknown, ", ".join(EVENTS)))
    merge = config.get("merge_seconds", 10)
    if not isinstance(merge, (int, float)) or merge < 0:
        raise ValueError("merge_seconds must be a number of 0 or more")
    return target, set(events), set(config.get("channels") or []), merge


class Howl:
    """What the plugin knows of the server, from `hello`, the events, and
    the `last` one of these before the `hello`."""

    def __init__(self, hello, last=None):
        self.me = hello["me"]["id"]
        self.server(hello["server"])
        # A user's state: None when offline, else (channel id, in voice),
        # with in voice None while unknown: a bot without presence.read
        # gets no `voice`.
        self.states = {}
        self.names = {}
        for u in hello["users"]:
            self.states[u["id"]] = (u["channel"], u.get("voice"))
            self.names[u["id"]] = u["name"]
        # Who was online before the `hello` and is not in it: their state
        # then, and until when it counts.
        self.away = {}
        if last is not None:
            now = time.monotonic()
            before = {id: (state, now + RETURN_WAIT) for id, state in last.states.items() if state}
            before.update((id, kept) for id, kept in last.away.items() if now < kept[1])
            self.away = {id: kept for id, kept in before.items() if id not in self.states}

    def server(self, server):
        self.name = server["name"]
        self.channels = {c["id"]: c["name"] for c in server["channels"]}

    def channel(self, id):
        return self.channels.get(id, "频道 %d" % id)

    def apply(self, event):
        """The user whose state `event` sets, their old state and the new
        one, or None."""
        t = event["t"]
        if t == "server":
            self.server(event)
            return None
        if t == "renamed":
            self.names[event["id"]] = event["name"]
            return None
        if t == "joined":
            user = event["user"]
            id, new = user["id"], (user["channel"], user.get("voice"))
            self.names[id] = user["name"]
            old, until = self.away.pop(id, (None, 0))
            if time.monotonic() >= until:
                old = self.states.get(id)
        else:
            id = event.get("id")
            old = self.states.get(id)
            if old is None:
                return None
            if t == "left":
                new = None
            elif t == "moved":
                new = (event["channel"], old[1])
            elif t == "voice":
                new = (event["channel"], event["on"])
            else:
                return None
        if id == self.me:
            return None
        self.states[id] = new
        return id, old, new


def changes(a, b, events):
    """What changed from state `a` to state `b`: (event, channel id, from
    channel id) each, a move before a change of voice. Coming online into
    voice and quitting from it are one change each: of voice when `events`
    leaves out `online` or `offline`."""
    if a == b:
        return []
    if a is None:
        return [("voice_on" if b[1] and "online" not in events else "online", b[0], None)]
    if b is None:
        return [("voice_off" if a[1] and "offline" not in events else "offline", a[0], None)]
    found = []
    if a[0] != b[0]:
        found.append(("moved", b[0], a[0]))
    if a[1] != b[1] and b[1] is not None:
        found.append(("voice_on" if b[1] else "voice_off", b[0], None))
    return found


def line(names, phrase, channel):
    """A line of text: "阿青、老陈 上线 · 大厅"; one of a move, which names
    its own channels, has no `channel`."""
    if len(names) > 3:
        who = "、".join(names[:3]) + "等 %d 人" % len(names)
    else:
        who = "、".join(names)
    if channel is None:
        return "%s %s" % (who, phrase)
    return "%s %s · %s" % (who, phrase, channel)


class Window:
    """Each user's states from the first event of a window on, in the order
    users first changed."""

    def __init__(self):
        self.paths = {}
        self.at = {}
        # Each channel's name at the last event that named it, so that one
        # deleted or renamed later in the window shows as it was.
        self.channels = {}

    def add(self, howl, id, old, new, at):
        self.paths.setdefault(id, [old]).append(new)
        self.at[id] = at
        for state in (old, new):
            if state is not None:
                self.channels[state[0]] = howl.channel(state[0])

    def channel(self, id):
        return self.channels.get(id, "频道 %d" % id)

    def say(self, found, state):
        """The phrase of the changes `found` that end in `state`, and the
        channel its line names."""
        phrases = []
        for event, channel, came_from in found:
            if event == "online":
                phrases.append("上线并加入语音" if state[1] else "上线")
            elif event == "offline":
                phrases.append("下线")
            elif event == "moved":
                phrases.append("从 %s 移至 %s" % (self.channel(came_from), self.channel(channel)))
            else:
                phrases.append("加入语音" if event == "voice_on" else "离开语音")
        moved = any(event == "moved" for event, _, _ in found)
        return " 并".join(phrases), None if moved else self.channel(found[-1][1])

    def body(self, howl, events, channels):
        """The POST body, or None when nothing passes the filters.

        Each user shows once, by the net change from the state before
        their first event to the last one, its channel and its voice each
        judged alone. A user back where they began, who changed in
        between, shows the first change and the way back, as "上线后下线".
        """

        def passes(change):
            event, channel, came_from = change
            if event not in events:
                return False
            shown = {channel, self.channel(channel)}
            if came_from is not None:
                shown |= {came_from, self.channel(came_from)}
            return not channels or bool(shown & channels)

        users = []
        for id, path in self.paths.items():
            start, end = path[0], path[-1]
            if start != end:
                kept = [c for c in changes(start, end, events) if passes(c)]
                if not kept:
                    continue
                phrase, channel = self.say(kept, end)
            else:
                between = [s for s in path if s != start]
                if not between:
                    continue
                back = changes(between[0], end, events)
                kept = [c for c in back if passes(c)]
                if not kept:
                    continue
                there, _ = self.say(changes(start, between[0], events), between[0])
                phrase, channel = self.say(back, end)
                phrase = there + "后" + phrase
            users.append((id, kept, phrase, channel))
        if not users:
            return None
        items = []
        # People with the same phrase in the same channel share a line.
        groups = {}
        for id, kept, phrase, channel in users:
            name = howl.names.get(id, id[:8])
            groups.setdefault((phrase, channel), []).append(name)
            for event, at_channel, came_from in kept:
                item = {
                    "channel": self.channel(at_channel),
                    "event": event,
                    "user": {"id": id, "name": name},
                    "at": self.at[id],
                }
                if came_from is not None:
                    item["from"] = self.channel(came_from)
                item["text"] = line([name], phrase, channel)
                items.append(item)
        text = "\n".join(line(names, *key) for key, names in groups.items())
        return {
            "server": howl.name,
            "at": max(item["at"] for item in items),
            "text": text,
            "events": items,
        }


def encode(message):
    return json.dumps(message, ensure_ascii=False).encode("utf-8")


def refusal(format, reply):
    """The reply of a robot that answers 2xx but did not send the message,
    or None. Slack and the robots' other failures use the HTTP status."""
    if format in ("json", "slack"):
        return None
    try:
        answer = json.loads(reply)
    except ValueError:
        answer = None
    if not isinstance(answer, dict):
        return reply[:200]
    if format == "telegram":
        failed = answer.get("ok") is not True
    else:
        # DingTalk's documented reply holds errcode as the string "0".
        failed = str(answer.get("code" if format == "feishu" else "errcode")) != "0"
    return reply[:200] if failed else None


def signed(url, secret):
    """`url` with DingTalk's signature: valid for an hour, so it is made
    for each try."""
    timestamp = str(round(time.time() * 1000))
    text = "%s\n%s" % (timestamp, secret)
    digest = hmac.new(secret.encode(), text.encode(), hashlib.sha256).digest()
    sign = urllib.parse.quote_plus(base64.b64encode(digest))
    return "%s%stimestamp=%s&sign=%s" % (url, "&" if "?" in url else "?", timestamp, sign)


HEADERS = {"Content-Type": "application/json; charset=utf-8", "User-Agent": "howl-presence-webhook"}


def attempt(url, data, read):
    """POSTs `data` to `url` once: the HTTP status and the start of the
    reply, which is read when `read` or the status is not 2xx. The whole
    try ends within TIMEOUT, however slowly the webhook answers."""
    parts = urllib.parse.urlsplit(url)
    kind = http.client.HTTPSConnection if parts.scheme == "https" else http.client.HTTPConnection
    connection = kind(parts.hostname, parts.port, timeout=TIMEOUT)
    path = (parts.path or "/") + ("?" + parts.query if parts.query else "")
    result = []

    def run():
        try:
            connection.request("POST", path, body=data, headers=HEADERS)
            response = connection.getresponse()
            ok = 200 <= response.status < 300
            reply = response.read(MAX_REPLY) if read or not ok else b""
            result.append((response.status, reply.decode("utf-8", "replace")))
        except Exception as e:
            result.append(e)

    # A socket timeout bounds each read, not the try: a webhook that
    # trickles its reply, or a name lookup that hangs, would hold the
    # sender. So the try runs aside and is cut off at the deadline.
    worker = threading.Thread(target=run, daemon=True)
    worker.start()
    worker.join(TIMEOUT)
    if worker.is_alive():
        sock = connection.sock
        if sock is not None:
            try:
                sock.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass
        raise TimeoutError("no whole answer within %d s" % TIMEOUT)
    connection.close()
    if isinstance(result[0], Exception):
        raise result[0]
    return result[0]


def post(target, data):
    url = signed(target.url, target.secret) if target.secret else target.url
    status, reply = attempt(url, data, target.format != "json")
    # A redirect fails too: following one would send no body.
    if not 200 <= status < 300:
        raise RuntimeError("the webhook answered HTTP %d %s" % (status, reply[:200]))
    problem = refusal(target.format, reply)
    if problem is not None:
        raise RuntimeError("the webhook answered %s" % problem)


def send_all(target, waiting):
    """POSTs each window that waits, in order, each piece within the
    robot's rate, and tries each failed piece again alone."""
    next_at = 0
    while True:
        body = waiting.get()
        for data in target.requests(body):
            for tries, wait in enumerate(RETRY_WAITS + (None,), 1):
                time.sleep(max(0, next_at - time.monotonic()))
                next_at = time.monotonic() + SPACING[target.format]
                try:
                    post(target, data)
                    break
                except Exception as e:
                    if wait is None:
                        log("dropped a POST after %d tries: %s" % (tries, e))
                    else:
                        log("POST failed, trying again in %d s: %s" % (wait, e))
                        time.sleep(wait)


def read_lines(lines):
    # Bytes in: the lines are UTF-8 whatever the locale says.
    for raw in sys.stdin.buffer:
        lines.put(raw)
    lines.put(None)


def main():
    # The runner reads UTF-8, whatever the locale says.
    sys.stderr.reconfigure(encoding="utf-8", errors="backslashreplace")
    try:
        target, events, channels, merge = load_config()
    except (OSError, ValueError) as e:
        log("config.json: %s" % e)
        sys.exit(1)
    waiting = queue.Queue(BACKLOG)
    threading.Thread(target=send_all, args=(target, waiting), daemon=True).start()
    lines = queue.Queue()
    threading.Thread(target=read_lines, args=(lines,), daemon=True).start()

    howl = None
    window, due = Window(), None

    def flush():
        nonlocal window, due
        body = window.body(howl, events, channels) if howl else None
        window, due = Window(), None
        if body is None:
            return
        try:
            waiting.put_nowait(body)
        except queue.Full:
            log("dropped a window: %d wait for the webhook" % BACKLOG)

    while True:
        try:
            timeout = None if due is None else max(0, due - time.monotonic())
            raw = lines.get(timeout=timeout)
        except queue.Empty:
            flush()
            continue
        if raw is None:
            flush()
            return
        event = json.loads(raw)
        if event.get("t") == "hello":
            flush()
            howl = Howl(event, howl)
            continue
        if howl is None:
            continue
        changed = howl.apply(event)
        if changed is None:
            continue
        id, old, new = changed
        window.add(howl, id, old, new, event.get("at") or int(time.time() * 1000))
        if due is None:
            due = time.monotonic() + merge
        if merge == 0:
            flush()


if __name__ == "__main__":
    main()
