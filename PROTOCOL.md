# Macro button protocol

Every board in this folder (XIAO ESP32-C3, M5StickS3, future ones — any
language or OS) behaves the same from the outside, so the USB settings page,
the Wi-Fi settings page and a future Mac helper work with all of them.

Version: **1** (M1.5)

---

## 1. Bluetooth

- Standard BLE HID keyboard (+ battery service where the board has a battery).
- **3 Mac slots.** Each slot has its own Bluetooth identity (random static
  address derived from the chip ID + slot number), so each Mac only ever sees
  "its" slot and Macs never fight over the board.
- Advertised name: user-configurable (1–20 chars), the same for every slot.
  Defaults: `xiao-key`; `StickyBot` on the M5StickS3 (firmware before the rename: `stick-key`;
  a saved name stays). Renaming restarts the board.
- Only the **active slot** advertises / connects. Switching slot restarts the board.
- Pairing:
  - Boards with a screen: **confirmed code** — the Mac and the board show the
    same 6-digit code; you click Connect on the Mac and accept on the board
    (main button = accept, second button = reject, 30 s timeout).
  - Boards without a screen: "Just Works" (no code).
- Slot actions: **switch** (restart into slot N), **disconnect** (stay paired,
  stop advertising until reconnect or restart), **reconnect**, **forget** (one
  slot or all).

## 2. Combo

One key combo, sent by the main button: button down = combo down,
button up = combo up (single press → once, double → twice, hold → held).

Text form, case-insensitive, parts joined with `+`:

| Part | Accepted |
|---|---|
| Modifiers | `cmd`/`command`/`gui`/`meta`, `opt`/`option`/`alt`, `ctrl`/`control`, `shift` |
| Keys | `a`–`z`, `0`–`9`, `f1`–`f20`, `space`, `return`/`enter`, `esc`/`escape`, `tab`, `backspace`, `delete`/`del`, `up`, `down`, `left`, `right`, `home`, `end`, `pageup`/`pgup`, `pagedown`/`pgdn`, `- = [ ] \ ; ' \` , . /` |

At most one non-modifier key. Modifier-only combos are allowed (`cmd+opt`).
Display order: Ctrl, Option, Shift, Cmd, key — e.g. `Option+Cmd`.

Numeric form (used by the pages): `mods` = bit mask (Ctrl 1, Shift 2,
Option 4, Cmd 8), `key` = HID usage code (0 = none).

Stored in the board's flash; survives power-off and re-flashing.

## 3. USB serial

115200 baud, lines ending in `\n`. Opening the port may restart the board
(ESP32 USB behaviour); wait for the `ready` line.

### Human commands

`help`, `show`, `set <combo>`, `name <text>`, `slot <1-3>`, `disconnect`, `reconnect`,
`forget <1-3|all>`, `web on`, `web off`.

### Machine commands (used by the USB settings page)

Format: `@<action> [name=value&name=value…]` — the same actions and
URL-encoded parameters as the HTTP API (section 4). Each produces exactly
**one** response line: `@` followed by JSON. All other lines are log output
and can be ignored.

On S3/Plus2 firmware, command replies belong to their requesting transport: a USB command
receives its reply only on USB; a TCP console command receives its reply only on that client,
not USB or other TCP viewers. The machine wire format stays `@` + JSON + `\r\n`; human
command output follows the same requester-only rule. Human setting commands acknowledge success
or failure with the result JSON on that connection; `show` and help retain their readable output.
BLE replies remain addressed to the originating authenticated connection.

Unsolicited USB/TCP diagnostics are a separate output path. They contain fixed event/status
codes and safe operational metadata, never host names, prompts/options/hints, event text,
raw Mac-link JSON, user-supplied identifiers/versions/filenames/SSID, or typed keys/pairing codes.
This applies in legacy and shared mode. Raw diagnostic text is omitted rather than broadcast;
intentional command responses still return the requested data to their requester.

```
→ @state
← @{"ok":true,"proto":1,"board":"xiao-esp32-c3","fw":"1.5.0", ...state... }
→ @combo text=cmd%2Bopt
← @{"ok":true,"combo":"Option+Cmd"}
```

| Action | Parameters | Does |
|---|---|---|
| `state` | | Full state (below) |
| `keys` | | `{"ok":true,"mods":[["Ctrl",1],…],"keys":[["(none)",0],["A",4],…]}` |
| `combo` | `text=<combo>` or `mods=<n>&key=<n>` | Set the combo |
| `test` | | Tap the combo once |
| `name` | `name=…` | Bluetooth name, 1–20 chars (board restarts) |
| `slot` | `n=1..3` | Switch Mac slot (board restarts) |
| `disconnect` / `reconnect` | | Stop / resume Bluetooth on the active slot |
| `forget` | `n=1..3` or `n=all` | Forget a slot's Mac; restarts if it was the active slot |
| `wifi` | `ssid=…&pass=…` | Save home Wi-Fi (empty ssid = clear) |
| `password` | `password=…` | Device password (hotspot + OTA), 8–63 chars |
| `web-on` / `web-off` | | Wi-Fi settings page on/off |
| `standby` | `min=0..120` | Battery boards: standby after N idle minutes on battery (0 = never) |
| `brightness` | `pct=10..100` | Boards with a screen: screen brightness |
| `wmic` | `on=0\|1` | StickS3: the wireless Wispr mic switch (see section 5) |
| `autorotate` | `on=0\|1` | StickS3: turn the screen with the motion sensor (state: `autoRotate`) |
| `landscape` | `on=0\|1` | StickS3 1.9.0+: with auto-rotate, landscape screens when held sideways (state: `landscape`) |
| `face` | `id=<face>` or `demo=<face\|all>` | StickS3 2.1.0+: the Home face (saved; state: `face`, and `faces`: `[{"id","title","about"}]`), or play a face's demo on the stick (A or B ends it). 2.4.0+: an installed face package's id works too |
| `faces` | `page=<n>` or `rm=<id\|all>` | StickS3 2.4.0+: the installed face packages, 6 a page, or remove them (see section 5, *Face packages over Bluetooth*; state: `pkgFaces`) |
| `clock24` | `on=0\|1` | StickS3 2.4.0+: the time as 24-hour ("15:05") on every face, the dock clock and the demos (state: `clock24`) |
| `mode` | `name=mouse\|presenter\|media\|home` | StickS3 2.5.0+: start a remote mode on the stick (air mouse, presenter, media remote), or end it (`home`). Human form: `mode <name>` |
| `air` | any of `sens=1..10`, `invx=0\|1`, `invy=0\|1`, `scroll=1..10`, `invscroll=0\|1`, `talk=0..600`, `keys=arrows\|pages` | StickS3 2.5.0+: the remote modes' settings (pointer speed, invert, tilt-scroll speed and direction, the presenter's talk length in minutes (0 = none), the slide keys). Replies `{"ok":true,"air":{…}}` |
| `games` | | StickS3 2.5.0+: the games and their best scores (kept on the stick, NVS): `{"ok":true,"games":[{"id":"stack","title":"Stack","best":23,"tilt":false,"low":false},…]}` — `best` 0 = not played yet; `low`: lower is better (Reaction, milliseconds). See section 5, *Games* |
| `ir` | `<op> ...` | StickS3 2.5.0+: the IR remote (see section 5, *IR remote*; state: `ir`) |
| `launcher` | `tiles=<ids>` or `reset=1`, or none | StickS3 2.5.1+: the Launcher's tiles (triple-press B), in order; the ones left out are hidden. Ids: `games`, `remote`, `air`, `presenter`, `media`, `faces`, `quick`, `settings` (each id's first letter works too). `quick` and `settings` are always shown: left out, they're added at the end. Saved on the stick. Replies `{"ok":true,"launcher":"grapmfqs","tiles":"games,remote,air,presenter,media,faces,quick,settings"}`; errors `unknown tile: <name>`, `tile listed twice: <name>`, `no tiles`. Human form: `launcher [<ids>\|reset]` |
| `buttons` | `b2=<action>&b3=<action>&ab=<action>&bh=<action>` | Replace the four global gesture bindings in one NVS write. Query-encode values. Replies with `{"ok":true,"buttons":{…}}`. Invalid mappings leave the previous table in place. |

