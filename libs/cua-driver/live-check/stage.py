# SPDX-License-Identifier: MIT
"""The driver under test and the apps it drives. Each app writes what it really received to its own log."""
import glob
import hashlib
import http.server
import json
import os
import re
import shutil
import signal
import subprocess
import tempfile
import threading
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
CACHE = Path.home() / "Library/Caches/cua-live-check"
SESSION = "live-check"
# Log lines of the test apps that stand for one command run.
COMMANDS = ("hit ", "menu ", "dialog ", "alert ", "panel ", "extra ", "table double ")


class Failed(Exception):
    pass


def check(condition, message):
    if not condition:
        raise Failed(message)


def until(probe, timeout, message):
    deadline = time.time() + timeout
    while True:
        found = probe()
        if found:
            return found
        if time.time() > deadline:
            raise Failed(message() if callable(message) else message)
        time.sleep(0.05)


def front_app():
    asn = subprocess.run(["lsappinfo", "front"], capture_output=True, text=True).stdout.strip()
    info = subprocess.run(["lsappinfo", "info", asn], capture_output=True, text=True).stdout
    pid = re.search(r"\bpid = (\d+)", info)
    return int(pid[1]) if pid else None


class FrontWatch(threading.Thread):
    """How long each app was in front at a stretch, since `take` was last called.

    An app can activate itself and only be sent back afterwards, so what counts is
    whether the user could have typed into it."""

    def __init__(self):
        super().__init__(daemon=True)
        self.longest, self.done = {}, threading.Event()
        self.start()

    def run(self):
        pid, since = front_app(), time.time()
        while not self.done.wait(0.02):
            now = front_app()
            self.longest[pid] = max(self.longest.get(pid, 0), time.time() - since)
            if now != pid:
                pid, since = now, time.time()

    def take(self):
        longest, self.longest = self.longest, {}
        return longest


class Driver:
    def __init__(self, binary):
        self.binary = binary
        self.session = f"{SESSION}-{os.getpid()}"
        self.used = set()

    def daemon(self):
        """The process that answers, so a crash behind a working retry still shows."""
        status = subprocess.run([self.binary, "status"], capture_output=True, text=True).stdout
        found = re.search(r"pid: (\d+)", status)
        return found and int(found[1])

    def raw(self, tool, arguments, timeout=100):
        """The reply as a dict, with `failed` and the plain `text`."""
        self.used.add(tool)
        body = arguments if isinstance(arguments, str) else json.dumps(arguments)
        run = subprocess.run([self.binary, "call", tool, body], capture_output=True, text=True, timeout=timeout,
                             env=dict(os.environ, CUA_OUTCOMES_OFF="1"))
        try:
            reply = json.loads(run.stdout)
        except ValueError:
            reply = {}
        reply = reply if isinstance(reply, dict) else {"value": reply}
        return {**reply, "failed": run.returncode != 0, "text": (run.stdout + run.stderr).strip()}

    def __call__(self, tool, **arguments):
        return self.raw(tool, {"intent": f"live check of {tool}", "session": self.session, **arguments})

    def ok(self, tool, **arguments):
        reply = self(tool, **arguments)
        check(not reply["failed"], f"{tool} failed: {reply['text'][:500]}")
        return reply

    def refused(self, tool, *words, **arguments):
        reply = self(tool, **arguments)
        check(reply["failed"], f"{tool} should have been refused: {reply['text'][:300]}")
        for word in words:
            check(word.lower() in reply["text"].lower(), f"{tool} refusal does not say {word!r}: {reply['text'][:400]}")
        return reply


