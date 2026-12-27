# Runs forward.py on sample event lines against a webhook on 127.0.0.1 and
# checks what it POSTs. Run: python3 test_forward.py
import base64
import hashlib
import hmac
import http.server
import importlib.util
import json
import os
import queue
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
import unittest
import urllib.parse
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
_spec = importlib.util.spec_from_file_location("forward", os.path.join(HERE, "forward.py"))
forward = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(forward)
ME = "9f" * 32
ANN, BOB, CAT, DAN, EVE = ("%02x" % n * 32 for n in range(1, 6))
NAMES = {ANN: "阿青", BOB: "小明", CAT: "老陈", DAN: "小林", EVE: "阿岚"}
HELLO = {
    "t": "hello",
    "api": 1,
    "me": {"id": ME, "name": "动态播报"},
    "scopes": ["presence.read"],
    "gates": [],
    "server": {"name": "开黑群", "channels": [{"id": 1, "name": "大厅"}, {"id": 2, "name": "游戏"}]},
    "users": [{"id": ANN, "name": "阿青", "channel": 1, "bot": False, "voice": False}],
}


def joined(id, channel=1, voice=False, at=1000):
    user = {"id": id, "name": NAMES[id], "channel": channel, "bot": False, "voice": voice}
    return {"t": "joined", "user": user, "at": at}


def left(id, channel=1, at=1000):
    return {"t": "left", "id": id, "channel": channel, "at": at}


def voice(id, on, channel=1, at=1000):
    return {"t": "voice", "id": id, "channel": channel, "on": on, "at": at}


def moved(id, channel, came_from, at=1000):
    return {"t": "moved", "id": id, "channel": channel, "from": came_from, "at": at}


class Webhook:
    """A webhook on 127.0.0.1 that keeps each body it gets. `answer` picks
    the reply to each request by its number, a status or a status and a
    body, and may wait first."""

    def __init__(self, answer=lambda n: 204):
        self.bodies = queue.Queue()
        # When each body came, by time.monotonic().
        self.times = queue.Queue()
        # The path and headers of each request, in step with `bodies`.
        self.requests = queue.Queue()
        self.count = 0
        self.gets = 0
        hook = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def do_POST(self):
                size = int(self.headers["Content-Length"])
                body = json.loads(self.rfile.read(size).decode("utf-8"))
                hook.count += 1
                hook.requests.put((self.path, dict(self.headers)))
                hook.times.put(time.monotonic())
                hook.bodies.put(body)
                reply = answer(hook.count)
                status, data, *more = reply if isinstance(reply, tuple) else (reply, b"")
                self.send_response(status)
                self.send_header("Content-Length", str(len(data)))
                for name, value in more:
                    self.send_header(name, value)
                self.end_headers()
                self.wfile.write(data)

            def do_GET(self):
                hook.gets += 1
                self.send_response(200)
                self.send_header("Content-Length", "0")
                self.end_headers()

            def log_message(self, *args):
                pass

        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.server.daemon_threads = True
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.url = "http://127.0.0.1:%d/hook" % self.server.server_address[1]

    def next(self, within=3):
        return self.bodies.get(timeout=within)

    def none(self, within):
        try:
            body = self.bodies.get(timeout=within)
        except queue.Empty:
            return
        raise AssertionError("an extra POST: %s" % body)

    def close(self):
        self.server.shutdown()
        self.server.server_close()