Responses that end in a restart include `"restarting":true`.

Errors: `@{"ok":false,"error":"<message>"}`.

### State object

```json
{
  "ok": true, "proto": 1, "board": "xiao-esp32-c3", "fw": "1.5.0",
  "name": "xiao-key",
  "combo": "Option+Cmd", "mods": 12, "key": 0,
  "connected": true, "bt": "connected",
  "battery": -1, "charging": false,
  "standby": 10, "brightness": 50,
  "slot": 1,
  "slots": [ {"n":1,"paired":true}, {"n":2,"paired":false}, {"n":3,"paired":false} ],
  "web": { "on": false, "mode": "off", "ssid": "", "url": "", "homeSsid": "" }
}
```

- `bt`: `connected` | `advertising` | `off` (disconnected on purpose)
- `battery`: 0–100, or -1 when the board has no battery
- `standby`: only present on boards with a battery (minutes, 0 = never)
- `brightness`: only present on boards with a screen (percent)
- `web.mode`: `off` | `joining` | `home` (joined home Wi-Fi) | `hotspot`
- StickS3 2.5.0+: `air`: `{"mode":"home|mouse|presenter|media","sens":5,"invX":false,"invY":false,
  "scroll":5,"invScroll":false,"talkMin":0,"keys":"arrows|pages","mouseKnown":true}`.
  `mouseKnown`: the Mac subscribed to the mouse report on this connection (false after it
  connected = it kept a keyboard-only copy from before 2.5.0: forget the stick on the Mac and
  pair again, once). The HID report map is keyboard (ID 1) + consumer (ID 2) + mouse (ID 3).
- StickS3 2.4.0+: `clock24` (true: 24-hour time), `pkgFaces` (`{"n":<installed face packages>,"fmt":[1]}`;
  their list is `@faces`, section 5)
- StickS3 2.5.0+: `ir` (`{"v":1,"n":<remotes>,"tx":46,"rx":42}`; the IR remote, section 5)
- StickS3 2.5.1+: `launcher`: the Launcher's tiles in order, one letter each (`"grapmfqs"` =
  games, remote, air, presenter, media, faces, quick, settings; a hidden tile is left out).
  Letters keep `@state` short (22 bytes); `@launcher` answers with the ids too.

### Launcher favorites and app navigation

A stick that supports favorites includes `launcherFav` in `@state`. It uses the same letters as
`launcher` and starts empty. The stick displays favorites first, preserving the configured tile
order within each group. To save both lists together, send
`@launcher tiles=media,air,quick,settings&favorites=air,media`. Use `favorites=-` to clear favorites.
A tiles-only save retains favorites that are still visible. Reset restores the original layout.
The dashboard sends `expected_address` with launcher writes whenever it read the layout over BLE
and received the peer address. This also protects tiles-only saves and resets on older firmware.

`stickOpen:1` in `@state` advertises `@stick-open app=<id>`. Accepted IDs are `games`, `remote`,
`air`, `presenter`, `media`, `faces`, `quick` and `settings`. The foreground Mac can request
navigation on its current Bluetooth connection. Success returns `{"ok":true,"app":"air"}` for
Air mouse. A hidden tile returns `Stick app is hidden`. A busy stick or an unsupported target
returns an error. The agent tool shares the notification rate limit (one action per second and
up to 20 per minute). Air mouse and Media require physical activation before sending motion input.

### Button bindings

The optional `buttons` object in `@state` advertises support on the StickS3 and StickC Plus2.
The dashboard reads this object from the selected stick before offering the editor. The Mac
HTTP wrapper returns the responding BLE peer in `device_address`. The dashboard sends it back
as `expected_address` with the save. A different peer or a missing address requires a new read.
The default is `{"b2":"unlock","b3":"launcher","ab":"reply","bh":"talk"}`.

| Key | Gesture | Action values |
|---|---|---|
| `b2`, `b3`, `ab` | Double B, triple B, A+B | `unlock`, `launcher`, `reply`, `talk`, `none`, `tile:<id>`, `app:<name>`, `quick:<name>` |
| `bh` | Hold B | `talk`, `dictation` |

At least one discrete gesture must open `launcher` or `tile:settings`. Invalid tables leave the saved bindings intact.

Tile IDs are the eight full IDs listed under `@launcher`. Named actions take a Mac application name
or the exact name of a saved quick command that can run without arguments. A name is at most 32
UTF-8 bytes. Path separators and control characters are invalid. For example, swapping the two
B tap gestures while keeping the chord and hold at their defaults takes one command:

```
@buttons b2=launcher&b3=unlock&ab=reply&bh=talk
```

A Mac advertises `"buttonActions":true` in its hello to receive named actions. A physical press
sends one message to the active Mac, such as
`{"src":"agent","evt":"button_action","gesture":"b2","action":"app:Notes"}`.
The Mac verifies the originating stick still has that binding before running the local action.
Opening the editor and saving a binding do not execute it. Earlier firmware omits `buttons`,
and an earlier Mac app can still use the stick's built-in actions.

### Status pages (firmware 2.10.0)

`@state` has `"pages":"home,agent,apps"`: the pages a wrist flick moves through, in order. Earlier
firmware omits it (its pages are Home, Agent, Status). Set them from the selected Mac with the
same `expected_address` check as `@buttons`:

```
@pages list=home,today,work,agent,apps
```

| Id | Page |
|---|---|
| `home` | the face and the card (always in the list) |
| `agent` | the last answer |
| `apps` | the Launcher itself (a flick on its grid moves on to the next page) |
| `today` | the Mac's remaining meetings today |
| `work` | GitHub: reviews waiting, your open PRs, failing CI |
| `status` | battery, Bluetooth, Wi-Fi, uptime |

Ids are exact (no letters or prefixes), each at most once, comma-separated (`%2C` works too).
An invalid list is refused and the saved one stays. A background Mac gets 403.

The Mac's hello carries the data for two of them (firmware 2.10.0 ignores neither; earlier
firmware ignores both):

- `"today":[{"t":"10:30","title":"Standup","now":true}, …]` — up to 4 of today's meetings that
  haven't ended, the one on now marked. Sent while the Calendar connection is on.
- `"work":{"r":2,"m":5,"ci":1,"items":[{"t":"#12 Fix login","k":"review"}, …]}` — reviews waiting
  for you, your open PRs, how many of them have CI failing, and up to 4 lines with
  `k` = `review`, `ci`, `changes` or `approved`. Sent once GitHub has been looked at.

## 4. Wi-Fi settings page + OTA

Off by default. Turned on per board (StickS3: menu; C3: RESET → hold BOOT;
any board: `web on` over USB). Joins saved home Wi-Fi (`http://<host>.local`),
otherwise / on failure starts a hotspot `<Board>-Setup` protected by the
device password. Turns itself off after 10 min without requests.

HTTP API — same actions as the machine commands, JSON responses:

| Method + path | Body (form-encoded) |
|---|---|
| `GET /api/state` | |
| `GET /api/keys` | |
| `POST /api/test` | |
| `POST /api/combo` | `text=…` or `mods=…&key=…` |
| `POST /api/slot` | `n=…` |
| `POST /api/name` | `name=…` |
| `POST /api/disconnect`, `POST /api/reconnect` | |
| `POST /api/forget` | `n=1..3` or `n=all` |
| `POST /api/wifi` | `ssid=…&pass=…` |
| `POST /api/password` | `password=…` |
| `POST /api/web-on`, `POST /api/web-off` | |
| `POST /api/standby` | `min=…` |
| `POST /api/brightness` | `pct=…` |
| `POST /update` | multipart file upload of `firmware.bin` (OTA) |