class App:
    """A running test app on the agent display."""

    def __init__(self, stage, name, log, pid, title, size):
        self.stage, self.name, self.log, self.pid, self.title = stage, name, log, pid, title
        self.driver = stage.driver
        self.scale = 1
        self.window = until(lambda: self.windows(title), 20, f"{name} shows no window {title!r}")[0]["window_id"]
        x, y = stage.origin
        self.driver.ok("set_window_frame", pid=pid, window_id=self.window, x=x + 40, y=y + 40, width=size[0], height=size[1])

    def windows(self, title=None):
        rows = self.driver.ok("list_windows", pid=self.pid)["windows"]
        return [w for w in rows if w["layer"] == 0 and w["is_on_screen"] and (title is None or w["title"] == title)]

    @property
    def target(self):
        return {"pid": self.pid, "window_id": self.window}

    def lines(self):
        return self.log.read_text().splitlines()

    def spot(self, name, dx=0, dy=0):
        """The middle of a control, moved by (dx, dy) points, in pixels of a fresh screenshot.

        The app itself laid the control out, so this is right even when the driver's tree is wrong."""
        self.look()
        row = [line for line in self.lines() if line.startswith(f"spot {name} ")][-1]
        x, y = map(int, row.removeprefix(f"spot {name} ").split()[:2])
        return {"x": (x + dx) * self.scale, "y": (y + dy) * self.scale}

    def look(self, **options):
        state = self.driver.ok("get_window_state", **{**self.target, "tree_format": "both", **options})
        if state.get("screenshot_width"):
            self.scale = state["screenshot_width"] / state["window_bounds"]["width"]
        return state

    def element(self, role, name=None, value=None, window=None, nth=0):
        """The token of one element, by what the driver lists for it."""
        state = self.look(include_screenshot=False, full_output=True, **({"window_id": window} if window else {}))
        rows = [e for e in state["elements"] if e["role"] == role
                and (name is None or e.get("label") == name) and (value is None or e.get("value") == value)]
        check(len(rows) > nth, f"{self.name}: no {role} {name or value or ''} is listed")
        return rows[nth]["element_token"]

    def received(self, act, *wanted, never=(), presses=None, timeout=5):
        """Run `act`, then hold the app to exactly what it should have received."""
        before = len(self.lines())
        reply = act()
        new = lambda: self.lines()[before:]
        for want in wanted:
            until(lambda: any(re.search(want, line) for line in new()), timeout,
                  lambda: f"{self.name} never received {want!r}; it received {new()[:12]}; the driver said {str(reply.get('text'))[:420]}")
        time.sleep(0.6)
        for want in wanted:
            # Text and scrolling arrive in steps; a command that arrives twice ran twice.
            twice = [line for line in new() if re.search(want, line) and line.startswith(COMMANDS)]
            check(len(twice) < 2, f"{self.name} ran a command {len(twice)} times: {twice}")
        for bad in never:
            check(not any(re.search(bad, line) for line in new()), f"{self.name} received {bad!r}: {new()[:12]}")
        if presses is not None:
            # Count 0 is the press that makes the window key; it is outside every view.
            got = [line for line in new() if line.startswith("raw press") and " n=0 " not in line]
            check(len(got) == presses, f"{self.name} received {len(got)} presses instead of {presses}: {got}")
        return reply

    def close(self):
        try:
            os.kill(self.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass


class Web(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.reply((HERE / "fixtures/page.html").read_bytes())

    def do_POST(self):
        text = self.rfile.read(int(self.headers["content-length"])).decode()
        with self.server.log.open("a") as log:
            log.write(text + "\n")
        self.reply(b"")

    def reply(self, body):
        self.send_response(200)
        self.send_header("content-type", "text/html")
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *_):
        pass


class Stage:
    """The agent display and every app opened on it; closing it removes them all."""

    def __init__(self, driver, folder):
        self.driver, self.folder = driver, folder
        driver.session = f"{SESSION}-{os.getpid()}-{folder.name}"
        self.apps, self.started, self.cleanups = {}, [], []
        # An Open panel does not show folders inside the hidden ~/Library.
        self.files = Path(tempfile.mkdtemp(prefix="live-check-", dir="/private/tmp"))
        self.cleanups.append(lambda: shutil.rmtree(self.files, ignore_errors=True))
        (self.files / "sub").mkdir()
        (self.files / "sub/inner.txt").write_text("x")
        self.open_display()

    def open_display(self):
        display = self.driver.ok("agent_display", action="create")
        self.display, self.origin = display["display_id"], (display["x"], display["y"])

    def app(self, name):
        if name not in self.apps:
            self.apps[name] = getattr(self, f"open_{name}")()
        return self.apps[name]

    def close_apps(self):
        for app in self.apps.values():
            app.close()
        self.apps.clear()

    def launch(self, bundle, log, title, size, name, **options):
        reply = self.driver.ok("launch_app", name=str(bundle), creates_new_application_instance=True,
                               env={"LIVE_CHECK_LOG": str(log), "LIVE_CHECK_FOLDER": str(self.files)}, **options)
        self.started.append(reply["pid"])
        return App(self, name, log, reply["pid"], title, size)

    def open_native(self):
        log = self.folder / f"native-{len(self.started)}.log"
        app = self.launch(native_bundle(), log, "Live check", (860, 652), "the native app")
        until(lambda: "ready" in app.lines(), 10, "the native app did not get ready")
        return app

    def open_java(self):
        log = self.folder / f"java-{len(self.started)}.log"
        app = self.launch(java_bundle(), log, "Live check Java", (500, 300), "the Java app")
        until(lambda: "ready" in app.lines(), 10, "the Java app did not get ready")
        return app

    def open_web(self):
        browsers = glob.glob(str(Path.home() / "Library/Caches/ms-playwright/chromium-*/*/*.app"))
        check(browsers, "no Chromium to test with; run `npx playwright install chromium`")
        log = self.folder / f"web-{len(self.started)}.log"
        server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Web)
        server.log = log
        threading.Thread(target=server.serve_forever, daemon=True).start()
        self.cleanups.append(server.shutdown)
        arguments = [f"--user-data-dir={self.folder / 'profile'}", "--no-first-run", "--no-default-browser-check",
                     "--use-mock-keychain", "--window-size=900,600", f"--app=http://127.0.0.1:{server.server_port}/"]
        app = self.launch(max(browsers), log, "Live check web", (900, 600), "the web page", additional_arguments=arguments)
        until(lambda: log.exists() and "ready" in app.lines(), 15, "the web page did not load")
        return app

    def close(self):
        for pid in self.started:
            subprocess.run(["pkill", "-KILL", "-P", str(pid)])
            try:
                os.kill(pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
        for cleanup in self.cleanups:
            cleanup()
        self.driver("end_session")


def bundle(name, source, build):
    """An app bundle built from `source`, again only when the source changes."""
    stamp = hashlib.sha256(source.read_bytes() + Path(__file__).read_bytes()).hexdigest()[:12]
    app = CACHE / f"{name}-{stamp}.app"
    if app.exists():
        return app
    for old in CACHE.glob(f"{name}-*.app"):
        shutil.rmtree(old)
    making = CACHE / f"making-{os.getpid()}.app"
    macos = making / "Contents/MacOS"
    macos.mkdir(parents=True)
    (making / "Contents/Info.plist").write_text(f"""<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict><key>CFBundleIdentifier</key><string>local.cua.{name}</string>
<key>CFBundleName</key><string>{name}</string><key>CFBundleExecutable</key><string>{name}</string>
<key>CFBundlePackageType</key><string>APPL</string><key>NSHighResolutionCapable</key><true/></dict></plist>""")
    build(macos)
    making.rename(app)
    return app


def native_bundle():
    source = HERE / "fixtures/Native.swift"
    return bundle("live-check-native", source, lambda out: subprocess.run(
        ["xcrun", "swiftc", "-O", "-o", str(out / "live-check-native"), str(source)], check=True))


def java_bundle():
    source = HERE / "fixtures/Swing.java"
    java = shutil.which("java")
    check(java and shutil.which("javac"), "no Java to test with; run `brew install openjdk`")

    def build(out):
        subprocess.run(["javac", "-d", str(out), str(source)], check=True)
        script = out / "live-check-java"
        script.write_text(f'#!/bin/sh\nexec "{java}" -cp "$(dirname "$0")" Swing\n')
        script.chmod(0o755)

    return bundle("live-check-java", source, build)


class Mcp:
    """One MCP client over stdio, as an agent harness runs it."""

    def __init__(self, binary, *arguments):
        self.process = subprocess.Popen([binary, "mcp", *arguments], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                        stderr=subprocess.DEVNULL, text=True, env=dict(os.environ, CUA_OUTCOMES_OFF="1"))
        self.count = 0
        self.ask("initialize", {"protocolVersion": "2025-06-18", "capabilities": {},
                                "clientInfo": {"name": "live-check", "version": "1"}})
        self.send({"jsonrpc": "2.0", "method": "notifications/initialized"})

    def send(self, message):
        self.process.stdin.write(json.dumps(message) + "\n")
        self.process.stdin.flush()

    def ask(self, method, params):
        self.count += 1
        self.send({"jsonrpc": "2.0", "id": self.count, "method": method, "params": params})
        for line in self.process.stdout:
            reply = json.loads(line)
            if reply.get("id") == self.count:
                return reply
        raise Failed("the MCP server closed its output")

    def close(self):
        self.process.stdin.close()
        return self.process.wait(10)