class Plugin:
    """forward.py in a folder of its own with `config`, which sends each
    change at once unless it sets `merge_seconds`."""

    def __init__(self, config):
        config = dict({"merge_seconds": 0}, **config)
        self.dir = tempfile.mkdtemp()
        shutil.copy(os.path.join(HERE, "forward.py"), self.dir)
        with open(os.path.join(self.dir, "config.json"), "w", encoding="utf-8") as f:
            json.dump(config, f)
        self.process = subprocess.Popen(
            [sys.executable, "forward.py"],
            cwd=self.dir,
            stdin=subprocess.PIPE,
            stderr=subprocess.PIPE,
            # As Python on a Chinese Windows.
            env=dict(os.environ, PYTHONIOENCODING="gbk"),
        )

    def send(self, *events):
        for event in events:
            self.process.stdin.write(json.dumps(event, ensure_ascii=False).encode() + b"\n")
        self.process.stdin.flush()

    def end(self):
        """Closes stdin and returns the log, which is UTF-8."""
        self.process.stdin.close()
        log = self.process.stderr.read().decode()
        self.process.stderr.close()
        self.process.wait(timeout=10)
        shutil.rmtree(self.dir)
        return log


class Forward(unittest.TestCase):
    def setUp(self):
        self.hook = Webhook()

    def tearDown(self):
        self.hook.close()

    def start(self, **config):
        plugin = Plugin(dict({"url": self.hook.url}, **config))
        self.addCleanup(plugin.end)
        plugin.send(HELLO)
        return plugin

    def test_each_event_posts_alone_without_merging(self):
        plugin = self.start()
        plugin.send(voice(ANN, True, at=1500))
        self.assertEqual(
            self.hook.next(),
            {
                "server": "开黑群",
                "at": 1500,
                "text": "阿青 加入语音 · 大厅",
                "events": [
                    {
                        "channel": "大厅",
                        "event": "voice_on",
                        "user": {"id": ANN, "name": "阿青"},
                        "at": 1500,
                        "text": "阿青 加入语音 · 大厅",
                    }
                ],
            },
        )
        plugin.send(moved(ANN, 2, 1))
        body = self.hook.next()
        self.assertEqual(body["text"], "阿青 从 大厅 移至 游戏")
        self.assertEqual(body["events"][0]["event"], "moved")
        self.assertEqual(body["events"][0]["channel"], "游戏")
        self.assertEqual(body["events"][0]["from"], "大厅")
        plugin.send(voice(ANN, False, channel=2))
        self.assertEqual(self.hook.next()["text"], "阿青 离开语音 · 游戏")
        plugin.send(left(ANN, channel=2))
        self.assertEqual(self.hook.next()["text"], "阿青 下线 · 游戏")
        plugin.send(joined(BOB, voice=True))
        body = self.hook.next()
        self.assertEqual(body["text"], "小明 上线并加入语音 · 大厅")
        self.assertEqual(body["events"][0]["event"], "online")

    def test_names_and_channels_follow_the_server(self):
        plugin = self.start()
        plugin.send(
            {"t": "renamed", "id": ANN, "name": "青"},
            {"t": "server", "name": "新群", "channels": [{"id": 1, "name": "客厅"}]},
            voice(ANN, True),
        )
        body = self.hook.next()
        self.assertEqual(body["server"], "新群")
        self.assertEqual(body["text"], "青 加入语音 · 客厅")

    def test_a_window_posts_each_users_net_change_once(self):
        plugin = self.start(merge_seconds=1)
        plugin.send(
            joined(BOB, at=1),
            joined(CAT, at=2),
            joined(DAN, at=3),
            # Comes and goes: shown as both.
            joined(EVE, at=4),
            left(EVE, at=5),
            # Joins voice and leaves it: back where she began.
            voice(ANN, True, at=6),
            voice(ANN, False, at=7),
            # Moves on: the net change is the move.
            voice(BOB, True, at=8),
            moved(BOB, 2, 1, at=9),
        )
        body = self.hook.next(within=5)
        self.assertEqual(body["at"], 9)
        self.assertEqual(
            body["text"].split("\n"),
            [
                "小明 上线并加入语音 · 游戏",
                "老陈、小林 上线 · 大厅",
                "阿岚 上线后下线 · 大厅",
                "阿青 加入语音后离开语音 · 大厅",
            ],
        )
        self.assertEqual(
            [(e["user"]["name"], e["event"], e["at"]) for e in body["events"]],
            [
                ("小明", "online", 9),
                ("老陈", "online", 2),
                ("小林", "online", 3),
                ("阿岚", "offline", 5),
                ("阿青", "voice_off", 7),
            ],
        )
        self.hook.none(within=1.5)

    def test_more_than_three_people_are_counted(self):
        plugin = self.start(merge_seconds=0.5)
        plugin.send(*(joined(id) for id in (BOB, CAT, DAN, EVE)), left(ANN))
        body = self.hook.next()
        self.assertEqual(body["text"], "小明、老陈、小林等 4 人 上线 · 大厅\n阿青 下线 · 大厅")

    def test_a_move_there_and_back_inside_a_window_shows_both(self):
        plugin = self.start(merge_seconds=0.5)
        plugin.send(moved(ANN, 2, 1), moved(ANN, 1, 2))
        self.assertEqual(self.hook.next()["text"], "阿青 从 大厅 移至 游戏后从 游戏 移至 大厅")

    def test_filters_drop_other_events_and_channels(self):
        plugin = self.start(events=["voice_on", "moved"], channels=["游戏"])
        plugin.send(
            joined(BOB, channel=2),  # Not an event asked for.
            voice(ANN, True),  # Not a channel asked for.
            voice(BOB, True, channel=2),
        )
        self.assertEqual(self.hook.next()["text"], "小明 加入语音 · 游戏")
        # A move counts for the channel it leaves too.
        plugin.send(moved(BOB, 1, 2))
        self.assertEqual(self.hook.next()["text"], "小明 从 游戏 移至 大厅")
        self.hook.none(within=0.5)

    def test_a_login_into_voice_and_a_quit_from_it_are_changes_of_voice(self):
        plugin = self.start(events=["voice_on", "voice_off"])
        plugin.send(joined(BOB, voice=True), left(BOB), joined(CAT), left(CAT), voice(ANN, True))
        for event, text in [
            ("voice_on", "小明 加入语音 · 大厅"),
            ("voice_off", "小明 离开语音 · 大厅"),
            # Cat came and went out of voice.
            ("voice_on", "阿青 加入语音 · 大厅"),
        ]:
            body = self.hook.next()
            self.assertEqual(body["text"], text)
            self.assertEqual([e["event"] for e in body["events"]], [event])

    def test_the_bot_itself_is_never_reported(self):
        plugin = self.start()
        plugin.send(
            {"t": "joined", "user": {"id": ME, "name": "动态播报", "channel": 1, "bot": True}},
            voice(ANN, True),
        )
        self.assertEqual(self.hook.next()["text"], "阿青 加入语音 · 大厅")

    def test_a_hello_drops_what_the_plugin_kept(self):
        plugin = self.start(merge_seconds=0.5)
        plugin.send(voice(ANN, True), dict(HELLO, users=[]), voice(ANN, False))
        # The window before the hello still goes out; the voice of a user
        # the new hello does not hold is not reported.
        self.assertEqual(self.hook.next()["text"], "阿青 加入语音 · 大厅")
        self.hook.none(within=1)

    def test_a_member_back_after_a_server_restart_shows_only_what_changed(self):
        # The server's first hello comes before the members are back.
        restart = dict(HELLO, users=[])
        plugin = self.start()
        plugin.send(restart, joined(ANN), joined(BOB))
        self.assertEqual(self.hook.next()["text"], "小明 上线 · 大厅")
        plugin.send(restart, restart, joined(BOB), joined(ANN, channel=2))
        self.assertEqual(self.hook.next()["text"], "阿青 从 大厅 移至 游戏")
        plugin.send(left(ANN, channel=2), joined(ANN))
        self.assertEqual(self.hook.next()["text"], "阿青 下线 · 游戏")
        self.assertEqual(self.hook.next()["text"], "阿青 上线 · 大厅")

    def test_a_member_back_long_after_a_server_restart_is_online(self):
        with mock.patch.object(forward, "RETURN_WAIT", 0):
            howl = forward.Howl(dict(HELLO, users=[]), forward.Howl(HELLO))
            self.assertEqual(howl.apply(joined(ANN)), (ANN, None, (1, False)))
            # Nor does the plugin keep those who never come back.
            empty = dict(HELLO, users=[])
            self.assertEqual(forward.Howl(empty, forward.Howl(empty, forward.Howl(HELLO))).away, {})

    def test_voice_unknown_before_the_grant_is_learned_after_it(self):
        # Before presence.read the hello holds no voice: Ann's is unknown.
        plugin = self.start()
        blind = dict(HELLO, scopes=[], users=[{"id": ANN, "name": "阿青", "channel": 1, "bot": False}])
        plugin.send(blind, {"t": "granted", "scopes": ["presence.read"]}, voice(ANN, False))
        self.assertEqual(self.hook.next()["text"], "阿青 离开语音 · 大厅")
        # The hello after the grant holds it.
        seen = dict(HELLO, users=[dict(HELLO["users"][0], voice=True)])
        plugin.send(seen, voice(ANN, False, at=2000))
        self.assertEqual(self.hook.next()["text"], "阿青 离开语音 · 大厅")
        self.hook.none(within=0.5)

    def test_a_quit_and_return_inside_a_window_shows_both(self):
        plugin = self.start(merge_seconds=0.5)
        plugin.send(left(ANN, at=10), joined(ANN, at=20))
        body = self.hook.next()
        self.assertEqual(body["text"], "阿青 下线后上线 · 大厅")
        self.assertEqual([(e["event"], e["at"]) for e in body["events"]], [("online", 20)])

    def test_a_channel_shows_by_its_name_when_it_changed(self):
        # The server moves Ann out of 大厅, then deletes it.
        plugin = self.start(merge_seconds=0.5, channels=["大厅"])
        plugin.send(moved(ANN, 2, 1), {"t": "server", "name": "开黑群", "channels": [{"id": 2, "name": "游戏"}]})
        body = self.hook.next()
        self.assertEqual(body["text"], "阿青 从 大厅 移至 游戏")
        self.assertEqual(body["events"][0]["from"], "大厅")
        # A new 大厅; Ann goes back, and 游戏 is renamed after she left it.
        plugin.send(
            {"t": "server", "name": "开黑群", "channels": [{"id": 3, "name": "大厅"}, {"id": 2, "name": "游戏"}]},
            moved(ANN, 3, 2),
            {"t": "server", "name": "开黑群", "channels": [{"id": 3, "name": "大厅"}, {"id": 2, "name": "客厅"}]},
        )
        self.assertEqual(self.hook.next()["text"], "阿青 从 游戏 移至 大厅")

    def test_a_move_and_a_change_of_voice_show_both(self):
        both = ["阿青 从 大厅 移至 游戏 并加入语音"]
        cases = [
            ("voice then move", None, [voice(ANN, True), moved(ANN, 2, 1)], both),
            ("move then voice", None, [moved(ANN, 2, 1), voice(ANN, True, channel=2)], both),
            ("voice only", ["voice_on"], [voice(ANN, True), moved(ANN, 2, 1)], ["阿青 加入语音 · 游戏"]),
            ("move only", ["moved"], [voice(ANN, True), moved(ANN, 2, 1)], ["阿青 从 大厅 移至 游戏"]),
        ]
        for name, events, sent, text in cases:
            with self.subTest(name):
                config = {"url": self.hook.url, "merge_seconds": 0.5}
                if events:
                    config["events"] = events
                plugin = Plugin(config)
                plugin.send(HELLO, *sent)
                body = self.hook.next()
                self.assertEqual(body["text"].split("\n"), text)
                plugin.end()
        body_events = [e["event"] for e in body["events"]]
        self.assertEqual(body_events, ["moved"])
        plugin = self.start(merge_seconds=0.5)
        plugin.send(voice(ANN, True), dict(HELLO, users=[dict(HELLO["users"][0], voice=True)]))
        self.hook.next()
        plugin.send(moved(ANN, 2, 1), voice(ANN, False, channel=2))
        body = self.hook.next()
        self.assertEqual(body["text"], "阿青 从 大厅 移至 游戏 并离开语音")
        self.assertEqual([e["event"] for e in body["events"]], ["moved", "voice_off"])
        self.assertEqual(body["events"][1]["channel"], "游戏")