OTA from PlatformIO while the page is on:
`pio run -t upload --upload-port <host>.local` (password = device password,
set via `upload_flags = --auth=<password>`).

Hosts: `xiao-key.local`, `stickybot.local` (M5StickS3; before the rename: `stick-key.local`).
Hotspots: `xiao-key-setup`, `stickybot-setup` (before: `stick-key-setup`).

## 5. Mac link (boards with a mic + screen: StickS3)

A Nordic UART service (`6e400001-b5a3-f393-e0a9-e50e24dcca9e`) on the same
Bluetooth connection as the keyboard. Writes need the paired (encrypted) link.

| Characteristic | UUID suffix | Direction | Content |
|---|---|---|---|
| RX | `…0002…` | Mac → board | JSON lines |
| TX | `…0003…` | board → Mac | JSON lines (notify, split into ≤180-byte pieces) |
| Audio | `…0004…` | board → Mac | agent audio frames (notify) |
| Audio in | `…0005…` | Mac → board | sound clips: `[0][samples u32][rate u16]` start, `[1][frame]` data, `[2]` end → play (write without response; first/last acknowledged) |
| OTA data | `…0006…` | Mac → board | firmware image packets `[offset u32 LE][bytes]` (write without response; StickS3 1.8.0+, see *Firmware update over Bluetooth*), and face packages (2.4.0+, *Face packages over Bluetooth*): one transfer at a time |

The service UUID is in the advertisement (while connected too), so Mac
programs find the board by it; they should then stay with the one board the
user picked (several boards can be in range).

**Claude Code permission prompts** (tools/claude-hook) use Claude's Hardware
Buddy messages with `"src":"cli"`; the board answers
`{"cmd":"permission","id":…,"decision":"once"|"deny"}` from buttons A / B.

