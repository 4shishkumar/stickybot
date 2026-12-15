"""The agent: stick talk -> speech to text -> quick command or Claude -> reply."""
import asyncio
import collections
import json
import logging
import os
import re
import time
import uuid

from . import (
    brain,
    brains,
    buttons,
    clips,
    commands,
    config,
    events,
    feed,
    github,
    home,
    ir,
    link,
    pet,
    stt,
    updates,
    weather,
    wispr_mic,
)
from . import stick_mic_device as mic_device
from .adpcm import Recording
from .speech import Sentences, Speaker, speakable

log = logging.getLogger("agent")

# Characters the stick's fonts have beyond ASCII (see m5-stick-s3/tools/make_fonts.py)
STICK_EXTRA = set("°’‘“”–—…•·×")


def stick_text(s):
    """Text the stick can draw: keeps ASCII + its extra symbols, transliterates the rest."""
    import unicodedata
    out = []
    for ch in s or "":
        if ch.isascii() or ch in STICK_EXTRA:
            out.append(ch)
        else:
            out.append(unicodedata.normalize("NFKD", ch).encode("ascii", "ignore").decode())
    return "".join(out)
READER_MAX = 3000      # the reply view's text (bytes, UTF-8; the stick keeps 3072)
PART_BYTES = 480       # ... sent in parts this long after "done"


def reader_text(text, limit=READER_MAX):
    """The whole reply for the stick's reply view (2.6.0): its paragraphs and list items kept,
    markdown marks dropped, the characters the stick can draw, at most `limit` bytes."""
    t = re.sub(r"^[ \t]*```.*$\n?", "", text or "", flags=re.M)  # code fences (the code stays)
    t = re.sub(r"\*\*|__|`", "", t)
    t = re.sub(r"^[ \t]*#{1,6}[ \t]*", "", t, flags=re.M)
    t = re.sub(r"^[ \t]*>[ \t]?", "", t, flags=re.M)
    t = re.sub(r"^([ \t]*)[-*][ \t]+", r"\1• ", t, flags=re.M)
    t = stick_text(t)
    t = re.sub(r"[ \t]+\n", "\n", t)
    t = re.sub(r"\n{3,}", "\n\n", t).strip()
    if len(t.encode()) > limit:
        t = t.encode()[:limit - 3].decode("utf-8", "ignore").rstrip() + "…"
    return t


def reply_parts(text, size=PART_BYTES):
    """`text` in pieces of at most `size` UTF-8 bytes, never splitting a character."""
    out, cur, n = [], [], 0
    for ch in text:
        b = len(ch.encode())
        if cur and n + b > size:
            out.append("".join(cur))
            cur, n = [], 0
        cur.append(ch)
        n += b
    if cur:
        out.append("".join(cur))
    return out


PROMPT_RESEND_S = 3    # the stick drops a prompt it hasn't heard about for 30 s
PROMPT_WAIT_S = 120


class StickStream:
    """The reply on the stick while Claude writes it: "working" updates, the latest text only,
    at most one per `interval` seconds and never two at once (Bluetooth writes queue up)."""

    def __init__(self, send, interval):
        self.send = send          # async (text) -> None
        self.interval = interval
        self.pending = None
        self.shown = None
        self.sent = 0             # updates sent (for the log / tests)
        self.closed = False
        self._last = 0.0
        self._wake = asyncio.Event()
        self._task = None

    def push(self, text):
        if self.closed or text == (self.pending if self.pending is not None else self.shown):
            return
        self.pending = text
        if self._task is None or self._task.done():
            self._task = asyncio.ensure_future(self._run())

    async def _run(self):
        while self.pending is not None and not self.closed:
            wait = self._last + self.interval - time.monotonic()
            if wait > 0:
                self._wake.clear()
                try:
                    await asyncio.wait_for(self._wake.wait(), wait)
                except TimeoutError:
                    pass
                continue
            text, self.pending = self.pending, None
            self._last = time.monotonic()
            self.shown = text
            self.sent += 1
            await self.send(text)

    async def send_now(self, text):
        """Sends this one straight away (a tool line: every one is shown), after one in flight."""
        self.pending = None
        self._wake.set()
        if self._task:
            await self._task
        if self.closed:
            return
        self._last = time.monotonic()
        self.shown = text
        self.sent += 1
        await self.send(text)

    async def close(self):
        """No more updates; returns once one being sent has gone (so "done" comes after it)."""
        self.closed = True
        self._wake.set()
        if self._task:
            await self._task