class Failures(unittest.TestCase):
    def test_a_hung_webhook_times_out_and_the_post_is_tried_again(self):
        # The first request outlasts the 5 s timeout.
        hook = Webhook(lambda n: time.sleep(7) or 204 if n == 1 else 204)
        self.addCleanup(hook.close)
        plugin = Plugin({"url": hook.url})
        plugin.send(HELLO, voice(ANN, True))
        self.assertEqual(hook.next()["text"], "阿青 加入语音 · 大厅")
        # While the POST hangs the plugin still reads: far more than a pipe
        # holds goes in at once.
        began = time.monotonic()
        plugin.send(*({"t": "renamed", "id": ANN, "name": "阿青"} for _ in range(5000)))
        self.assertLess(time.monotonic() - began, 2)
        # The timeout at 5 s, a wait of 1 s, then the second try.
        self.assertEqual(hook.next(within=10)["text"], "阿青 加入语音 · 大厅")
        log = plugin.end()
        self.assertIn("POST failed, trying again in 1 s", log)

    def test_a_failing_webhook_is_tried_four_times_and_the_post_dropped(self):
        hook = Webhook(lambda n: 500)
        self.addCleanup(hook.close)
        plugin = Plugin({"url": hook.url})
        plugin.send(HELLO, voice(ANN, True))
        began = time.monotonic()
        for _ in range(4):
            hook.next(within=6)
        self.assertGreaterEqual(time.monotonic() - began, 1 + 2 + 4 - 0.5)
        hook.none(within=1)
        log = plugin.end()
        self.assertIn("dropped a POST after 4 tries", log)

    def test_a_bad_config_stops_the_plugin_with_its_reason(self):
        plugin = Plugin({"url": "hooks.example.com", "merge_seconds": 1})
        self.assertIn("config.json: url must start with http:// or https://", plugin.end())
        plugin = Plugin({"url": "http://127.0.0.1:9", "events": ["typing"]})
        self.assertIn("unknown events ['typing']", plugin.end())

    def test_a_trickling_answer_is_cut_off_and_later_posts_go(self):
        # The first answer sends its status line, then a byte a second.
        server = socket.socket()
        server.bind(("127.0.0.1", 0))
        server.listen(4)
        self.addCleanup(server.close)
        got = queue.Queue()

        def serve():
            n = 0
            while True:
                try:
                    conn, _ = server.accept()
                except OSError:
                    return
                n += 1
                head = b""
                while b"\r\n\r\n" not in head:
                    head += conn.recv(4096)
                got.put((n, time.monotonic()))
                try:
                    if n == 1:
                        conn.sendall(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n")
                        for _ in range(20):
                            time.sleep(1)
                            conn.sendall(b"x")
                    else:
                        conn.sendall(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
                except OSError:
                    pass
                conn.close()

        threading.Thread(target=serve, daemon=True).start()
        url = "http://127.0.0.1:%d/hook" % server.getsockname()[1]
        plugin = Plugin({"url": url, "format": "slack"})
        plugin.send(HELLO, voice(ANN, True))
        _, began = got.get(timeout=3)
        plugin.send(voice(ANN, False))
        # The try ends at 5 s, the wait is 1 s, and the second try goes.
        _, again = got.get(timeout=9)
        self.assertLess(again - began, 7.5)
        got.get(timeout=3)
        log = plugin.end()
        self.assertIn("no whole answer within 5 s", log)
        self.assertNotIn("dropped", log)

    def test_a_redirect_fails_and_an_error_logs_its_answer(self):
        answers = {1: (302, b"", ("Location", "/landed")), 2: (400, '{"description":"群不存在"}'.encode())}
        hook = Webhook(lambda n: answers.get(n, 204))
        self.addCleanup(hook.close)
        plugin = Plugin({"url": hook.url})
        plugin.send(HELLO, voice(ANN, True))
        for _ in range(3):
            hook.next(within=5)
        log = plugin.end()
        self.assertEqual(hook.gets, 0)
        self.assertIn("POST failed, trying again in 1 s: the webhook answered HTTP 302", log)
        self.assertIn('the webhook answered HTTP 400 {"description":"群不存在"}', log)

    def test_merge_seconds_is_10_when_left_out(self):
        folder = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, folder)
        with open(os.path.join(folder, "config.json"), "w") as f:
            json.dump({"url": "http://127.0.0.1:9"}, f)
        here = os.getcwd()
        os.chdir(folder)
        try:
            _, _, _, merge = forward.load_config()
        finally:
            os.chdir(here)
        self.assertEqual(merge, 10)


OK = json.dumps({"errcode": 0, "errmsg": "ok"}).encode()


class Formats(unittest.TestCase):
    """Each chat robot gets the merged text as its plain text message."""

    def robot(self, reply=(200, OK), **config):
        hook = Webhook(lambda n: reply)
        self.addCleanup(hook.close)
        plugin = Plugin(dict({"url": hook.url + "?key=k", "merge_seconds": 0.5}, **config))
        self.addCleanup(plugin.end)
        plugin.send(HELLO, voice(ANN, True), joined(BOB))
        body = hook.next()
        path, headers = hook.requests.get(timeout=1)
        self.assertEqual(headers["Content-Type"], "application/json; charset=utf-8")
        return body, path

    TEXT = "阿青 加入语音 · 大厅\n小明 上线 · 大厅"

    def test_wecom(self):
        body, path = self.robot(format="wecom")
        self.assertEqual(body, {"msgtype": "text", "text": {"content": self.TEXT}})
        self.assertEqual(path, "/hook?key=k")

    def test_feishu(self):
        reply = {"StatusCode": 0, "StatusMessage": "success", "code": 0, "data": {}, "msg": "success"}
        body, _ = self.robot((200, json.dumps(reply).encode()), format="feishu")
        self.assertEqual(body, {"msg_type": "text", "content": {"text": self.TEXT}})

    def test_dingtalk(self):
        body, path = self.robot((200, b'{"errcode":"0","errmsg":"ok"}'), format="dingtalk")
        self.assertEqual(body, {"msgtype": "text", "text": {"content": self.TEXT}})
        self.assertEqual(path, "/hook?key=k")

    def test_dingtalk_signs_the_url_with_the_secret(self):
        began = round(time.time() * 1000)
        _, path = self.robot(format="dingtalk", secret="SECabc")
        query = urllib.parse.parse_qs(urllib.parse.urlsplit(path).query)
        timestamp = query["timestamp"][0]
        self.assertTrue(began <= int(timestamp) <= round(time.time() * 1000))
        text = ("%s\n%s" % (timestamp, "SECabc")).encode()
        digest = hmac.new(b"SECabc", text, hashlib.sha256).digest()
        self.assertEqual(query["sign"], [base64.b64encode(digest).decode()])
        self.assertEqual(query["key"], ["k"])

    def test_telegram(self):
        reply = json.dumps({"ok": True, "result": {}}).encode()
        body, _ = self.robot((200, reply), format="telegram", chat_id=-1001234)
        self.assertEqual(body, {"chat_id": -1001234, "text": self.TEXT})

    def test_slack(self):
        body, _ = self.robot((200, b"ok"), format="slack")
        self.assertEqual(body, {"text": self.TEXT, "mrkdwn": False})

    def test_json_is_the_whole_post(self):
        body, _ = self.robot(format="json")
        self.assertEqual(body["text"], self.TEXT)
        self.assertEqual(len(body["events"]), 2)

    def test_a_200_that_says_failure_is_tried_again(self):
        refusals = {
            "wecom": b'{"errcode":93000,"errmsg":"invalid webhook url"}',
            "feishu": b'{"code":19024,"msg":"Key Words Not Found"}',
            "dingtalk": b'{"errcode":310000,"errmsg":"sign not match"}',
            "telegram": b'{"ok":false,"error_code":400,"description":"chat not found"}',
        }
        for format, refusal in refusals.items():
            with self.subTest(format):
                answers = {1: (200, refusal)}
                hook = Webhook(lambda n: answers.get(n, (200, b'{"errcode":0,"code":0,"ok":true}')))
                config = {"url": hook.url, "format": format}
                if format == "telegram":
                    config["chat_id"] = 1
                plugin = Plugin(config)
                plugin.send(HELLO, voice(ANN, True))
                # The robot's rate spaces the tries up to 3 s apart.
                first, again = hook.next(), hook.next(within=5)
                self.assertEqual(first, again)
                hook.none(within=0.5)
                log = plugin.end()
                hook.close()
                self.assertIn("POST failed, trying again in 1 s: the webhook answered", log)
                self.assertIn(refusal.decode(), log)

    def test_a_format_needs_its_keys(self):
        cases = [
            ({"format": "teams"}, "unknown format 'teams'"),
            ({"format": "telegram"}, "format telegram needs chat_id"),
            ({"format": "slack", "chat_id": 1}, "chat_id goes with format telegram only"),
            ({"format": "feishu", "secret": "s"}, "secret goes with format dingtalk only"),
        ]
        for config, reason in cases:
            plugin = Plugin(dict({"url": "http://127.0.0.1:9"}, **config))
            self.assertIn("config.json: " + reason, plugin.end())

    def test_names_never_mention_anyone(self):
        loud = {ANN: "<!channel>", BOB: '<at user_id="all"></at>'}
        hello = dict(HELLO, users=[dict(HELLO["users"][0], name=loud[ANN])])
        for format in ("slack", "feishu", "wecom", "dingtalk", "telegram"):
            with self.subTest(format):
                hook = Webhook(lambda n: (200, b'{"errcode":0,"code":0,"ok":true}'))
                config = {"url": hook.url, "format": format, "merge_seconds": 0.5}
                if format == "telegram":
                    config["chat_id"] = 1
                plugin = Plugin(config)
                bob = joined(BOB)
                bob["user"]["name"] = loud[BOB]
                plugin.send(hello, voice(ANN, True), bob)
                body = json.dumps(hook.next(), ensure_ascii=False)
                plugin.end()
                hook.close()
                self.assertNotIn("<", body)
                if format == "slack":
                    self.assertIn("&lt;!channel&gt;", body)
                else:
                    self.assertIn("＜!channel＞", body)
                    self.assertIn("＜at user_id=", body)

    def test_a_long_window_goes_in_pieces_at_the_robots_rate(self):
        # 40 channels, each with someone online: 40 lines, far past 2048
        # bytes. Each piece is whole lines, and the pieces come 3 s apart.
        channels = [{"id": n, "name": "频道名字有点长的第%02d号" % n} for n in range(1, 41)]
        users = ["%02x" % n * 32 for n in range(100, 140)]
        hook = Webhook(lambda n: (200, OK))
        self.addCleanup(hook.close)
        plugin = Plugin({"url": hook.url, "format": "wecom", "merge_seconds": 0.5})
        self.addCleanup(plugin.end)
        plugin.send(dict(HELLO, server={"name": "开黑群", "channels": channels}))
        for n, id in enumerate(users, 1):
            user = {"id": id, "name": "成员名字也很长的第%02d位" % n, "channel": n, "bot": False, "voice": True}
            plugin.send({"t": "joined", "user": user, "at": n})
        pieces, times = [], []
        while len("\n".join(pieces).split("\n")) < 40:
            pieces.append(hook.next(within=5)["text"]["content"])
            times.append(hook.times.get(timeout=1))
        self.assertGreater(len(pieces), 1)
        self.assertTrue(all(len(p.encode()) <= 2048 for p in pieces))
        lines = "\n".join(pieces).split("\n")
        self.assertEqual(lines[0], "成员名字也很长的第01位 上线并加入语音 · 频道名字有点长的第01号")
        self.assertEqual(len(lines), 40)
        self.assertTrue(all(b - a >= 2.9 for a, b in zip(times, times[1:])))


class Pieces(unittest.TestCase):
    """How a robot's text is cut so that each message fits."""

    def target(self, format):
        config = {"url": "http://127.0.0.1:9", "format": format}
        if format == "telegram":
            config["chat_id"] = -1001234
        return forward.Target(config)

    def texts(self, format, text):
        target = self.target(format)
        out = []
        for data in target.requests({"text": text}):
            message = json.loads(data)
            if format in ("wecom", "dingtalk"):
                out.append(message["text"]["content"])
            elif format == "feishu":
                out.append(message["content"]["text"])
            else:
                out.append(message["text"])
        return out

    def test_wecom_counts_utf8_bytes(self):
        # 3 bytes a Chinese character, 4 an emoji, 1 a line end.
        line = "青" * 99 + "😀"  # 301 bytes
        text = "\n".join([line] * 6) + "\n" + "a" * 241  # 6 * 302 + 241 = 2053
        text = text[:-5]  # 2048 bytes
        self.assertEqual(len(text.encode()), 2048)
        self.assertEqual(self.texts("wecom", text), [text])
        over = text + "a"
        pieces = self.texts("wecom", over)
        self.assertEqual(pieces, ["\n".join([line] * 6), "a" * 237])

    def test_telegram_counts_utf16_units(self):
        # An emoji is two units.
        text = "😀" * 2048
        self.assertEqual(self.texts("telegram", text), [text])
        self.assertEqual(self.texts("telegram", text + "\n青"), [text, "青"])

    def test_slack_counts_its_escapes(self):
        # Each "&" goes as "&amp;", five units.
        text = "&" * 8000
        self.assertEqual(self.texts("slack", text), ["&amp;" * 8000])
        pieces = self.texts("slack", text + "\n&")
        self.assertEqual(pieces, ["&amp;" * 8000, "&amp;"])

    def test_feishu_and_dingtalk_count_the_whole_body(self):
        for format, empty in (("feishu", '{"msg_type": "text", "content": {"text": ""}}'), ("dingtalk", '{"msgtype": "text", "text": {"content": ""}}')):
            with self.subTest(format):
                room = 20000 - len(empty.encode())
                # A quote goes as \", two bytes.
                text = "青" * ((room - 2) // 3) + '"' * (((room - 2) % 3) // 2)
                text = text + "a" * (room - len(json.dumps(text, ensure_ascii=False).encode()) + 2)
                data = self.target(format).requests({"text": text})
                self.assertEqual(len(data), 1)
                self.assertEqual(len(data[0]), 20000)
                self.assertEqual(len(self.target(format).requests({"text": text + "\na"})), 2)

    def test_a_line_too_long_alone_is_cut_with_an_ellipsis(self):
        line = "青" * 1000
        pieces = self.texts("wecom", "上线\n" + line + "\n下线")
        self.assertEqual(len(pieces), 3)
        self.assertTrue(pieces[1].endswith("…"))
        self.assertTrue(line.startswith(pieces[1][:-1]))
        self.assertEqual(len(pieces[1].encode()), 2046)
        self.assertEqual((pieces[0], pieces[2]), ("上线", "下线"))

    def test_json_stays_whole(self):
        body = {"server": None, "at": 1, "text": "青" * 10000, "events": []}
        self.assertEqual(self.target("json").requests(body), [json.dumps(body, ensure_ascii=False).encode()])


if __name__ == "__main__":
    unittest.main()