**Questions from a Claude session** (the agent's stick tools, `ask()`; firmware 1.7.2 draws them)
use the same message with extra fields:
`{"src":"cli","prompt":{"id":"ask-…","tool":"Question","hint":"<question> - A: <a> / B: <b>","from":"web","kind":"ask","q":"<question>","a":"<label A>","b":"<label B or empty>"}}`.
1.7.2 shows `q` with the labels on two button rows; A answers `once` (the first option), B `deny`
(the second; with no `b`, B dismisses) and a **shake** answers `"decision":"dismiss"`. Older firmware
ignores the extra fields and shows it as an approval (A yes / B no, the options in `hint`; a shake
then answers `deny`). The agent re-sends it every 3 s like an approval, holds it back while an
approval is pending (one prompt on the screen at a time) and clears it with `{"src":"cli"}`.

The agent may also send the Hardware Buddy `{"cmd":"status"}` over this link (the stick tools'
`stick_status()`); the board answers `{"ack":"status","ok":true,"data":{"name","sec","bat":{"pct","mV","usb"},"sys":{"up","heap"}}}`.

**Mac agent** (tools/mac-agent), all messages tagged `"src":"agent"`:

| Direction | Message |
|---|---|
| Mac → board | `{"src":"agent","hello":1,"v":1}` every ≤10 s — the board shows "agent ready" for 25 s after each |
| board → Mac | `{"src":"agent","evt":"talk","state":"start","rate":16000,"codec":"ima-adpcm"}` when B becomes a hold |
| board → Mac | `{"src":"agent","evt":"talk","state":"stop"}` after the last audio frame |
| Mac → board | `"wmic":true\|false` in the hello (and on its own, `{"src":"agent","wmic":…}`, when it changes) — the agent can play the wireless Wispr mic (its `wireless_mic` is on and a carrier works: the Apple audio tap passed its check, or BlackHole 2ch was found) |
| Mac → board | `"wready":true` in the hello (agent 1.7.1+) — it answers `prepare` with `ready` (makes the *<stick>-bt-mic* device) |
| board → Mac | `{"src":"agent","evt":"wispr","state":"prepare","id":n,"rate":16000,"codec":"ima-adpcm"}` when A goes down for Wispr away from USB and the agent said `wready` (firmware 1.7.1+); audio frames follow at once |
| Mac → board | `{"src":"agent","wispr":"ready","id":n}` — the device is there and Wispr has had its switch time: press the key. `"device":false` = no device (stick on USB, no carrier, CoreAudio error): press anyway |
| board → Mac | `{"src":"agent","evt":"wispr","state":"start","rate":16000,"codec":"ima-adpcm"}` instead of `prepare`, to an agent without `wready` (firmware 1.7.0 always) |
| board → Mac | `{"src":"agent","evt":"wispr","state":"stop"}` after the last audio frame (also after a press cancelled before `ready`) |
| board → Mac | `{"src":"agent","evt":"usb","mounted":true\|false}` — plugged into a computer that enumerated its USB device (firmware 1.7.1+): when it changes, to a new agent, and every 20 s with the hellos; `usbMounted` in `@state` |
| Mac → board | `{"src":"agent","state":"thinking"\|"working"\|"done"\|"error","heard":"…","text":"…"}` — shown on screen. While Claude writes, repeated `working` messages carry the answer so far (≤ ~3 per second, ≤ 300 characters); `done` (with its chime) follows once |
| Mac → board | `"rid":n,"parts":k` in a `done` whose answer is longer than its 300 characters (Mac apps after 2.3.2): the whole answer follows in `k` parts, see *The reply view* below |
| Mac → board | `{"src":"agent","reply":{"rid":n,"i":0…k-1,"t":"…"}}` — one part of the whole answer, in order right after its `done` |
| Mac → board | `"speak":true` in the hello (Mac apps after 2.3.2) — it reads the last answer aloud when the board asks |
| board → Mac | `{"src":"agent","evt":"speak","what":"last"\|"stop"}` — the reply view's **hold A** (firmware 2.6.0): read the last answer aloud / stop |
| Mac → board | `{"src":"agent","speech":"on"\|"off"}` — reading aloud started / ended (any reading: asked on the board, or the automatic *Read replies aloud*) |
| Mac → board | `{"src":"agent","bye":true}` — the agent is going: paused, another board picked, or quitting (Mac apps after 2.3.2). The board shows the agent offline at once; without it, only once the hellos have stopped for 25 s (the Bluetooth link itself stays up for the keyboard) |

**The reply view** (firmware 2.6.0, Mac apps after 2.3.2): after `done` the board shows the whole answer
to read. The agent sends it when the answer (as the board can draw it) is longer than the 300
characters `done` carries: `done` gets `"rid"` (a number, new for each answer) and `"parts"`, then
`{"reply":{"rid","i","t"}}` messages follow, `i` from 0, each `t` at most 480 bytes of UTF-8 (cut
between characters), together at most 3000 bytes. The text keeps paragraphs (`\n`, a blank line
between them) and list items (`• `); markdown marks and code fences are dropped (the code stays),
characters outside the stick's fonts are transliterated (as for `text`). Each part is one JSON
line, so the link's usual 180-byte writes carry it and the board's line limit (4 KB) is never
near; nothing else waits for them. The board keeps up to 3072 bytes; it shows the 300 characters
of `done` until the last part is in, and keeps them if a part is missing (an `i` out of order).
A new `done` or `thinking` starts over.

On the board (logic/actions.cpp, `docs/CONTEXT-ACTIONS.md`): **A** = the next page (back to the
top after the last), **hold A** = `{"evt":"speak","what":"last"}`, again while it reads = `"stop"`
(shown only when the hello said `"speak":true`), **tilt** forward / back = scroll, **B** or a
**shake** = close (also stops the reading), **hold B** = talk as everywhere. A is not the key
combo while the reply view shows. It stays 60 s after the last touch (and while it reads), then
Home. The board shows "Reading aloud" between `speech` `on` and `off`; asked and not answered
within 8 s, it goes back.

The agent reads the answer whole for `"what":"last"` (sentence by sentence; `speak_max_words` only
limits the automatic reading), through the speaker the *Read replies aloud* output setting picks
(the stick's, or the Mac's when it isn't connected). Nothing to read: it answers `"speech":"off"`.

**Older boards and agents.** Firmware before 2.6.0 takes `reply`, `speech` and `bye` messages
(no `"state"`) for hellos: nothing changes on its screen (a `bye` then keeps the agent "ready" for
its 25 s, as before); `rid` / `parts` in `done` are ignored and the 300 characters show as before.
A Mac app up to 2.3.2 never says `"speak":true`, so the board offers no listen.

Audio frames: 16 kHz mono IMA-ADPCM, ≤20 ms each, little-endian:
`[seq u16][predictor i16][step index u8][samples, 4 bits each, low nibble first]`.
Each frame carries the decoder state at its start, so a lost frame only loses
its own 20 ms. `seq` restarts at 0 for every talk. The first frames are the
pre-roll (recorded since B went down) and arrive faster than real time.

**Wireless Wispr mic** (StickS3 firmware 1.7.0+; the mic device 1.7.1+): the same audio frames, for Wispr
instead of a request. The board streams while A holds the combo when all of these
hold: its own switch is on (menu *Wireless mic*, `@wmic on=0|1`, state `wirelessMic`,
default on), the agent's last hello said `"wmic":true`, the agent was heard from in
the last 25 s, it is not plugged into a computer (1.7.0: no host has the USB microphone open), and no B talk is recording. The
key goes down first (1.7.1 with a `wready` agent: see *the mic device* below) and the stream starts with it (no pre-roll: Wispr records from
key-down; the first ~100 ms are the mic's settle silence). While streaming, the
key-up waits 250 ms so the audio still on its way reaches Wispr before it stops.
`seq` restarts at 0 for every stream. The agent doesn't transcribe these: it plays
them in real time into the mic device's carrier (below; a lost frame becomes 20 ms
of silence). The speaker stays quiet meanwhile (the codec is half-duplex: cues wait
until the mic is off). Older agents never send `wmic`, so the board never streams to them.

*The mic device* (firmware 1.7.1 + agent with `wready`): the agent shows a public CoreAudio
aggregate device named **<stick>-bt-mic** (config `wispr_mic_name`; UID
`com.stickkey.wireless-mic`; the Rust app: the same name, UID `com.stickkey.rust-wireless-mic`) only around a hold, and the user ranks it first in Wispr's
microphone list once; Wispr switches to the highest-ranked mic present whenever devices
change. What the agent plays becomes its input through one of two *carriers* (config
`wireless_mic_carrier`: `auto` (default) | `tap` | `blackhole`):

- **Apple audio tap** (macOS 14.2+, no driver): a public, muting Core Audio process tap of
  the agent's own output in the aggregate's tap list (sub-device: the default output, for
  the clock). The agent plays into the default output; the tap mutes it and feeds the
  aggregate. Needs *System Audio Recording* (macOS asks once). Until it's granted a tap
  is silent and doesn't mute, so it's only used after an inaudible check (-80 dBFS tone
  through a test-named device, `….check`) heard the tone, and audio only goes out while
  the agent's tap exists. Tap + device are made per hold (~90–150 ms) and removed with it.
- **BlackHole 2ch**: the aggregate's only sub-device; the agent plays into BlackHole's
  output. Wispr is never set to BlackHole itself.

`auto` = the tap once its check passed, else BlackHole if installed. The name and UID are
the same for both, so Wispr's ranking survives a switch. Per press:

1. A down → the board sends `prepare` (id = a press counter) and streams right away, but
   **holds the key**.
2. The agent opens its output stream, creates the device if it isn't there (~100–170 ms; tap: tap + device),
   waits `wispr_switch_ms` (default 250) only if it just created it, and sends `ready`
   with the same id. A `ready` with another id is ignored.
3. The board presses the key on `ready`, or after **800 ms** without one
   (`wispr::READY_TIMEOUT_MS`). A released before that is cancelled: no key at all,
   the stream ends with `stop`.
4. Release → the 250 ms tail → key up → `stop`. The agent keeps the device
   `wispr_tail_ms` (default 800), longer while another process is still reading it
   (≤ 4 s more; removing it mid-dictation stops Wispr with *MicDisconnected*), then
   destroys it. A `prepare` in that time finds it present: `ready` at once.

The device exists only while the board is connected by Bluetooth and not USB-mounted:
the agent answers `prepare` with `"device":false` and removes the device at once on
`{"evt":"usb","mounted":true}` or when the link drops; also when `wireless_mic` is turned
off, on exit / SIGTERM / restart, and (left over from a crash) at start.

**USB wins**: while the board is plugged into a computer (TinyUSB mounted *and* VBUS
present — a charger-only cable never mounts), A is the USB microphone exactly as
before 1.7: the key at once, no `prepare`, no Bluetooth audio. The USB mic is named
**<stick>-usb-mic**, named after the stick ("Arbaaz StickS3" → *arbaaz-sticks3-usb-mic*: lower case, other characters → "-"; *stickybot-usb-mic* when the name has nothing usable; its audio interface string; firmware 1.8.1–1.8.x: *<stick>-mic-usb*, 1.7.1–1.8.0: *stick-mic-usb*, before: "TinyUSB UAC1"). The agent names the Bluetooth one *<stick>-bt-mic* the same way (fallback *stickybot-bt-mic*; agents before the rename: *<stick>-mic-bluetooth*).

**Sounds** (`"src":"agent"`):

| Direction | Message |
|---|---|
| Mac → board | `{"src":"agent","sound":{"get":1}}`, `{"sound":{"set":{"answer":"confirmation_001"}}}`, `{"sound":{"play":"answer"}}` (an event or a tune/clip name), `{"sound":{"on":true}}`, `{"sound":{"volume":0-255}}` |
| board → Mac | `{"src":"agent","evt":"sounds","sounds":{"tunes":[…],"map":{event: tune},"on":…,"volume":…}}` after each of those |

Events: sent, answer, approval, approved, denied, error, connected, disconnected, unlock, charging, lowbattery.
Tunes: built-in Kenney clips (CC0, `tools/make_sounds.py`), the celebration clips (firmware 2.7.0+:
`applause`, `clap`, `cheer`, `party_horn`, `tada`, `drumroll`, `level_up`, `coins`; synthesized by
`tools/synth_sounds.py`, sources in [m5-stick-s3/SOUNDS.md](m5-stick-s3/SOUNDS.md)) and synthesized beeps; `off` = silent.
They're listed in `tunes` (clips first), so the dashboard offers whatever the board has.
The agent's hello may also carry `"home":{"k","a","b","u"}` (home screen card) and `"wx":{"t","hi","lo","i","c","day","at"}` (weather).
`{"src":"agent","home":{…}}` on its own (no `hello`) updates the card at once — the agent sends it when a Claude
session's `progress()` / `pin_home()` changes it (at most every 0.5 s); boards since the home card handle it.

**Events** (notification screens on StickS3 and StickC Plus2):

| Direction | Message |
|---|---|
| Mac → board | `{"src":"agent","event":{"id":"e123","level":"celebrate"\|"nice"\|"headsup","title":"PR #5507 merged","sub":"acme/web · feat: dark mode","icon":"merge"\|"pr"\|"check"\|"x"\|"review"\|"claude"\|"star"\|"bell","sound":""}}` |
| board → Mac | `{"src":"agent","evt":"event_shown","id":"e123"}` when it appears on screen |
| Mac → board | `"eventActions":1` inside the sending Mac’s hello advertises open and read-aloud support |
| board → Mac | `{"src":"agent","evt":"event_action","id":"e123","action":"open","url":"https://github.com/acme/web/pull/9"}` |
| board → Mac | `{"src":"agent","evt":"event_action","id":"e123","action":"read"}` |

- `celebrate`: confetti, a colour pulse, the happy face and the big icon, ~6 s; default sound `jingle_win` (Kenney Music Jingles, CC0).
- `nice`: a teal-to-green toast that slides in, ~4 s; default sound `confirmation_002`.
- `headsup`: orange, pulsing; waits up to 60 s for a button press; default sound `question_001`.
- `sound`: any event, tune or clip name the board knows (see Sounds); empty = the level's default; `off` = silent
  (quiet hours); nothing plays if sounds are off. Firmware 2.7.0+: a name the board doesn't know plays the
  level's default (older firmware played nothing). The Mac picks it per event kind (dashboard → Events,
  settings `event_sounds` {kind: name | `off` | `""`}; defaults: `pr_merged` → `applause`, `release` →
  `party_horn`, `ci_fixed` → `cheer`, the rest `""`), and sends `""` for a name missing from the board's
  last `tunes` list, so older firmware still plays the level's sound.
- Up to 5 are queued and shown one at a time. They wait while an approval prompt, pairing, the menu (2.5.1+: or the Launcher), dictation (A held) or talking (B held) is on.
- Serial test: `event celebrate|nice|headsup <title>|<sub>|<icon>`; the `screens` demo shows all three.
- `kind` (agent with faces, optional): the event's kind (`pr_merged`, `ci_failed`, `ci_fixed`, `claude_done`,
  `release`, `review_requested`, ...). Firmware 2.1.0+ lets the Home face react to it as well (once the event
  screen is gone); older firmware ignores it.