class Agent:
    def __init__(self):
        config.ensure_home()
        self.cfg = config.load()
        self.stt = stt.STT()
        self.brain = brains.Brains(self)  # Claude Code or OpenRouter, as picked in Settings
        self.link = link.Link(self._on_message, self._on_audio, self._on_link, self._hello_extra)
        self.last_reply = None  # {"t", "text"} for the home screen
        self.last_done = ""     # the last answer the stick showed ("done"): what "listen" reads
        self._rid = 0           # the full reply's id (reply view, 2.6.0)
        self.weather = weather.Weather()
        self.sounds = None          # the stick's sound settings, as it last reported them
        self._sound_lock = asyncio.Lock()  # sound replies have no request ID
        self._sounds_seen = None    # asyncio.Event, set when a report arrives
        self.feed = feed.Feed()
        self.notifier = events.Events(self)  # (self.events is the dashboard feed)
        self.github = github.GitHub(self)
        # the faces' pet progress (pet.py); a new one starts with the PRs the watcher saw merged
        self.pet = pet.Pet(initial_merged=sum(1 for p in ((self.github.state or {}).get("prs") or {}).values()
                                              if p.get("merged")))
        self.updates = updates.Updates(self)  # newer releases / firmware (dashboard, menu bar, stick)
        self.home = home.Home()
        self.link_state = "starting"
        self.state = "starting"          # ready | listening | transcribing | thinking | working | error | ...
        self.detail = ""
        self.stt_ready = False
        self.rec = None
        self.recording_peer = None
        self.brain_peer = None
        self.events = collections.deque(maxlen=300)   # for the dashboard
        self.subscribers = set()                       # SSE queues
        self.prompts = {}                              # id -> {"tool","hint","from","future"}
        self.asks = {}                                 # id -> {"question","options","from","future"} (ask_user)
        self.last_input = None                         # time.time() of the last press / gesture we heard of
        self.loop = None
        self.stats = {"requests": 0, "quick": 0, "claude": 0, "started": time.time()}
        self.button_task = None
        self.listeners = []  # extra callbacks for every message from the stick
        self.window = None   # (page) -> bool: shows the dashboard in the StickyBot window (menubar.py sets it)
        self.speaker = Speaker(lambda: self.link, self._speech_output,
                               lambda: self.cfg.get("speak_voice") or "", on_speech=self._speech_changed)
        # A held away from USB: the stick's mic into the carrier (the Apple audio tap or BlackHole)
        self.wispr = wispr_mic.WisprMic(emit=self.emit_soon)
        self.wispr.set_enabled(self.cfg.get("wireless_mic"))
        # ...heard by Wispr through the "<stick>-bt-mic" device, which exists only around an A hold
        self.stick_usb = None  # the stick is plugged into a computer by USB (it says so; None = unknown / older)
        self.mic_dev = mic_device.StickMicDevice(name=self._mic_name())
        self.holds = mic_device.Holds(self.mic_dev, send=lambda msg: self.link.send(msg),
                                            allowed=self.mic_device_unavailable, settings=self._hold_settings,
                                            emit=self.emit_soon, removed=lambda: self.wispr.release())
        if self.wispr.enabled:
            self._apply_carrier()
        # The IR remote (ir.py): learned buttons on the stick, voice commands, the brain's tools
        self.ir = ir.IR(self)
        ir.ensure_voice_commands(self.cfg, self._save_cfg)

    def _save_cfg(self, changes):
        self.cfg.update(changes)
        config.save(self.cfg)

    # --- the carrier: the Apple audio tap or BlackHole ------------------------------

    def _carrier_pref(self):
        pref = self.cfg.get("wireless_mic_carrier") or "auto"
        return pref if pref in mic_device.CARRIER_PREFS else "auto"

    def _tap_wanted(self):
        """The tap may be used (and so is worth checking): macOS 14.2+ and not set to BlackHole."""
        return mic_device.macos_supports_tap() and self._carrier_pref() != mic_device.BLACKHOLE

    def _apply_carrier(self):
        """Picks the carrier from the setting, the macOS version, the tap check and BlackHole;
        a change removes a device made with the old one."""
        state = "checking" if self.holds.checking else self.mic_dev.check.get("state")
        bh = self.wispr.has_blackhole()
        carrier, why = mic_device.pick_carrier(self._carrier_pref(), mic_device.macos_supports_tap(), state, bh)
        old = self.mic_dev.mode
        if carrier:
            self.mic_dev.mode = carrier
        tap = carrier == mic_device.TAP
        gate = (lambda: self.mic_dev.tap_live) if tap else None
        # tap mode: play into the output the tapped device is clocked by (built-in when the default is Bluetooth)
        self.wispr.set_carrier(carrier, why, gate, output=self.mic_dev.output_for_tap if tap else None)
        if carrier and carrier != old and self.mic_dev.present and self.loop is not None:
            asyncio.ensure_future(self.holds.drop(f"now carried by {mic_device.CARRIER_TITLES[carrier]}"))
        return carrier

    async def check_tap(self, force=False):
        """Runs the tap check (inaudible; never during a hold), then picks the carrier again and tells
        the stick whether to stream. -> the check's result, or None when it didn't run."""
        if not force and not self._tap_wanted():
            return None
        if not mic_device.macos_supports_tap():
            return None
        res = await self.holds.check()
        if self.wispr.enabled:
            self._apply_carrier()
            if self.link.connected:
                self.wispr.warm()
                await self.link.send({"src": "agent", "wmic": self.wispr.ready})
        self.emit("wispr_mic", **self.wireless_status())
        return res

    async def show_mic(self, secs):
        """The device for `secs` from the dashboard (the ranking step); tap mode: our output stream
        plays silence through it. -> "" or why not."""
        if self.wispr.enabled and self.wispr.carrier:
            self.wispr.open()
        return await self.holds.show(secs)

    # --- the <stick>-bt-mic device --------------------------------------------

    def _mic_name(self):
        """wispr_mic_name if set, else named after the picked stick ("stickybot-bt-mic")."""
        name = str(self.cfg.get("wispr_mic_name") or "").strip()
        if name and not mic_device.is_auto_name(name):  # old automatic names mean "automatic" too
            return name
        return mic_device.name_for((self.cfg.get("stick") or {}).get("name"))

    def _note_name(self, msg):
        """A @state reply: remember the stick's current name (the mic is named after it)."""
        reply = msg.get("reply") if msg.get("evt") == "proto" else None  # {"evt":"proto","id","reply":{...}}
        if not isinstance(reply, dict):
            return
        stick, name = self.cfg.get("stick"), reply.get("name")
        if stick and isinstance(name, str) and name and reply.get("board") and name != stick.get("name"):
            log.info("the stick is now called %r (was %r)", name, stick.get("name"))
            self.cfg["stick"] = {**stick, "name": name}  # not update_config: that reconnects the link
            config.save(self.cfg)
            self._rename_mic("the stick was renamed")

    def _rename_mic(self, why):
        """The stick or the setting changed: the device is made again under the new name next hold."""
        if self._mic_name() != self.mic_dev.name:
            self.mic_dev.name = self._mic_name()
            asyncio.ensure_future(self.holds.drop(why))

    def mic_device_unavailable(self):
        """"" if the Bluetooth mic device may exist now, else why not."""
        if not self.wispr.enabled:
            return "the wireless Wispr mic is off"
        if not self.wispr.carrier:
            return self.wispr.unavailable or "nothing can carry the audio"
        if not self.link.connected:
            return "the stick isn't connected by Bluetooth"
        if self.stick_usb:
            return "the stick is plugged in by USB: Wispr uses its USB mic"
        return ""

    def _hold_settings(self):
        def ms(key, default, hi):
            try:
                return min(hi, max(0, int(self.cfg.get(key, default))))
            except (TypeError, ValueError):
                return default
        return (ms("wispr_switch_ms", mic_device.LEAD_MS, 2000),
                ms("wispr_tail_ms", mic_device.TAIL_MS, 5000))

    def wireless_status(self):
        check = self.mic_dev.check
        return {**self.wispr.status(), "device_mic": self.holds.status(), "stick_usb": self.stick_usb,
                "unavailable": self.mic_device_unavailable(), "carrier_pref": self._carrier_pref(),
                "carrier_title": mic_device.CARRIER_TITLES.get(self.wispr.carrier),
                "tap": {"supported": mic_device.macos_supports_tap(), "state": "checking" if self.holds.checking
                        else check.get("state"), "detail": check.get("detail"), "at": check.get("at"),
                        "create_ms": check.get("create_ms"), "first_ms": check.get("first_ms"),
                        "ms": check.get("ms"), "hint": mic_device.PERMISSION_HINT}}

    def shutdown(self):
        """Exit / SIGTERM / restart: never leave the device behind (it outlives us otherwise);
        tell the stick we're going (it shows "Agent offline" at once)."""
        self._bye_now()
        self.holds.shutdown()

    def _bye_now(self, timeout=1.0):
        """The stick's bye from outside the event loop (atexit, SIGTERM): waits up to `timeout`."""
        loop = self.loop
        if not loop or not loop.is_running() or not self.link.connected:
            return
        try:
            if asyncio.get_running_loop() is loop:  # on the loop itself: can't wait for it
                asyncio.ensure_future(self.link.bye())
                return
        except RuntimeError:
            pass
        try:
            asyncio.run_coroutine_threadsafe(self.link.bye(), loop).result(timeout)
        except Exception as e:  # noqa: BLE001 — timed out, loop closing
            log.info("bye: %s", e)

    def restart_now(self):
        """Starts the agent again in this process (new code from disk; launchd sees the same pid).
        execv skips atexit: remove the stick mic device first."""
        from . import app
        self.shutdown()
        exe, argv = app.restart_argv()  # as StickyBot.app if that's what we are
        os.execv(exe, argv)

    def open_page(self, page=""):
        """The dashboard (at #page) in the StickyBot window if there is one, else the browser.
        Any thread."""
        if self.window and self.window(page):
            return
        import webbrowser
        webbrowser.open(f"http://localhost:{config.PORT}/" + (f"#{page}" if page else ""))

    def restart_soon(self, delay=0.3):
        """restart_now() once the current reply (e.g. an HTTP response) has gone out."""
        asyncio.get_running_loop().call_later(delay, self.restart_now)

    # --- events for the dashboard / menu bar --------------------------------

    def emit(self, kind, **data):
        ev = {"t": time.time(), "kind": kind, **data}
        self.events.append(ev)
        for q in list(self.subscribers):
            q.put_nowait(ev)
        return ev

    def emit_soon(self, kind, **data):
        """emit() from any thread (the stick mic reports from its worker)."""
        try:
            running = asyncio.get_running_loop()
        except RuntimeError:
            running = None
        if self.loop is not None and running is not self.loop and self.loop.is_running():
            self.loop.call_soon_threadsafe(lambda: self.emit(kind, **data))
        else:
            self.emit(kind, **data)

    def set_state(self, state, detail=""):
        self.state, self.detail = state, detail
        self.emit("state", state=state, detail=detail)

    def status(self):
        return {"state": self.state, "detail": self.detail, "link": self.link_state, "stick": self.cfg.get("stick"),
                "stt_ready": self.stt_ready, "busy": self.brain.busy, "mtu": self.link.mtu, "stats": self.stats,
                "prompts": [{"id": k, **{x: v[x] for x in ("tool", "hint", "from")}} for k, v in self.prompts.items()],
                "asks": [{"id": k, **{x: v[x] for x in ("question", "options", "from")}} for k, v in self.asks.items()],
                "mcp": self.cfg.get("mcp_server", True),
                "model": self.cfg.get("model"), "weather": self.weather.now, "github": self.github.status(),
                "stick_approvals": self.cfg.get("stick_approvals", True), "wireless_mic": self.wireless_status(),
                "update": {k: v for k, v in self.updates.status().items()
                           if k in ("available", "title", "agent_update", "firmware_update", "checking")},
                "brain": self.brain.status() if getattr(self.brain, "status", None) else None,
                "app": self.app_status()}

    def app_status(self):
        """How macOS knows this process: "StickyBot" (the app bundle) or "Python"."""
        from . import app
        return {"name": app.display_name(), "window": bool(self.window)}

    def _history(self, entry):
        with config.HISTORY.open("a") as f:
            f.write(json.dumps(entry) + "\n")

    # --- stick -> agent -----------------------------------------------------

    def _on_link(self, state):
        self.link_state = state
        self.notifier.deliveries.clear()
        self.emit("link", state=state)
        self.updates.link_changed(state)
        if state == "connected":
            asyncio.ensure_future(self.sound({"get": 1}))
            # its name now (renamed on the stick?): the reply comes back through _on_message
            asyncio.ensure_future(self.link.send({"src": "agent", "proto": "@state", "id": "name"}))
            if getattr(self.brain, "prewarm", None):
                asyncio.ensure_future(self.brain.prewarm())  # Claude Code ready before the first request (if picked)
            self.wispr.warm()  # ready before the first key-down
        else:
            self.wispr.stop()
            self.wispr.close()
            self.stick_usb = None
            asyncio.ensure_future(self.holds.drop("the stick disconnected"))
        if self.state in ("starting", "ready", "no-stick", "searching", "paused") and self.stt_ready:
            self.set_state("ready" if state == "connected" else state)

    def _on_message(self, msg):
        for listen in list(self.listeners):  # e.g. firmware_api waiting for a "proto" reply
            listen(msg)
        self._note_name(msg)
        if msg.get("cmd") == "permission" or (msg.get("src") == "agent" and (
                msg.get("evt") in ("talk", "cancel") or (msg.get("evt") == "wispr" and msg.get("state") != "stop"))):
            self.last_input = time.time()  # a button press or a gesture (for stick_status)
        if msg.get("cmd") == "permission" and msg.get("id") in self.asks:
            self._answer(msg["id"], msg.get("decision"), "stick")
            return
        if msg.get("src") == "agent" and msg.get("evt") == "button_action":
            if self.link.connected and (self.button_task is None or self.button_task.done()):
                self.last_input = time.time()
                client, target = self.link.client, self.link.target
                with link.pin_peer(client, target):
                    self.button_task = asyncio.create_task(buttons.run(self, msg, client, target))
            return
        if msg.get("src") == "agent" and msg.get("evt") == "event_shown":
            self.notifier.acked(msg.get("id"))
            return
        if msg.get("src") == "agent" and msg.get("evt") == "event_action":
            self.notifier.act(msg)
            return
        if msg.get("src") == "agent" and msg.get("evt") == "game":  # a game finished on the stick (2.5.0)
            self._on_game(msg)
            return
        if msg.get("src") == "agent" and msg.get("evt") == "sounds":
            self.sounds = msg.get("sounds")
            if self._sounds_seen:
                self._sounds_seen.set()
            self.emit("sounds", sounds=self.sounds)
            return
        if msg.get("src") == "agent" and msg.get("evt") == "talk":
            if msg.get("state") == "start":
                self.stop_speaking()  # talking again interrupts a reply being read out
                self.rec = Recording()
                self.recording_peer = (getattr(self.link, "client", None), self.link.target)
                self.set_state("listening")
            elif msg.get("state") == "stop" and self.rec is not None:
                rec, self.rec = self.rec, None
                peer, self.recording_peer = self.recording_peer, None
                asyncio.ensure_future(self._handle_talk(rec, peer))
        elif msg.get("src") == "agent" and msg.get("evt") == "wispr":  # A held: the mic for Wispr, not a request
            if msg.get("state") == "prepare":  # 1.7.1+: the key waits for our "ready"
                self.wispr.start(msg.get("rate") or wispr_mic.RATE)  # the output stream is open before "ready"
                asyncio.ensure_future(self.holds.prepare(msg.get("id")))
            elif msg.get("state") == "start":  # 1.7.0: the key is already down, too late for the device
                self.wispr.start(msg.get("rate") or wispr_mic.RATE)
            elif msg.get("state") == "stop":
                self.wispr.stop()
                self.holds.stop()
        elif msg.get("src") == "agent" and msg.get("evt") == "usb":  # plugged into / out of a computer by USB
            usb = bool(msg.get("mounted"))
            if usb != self.stick_usb:
                log.info("the stick is %s USB", "on" if usb else "off")
            self.stick_usb = usb
            if usb:
                asyncio.ensure_future(self.holds.drop("the stick is on USB"))
            self.emit("wispr_mic", **self.wireless_status())
        elif msg.get("src") == "agent" and msg.get("evt") == "speak":  # the reply view's "listen" (2.6.0)
            if msg.get("what") == "stop":
                log.info("reading aloud: stopped on the stick")
                self.stop_speaking()
            else:
                self.last_input = time.time()
                self.speak_last()
        elif msg.get("src") == "agent" and msg.get("evt") == "cancel":
            log.info("cancelled on the stick")
            self.brain.cancel()
            self.stop_speaking()
            self.set_state("ready" if self.link_state == "connected" else self.link_state)
        elif msg.get("cmd") == "permission" and msg.get("id") in self.prompts:
            self._decide(msg["id"], msg.get("decision"), "stick")

    def _on_game(self, msg):
        """{"evt":"game","id","score","best","new_best"}: a little XP (capped a day, pet.py) and the
        dashboard's Games card."""
        gid, score = msg.get("id"), msg.get("score")
        xp = self.pet.game(gid, score, msg.get("best"), msg.get("new_best") is True)
        if gid not in pet.GAMES:
            log.info("game event for an unknown game %r: ignored", gid)
            return
        log.info("game %s: %s%s, +%d XP", gid, score, " (new best)" if msg.get("new_best") is True else "", xp)
        self.emit("game", id=gid, score=score, best=msg.get("best"), new_best=msg.get("new_best") is True, xp=xp)
        try:
            asyncio.get_running_loop()
        except RuntimeError:  # no event loop (called directly, in tests)
            return
        if xp:
            asyncio.ensure_future(self.push_world(only_changed=True))  # the faces show the XP

    def _on_audio(self, frame):
        if self.wispr.active:
            self.wispr.add(frame)
        elif self.rec is not None:
            self.rec.add(frame)

    def home_card(self):
        card = dict(self.home.card(self))
        card["a"] = stick_text(card.get("a", ""))[:60]
        card["b"] = stick_text(card.get("b", ""))[:140]
        return card

    def world(self):
        """The faces' data (pet.py): PR counts, CI, Claude sessions, what waits, the pet."""
        try:
            return pet.world(self)
        except Exception as e:  # noqa: BLE001 — never break the hello for it
            log.warning("world: %s", e)
            return {}

    async def push_world(self, only_changed=False):
        """The world now (a PR merged, Claude finished...), not with the next hello."""
        w = self.world()
        if only_changed and w == getattr(self, "_world_sent", None):
            return False
        self._world_sent = w
        return await self.link.send({"src": "agent", "world": w})

    async def push_home(self):
        """The home card now, not with the next hello (up to 8 s later)."""
        return await self.link.send({"src": "agent", "home": self.home_card()})

    def _hello_extra(self):
        # wready: we answer the stick's "prepare" with "ready" (it holds the key until then)
        # speak: we read the last reply aloud when the stick asks ({"evt":"speak"}, 2.6.0)
        extra = {"home": self.home_card(), "wmic": self.wispr.ready, "wready": True, "speak": True, "eventActions": 1,
                 "world": self.world(), "buttonActions": True}
        if self.weather.now:
            extra["wx"] = {**self.weather.now, "at": stick_text(self.weather.now.get("at", ""))}
        return extra

    async def tell_stick(self, state, heard="", text=""):
        msg = {"src": "agent", "state": state, "heard": stick_text(heard)[:200], "text": stick_text(text)[:300]}
        parts = []
        if state == "done":
            self.last_done = text or ""
            if len(stick_text(text)) > 300:  # the reply view gets the rest after it (firmware 2.6.0+)
                parts = reply_parts(reader_text(text))
                self._rid += 1
                msg.update(rid=self._rid, parts=len(parts))
        await self.link.send(msg)
        for i, p in enumerate(parts):
            if not await self.link.send({"src": "agent", "reply": {"rid": self._rid, "i": i, "t": p}}):
                break

    def speak_last(self):
        """Reads the last answer aloud (the stick's "listen"), whatever the speak settings say."""
        text = self.last_done or (self.last_reply or {}).get("text") or ""
        if not speakable(text).strip():
            log.info("reading aloud: nothing to read")
            self._speech_changed(False)
            return False
        log.info("reading aloud: the last reply (%d words)", len(text.split()))
        self.speaker.say(text)
        self.emit("spoken", text=text)
        return True

    def _speech_changed(self, on):
        """Tells the stick speech started / ended (its reply view shows "Reading aloud")."""
        try:
            asyncio.get_running_loop()
        except RuntimeError:
            return
        asyncio.ensure_future(self.link.send({"src": "agent", "speech": "on" if on else "off"}))

    # --- handling a request ---------------------------------------------------

    async def _handle_talk(self, rec, peer=None):
        """Always ends by telling the stick something (it waits on "Thinking...")."""
        try:
            await self._handle_talk_inner(rec, peer)
        except Exception as e:  # noqa: BLE001
            log.exception("talk failed")
            await self.tell_stick("error", "", f"Something went wrong: {e}"[:120])
            self.set_state("ready" if self.link_state == "connected" else self.link_state)

    async def _handle_talk_inner(self, rec, peer=None):
        audio = rec.audio()
        secs = len(audio) / 16000
        if secs < 0.6:
            await self.tell_stick("error", "", "Too short - hold B while you speak.")
            self.set_state("ready")
            return
        self.set_state("transcribing", f"{secs:.1f}s of audio")
        if not self.stt_ready:
            await self.tell_stick("error", "", "Speech model still loading, try again in a moment.")
            self.set_state("ready")
            return
        t = time.time()
        text = await asyncio.get_running_loop().run_in_executor(self.stt.thread, self.stt.transcribe, audio)
        log.info("heard (%.1fs audio, %.2fs, %d lost): %s", secs, time.time() - t, rec.lost, text)
        if not text and secs < 2.5:
            # a quick press with no words: just close the screen quietly
            await self.tell_stick("cancelled")
            self.set_state("ready")
            return
        if not text:
            await self.tell_stick("error", "", "Didn't catch that.")
            self.set_state("ready")
            return
        await self.handle_text(text, source="voice", peer=peer)

    async def handle_text(self, text, source="typed", peer=None):
        if peer is None:
            peer = (getattr(self.link, "client", None), self.link.target)
        self.stats["requests"] += 1
        started = time.time()
        self.emit("heard", text=text, source=source)
        entry = {"t": started, "heard": text, "source": source}
        reset, rest = brain.split_new_chat(text)
        if reset:  # "new chat", "start over" (+ maybe the request itself)
            self.brain.forget()
            self.emit("info", text="Next request starts a new conversation")
            if not rest:
                reply = "OK, new chat."
                self.emit("reply", text=reply, via="quick", ms=int((time.time() - started) * 1000))
                await self.tell_stick("done", text, reply)
                self._history({**entry, "via": "new_chat", "reply": reply})
                self.set_state("ready")
                return
            text = rest
        hit = commands.match(text)
        if hit and "ir" in hit[0]:  # an IR remote button (ir.py): sent by the stick
            cmd = hit[0]
            ok, result = await self.ir.voice(cmd["ir"])
            self.stats["quick"] += 1
            self.emit("reply", text=result, via="quick", ms=int((time.time() - started) * 1000))
            await self.tell_stick("done" if ok else "error", text, result)
            self._history({**entry, "via": "quick", "command": cmd.get("name"), "reply": result})
            self.set_state("ready")
            return
        if hit:
            cmd, slots = hit
            result = await asyncio.get_running_loop().run_in_executor(None, commands.run, cmd, slots)
            if result is not None:
                self.stats["quick"] += 1
                self.emit("reply", text=result, via="quick", ms=int((time.time() - started) * 1000))
                await self.tell_stick("done", text, result)
                self._history({**entry, "via": "quick", "command": cmd.get("name"), "reply": result})
                self.set_state("ready")
                await self.speak(result, quick=True)
                return
        if self.brain.busy:
            await self.tell_stick("error", text, "Still working on the last request.")
            return
        self.stats["claude"] += 1
        self.set_state("thinking", text)
        await self.tell_stick("thinking", text, "")

        async def to_stick(line):
            await self.tell_stick("working", text, line)
        stream = StickStream(to_stick, max(0.1, float(self.cfg.get("stream_interval_ms") or 300) / 1000))
        live = self.cfg.get("stream_replies", True)
        # Speech sentence by sentence as the answer is written (see speech.py)
        utter = self.speaker.start(int(self.cfg.get("speak_max_words") or 40)) if self._stream_speech() else None
        sentences = Sentences()

        async def progress(line):
            self.set_state("working", line)
            self.emit("progress", text=line)
            await stream.send_now(line)

        async def on_text(answer):
            if utter:
                for sentence in sentences.feed(answer):
                    utter.add(sentence)
            shown = brain.plain(answer)
            if live and shown:
                stream.push(shown)

        self.brain_peer = peer
        try:
            ok, reply = await self.brain.ask(text, progress, on_text)
        except BaseException:
            if utter:
                utter.cancel()
            raise
        finally:
            if self.brain_peer is peer:
                self.brain_peer = None
            await stream.close()
        if self.brain.cancelled:  # dismissed on the stick: say nothing more
            if utter:
                utter.cancel()
            self._history({**entry, "via": "claude", "ok": False, "reply": "(cancelled)"})
            return
        if stream.sent:
            log.info("reply streamed to the stick in %d update%s", stream.sent, "s" if stream.sent != 1 else "")
        self.emit("reply", text=reply, via="claude", ok=ok, ms=int((time.time() - started) * 1000))
        if ok:
            self.last_reply = {"t": time.time(), "text": reply}
        await self.tell_stick("done" if ok else "error", text, reply)
        self._history({**entry, "via": "claude", "ok": ok, "reply": reply})
        self.set_state("ready" if self.link_state == "connected" else self.link_state)
        if utter and ok and sentences.text and not utter.cancelled:
            for sentence in sentences.finish():
                utter.add(sentence)
            utter.close()
            if utter.spoken:
                self.emit("spoken", text=" ".join(utter.spoken))
        else:
            if utter:
                utter.cancel()
            await self.speak(reply)

    def _stream_speech(self):
        return bool(self.cfg.get("speak_replies") and self.cfg.get("speak_stream", True))

    def _speech_output(self):
        return "stick" if self.cfg.get("speak_output", "stick") == "stick" and self.link.connected else "mac"

    def should_speak(self, text, quick=False):
        if not text or not self.cfg.get("speak_replies"):
            return False
        if quick and not self.cfg.get("speak_quick"):
            return False
        return len(text.split()) <= int(self.cfg.get("speak_max_words") or 40)

    async def speak(self, text, quick=False, force=False):
        """Reads a reply aloud if it's short enough (longer ones stay on the screen). Returns at once;
        the speech goes on in the background (self.speaker.current)."""
        if not force and not self.should_speak(text, quick):
            return False
        self.speaker.say(text)
        self.emit("spoken", text=text)
        return True

    def stop_speaking(self):
        self.speaker.stop()

    # --- permission prompts (from the Claude Code hook) -----------------------

    async def ask_permission(self, tool, hint, origin, wait=PROMPT_WAIT_S):
        """Shows a Claude Code permission prompt on the stick + dashboard; returns
        'allow' / 'deny', or None if nobody answered (Claude Code then asks in the terminal)."""
        if not self.cfg.get("stick_approvals", True):
            return None  # turned off: Claude Code asks in the terminal straight away
        pid = "cli-" + uuid.uuid4().hex[:8]
        fut = asyncio.get_running_loop().create_future()
        self.prompts[pid] = {"tool": tool, "hint": hint, "from": origin, "future": fut}
        self.emit("prompt", id=pid, tool=tool, hint=hint, origin=origin)
        prompt = {"src": "cli", "prompt": {"id": pid, "tool": tool, "hint": hint[:160], "from": origin}}
        try:
            deadline = time.time() + min(wait, PROMPT_WAIT_S)
            while time.time() < deadline and not fut.done():
                await self.link.send(prompt)
                try:
                    await asyncio.wait_for(asyncio.shield(fut), PROMPT_RESEND_S)
                except TimeoutError:
                    pass
            return fut.result() if fut.done() else None
        finally:
            self.prompts.pop(pid, None)
            await self.link.send({"src": "cli"})  # clear it on the stick
            self.emit("prompt_done", id=pid, decision=fut.result() if fut.done() else None)

    def _decide(self, pid, decision, by):
        p = self.prompts.get(pid)
        if p and not p["future"].done():
            allow = decision in ("once", "allow", "always")
            p["future"].set_result("allow" if allow else "deny")
            log.info("prompt %s %s on %s", pid, "approved" if allow else "denied", by)

    def decide(self, pid, allow):
        self._decide(pid, "allow" if allow else "deny", "dashboard")

    # --- questions from a Claude session (the stick tools' ask()) ----------------

    def busy_reason(self):
        """Why the stick can't take a question now ("" = it can)."""
        if self.prompts:
            return "an approval prompt is waiting on the stick"
        if self.asks:
            return "another question is waiting on the stick"
        if self.rec is not None or self.state in ("listening", "transcribing"):
            return "the user is talking to the stick"
        if self.wispr.active:
            return "the user is dictating with the stick"
        return ""

    async def ask_user(self, question, options, timeout_s, origin):
        """Shows a question on the stick (A = options[0], B = options[1]) and the dashboard.
        Returns the chosen label, "dismissed", "timeout", "busy: <why>" or "stick not connected".

        Shown with the approval prompt's message ("src":"cli", see PROTOCOL.md), plus "kind":"ask"
        and the button labels for firmware 1.7.2+ (older firmware shows "A yes / B no" and the
        options in the text). An approval that arrives meanwhile goes in front: the question waits
        (its time keeps running) and comes back once the approval is answered."""
        if not self.link.connected:
            return "stick not connected"
        why = self.busy_reason()
        if why:
            return f"busy: {why}"
        aid = "ask-" + uuid.uuid4().hex[:8]
        fut = asyncio.get_running_loop().create_future()
        q = stick_text(question)[:160]
        labels = [stick_text(o)[:16] for o in options]
        self.asks[aid] = {"question": q, "options": labels, "from": origin, "future": fut}
        self.emit("ask", id=aid, question=question, options=labels, origin=origin, timeout_s=timeout_s)
        fallback = " - " + " / ".join(f"{k}: {o}" for k, o in zip("AB", labels, strict=False))
        prompt = {"src": "cli", "prompt": {"id": aid, "tool": "Question", "hint": (q + fallback)[:160],
                                           "from": stick_text(origin)[:24], "kind": "ask", "q": q,
                                           "a": labels[0], "b": labels[1] if len(labels) > 1 else ""}}
        shown = False
        answer = "cancelled"  # unless it ends normally (the caller went away, e.g. an interrupted session)
        try:
            deadline = time.monotonic() + timeout_s
            while not fut.done() and (left := deadline - time.monotonic()) > 0:
                if self.prompts:  # an approval is on the stick: wait for it
                    shown = False
                    wait = min(0.5, left)
                else:
                    shown = await self.link.send(prompt) or shown
                    wait = min(PROMPT_RESEND_S, left)
                try:
                    await asyncio.wait_for(asyncio.shield(fut), wait)
                except TimeoutError:
                    pass
            answer = fut.result() if fut.done() else "timeout"
        finally:
            self.asks.pop(aid, None)
            if not fut.done():
                fut.cancel()
            if shown and not self.prompts:
                await self.link.send({"src": "cli"})  # clear it on the stick (never an approval)
            self.emit("ask_done", id=aid, answer=answer)
        return answer

    def _answer(self, aid, decision, by):
        """A (once) = the first option, B (deny) = the second, "dismiss" (shake) = dismissed."""
        a = self.asks.get(aid)
        if not a or a["future"].done():
            return
        opts = a["options"]
        if decision in ("once", "allow", "always"):
            choice = opts[0]
        elif decision == "deny" and len(opts) > 1:
            choice = opts[1]
        else:
            choice = "dismissed"
        a["future"].set_result(choice)
        log.info("question %s answered on %s: %s", aid, by, choice)

    def answer(self, aid, choice):
        """From the dashboard: choice = an option's index, or None = dismiss."""
        a = self.asks.get(aid)
        if not a:
            return False
        decision = "once" if choice == 0 else "deny" if choice == 1 and len(a["options"]) > 1 else "dismiss"
        self._answer(aid, decision, "dashboard")
        return True

    # --- the stick's own state (battery etc., for the stick tools' stick_status()) ---

    async def stick_report(self, wait=2.0):
        """Asks the stick for its status ({"cmd":"status"}, the Hardware Buddy message): battery,
        USB power, uptime. None if it isn't connected or doesn't answer."""
        got = asyncio.get_running_loop().create_future()

        def listen(msg):
            if msg.get("ack") == "status" and not got.done():
                got.set_result(msg.get("data") or {})
        self.listeners.append(listen)
        try:
            if not await self.link.send({"cmd": "status"}):
                return None
            return await asyncio.wait_for(got, wait)
        except TimeoutError:
            return None
        finally:
            self.listeners.remove(listen)

    # --- sounds on the stick -------------------------------------------------------

    async def sound(self, payload):
        """Sends {"get":1} / {"set":{event: tune}} / {"play": name} / {"on"} / {"volume"} to the
        stick and returns its sound settings (None if the stick didn't answer)."""
        async with self._sound_lock:
            self._sounds_seen = asyncio.Event()
            if not await self.link.send({"src": "agent", "sound": payload}):
                return None
            try:
                await asyncio.wait_for(self._sounds_seen.wait(), 3)
            except TimeoutError:
                return None
            return self.sounds

    async def play_clip(self, pack, name):
        """Plays a sound-pack clip on the stick's speaker. Returns an error string or None."""
        f = clips.find(pack, name)
        if not f:
            return "no such sound"
        pcm = await asyncio.get_running_loop().run_in_executor(None, clips.load, f)
        t = time.time()
        ok = await self.link.send_audio(clips.packets(pcm))
        log.info("clip %s/%s: %.2fs of audio sent in %.2fs", pack, name, len(pcm) / clips.RATE, time.time() - t)
        return None if ok else "stick not connected"

    # --- events -----------------------------------------------------------------

    async def claude_finished(self, elapsed_s, cwd, prompt, summary=""):
        """From the Claude Code Stop hook: "Claude finished in <project>" for long tasks.
        Every finished task feeds the pet (its fish leaps out in the Aquarium)."""
        self.pet.claude_done()
        await self.push_world()
        if elapsed_s < int(self.cfg.get("claude_done_min_s") or 0):
            return None
        project = os.path.basename(cwd.rstrip("/")) or "a session"
        took = f"{elapsed_s // 60} min" if elapsed_s >= 60 else f"{elapsed_s} s"
        sub = f"took {took}" + (f" - {prompt[:60]}" if prompt else "")
        return await self.notifier.notify("claude_done", f"Claude finished in {project}", sub, body=summary or prompt)

    # --- settings ---------------------------------------------------------------

    def update_config(self, changes):
        recheck = any(k in changes and changes[k] != self.cfg.get(k) for k in ("update_channel", "update_check"))
        self.cfg.update(changes)
        config.save(self.cfg)
        if "stick" in changes:
            self.link.set_target(self.cfg["stick"])
        if "stick" in changes or "wispr_mic_name" in changes:
            self._rename_mic("renamed: made again under the new name next time")
        if "wireless_mic" in changes or "wireless_mic_carrier" in changes:
            self.wispr.set_enabled(self.cfg.get("wireless_mic"))
            if not self.wispr.enabled:
                asyncio.ensure_future(self.holds.drop("turned off"))
            else:
                self._apply_carrier()
                if self._tap_wanted() and self.mic_dev.check.get("state") != "ok" and self.loop is not None:
                    asyncio.ensure_future(self.check_tap())  # the first one makes macOS ask for the permission
            if self.link.connected:
                self.wispr.warm()
                asyncio.ensure_future(self.link.send({"src": "agent", "wmic": self.wispr.ready}))
        if "idle_content" in changes:
            self.feed._next = 0
        if "brain" in changes and getattr(self.brain, "switched", None):
            self.brain.switched()
            if self.link.connected and self.loop:
                asyncio.ensure_future(self.brain.prewarm())  # back to Claude: its session ready again
        if recheck and self.cfg.get("update_check", True) is not False and self.loop:
            asyncio.ensure_future(self.updates.check())  # e.g. the new channel's latest release
        if "weather" in changes or "weather_location" in changes:
            asyncio.ensure_future(self.weather.refresh(self.cfg, force=True))
        self.emit("config", config=self.cfg)

    # --- run ----------------------------------------------------------------------

    async def run(self):
        self.loop = asyncio.get_running_loop()
        await self.loop.run_in_executor(None, self.mic_dev.cleanup_stale)  # left by an agent that crashed
        if self.wispr.enabled and self._tap_wanted():
            asyncio.ensure_future(self.check_tap())  # is the Apple audio tap allowed? (inaudible)
        self.link.set_target(self.cfg.get("stick"))
        link_task = asyncio.create_task(self.link.run())

        async def weather_loop():
            while True:
                await self.weather.refresh(self.cfg)
                await self.feed.refresh(self.cfg)
                await asyncio.sleep(60)
        asyncio.create_task(weather_loop())
        asyncio.create_task(self.github.run())
        asyncio.create_task(self.updates.run())
        self.set_state("starting", "loading speech model")
        try:
            await self.loop.run_in_executor(self.stt.thread, self.stt.load,
                                            self.cfg.get("stt_model") or stt.MODEL)
            self.stt_ready = True
        except Exception as e:  # noqa: BLE001
            log.exception("speech model failed")
            self.set_state("error", f"speech model failed: {e}")
        if self.stt_ready:
            self.set_state("ready" if self.link_state == "connected" else self.link_state)
        await link_task