Event detail fields are optional. `actor` holds up to 24 characters, `body` up to 300 and `url`
a complete HTTP(S) URL up to 200 characters. A URL that exceeds the limit is omitted. A opens
the detail page while the notification is visible. On the detail page, tap A to open a link,
hold A to read the notification aloud, or press B to close. Viewing details also works on events
without a link. Firmware offers remote actions only for a sender that advertised support.

The stick routes actions back to the Mac connection that supplied the displayed event. Each Mac
keeps up to 16 successfully delivered events per recipient connection for five minutes. To open
a link it must find that event ID on the same connection, check the submitted URL matches the
sent URL exactly, and open the stored URL. To read aloud it uses the stored notification text.
A background Mac uses its own speaker when the stick’s speaker is reserved for the selected Mac.
Each action can be used once per event. Reconnecting invalidates old requests. The on-disk
notification feed does not authorize actions.

**Faces** (StickS3 2.1.0+; the Home screen's looks, picked with `@face id=…`):

| Direction | Message |
|---|---|
| Mac → board | `{"src":"agent","world":{…}}` when something in it changes, and `"world":{…}` in every hello |

```json
"world": {
  "mergedToday": 2, "merged": 41, "ci": "green", "asks": 0, "reviews": 1,
  "claude": [{"p": "web", "s": 1500, "id": 4711}],
  "pet": {"xp": 420, "streak": 6, "acc": 3, "seed": 20261106, "greens": 14, "towers": [9, 21]}
}
```

- `merged` / `mergedToday`: PRs merged in all (one building each in StickyWorld) / today.
- `ci`: `green` | `red` | `none`, over your open PRs (red if any failed).
- `asks`: approvals and questions waiting; `reviews`: review requests waiting for you.
- `claude`: Claude Code sessions working right now (a prompt sent, its Stop not yet; at most 6):
  project (≤12 characters), seconds running, a stable 16-bit id. A session gone from the list = finished.
- `pet`: StickyBot's progress, kept by the agent (`~/.stick-agent/pet.json`; it sees every event and survives
  reflashing the stick). `xp` (the stick works out the level: level n → n+1 needs 10 + 10·n XP), `streak` (days in a
  row with a merged PR or a finished Claude task), `acc` (bits: 1 hat = 5-day best streak, 2 sunglasses = 10 green
  builds, 4 crown = 100 PRs), `seed` (the city's look), `greens` (green builds), `towers` (≤8: a release tower stands
  after that many buildings). XP: merged PR +10, CI green +3, Claude task +2, release +25.
- Usually 150–300 bytes; split into ≤180-byte writes like every message. The board keeps the last one (without the
  sessions) in NVS, so the faces draw before the agent connects. It compares each new one with the last to react
  (a PR merged → StickyBot eats a snack, a session gone → its fish leaps out); the first one after a restart isn't news.

**Games** (StickS3 2.5.0+; the menu's *Games*):

| Direction | Message |
|---|---|
| board → Mac | `{"src":"agent","evt":"game","id":"stack","score":12,"best":15,"new_best":false}` at the end of each game (also one quit or restarted from the pause menu with points), when the agent is linked |

- `id`: `stack`, `flappy`, `dino`, `reaction`, `maze`, `balance`, `catch` (`@games` lists them).
- `score`: the game's score (Reaction: the average of three rounds in ms, lower is better; `0` = a false
  start). `best`: the stick's best after this game (it keeps the bests in NVS; the agent only remembers the
  last it heard, for the dashboard). `new_best`: this game set it.
- The agent gives StickyBot a little XP: +1 for a game with points, +3 for a new best, **at most 10 XP a
  day from games** (`pet.py`: `GAME_XP_DAY_CAP`), so playing can't outrun real work (a merged PR is +10;
  a level from level 2 on needs 30+). Games don't count for the streak. The new XP reaches the faces in
  the next `world`.
- Sent once, not acknowledged: a game finished while the agent isn't linked earns nothing (the best still
  counts on the stick and shows in `@games`).
- While a game is on, approvals and questions still take the screen (the game pauses), events wait until
  the games close, and a firmware update or a face package is refused with `"why":"game"`.

### Firmware update over Bluetooth (StickS3 1.8.0+)

The agent can update the stick over this link — no USB cable, no Wi-Fi. Only the
**app image** is sent (`app.bin`, offset 0x10000 in the bundle); the bootloader,
partition table and settings (NVS) are never touched. The stick writes it to its
*other* OTA slot (`default_8MB.csv`: `ota_0` at 0x10000, `ota_1` at 0x340000,
3.2 MB each, `otadata` at 0xE000), so the running firmware stays intact until the
new one is checked and made the boot slot.

**Support:** the board's `@state` has `"ota":1` (and `"otaPending":true|false`).
Older firmware has neither, and no `…0006…` characteristic: update it over USB once.

**Messages** (all `"src":"agent"`; the board's answers are `"evt":"ota"`):

| Direction | Message |
|---|---|
| Mac → board | `{"ota":{"begin":{"size":N,"sha256":"<64 hex>","version":"1.8.1","compressed":false,"force":false}}}` |
| board → Mac | `{"evt":"ota","state":"ready","offset":0,"size":N,"resumed":false,"window":16384,"chunk":240}` — send from `offset`; at most `window` bytes past the last ack; at most `chunk` data bytes per packet (MTU − 3 − 4) |
| board → Mac | `{"evt":"ota","state":"refused","error":"busy","why":"dictation"}` — nothing started (codes below) |
| Mac → board | packets on `…0006…`: `[offset u32 LE][bytes]`, in order, write without response |
| board → Mac | `{"evt":"ota","state":"ack","offset":N}` — everything before N is written; after every 4 KB, at the end, and 150 ms after the last ack when more arrived |
| board → Mac | `{"evt":"ota","state":"ack","offset":N,"gap":true}` — a packet past N arrived, so something was lost: **resend from N** (packets after a gap are dropped; repeated every 300 ms until the resend starts) |
| Mac → board | `{"ota":{"end":1}}` once everything is acknowledged |
| board → Mac | `{"evt":"ota","state":"done","offset":N}` — size and SHA-256 match, the image is valid and set to boot; the board restarts ~1.5 s later. A repeated `end` gets `done` again |
| board → Mac | `{"evt":"ota","state":"error","error":"sha"\|"image"\|…,"offset":N}` — the transfer is over (`incomplete` is the exception: bytes are missing, the session stays; `begin` again to resume) |
| Mac → board | `{"ota":{"cancel":1}}` → `{"evt":"ota","state":"cancelled","by":"agent"}`; the stick's **B** on the update screen → `"by":"stick"` |
| Mac → board | `{"ota":{"status":1}}` → `{"evt":"ota","state":"status","receiving":…,"offset":…,"size":…,"pending":…}` |
| board → Mac | `{"evt":"ota","state":"confirmed","fw":"1.8.1"}` — after a reboot into a new image, once it has confirmed itself (see Rollback) |

Refusal / error codes: `busy` (+ `why`: `dictation`, `talk`, `approval`, `pairing`, `menu` (2.5.1+: also the Launcher), `wifi-update`, `faces` (2.4.0), `game`, `remote` (an air mouse / presenter / media mode), `ir` (the Remote screen, an IR learn or send) (2.5.0)),
`battery` (below 30 % and not on USB power; unknown counts as low), `pending` (the running image isn't
confirmed yet), `unsupported` (`compressed:true` — not implemented, send the raw image), `size` (0, bigger
than the slot, or data past the end), `sha` (not 64 hex digits, or the image read back from flash doesn't
match), `downgrade` / `same` (older / the running version without `force`), `image` (not an ESP32-S3 app
image — magic 0xE9 and chip id 9 in its header — or `esp_ota_end` refused it), `open`, `write`, `read`,
`incomplete`, `timeout` (no data or `begin` for 3 min), `not_started`.

**Flow control:** write-without-response packets can be dropped under pressure (Core Bluetooth drops them
when its queue is full; the agent waits for `canSendWriteWithoutResponse`, and the stick drops packets when
its 24 KB queue is full). The board only takes bytes in order and says where it is; the agent keeps at most
`window` bytes unacknowledged, rewinds to the offset of a `gap`, and resends from the last ack when nothing
comes back for 1 s with the window full. Duplicates are ignored (and re-acked).

**Resume:** if the link drops, the stick keeps the session (and the update screen, "Waiting for the Mac…")
for 3 minutes. A `begin` with the same `size` + `sha256` answers `ready` with `"resumed":true` and the
offset to continue from; anything else starts over.

**Checks:** the link must be encrypted (the characteristic is `WRITE_ENC`, i.e. the paired Mac); the agent
checks app.bin against the bundle manifest's sha256; the stick reads the written image back from flash,
compares its SHA-256 (mbedTLS) with `begin.sha256`, then `esp_ota_end` validates the image itself
(segments, checksum, appended hash) before `esp_ota_set_boot_partition`. Signing is not implemented yet
(hooks: `ota.verify_signature()` in the agent, before `commit()` in `ota.cpp`).

**Rollback:** the bootloader is built with `CONFIG_BOOTLOADER_APP_ROLLBACK_ENABLE`. A new image boots as
*pending verify*; firmware 1.8.0+ confirms it (`esp_ota_mark_app_valid_cancel_rollback`) after it has run
**25 s** with Bluetooth on, under the loop watchdog (5 s). Any reset before that — a crash, a hang (the
watchdog), a power cut — makes the bootloader start the previous firmware again. While pending, the stick
doesn't go to standby (waking is a reset) and refuses another update (`pending`).

**On the stick:** "Updating NN %" with a bar and the version; **B** cancels (nothing changes); the menu,
prompts, events and standby wait. Then "Restarting". On `begin` the stick asks the Mac for a quick connection interval, long
link-layer packets and the 2M PHY (macOS decides what it grants; apps on the Mac cannot set these).

### Face packages over Bluetooth (StickS3 2.4.0+)

Faces made of data ([docs/faces/FORMAT.md](docs/faces/FORMAT.md)): the dashboard installs a compiled
face (`.sfb`, at most 64 KB) on the stick, which keeps it in its flash (LittleFS on the 1.5 MB `spiffs`
partition, `/fs/faces/<id>.sfb`, at most 12). The transfer is the firmware update's: the same receiver
(windows, acks, gaps, resume), the same `…0006…` characteristic, only a file at the end instead of a
firmware image. **One bulk transfer at a time:** while a face arrives it owns `…0006…` and a firmware
`begin` is refused `busy` with `"why":"faces"`; while a firmware update runs (or is about to restart), a
face is refused `ota`.

**Support:** `@state` has `"pkgFaces":{"n":3,"fmt":[1]}` (the faces installed, the face formats the
stick reads). Older firmware has no `pkgFaces`: don't send `faces` messages or `@faces` to it.

**Messages** (all `"src":"agent"`; the board's answers are `"evt":"faces"`, with `"src":"agent"` like the
`ota` ones):

| Direction | Message |
|---|---|
| Mac → board | `{"faces":{"put":{"id":"catnap","version":"1.0.0","size":8772,"sha256":"<64 hex>","name":"Cat Nap"}}}` — `name` is optional (what the toast says; else the id) |
| board → Mac | `{"evt":"faces","state":"ready","id":"catnap","offset":0,"size":8772,"window":16384,"chunk":240,"resumed":false}` — send from `offset` (window and chunk as for firmware) |
| board → Mac | `{"evt":"faces","state":"refused","error":"busy","why":"dictation"}` — nothing started (codes below) |
| Mac → board | packets on `…0006…`: `[offset u32 LE][bytes]`, in order, write without response |
| board → Mac | `{"evt":"faces","state":"ack","offset":N}` and `…,"gap":true}` — exactly as for firmware (every 4 KB, at the end, 150 ms after news; gap: resend from N) |
| Mac → board | `{"faces":{"end":1}}` once everything is acknowledged |
| board → Mac | `{"evt":"faces","state":"done","id":"catnap","version":"1.0.0"}` — the sha256 of the file read back from flash matches, the face loads (the same checks as when it's drawn), and it replaced the old `<id>.sfb` at once. `version` is the manifest's. A repeated `end` gets `done` again |
| board → Mac | `{"evt":"faces","state":"error","error":"invalid","why":"portrait element 3: unknown type 'video'","offset":N}` — the transfer is over and nothing was installed (`incomplete` is the exception: bytes are missing, the session stays; `put` again to resume) |
| Mac → board | `{"faces":{"cancel":1}}` → `{"evt":"faces","state":"cancelled","by":"agent","offset":N}`; **B** on the stick while the toast shows → `"by":"stick"` |
| Mac → board | `{"faces":{"rm":"catnap"}}` → `{"evt":"faces","state":"removed","id":"catnap","n":1}`; `"rm":"all"` removes every one (`"id":"all","n":<how many>`); a face that isn't installed → `{"evt":"faces","state":"error","error":"notfound","id":"catnap"}` (the OTA code `not_started` keeps its underscore) |
| Mac → board | `@face id=catnap` (unchanged): make it the Home face |

Refusals (`put`): `busy` (+ `why`: `dictation`, `talk`, `approval`, `pairing`, `menu`, `wifi-update`, `game` (2.5.0), as
for firmware), `ota` (a firmware update is running), `size` (0 or more than 64 KB), `full` (12 faces
installed, or not enough room; + `why`), `id` (not `^[a-z][a-z0-9]{2,11}$`, or a built-in face's or a
reserved id), `sha` (not 64 hex digits). There is no battery minimum.

Errors (after the bytes, or instead of them): `sha` (the file read back doesn't match), `invalid` (+ `why`:
the stick never trusts the Mac, see FORMAT.md section 16), `format` (a face format this firmware doesn't
read), `firmware` (the manifest's `minFirmware` is newer than the stick's; + `why`: "needs firmware 2.5.0"),
`incomplete`, `timeout` (nothing for 3 min), `size` (data past the end), `open`, `write`, `read`,
`not_started`. **`format` and `firmware` are errors, not refusals:** the stick only knows them once it has
the file (the agent should check the catalog's `format` and `minFirmware` before sending).

**Resume:** as for firmware, the session stays 3 min after a disconnect and the same `put` (id, size,
sha256) answers `ready` with `"resumed":true`. The stick also keeps the part file
(`/fs/faces/.part` + `.part.json`), so the same `put` after a restart resumes from what it had.

**On the stick:** a small toast over Home, "Installing Cat Nap  60 %" ("waiting" when the data stops),
then "Installed Cat Nap" or "Couldn't install …" for a few seconds; the screen wakes for it.

**Listing:** `@faces` (also over Bluetooth as `{"proto":"@faces"}`) answers one page of the installed
faces, at most 6, so the reply stays short:

```json
{"ok":true,"faces":[{"id":"catnap","v":"1.0.0","sz":8772,"sha":"3f9c0a1b"},
                    {"id":"dialclock","v":"1.0.0","sz":3224,"sha":"7d10e2c4","err":"image 0: short image data"}],
 "free":712,"max":12,"more":false}
```

`v` the face's version, `sz` its size in bytes, `sha` the first 8 hex digits of its sha256, `err` only for
a face that doesn't load (the stick draws Classic instead), `free` the room left in KB, `more`: `@faces
page=1` has the next 6. `@faces rm=<id|all>` removes (`{"ok":true,"removed":N}`; 404 if it isn't
installed). Removing the Home face makes Classic the Home face. Names and titles stay on the Mac (the
catalog has them). `@state`'s `faces` still lists only the built-in faces.

### IR remote (StickS3 2.5.0+)

The stick's infrared LED and receiver (pins in `src/ir/pins.h`: TX G46, RX G42 by M5Stack's pin map;
`@ir diag` checks it) make it a learning remote. It keeps the codes itself, so its **Remote** screen
(menu → *Remote*) works without the Mac: LittleFS `/ir/<device>.json` (the face packages' partition),
at most 16 remotes of 48 buttons, 48 KB a file (`src/logic/ir_doc.h`).

**Support:** `@state` has `"ir":{"v":1,"n":<remotes>,"tx":46,"rx":42}`. Older firmware answers `@ir`
with `Unknown command`.

**Codes** are strings (`src/logic/ir_codec.h`): `nec:<addr>:<cmd>` (hex; an address / command that
isn't followed by its inverse is NEC-extended, 16 bits), `samsung:7:2`, `lg:88:c05` (LG's 28-bit AC
protocol; LG TVs are NEC), `sony12|sony15|sony20:<addr>:<cmd>`, `rc5:<addr>:<cmd>`, `rc6:<addr>:<cmd>`
(mode 0), `panasonic:<addr>:<cmd>` / `kaseikyo:<vendor>:<addr>:<cmd>`, and `raw:<kHz>:<µs>,<µs>,...`
(marks and spaces from a mark) or its compact form `raw:<kHz>:<v0>,<v1>,...:<one character 0-9a-z per
duration>`. Remotes the decoders don't know (air conditioners' long state frames) are kept raw.

**Commands** (`@ir <op> name=value&...` — on the serial port also space-separated: `ir send dev=tv
btn=volume up`). Names: devices `[a-z0-9-]`, 1–16 (`"Living Room TV"` → `living-room-tv`); buttons
lower case, letters, digits, spaces, `+ - _ . #`, 1–24.

| Op | Parameters | Answer |
|---|---|---|
| `list` | — or `dev=` (+ `page=`) | `{"devices":[{"id","n","fav"}],"max":16,"maxButtons":48,"free":<KB>}`; with `dev`: `{"dev","buttons":[{"n","p","f"}],"page","total","more"}`, 12 a page |
| `get` | `dev= btn=` | `{"dev","btn","c":"<code>","f"}` (export) |
| `send` | `dev= btn= [repeat=]` or `code= [repeat=]` | `{"sent":…}` at once; the stick sends in the background. `repeat` = extra frames (NEC/LG: repeat frames; the others the frame again; Sony at least 3) |
| `learn` | `dev= [btn=] [once=1]` | `{"learning":true,"dev","btn"}`; events follow. No `btn`: "button N". `once`: one press is enough (state remotes) |
| `listen` | `[secs=10]` | the receiver on for a while: a `heard` event per signal (finding the right pin / remote) |
| `cancel` | | stops a learn / listen |
| `put` | `dev= btn= code= [fav=]` | stores a code (import, built-in code sets) |
| `rm` | `dev= [btn=]` | removes a button, or the whole remote |
| `rename` | `dev= [btn=] to=` | renames a button, or the remote |
| `fav` | `dev= btn= [on=0\|1]` | favourites come first on the stick |
| `diag` | | `{"tx":46,"rx":42,"txIdle","rxIdle","pins":"ok"\|"swapped"\|"unknown","rmtTx","rmtRx",...}`: a receiver idles high, the LED driver's input low |

Errors: `{"ok":false,"error":"<words>","code":"notfound"|"code"|"name"|"full"|"exists"|"hardware"|"storage"}`.

Over Bluetooth the agent sends these as `{"proto":"@ir op=…"}`, or as `{"src":"agent","ir":{"<op>":{…args}}}`
(answered `{"src":"agent","evt":"ir","op":"<op>","reply":{…}}`). Learning and listening report
(board → Mac, `"src":"agent","evt":"ir"`):

| `state` | Fields | When |
|---|---|---|
| `learning` | `dev`, `btn`, `step` 1 / 2 | started; first press heard (press again) |
| `mismatch` | `dev`, `btn` | the second press differed: press again (it counts as the first) |
| `saved` | `dev`, `btn`, `p` (protocol or `raw`), `code` (≤ 64 chars), `n` | learned and stored |
| `timeout` / `error` (`error`) / `cancelled` (`by`) | | nothing for 30 s / couldn't store / stopped (B on the stick or `cancel`) |
| `listening` / `heard` (`code` or `p:"raw"`, `n`) / `listened` | | `listen` |

**Receiving** uses the RMT peripheral (DMA, two buffers taking turns, a 1 µs glitch filter, 12 ms idle
ends a frame; frames < 150 ms apart are one capture with their gap). Learning compares two presses (the
same protocol code, or every duration within 25 %). **Sending**: RMT at 1 µs with the protocol's carrier
(38 kHz; Sony 40, RC5/RC6 36, Panasonic 37; raw: its own), 33 % duty.

**On the stick:** menu → *Remote*: the remotes (and *Favourites*), A opens, B next, B-B previous, hold B
leaves; in a remote A sends (held: repeats), B-B-B stars, *+ Learn a button* learns. A learn started
from the Mac shows on the stick too (B cancels).

## 6. Multiple Macs and devices (capability `multiHost`)

This extension is opt-in. Existing firmware and applications retain section 1's slots and
section 5's single-app messages. A new application first reads `@state`; only firmware with
`multiHost:1` receives the host extension. New firmware defaults to legacy mode, retains all
slot bonds, and reports a stable `deviceId`, canonical `board`, and `maxHosts:3`. Device IDs,
Mac installation IDs and CoreBluetooth peripheral UUIDs are separate identities. Labels never
identify or authenticate a peer.

### Host handshake and labels

After pairing/encryption, each new app hello includes:

```json
{"src":"agent","hello":1,"host":{"id":"host-id","name":"Test Laptop","label":"Desk","session":"connection-nonce"}}
```

`id` is persisted on that Mac installation. `name` is its detected ComputerName (max 80
characters, bounded UTF-8); `label` is a printable ASCII display label (max 12 characters).
Automatic labels are transliterated for the stick's fonts; custom labels must fit that character set. An empty user override derives the label from `name`.
A label change updates the next hello without changing bonds or identity. Firmware retains
labels for offline hosts. A host record may also include `display`, its disambiguated screen label,
which dashboards should prefer. Duplicate labels are distinguished with a stable short ID suffix
in pickers; the short label itself is never a security identity.

Shared-mode firmware binds the host to the authenticated BLE identity and that connection's
session. Legacy mode does not enroll or enforce shared host records; reinstalling the app or
changing macOS users cannot prevent the legacy hello from being handled. A timed-out capability
probe is retried with bounded backoff; a definite legacy reply keeps the legacy wire format.
In shared mode every subsequent app JSON write carries `hs` equal to this session. Handshake
is allowed before `hs` is established; a different host ID cannot overwrite an existing bonded
peer's identity. A new session invalidates old requests; invalid session, unencrypted writes,
unknown hosts and malformed/oversized names are refused. Binary streams are owned by the
connection/session that started them. RX line assembly is per connection. TX/audio/HID
notifications select one connection explicitly; private TX/audio data is not available through
shared characteristic reads. Notifications never broadcast private replies to subscribed peers.

### State, selection and mode

`@hosts` queries the bounded host list. Its response, and the unsolicited host-state event, use:

```json
{"src":"agent","evt":"hosts","shared":true,"active":"host-id","deviceId":"device-id","board":"m5-sticks3","multiHost":1,"maxHosts":3,"hosts":[{"id":"host-id","name":"Test Laptop","label":"Desk","online":true,"app":true,"active":true}]}
```

`@hosts shared=1` explicitly enables shared mode using the current slot's persistent Bluetooth
identity; the command explains that other slot identities may need guided re-pairing. `shared=0`
returns to legacy mode without deleting saved slots or bonds. An old app is supported in legacy
mode; it must upgrade before participating in shared mode. The XIAO C3 has no Mac-link extension
and retains its existing keyboard behavior.

`@hosts forget=<host-id>` removes one saved shared host; `@hosts forget=all` removes all.
Over Bluetooth, either form returns `ok:false` with an explanation to use the stick or USB;
no settings are changed and no restart is requested, even for the active authenticated host.
The stick's shared-mode **Forget saved Macs** menu action also removes all after a second press.
These actions refuse while a resource is busy, remove the corresponding host passwords and
restart after acknowledgement. Bluetooth bonds and legacy slots remain intact; Macs can enroll
again through a fresh hello. USB commands provide recovery when no app can enroll.

`{"src":"agent","hs":"connection-nonce","hosts":{"select":"host-id"}}` requests a focus
change; a request from an app requires physical confirmation. The stick's host picker can select
an authenticated connected host directly. Selection releases all keyboard/mouse state on the
old peer first and waits/refuses while recording or a transfer is busy. Reconnection never
changes focus; loss of the focused host stops input rather than choosing another host.

Keyboard/mouse/media/unlock and new voice requests go only to the selected host. The screen
shows its short label. Approval/event UI also shows the origin host, which can differ from the
selected input host. Replies and cancellation go only to the originating host and session.
Host heartbeats expire independently; an OS HID connection can remain after its app quits.
Settings queries can be answered to their requester; mutations must respect focus and resource
ownership. One operation owns each microphone, speaker and bulk transfer channel. Another host
gets a bounded busy response instead of changing someone else's operation. Disconnect/restart
revokes the connection lease; stale binary frames or responses never attach to a later operation.
Firmware/face transfer state retains its existing three-minute resume window: only the same
saved bonded host can reclaim it with a fresh-session `begin`/`put` before sending more bytes.

Passwords in shared mode belong to authenticated host records and remain write-only. A legacy
global unlock password is not automatically assigned to all hosts. USB mounted alone does not
identify its Mac: shared mode uses wireless audio unless association with the selected Mac is
verified, so a cable cannot redirect speech to another computer.

### Mac app device routing

The Rust app maintains multiple independent device sessions, with one persisted default for
legacy hooks and unscoped API calls. CoreBluetooth IDs are local transport addresses; physical
`deviceId` deduplicates a board across transports when available. Old single `stick` configuration
migrates without discarding preferences. Discovery never automatically enrolls unrelated devices.

- `GET /api/devices`: configured device list, default ID and local host metadata.
- `POST /api/devices` with `{address,name}`: explicitly add a scanned target.
- `DELETE /api/devices/{id}`: remove/pause only that device.
- `POST /api/devices/{id}/default`: choose default for unscoped calls.
- `POST /api/devices/{id}/pause` with `{paused:true|false}`: pause/resume only that device.
- `/api/devices/{id}/api/...`: existing API route against that immutable device session.
- `GET /api/host` and `PUT /api/host` with `{label:"Desk"}`: local Mac name/effective short
  label; empty label restores the automatic abbreviation.

Device events include `device_id`; changing a browser view never retargets an existing job.
A missing device returns an explicit error rather than falling back to the default. MCP tools
can select `device_id`; omitted IDs use the default. Shared dashboard clients capability-gate
the device manager and retain the legacy single-device UI when these endpoints are absent.

Voice replies retain originating device/session. A shared speech model and Mac audio device
are arbitrated: only one dictation stream runs per Mac, with explicit busy responses to others.
Approval requests sent to multiple configured destinations resolve once, then clear all other
displays. Permission prompts retain destination device IDs across reconnects and resend on each
device's current session; stale-session work and answers from unrelated devices are rejected.
Questions and voice results remain session-bound. With no valid configured approval destinations,
the permission hook returns immediately for terminal fallback. Removal prunes saved destination
lists, and invalid saved device entries are skipped at startup without stopping healthy sessions.
Notifications default to the default device; additional destinations are explicit.
Mac config `notification_devices` and `approval_devices` are `null` for the default, an array of
configured IDs for those destinations, or `[]` for no hardware destinations. The Devices page
edits these through `/api/devices/primary/api/config`, independent of the selected/default view.
Firmware operations bind to a device and require compatible board/chip/layout metadata before
any BLE/USB write. Missing compatible firmware means unavailable, never a different board's image.

### USB identity checks and recovery

`GET /api/firmware` in the Rust app includes `usb_recovery:{ports,boards}`: passive candidate port
metadata and supported models with available matching bundles. Generic CH9102/CH343 bridges are
never opened during discovery, fallback routing or bootloader polling. Only an explicitly selected
flash/recovery port is probed. Normal flash jobs issue `@state` at most once and use its identity
for both device selection and bundle validation.

`POST /api/firmware/flash` accepts `{port,backup,recovery_board?}`. Recovery requires an explicit
physical model (`m5-sticks3` or `m5-stickc-plus2`) and USB port; it can work without running
firmware. A supplied model must agree with any working firmware reply. Without a reply, esptool
checks the model's chip using a ROM command before writing; a mismatch/error stops the job.
The chip check does not claim to identify the physical board model, which the person selects.
App/bootloader silicon, manifest layout, hashes and the NVS exclusion are still enforced.

After an S3 touch, a matching serial is preferred. If ROM uses a different serial, the fallback
requires exactly one bootloader, newly appeared since that touch, with the old application port
gone. Existing unrelated bootloaders and ambiguous candidates never qualify. Exact descriptor
observations and remaining recovery checks are recorded in `docs/MULTI_DEVICE.md`. Legacy Python
omits this recovery capability and retains its existing USB API/UI.
