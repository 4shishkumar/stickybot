// BLE macro keyboard — M5StickS3
//
// Button A (front) mirrors a key combo over Bluetooth: press = combo down,
// release = combo up (single press = once, double = twice, hold = held).
// Button B factory defaults: click = Enter, double = unlock the Mac, hold = talk to the
// Mac agent (tools/mac-agent), triple = wake the screen / open the Launcher (2.5.1: a grid
// of app tiles, launcher_session.h; its Settings tile is the settings menu).
//
// Context actions (2.6.0, logic/actions.h, docs/CONTEXT-ACTIONS.md): a screen can give the
// buttons its own meaning, shown in a hint bar at its bottom. The reply view (the agent's
// answer): A = next page, hold A = read it aloud / stop, tilt = scroll, B = close; A is not
// the key combo there. The dashboard configures double B, triple B, hold B and A+B.
//
// Motion: lift = wake screen, face-down = standby, shake = Escape (or deny a
// Claude prompt). Each can be turned off in the menu / settings page.
//
// Battery: CPU at 80 MHz, screen off by default (on for a minute after boot,
// then only via button B), standby (deep sleep) after N minutes without a
// press while on battery — button A wakes it.
//
// Microphone (push-to-talk): while A is held it streams to the Mac as a USB
// microphone (for Wispr Flow etc.); while B is held it streams to the Mac
// agent over Bluetooth.
//
// Settings live in flash and can be changed from the menu, the Wi-Fi or USB
// settings page, or serial commands — see ../PROTOCOL.md.

#include <M5Unified.h>
#include <time.h>
#include "netlog.h"
#include <WiFi.h>
#include <driver/rtc_io.h>
#include "config.h"
#include "settings.h"
#include "hid.h"
#include "ui.h"
#include "menu.h"
#include "launcher_session.h"
#include "faces/pkg/install.h"
#include "faces/pkg/package.h"
#include "web.h"
#include "battery.h"
#include "protocol.h"
#include "buddy.h"
#include "motion.h"
#include "mic.h"
#include "logic/clock.h"
#include "logic/wispr.h"
#include "logic/prompt.h"
#include "logic/orientation.h"
#include "logic/reader.h"
#include "logic/actions.h"
#include "sound.h"
#include "events.h"
#include "logic/event_sound.h"
#include "ota.h"
#include "faces/faces.h"
#include "air.h"
#include "games/games.h"
#include "ir/ir.h"
#include <HijelHID_BLEKeyboard.h>  // KEY_MOD_* constants

constexpr uint32_t CPU_MHZ           = 80;
constexpr uint32_t BOOT_SCREEN_MS    = 60000;  // screen on after power-on
constexpr uint32_t WAKE_SCREEN_MS    = 10000;  // screen on after waking from standby
constexpr uint32_t B_SCREEN_MS       = 20000;  // screen on after button B
constexpr uint32_t STATUS_POLL_MS    = 1000;
constexpr uint32_t BATTERY_REPORT_MS = 60000;  // how often the Mac is told the level
constexpr uint32_t REPEAT_DELAY_MS   = 500;
constexpr uint32_t REPEAT_EVERY_MS   = 120;
constexpr uint32_t B_HOLD_MS         = 600;   // B held this long = menu, shorter = Enter
constexpr uint32_t ENTER_MIN_HOLD_MS = 1000;  // "Enter after hold" ignores shorter A presses
constexpr int      USB_POWER_MV      = 4000;   // VBUS above this = plugged in, no standby
constexpr gpio_num_t WAKE_PIN        = board::WAKE_PIN;  // button A

constexpr uint16_t COLOR_OK   = 0x03E0;
constexpr uint16_t COLOR_WARN = 0xC300;
constexpr uint16_t COLOR_DIM  = 0x2104;

// GAME: the games (games/games.h) own the screen and buttons; LAUNCHER: the app grid, Quick
// settings and the Faces picker (launcher_session.h)
enum class Mode { STATUS, MENU, WEB, GAME, LAUNCHER };

static Mode       mode = Mode::STATUS;
static bool       agentTalking = false, latchedTalk = false, bDictating = false;
static reader::Overlay agentView;
static buttons::Chord chord;
static uint32_t   latchedAt = 0;
static bool       swallowB = false;     // a B press that dismissed an event: ignore its click
static uint32_t   swallowBUntil = 0;
static uint32_t   agentSeenAt = 0, talkEndedAt = 0, lastFrame = 0, promptAt = 0, pageAt = 0;
// The Launcher opened by flicking onto the Apps page: a flick on its grid moves on to the next page
static bool       launcherAsPage = false;
constexpr uint32_t PAGE_RETURN_MS = 10000;  // other pages go back to Home after this
constexpr uint32_t DOCK_IDLE_MS = 30000;    // on USB and untouched this long: the dock clock
static bool       docked = false;
// The dock clock is always landscape: turned to whichever long side is down, read from the
// same forgiving tracker as the landscape screens (a tilted stick counts too), or the last such
// side (default +1) while it stands upright or lies flat.
static int dockSide() {
  static int last = 1;
  switch (motion::facing().current()) {
    case orientation::Orient::LANDSCAPE_RIGHT: last = 1; break;   // rotation 1
    case orientation::Orient::LANDSCAPE_LEFT:  last = -1; break;  // rotation 3
    default: break;
  }
  return last;
}
constexpr uint32_t NO_ANSWER_MS = 20000;    // "Thinking..." with no word from the agent: give up
constexpr uint32_t REPLY_IDLE_MS = 60000;   // the reply view: back to Home after this without a touch
constexpr uint32_t HOME_HINTS_MS = 4000;    // Home's hint bar, after the screen wakes

// The reply view (2.6.0): the agent's answer ("done") to read, page and scroll, and to have read
// aloud. Which line is at the top, the tilt that scrolls it, and A while it's the reader's.
static reader::Pager      replyPager;
static reader::TiltScroll replyTilt;
// the notification detail page's body: its first line, and how many there are / fit
static reader::TiltScroll detailTilt;
static uint32_t           detailTiltAt = 0;
static int                detailTop = 0, detailTotal = 0, detailVisible = 0;
static bool               replyA = false;      // this A press began on the reply view: not the key combo
static uint32_t           replyTiltAt = 0;
static uint32_t           homeHintsUntil = 0;
static std::string        replyShort;          // "done"'s 300 characters, until the full reply is in

static bool nightTime() { return clockfmt::isNight(buddy::hour()); }
static uint32_t   lastPing = 0;  // approval prompt sound
constexpr uint32_t PROMPT_GUARD_MS = 600;  // presses this soon after a prompt appears don't answer it
static bool       comboDown = false, dirty = true, ignoreAUntilRelease = false, ignoreBUntilRelease = false;
static uint32_t   comboSince = 0, enterAt = 0;
static bool       showingPairing = false, onUsbPower = true;
static wispr::Path aPath = wispr::Path::NONE;  // where the mic goes for the current / last A press
static uint32_t   messageUntil = 0, lastPoll = 0, lastRepeat = 0, lastInput = 0;
static uint32_t   lastBatteryReport = 0;
static int        reportedBattery = -1;
static ui::Status status{};
static ui::Page   page = ui::Page::HOME;
static orientation::Screen shownScreen{false, 0};  // the rotation the screens use now
static bool       devActive = false;  // developer mode: Wi-Fi kept on while on USB

static ui::Status readStatus() {
  hid::Bt bt = hid::state();
  return {settings::combo(), hid::slot(),
          bt == hid::Bt::CONNECTED ? 0 : bt == hid::Bt::ADVERTISING ? 1 : 2,
          battery::level(), battery::charging(), battery::line()};
}

static String   msgTitle, msgSub;  // the message on screen (redrawn when the stick turns)
static bool     msgHasSub = false;
static uint16_t msgBg = 0;

static void showMessage(const char* title, const char* sub, uint16_t bg, uint32_t ms = 1500) {
  ui::wake(ms + B_SCREEN_MS);
  ui::drawMessage(title, sub, bg);
  msgTitle = title;
  msgHasSub = sub != nullptr;
  msgSub = sub ? sub : "";
  msgBg = bg;
  messageUntil = millis() + ms;
}

static void webLines(String out[], int& n) {
  String m = web::mode(), url = web::url();
  url.replace("http://", "");
  n = 0;
  if (m == "joining") {
    out[n++] = "Joining Wi-Fi:";
    out[n++] = web::ssid();
  } else if (m == "home") {
    out[n++] = "On your Mac open:";
    out[n++] = url;
    out[n++] = "or:";
    out[n++] = WiFi.localIP().toString();
  } else if (m == "hotspot") {
    out[n++] = "Join Wi-Fi:";
    out[n++] = web::ssid();
    out[n++] = "Password:";
    out[n++] = web::password();
    out[n++] = "Then open:";
    out[n++] = url;
  }
}

// The loop task's stack (the default is 8 KB): the screens draw through deep call chains (faces,
// fonts, the dock clock) on top of the BLE handling. 16 KB leaves room to spare.
SET_LOOP_TASK_STACK_SIZE(16 * 1024);

// The screen's data, filled in place: one static copy, never a fresh one on the loop task's stack
// for each frame (the dock clock draws deep enough that a ~1 KB copy overflowed it, 2.10.0).
static ui::Dash dash_;
static const ui::Dash& readDash() {
  dash_ = ui::Dash{};
  ui::Dash& d = dash_;
  d.combo = settings::combo();
  d.slot = hid::slot();
  hid::Bt bt = hid::state();
  d.bt = bt == hid::Bt::CONNECTED ? 0 : bt == hid::Bt::ADVERTISING ? 1 : 2;
  d.name = hid::name();
  d.battery = battery::level();
  d.charging = battery::charging();
  d.batLine = battery::line();
  d.linked = buddy::linked();
  d.sessions = buddy::total();
  d.running = buddy::running();
  d.waiting = buddy::waiting();
  d.tokens = buddy::tokensToday();
  d.claudeMsg = buddy::lastMessage();
  d.clock = buddy::clock();
  d.ampm = buddy::ampm();
  d.clock24 = settings::clock24();
  clockfmt::Local lt;
  if (buddy::localTime(lt)) {
    d.wday = lt.wday;
    d.mday = lt.mday;
    d.mon = lt.mon;
  }
  d.date = buddy::date();
  d.longDate = buddy::longDate();
  d.minute = buddy::minuteOfDay();
  d.second = d.minute >= 0 ? (int)(time(nullptr) % 60) : -1;
  buddy::HomeCard hc = buddy::homeCard();
  d.cardKind = hc.kind;
  d.cardA = hc.a;
  d.cardB = hc.b;
  d.cardUrgent = hc.urgent;
  d.cardIndex = hc.index;
  d.cardCount = hc.count;
  d.hints = millis() < homeHintsUntil;
  const buddy::Weather& wx = buddy::weather();
  d.wxValid = wx.valid;
  d.wxTemp = wx.temp;
  d.wxHi = wx.hi;
  d.wxLo = wx.lo;
  d.wxIcon = wx.icon;
  d.wxCond = wx.cond;
  d.wxDay = wx.day;
  d.agentLinked = buddy::agentLinked();
  d.agentHeard = buddy::lastAnswer().heard;  // the Agent page shows the last good answer only
  d.agentText = buddy::lastAnswer().text;
  d.wifi = web::active() ? String(web::mode()) : "off";
  {  // the Today / Work / Apps pages
    const auto& t = buddy::today();
    d.todayValid = t.valid;
    d.todayN = t.n;
    for (int i = 0; i < t.n; ++i) {
      d.todayTime[i] = t.items[i].time;
      d.todayTitle[i] = t.items[i].title;
      d.todayNow[i] = t.items[i].now;
    }
    const auto& w = buddy::work();
    d.workValid = w.valid;
    d.workReviews = w.reviews;
    d.workMine = w.mine;
    d.workRed = w.red;
    d.workN = w.n;
    for (int i = 0; i < w.n; ++i) {
      d.workText[i] = w.items[i].text;
      d.workKind[i] = w.items[i].kind;
    }
    d.appsN = launcher::visibleLabels(d.appsLabel, 8);
    const auto& order = settings::pageOrder();
    ui::setPageDots(max(0, order.indexOf((pages::Id)page)), order.n);
  }
  d.fw = FW_VERSION;
  d.uptimeS = millis() / 1000;
  d.heap = ESP.getFreeHeap();
  d.chargerRestarts = battery::chargerRestarts();
  return d;
}

static uint8_t replyFlags() {
  return (buddy::agentSpeaks() ? actions::SPEECH : 0) | (buddy::agentSpeaking() ? actions::SPEAKING : 0) |
         (replyPager.paged() ? actions::PAGED : 0);
}

static void drawReplyView() {
  ui::ReplyView v;
  v.heard = buddy::lastAnswer().heard;
  const std::string& full = buddy::replyFull();
  if (full.empty()) replyShort = buddy::lastAnswer().text.c_str();
  v.text = full.empty() ? &replyShort : &full;
  v.top = replyPager.top;
  v.flags = replyFlags() & ~actions::PAGED;
  ui::ReplyLayout l = ui::drawReply(v);
  replyPager.total = l.total;
  replyPager.visible = l.visible;
  replyPager.top = l.top;
}

static void render() {
  switch (mode) {
    case Mode::STATUS:
      if (docked)                         ui::drawDock(readDash(), dockSide(), nightTime());
      else if (comboDown)                 ui::drawHolding(status.combo, aPath == wispr::Path::USB, wispr::streams(aPath));
      else if (agentTalking)              ui::drawTalk(buddy::agentLinked(), latchedTalk);
      else if (millis() < agentView.until && agentSeenAt < talkEndedAt) ui::drawAgent("thinking", "", "");
      else if (millis() < agentView.until && (agentView.recalled || buddy::agent().state == "done")) drawReplyView();
      else if (millis() < agentView.until) ui::drawAgent(buddy::agent().state, buddy::agent().heard, buddy::agent().text);
      else                                ui::drawPage(page, readDash());
      break;
    case Mode::MENU:
      ui::drawMenu(menu::view());
      break;
    case Mode::LAUNCHER:
      launcher::draw();
      break;
    case Mode::GAME:  // the games draw themselves
      break;
    case Mode::WEB: {
      String lines[8];
      int n;
      webLines(lines, n);
      ui::drawInfo("Web settings", lines, n, "Triple-B: close");
      break;
    }
  }
  if (settings::sharedHosts() && mode == Mode::STATUS) ui::drawHostLabel(buddy::activeHostLabel());
}

// --- Standby -----------------------------------------------------------------

static void standby() {
  Log.event(diagnostics::Event::Power);
  Serial.flush();
  hid::up();
  ui::wake(2000);
  ui::drawMessage("Standby", "Press A to wake", COLOR_DIM);
  delay(1500);
  ui::off();
  board::prepareStandby();  // M5.begin() turns it all back on after waking
  if (board::WAKE_PIN_PULLUP) {
    rtc_gpio_pullup_en(WAKE_PIN);
    rtc_gpio_pulldown_dis(WAKE_PIN);
  }
  esp_sleep_enable_ext0_wakeup(WAKE_PIN, 0);  // button A pulls the pin low
  esp_deep_sleep_start();
}

static void powerOff() {
  Log.event(diagnostics::Event::Power);
  Serial.flush();
  hid::up();
  ui::wake(2000);
  ui::drawMessage("Power off", "Side button turns on", COLOR_DIM);
  delay(1500);
  M5.Power.powerOff();  // power chip L0: everything off, charges at full speed
}

// Double-press B: wake the Mac's lock screen and type the saved password.
static void unlockMac() {
  String pass = buddy::macPassword();
  if (pass.isEmpty()) { showMessage("No password", "Set it on the settings page", COLOR_WARN, 2500); return; }
  if (!hid::connected()) { showMessage("Not connected", nullptr, COLOR_WARN); return; }
  ui::wake(5000);
  String targetName = buddy::activeHostLabel();
  ui::drawMessage("Unlocking", targetName.length() ? targetName.c_str() : "Mac", COLOR_OK);
  hid::tap(Combo{KEY_MOD_LSHIFT, 0});  // wake the display / lock screen
  delay(1200);
  hid::typeText(pass);
  hid::tapEnter();
  Log.event(diagnostics::Event::Input);  // never log the password itself
  sound::play(sound::Cue::UNLOCK);
  dirty = true;
}

static bool canStandby() {
  uint8_t m = settings::standbyMin();
  return m && !onUsbPower && mode == Mode::STATUS && !comboDown && !web::active() && !ota::active() &&
         !ota::pendingVerify() &&  // waking from standby is a reset: it would roll a new firmware back
         !hid::pairingCode() && millis() - lastInput > (uint32_t)m * 60000;
}

// --- Button A: the combo -------------------------------------------------------

// Wireless Wispr mic: while streaming, the key-up waits a moment (keyUpAt) for the
// audio still on its way to the Mac, so Wispr doesn't stop before the last words.
// With a 1.7.1+ agent the key-down waits too (wisprGate): the agent first makes the
// "stick-mic-bluetooth" device appear, so Wispr has switched to it when it starts.
// Plugged into a computer by USB, A is the USB mic exactly as before (no waiting).
static bool        wisprMic = false;
static uint32_t    keyUpAt = 0, releasedAt = 0;
static wispr::Gate wisprGate;
static uint16_t    holdId = 0;


static void comboKeyDown() {
  hid::down(settings::combo());
  Log.event(diagnostics::Event::Input);
}

static void comboUp() {
  keyUpAt = 0;
  hid::up();  // always release, even if pairing dropped mid-press
  if (wisprMic) mic::wisprEnd();
  wisprMic = false;
  Log.event(diagnostics::Event::Input);
  uint16_t delayMs = settings::enterDelayMs();
  if (delayMs && releasedAt - comboSince >= ENTER_MIN_HOLD_MS)
    enterAt = max((uint32_t)millis() + 1, releasedAt + delayMs);  // from the release, as without the tail
}

static void comboPress() {
  if (!hid::connected()) {
    if (ui::awake()) showMessage("Not connected", "Pair on the Mac first", COLOR_WARN);
    Log.event(diagnostics::Event::Settings);
    return;
  }
  if (keyUpAt) comboUp();  // pressed again during the tail: finish the last press first
  enterAt = 0;  // a new press cancels a pending Enter
  aPath = wispr::choosePath({settings::wirelessMic(), buddy::agentWirelessMic(), buddy::agentPreparesMic(),
                             buddy::agentLinked(), mic::usbMounted(), mic::usbStreaming(),
                             mic::wisprStreaming() || agentTalking});
  if (settings::sharedHosts() && settings::wirelessMic() && aPath != wispr::Path::BT_PREPARE) {
    showMessage("Mac mic unavailable", "Open the app on the input Mac", COLOR_WARN);
    return;
  }
  bool prepare = aPath == wispr::Path::BT_PREPARE;
  if (wispr::streams(aPath) && !mic::wisprStart(prepare, ++holdId)) aPath = wispr::Path::NONE;  // mic busy
  wisprMic = wispr::streams(aPath);
  comboDown = true;
  mic::usbTalk(true);
  comboSince = millis();
  dirty = true;
  if (aPath == wispr::Path::BT_PREPARE) {  // the stream runs already; the key waits for the agent's mic
    wisprGate.begin(millis(), holdId);
    Log.event(diagnostics::Event::Mic);
  } else {
    comboKeyDown();  // USB / no stick mic / older agent: the key never waits
  }
}

// The agent's "ready" (or the timeout) puts the key down for a waiting press.
static void wisprGateLoop() {
  uint16_t id;
  if (buddy::takeWisprBusy(id) && id == holdId) {
    wisprGate.release(); hid::up(); mic::wisprEnd();
    wisprMic = comboDown = false; enterAt = keyUpAt = 0;
    showMessage("Microphone busy", "Another stick is dictating", COLOR_WARN);
    dirty = true; return;
  }
  if (buddy::takeWisprReady(id) && !wisprGate.ready(id)) Log.event(diagnostics::Event::Mic);
  if (wisprGate.poll(millis()) != wispr::Gate::Step::PRESS) return;
  if (wisprGate.timedOut() && settings::sharedHosts()) {
    mic::wisprEnd(); wisprMic = comboDown = false; enterAt = keyUpAt = 0;
    showMessage("Mic not ready", "Try again when the Mac is ready", COLOR_WARN);
    dirty = true; return;
  }
  if (wisprGate.timedOut()) Log.event(diagnostics::Event::Mic);
  else Log.event(diagnostics::Event::Mic);
  comboKeyDown();
}

static void sendEnter(const char* why) {
  if (!hid::connected()) return;
  hid::tapEnter();
  Log.event(diagnostics::Event::Input);
}

static void comboRelease() {
  if (!comboDown) return;
  comboDown = false;
  mic::usbTalk(false);
  dirty = true;
  releasedAt = millis();
  if (wisprGate.release() == wispr::Gate::Step::CANCEL) {  // let go before the mic was ready: no key at all
    if (wisprMic) mic::wisprEnd();
    wisprMic = false;
    enterAt = 0;
    Log.event(diagnostics::Event::Mic);
    return;
  }
  uint32_t tail = wispr::keyUpDelayMs(wisprMic);
  if (tail) keyUpAt = millis() + tail;
  else comboUp();
}

// --- Firmware update over Bluetooth ------------------------------------------------

// Why an update can't start right now (the agent shows it), nullptr = it can.
static const char* otaBusy() {
  if (comboDown || mic::wisprStreaming()) return "dictation";
  if (agentTalking) return "talk";
  if (buddy::hasPrompt()) return "approval";
  if (hid::pairingCode()) return "pairing";
  if (mode == Mode::MENU || mode == Mode::LAUNCHER) return "menu";
  if (mode == Mode::GAME) return "game";
  if (web::busy()) return "wifi-update";
  if (faces::pkg::install::receiving()) return "faces";  // a face package is arriving (one transfer at a time)
  if (air::active()) return "remote";  // the air mouse / presenter / media remote (air.h)
  if (ir::screenActive() || ir::learning() || ir::sending()) return "ir";  // the IR remote screen, a learn or a send
  return nullptr;
}

// While an update runs it owns the screen and the buttons: B cancels, A does nothing.
static bool otaLoop() {
  static bool was = false;
  ota::loop();
  if (ota::active()) {
    was = true;
    if (M5.BtnB.wasPressed()) {
      ota::cancelByUser();
      swallowB = true;  // that press isn't an Enter
    }
    return true;
  }
  if (was) {
    was = false;
    ignoreAUntilRelease = M5.BtnA.isPressed();
    swallowB = swallowB || M5.BtnB.isPressed();
    dirty = true;
  }
  // A face package arriving: a toast over Home (faces/pkg/install.cpp), B cancels it
  faces::pkg::install::loop();
  faces::pkg::loop();
  if (faces::pkg::install::receiving() && mode == Mode::STATUS && ui::awake() && M5.BtnB.wasPressed()) {
    faces::pkg::install::cancelByUser();
    swallowB = true;  // that press isn't an Enter
  }
  String notice;
  if (ota::takeNotice(notice)) showMessage(notice.c_str(), "Nothing changed on the stick", COLOR_WARN, 3000);
  return false;
}

// --- Menu ------------------------------------------------------------------------

static void onMenu(menu::Action a) {
  switch (a) {
    case menu::Action::NONE:
      return;
    case menu::Action::REDRAW:
      break;
    case menu::Action::TEST:
      if (hid::connected()) hid::tap(menu::draft().combo);
      else showMessage("Not connected", nullptr, COLOR_WARN);
      break;
    case menu::Action::WEB:
      web::start();
      mode = Mode::WEB;
      break;
    case menu::Action::FLIP:
      settings::saveFlipped(!settings::flipped());
      ui::setFlipped(settings::flipped());
      break;
    case menu::Action::POWER_OFF:
      powerOff();
      break;
    case menu::Action::VOLUME:  // takes effect (and plays a preview) right away
      sound::setVolume(menu::draft().volume);
      if (menu::draft().sound && !sound::on()) sound::setOn(true);  // Sounds ON in the draft: hear the level
      sound::play(sound::Cue::TEST);
      dirty = true;
      return;
    case menu::Action::BRIGHTNESS:
      ui::setBrightness(menu::draft().brightnessPct);
      break;
    case menu::Action::BT_TOGGLE:
      if (hid::state() == hid::Bt::OFF) hid::reconnect();
      else hid::disconnect();
      break;
    case menu::Action::HOST_INFO: {
      String name = buddy::activeHostName(), label = buddy::activeHostLabel();
      showMessage(label.length() ? label.c_str() : "Legacy mode", name.c_str(), COLOR_OK, 6000);
      break;
    }
    case menu::Action::HOST_BUSY:
      showMessage("Cannot switch Mac", buddy::hostBusy() ? "Finish the active task first" : "No other Mac connected", COLOR_WARN, 3000);
      break;
    case menu::Action::FORGET:
      if (settings::sharedHosts()) {
        if (!buddy::forgetHosts("all")) {
          showMessage("Device is busy", "Finish the active task first", COLOR_WARN, 3000);
          break;
        }
      } else hid::forget(hid::slot());
      Log.event(diagnostics::Event::Settings);
      ui::drawMessage("Forgotten", settings::sharedHosts() ? "Macs can enroll again" : "Remove it on the Mac too", COLOR_WARN);
      delay(2000);
      ESP.restart();
      break;
    case menu::Action::SAVE: {
      const menu::Draft& d = menu::draft();
      settings::saveCombo(d.combo);
      settings::saveEnterDelayMs(d.enterDelayMs);
      settings::saveMotion(d.lift, d.faceDown, d.shake);
      settings::saveAutoRotate(d.autoRotate);
      settings::saveLandscape(d.landscape);
      settings::saveClock24(d.clock24);
      settings::saveDevMode(d.devMode);
      sound::setOn(d.sound);
      sound::setVolume(d.volume);
      settings::saveWirelessMic(d.wmic);
      if (!d.autoRotate) ui::setFlipped(settings::flipped());
      settings::saveStandbyMin(d.standbyMin);
      settings::saveBrightnessPct(d.brightnessPct);
      Log.event(diagnostics::Event::Power);
      if (d.slot != hid::slot()) settings::saveSlot(d.slot);
      if (hid::needsRestart(d.combo)) {  // Fn added or removed: new keyboard identity
        Log.event(diagnostics::Event::Settings);
        ui::drawMessage("Restarting", "Fn: re-pair on the Mac", COLOR_OK);
        delay(2500);
        ESP.restart();
      }
      if (d.slot != hid::slot()) {
        settings::saveSlot(d.slot);
        Log.event(diagnostics::Event::Settings);
        ui::drawMessage("Restarting", "Switching Mac", COLOR_OK);
        delay(1500);
        ESP.restart();
      }
      mode = Mode::STATUS;
      status = readStatus();
      showMessage("Saved", comboToString(d.combo).c_str(), COLOR_OK);
      break;
    }
    case menu::Action::CANCEL:
      ui::setBrightness(settings::brightnessPct());  // undo preview
      mode = Mode::STATUS;
      break;
  }
  dirty = true;
}

// The settings menu (the Launcher's Settings tile)
static void openSettings() {
  menu::open({settings::combo(), hid::slot(), settings::standbyMin(), settings::brightnessPct(),
              settings::enterDelayMs(),
              settings::liftWakes(), settings::faceDownSleeps(), settings::shakeEscapes(),
              settings::autoRotate(), settings::landscape(), settings::clock24(), settings::devMode(), sound::on(), sound::volume(),
              settings::wirelessMic()},
             hid::state() == hid::Bt::OFF);
  mode = Mode::MENU;
  dirty = true;
}

// --- Launcher (launcher_session.h) ------------------------------------------------------------------

// The apps it opens end at Home (as before). The B click that opened one isn't a click there
// too (the IR remote reads B's click count; on Home a B click is Enter): it's swallowed.
static void onLauncher(launcher::Action a, bool byHold, bool fromAgent = false) {
  using A = launcher::Action;
  if (a == A::NONE) return;
  const bool leaves = a != A::REDRAW;
  switch (a) {
    case A::GAMES:
      games::open(shownScreen.flipped, dockSide());
      mode = Mode::GAME;
      break;
    case A::REMOTE:
      mode = Mode::STATUS;
      ir::screenOpen();
      break;
    case A::AIR: case A::PRESENTER: case A::MEDIA:  // air.h; the loop takes over at its next pass
      air::request(a == A::AIR ? air::Mode::MOUSE : a == A::PRESENTER ? air::Mode::PRESENTER : air::Mode::MEDIA, fromAgent);
      mode = Mode::STATUS;
      break;
    case A::SETTINGS:
      openSettings();
      break;
    case A::HOME:
      mode = Mode::STATUS;
      page = ui::Page::HOME;
      break;
    default:
      break;
  }
  if (leaves && mode != Mode::MENU && mode != Mode::GAME) {
    if (byHold) ignoreBUntilRelease = M5.BtnB.isPressed();
    else swallowB = true;
  }
  lastInput = millis();
  dirty = true;
}

static bool leaveWebSettings() {
  if (web::busy()) return false;
  if (devActive) web::hide();  // developer USB Wi-Fi runs in the background
  else web::stop();
  mode = Mode::STATUS;
  dirty = true;
  return true;
}

launcher::OpenResult launcher::openFromAgent(Tile tile) {
  if (!visible(tile)) return OpenResult::HIDDEN;
  // Only Home (including a pending voice reply) or the launcher grid can yield.
  // Never cancel or answer a prompt, interrupt a physical input, or discard a settings draft.
  OpenContext context;
  context.yieldingScreen = mode == Mode::STATUS || (mode == Mode::LAUNCHER && onGrid());
  context.physicalInput = comboDown || keyUpAt || enterAt || M5.BtnA.isPressed() || M5.BtnA.wasReleased() ||
                          M5.BtnB.isPressed() || M5.BtnB.wasReleased();
  context.recording = agentTalking || bDictating || mic::live() || buddy::agent().state == "listening";
  context.confirmation = buddy::hasPrompt() || hid::pairingCode();
  context.transfer = ota::active() || faces::pkg::install::receiving() || ir::sending() || web::busy();
  context.overlay = air::active() || ir::screenActive() || faces::demoActive() ||
                    events::active() || events::pending() || web::shown();
  if (!context.available()) return OpenResult::BUSY;

  agentView.close();
  talkEndedAt = 0;
  messageUntil = 0;
  docked = false;
  swallowBUntil = millis() + 900;  // pending decisions for a B click made on the previous screen
  mode = Mode::LAUNCHER;
  ui::wake(B_SCREEN_MS);
  onLauncher(openTile(tile, false), false, true);
  return OpenResult::OPENED;
}

static void mappedGesture(buttons::Slot slot) {
  const auto& binding = settings::buttonMap()[slot];
  using D = actions::Do;
  if (mode == Mode::WEB && (binding.action == D::LAUNCHER || binding.action == D::OPEN_TILE) &&
      !leaveWebSettings()) return;
  switch (binding.action) {
    case D::UNLOCK: unlockMac(); break;
    case D::LAUNCHER:
      launcher::open();
      mode = Mode::LAUNCHER;
      ui::wake(B_SCREEN_MS);
      break;
    case D::OPEN_TILE:
      launcher::open();
      mode = Mode::LAUNCHER;
      ui::wake(B_SCREEN_MS);
      onLauncher(launcher::openTile(binding.tile), false);
      break;
    case D::LAST_REPLY:
      if (buddy::lastAnswer().state != "done") {
        showMessage("No reply yet", nullptr, COLOR_WARN);
      } else {
        talkEndedAt = 0;
        replyPager = reader::Pager{};
        replyTilt.begin();
        replyTiltAt = 0;
        agentView.recall(millis() + REPLY_IDLE_MS);
        ui::wake(REPLY_IDLE_MS);
      }
      break;
    case D::TALK:
      if (mic::wisprStreaming()) break;
      if (slot != buttons::Slot::HOLD && !buddy::agentLinked()) {
        showMessage("Agent offline", "Open StickyBot on the Mac", COLOR_WARN);
        break;
      }
      agentView.close();
      agentTalking = true;
      latchedTalk = slot != buttons::Slot::HOLD;
      latchedAt = millis();
      if (buddy::agentLinked()) { mic::agentTalk(); sound::playListen(); }
      else mic::agentEnd();
      Log.event(diagnostics::Event::Mic);
      ui::wake(B_SCREEN_MS);
      break;
    case D::COMBO:
      mic::agentEnd();  // release any pre-roll before Bluetooth dictation takes the mic
      comboPress();
      bDictating = comboDown;
      break;
    case D::MAC_APP:
    case D::QUICK:
      if (!buddy::buttonAction(buttons::key(slot), binding.wire.c_str()))
        showMessage("Mac action unavailable", "Open or update StickyBot", COLOR_WARN);
      break;
    default: break;
  }
  dirty = true;
}

// --- Serial ------------------------------------------------------------------------

// Serial "screens": shows every screen with sample data (~3 s each), for design review:
// portrait first, then the landscape layouts (button A on the right, then on the left).
// "screens landscape" shows only the landscape ones.
static void screenDemo(bool portrait = true) {
  Log.event(diagnostics::Event::Display);
  ui::wake(240000);
  ui::Dash d = readDash();
  auto hold = [](uint32_t ms, auto draw) {
    for (uint32_t t0 = millis(); millis() - t0 < ms;) {
      ui::setLevel((int)(9000 + 7000 * sinf(millis() / 160.0f)));
      draw();
      ui::keepAwake();
      delay(40);
    }
  };
  auto prompts = [&] {
    hold(4000, [] { ui::drawPrompt("Bash", "rm -rf build/ && npm run build", "web"); });
    hold(4000, [] { ui::drawPrompt("Edit", "src/components/settings/ThemeToggle.tsx: replace the toggle with a three-way "
                                           "switch (light / dark / system) and keep the saved choice", "acme-web"); });
    hold(4000, [] { ui::drawAsk("Deploy the preview build to staging now, or wait for the tests to finish first?",
                                "acme-web", "Staging now", "Wait"); });
  };
  auto events = [&] {
    uint32_t t0 = millis();
    hold(6000, [&] { ui::drawEvent(0, "PR #5507 merged!", "acme/web - feat: dark mode", "merge", millis() - t0); });
    t0 = millis();
    hold(4000, [&] { ui::drawEvent(1, "PR approved", "#5510 by teammate - ready to merge", "check", millis() - t0); });
    t0 = millis();
    hold(4000, [&] { ui::drawEvent(2, "Review requested", "#5512 - fix login redirect", "review", millis() - t0); });
  };
  // The screens with text to read (all of them have a landscape layout)
  auto reading = [&](bool moods) {
    const auto& order = settings::pageOrder();
    for (int i = 0; i < order.n; i++) {
      ui::setPageDots(i, order.n);
      hold(3000, [&] { ui::drawPage((ui::Page)order.ids[i], d); });
    }
    hold(3500, [&] { ui::drawHolding(settings::combo(), true); });
    hold(3500, [] { ui::drawTalk(true); });
    hold(2500, [] { ui::drawTalk(false); });
    hold(3000, [] { ui::drawAgent("thinking", "what's on my calendar today", ""); });
    hold(3000, [] { ui::drawAgent("working", "how much disk space do I have", "Running: df -h /"); });
    hold(4000, [] { ui::drawAgent("done", "what's the weather in Bangalore", "It's 28°C in Bangalore with patchy rain nearby and 54% humidity."); });
    hold(2500, [] { ui::drawAgent("error", "open the thing", "Didn't catch that."); });
    prompts();
    if (moods) {
      static const char* MOODS[] = {"Idle", "Listening", "Thinking", "Working", "Done", "Error", "Needs you", "Offline", "Party"};
      for (int m = 0; m < ui::MOOD_COUNT; m++) hold(1800, [&] { ui::drawMood(m, MOODS[m]); });
    }
    {  // home: a fact, then the eyes peek and a news item fades in
      ui::Dash h = d;
      h.agentLinked = true; h.bt = 0;
      h.cardKind = "fact"; h.cardA = "Did you know?"; h.cardB = "Honey never spoils."; h.cardUrgent = false;
      h.cardIndex = 1; h.cardCount = 5;
      hold(1500, [&] { ui::drawPage(ui::Page::HOME, h); });
      ui::forceHomePeek();
      h.cardKind = "news"; h.cardA = "Hacker News - 433 pts"; h.cardB = "OpenBSD 8.0 released"; h.cardIndex = 2;
      hold(2800, [&] { ui::drawPage(ui::Page::HOME, h); });
      h.cardKind = "wiki"; h.cardA = "Wikipedia: London Monster"; h.cardB = "An attacker of women in London, 1788-1790."; h.cardIndex = 3;
      hold(1500, [&] { ui::drawPage(ui::Page::HOME, h); });
    }
    events();
    hold(3000, [] { ui::drawPairing(482913); });
    hold(2500, [] { ui::drawMessage("Saved", "Option+Cmd", 0x03E0); });
    {
      static const String WEB[] = {"Join Wi-Fi:", AP_SSID, "Password:", DEFAULT_PASSWORD, "Then open:", HOSTNAME ".local"};
      hold(2500, [] { ui::drawInfo("Web settings", WEB, 6, "Triple-B: close"); });
    }
  };

  if (portrait) {
    ui::setOrientation(shownScreen.flipped, 0);
    reading(true);
    {  // dock: landscape, portrait, night
      ui::Dash k = d;
      k.charging = true;
      hold(3500, [&] { ui::drawDock(k, 1, false); });
      hold(3000, [&] { ui::drawDock(k, 0, false); });
      hold(2500, [&] { ui::drawDock(k, 1, true); });
      hold(2000, [&] { ui::drawDock(k, 0, true); });
      ui::dockEnd();
    }
  }
  // Landscape: turn the stick so the arrow on the A chip points at button A
  ui::setOrientation(shownScreen.flipped, 1);
  hold(4000, [] { ui::drawMessage("Landscape, A on the right", "Turn the stick until this reads upright: the arrow on A points at button A", 0x03E0); });
  reading(false);
  ui::setOrientation(shownScreen.flipped, -1);
  hold(4000, [] { ui::drawMessage("Landscape, A on the left", "Turn the stick until this reads upright: the arrow on A points at button A", 0x03E0); });
  prompts();
  events();
  hold(4000, [] { ui::drawAgent("done", "what's the weather in Bangalore", "It's 28°C in Bangalore with patchy rain nearby and 54% humidity."); });
  ui::setOrientation(shownScreen.flipped, shownScreen.side);  // back to how the stick is held
  Log.event(diagnostics::Event::Display);
}

static void pollSerial() {
  static String line;
  while (Serial.available()) {
    char c = Serial.read();
    if (c == '\n' || c == '\r') {
      if (line == "screens") screenDemo();
      else if (line == "screens faces") faces::demoStart("all");  // runs in the loop; A or B stops it
      else if (line == "screens landscape") screenDemo(false);
      else if (line.startsWith("event ")) {  // event celebrate|nice|headsup <title>|<sub>|<icon>
        String rest = line.substring(6);
        rest.trim();
        int sp = rest.indexOf(' ');
        events::Event ev;
        String lvl = sp < 0 ? rest : rest.substring(0, sp), body = sp < 0 ? "" : rest.substring(sp + 1);
        if (!events::parseLevel(lvl, ev.level)) {
          Serial.println("event celebrate|nice|headsup <title>|<sub>|<icon>");
        } else {
          int p1 = body.indexOf('|'), p2 = p1 < 0 ? -1 : body.indexOf('|', p1 + 1);
          ev.title = p1 < 0 ? body : body.substring(0, p1);
          ev.sub = p1 < 0 ? "" : body.substring(p1 + 1, p2 < 0 ? body.length() : p2);
          ev.icon = p2 < 0 ? (ev.level == events::Level::CELEBRATE ? "merge" : ev.level == events::Level::NICE ? "check" : "review")
                           : body.substring(p2 + 1);
          if (!ev.title.length()) ev.title = lvl == "celebrate" ? "PR #5507 merged!" : lvl == "nice" ? "PR approved" : "Review requested";
          ev.id = "serial-" + String(millis());
          events::push(ev);
        }
      }
      else if (line.startsWith("sound")) {  // sound test | on | off | vol <0-255>
        String arg = line.substring(5);
        arg.trim();
        if (arg == "on" || arg == "off") sound::setOn(arg == "on");
        else if (arg.startsWith("vol")) sound::setVolume(constrain(arg.substring(3).toInt(), 0, 255));
        else if (arg.startsWith("play ")) {
          String name = arg.substring(5);
          name.trim();
          if (!sound::play(name)) Serial.printf("unknown sound '%s'\n", name.c_str());
          else Serial.printf(sound::on() && sound::volume() ? "playing %s\n" : "%s: muted\n", name.c_str());
        } else sound::play(sound::Cue::TEST);
        Serial.printf("Sounds %s, volume %u\n", sound::on() ? "on" : "off", sound::volume());
      }
      else protocol::serialLine(line);
      line = "";
      dirty = true;
    } else if (line.length() < 300) {
      line += c;
    }
  }
}

// -----------------------------------------------------------------------------------

void setup() {
  bool fromStandby = esp_sleep_get_wakeup_cause() == ESP_SLEEP_WAKEUP_EXT0;
  auto cfg = M5.config();
  M5.begin(cfg);
  setCpuFrequencyMhz(CPU_MHZ);
  M5.BtnB.setHoldThresh(B_HOLD_MS);
  board::begin();
  Serial.begin(115200);

  settings::begin();
  Serial.printf("memory: heap %u, PSRAM %u\n", (unsigned)ESP.getFreeHeap(), (unsigned)ESP.getPsramSize());
  {  // why the last start happened: a crash says PANIC (or a watchdog), so a loop like 2.10.0's shows on USB
    static const char* why[] = {"unknown", "power on", "external", "software", "PANIC", "interrupt watchdog",
                                "task watchdog", "watchdog", "deep sleep", "brownout", "sdio", "usb", "jtag",
                                "efuse", "power glitch", "cpu lockup"};
    const int r = (int)esp_reset_reason();
    Serial.printf("last reset: %s\n", r >= 0 && r < 16 ? why[r] : "?");
  }
  air::begin();
  faces::begin();
  faces::select(settings::face());
  launcher::begin();
  ui::begin();
  ui::setFlipped(settings::flipped());
  ui::setBrightness(settings::brightnessPct());
  ui::wake(fromStandby ? WAKE_SCREEN_MS : BOOT_SCREEN_MS);
  hid::begin(settings::slot());
  motion::begin();
  motion::resetFacing(settings::flipped() ? orientation::Orient::PORTRAIT_FLIPPED : orientation::Orient::PORTRAIT);
  mic::begin();
  sound::begin();

  ignoreAUntilRelease = fromStandby;  // the press that woke us isn't a combo press
  lastInput = millis();
  status = readStatus();
  ota::setBusyCheck(otaBusy);
  faces::pkg::install::setBusyCheck(otaBusy);
  ir::begin();
  ota::bootCheck();  // last: it may start the loop watchdog until a new firmware is confirmed
  Log.event(diagnostics::Event::Device);
}

void loop() {
  M5.update();
  battery::update();
  hid::loop();
  buddy::loop();
  web::loop();
  netlog::loop();
  mic::loop();
  sound::loop();
  ir::loop();
  pollSerial();
  if (otaLoop()) {
    if (events::active()) events::finish();
    delay(2);  // the update screen: no other screens, buttons or standby meanwhile
    return;
  }

  // Developer mode: on USB power keep Wi-Fi (home network) on for OTA + logs.
  {
    bool want = settings::devMode() && battery::usbPower() && settings::wifiSsid().length();
    if (want && !web::active()) web::start(false);  // in the background, no info screen
    if (want != devActive) {
      devActive = want;
      web::setKeepAlive(want);
      Log.event(diagnostics::Event::Settings);
    }
  }

  // Mode follows Wi-Fi state (it can be turned on/off over USB or by idle timeout)
  if (mode == Mode::STATUS && web::shown()) { mode = Mode::WEB; ui::wake(B_SCREEN_MS); dirty = true; }
  if (mode == Mode::WEB && !web::shown())   { mode = Mode::STATUS; dirty = true; }

  if (millis() - lastPoll > STATUS_POLL_MS) {
    lastPoll = millis();
    onUsbPower = M5.Power.getVBUSVoltage() > USB_POWER_MV;
    mic::setUsbPower(onUsbPower);
    ui::Status s = readStatus();
    if (s.bt != status.bt) {
      Log.event(diagnostics::Event::Link);
      if (s.bt == 0 || status.bt == 0) sound::play(s.bt == 0 ? sound::Cue::CONNECTED : sound::Cue::DISCONNECTED);
    }
    if (s.charging && !status.charging && millis() > 15000) sound::play(sound::Cue::CHARGING);
    static bool lowWarned = false;
    if (s.battery >= 0 && s.battery <= 15 && !s.charging && !lowWarned) { lowWarned = true; sound::play(sound::Cue::LOW_BATTERY); }
    if (s.battery > 20 || s.charging) lowWarned = false;
    if (s.battery >= 0 && s.battery != reportedBattery &&
        (reportedBattery < 0 || millis() - lastBatteryReport > BATTERY_REPORT_MS)) {
      hid::setBattery(s.battery);
      reportedBattery = s.battery;
      lastBatteryReport = millis();
    }
    if (s != status && !comboDown) dirty = true;
    status = s;
    if (mode == Mode::WEB || (mode == Mode::STATUS && ui::awake() && !comboDown)) dirty = true;
  }

  if (keyUpAt && millis() >= keyUpAt) comboUp();
  wisprGateLoop();
  buddy::setUsbMounted(mic::usbMounted());
  if (enterAt && millis() >= enterAt) {
    enterAt = 0;
    sendEnter("after hold");
  }

  auto& A = M5.BtnA;
  auto& B = M5.BtnB;
  bool aDown = A.wasPressed(), aUp = A.wasReleased(), bDown = B.wasPressed();
  bool bHold = B.wasHold();
  bool bSingle = B.wasDecideClickCount() && B.getClickCount() == 1;
  bool bDouble = B.wasDecideClickCount() && B.getClickCount() == 2;
  bool bTriple = B.wasDecideClickCount() && B.getClickCount() >= 3;
  bool bClick = B.wasClicked();  // released before the hold time (the Launcher: no wait for the count)
  if (aDown || bDown) lastInput = millis();
  if (ignoreBUntilRelease) {  // the hold that opened the menu
    if (!B.isPressed()) ignoreBUntilRelease = false;
    bDown = bSingle = bDouble = bTriple = bHold = bClick = false;
  }
  if (bDictating && !B.isPressed()) {
    comboRelease();
    bDictating = false;
  }
  if (agentTalking && buttons::finishTalk(latchedTalk, bDown, B.isPressed(), buddy::agentLinked(), millis() - latchedAt)) {
    if (latchedTalk && bDown) { swallowB = true; bDown = false; }
    latchedTalk = false;
    agentTalking = false;
    mic::agentEnd();
    if (buddy::agentLinked()) sound::play(sound::Cue::SENT);  // plays once the mic has stopped
    bSingle = bDouble = bTriple = false;
    talkEndedAt = millis();
    agentView.show(buddy::agentLinked() ? millis() + NO_ANSWER_MS : 0);  // "Thinking..." until the agent answers
    dirty = true;
  }
  // New status from the agent: show it (and wake the screen)
  if (buddy::agentUpdated() != agentSeenAt) {
    agentSeenAt = buddy::agentUpdated();
    const String& st = buddy::agent().state;
    if (st == "cancelled") {  // a quick press with no words: back to the normal screen, quietly
      agentView.close();
      talkEndedAt = 0;
      dirty = true;
    } else {
      if (st == "done") sound::play(sound::Cue::ANSWER);
      else if (st == "error") sound::play(sound::Cue::ERROR);
      uint32_t keep = st == "done" ? REPLY_IDLE_MS : st == "error" ? 6000 : 90000;  // working: Claude can take a while
      if (st == "done") {  // a new answer: the reader from the top
        replyPager = reader::Pager{};
        replyTilt.begin();
        replyTiltAt = 0;
      }
      agentView.show(millis() + keep);
      ui::wake(keep);
      dirty = true;
    }
  }
  if (agentView.until && millis() >= agentView.until) {
    // Still "Thinking..." with no word from the agent at all: say so instead of hanging
    if (agentSeenAt < talkEndedAt && talkEndedAt) {
      talkEndedAt = 0;
      showMessage("No answer", "The Mac agent didn't respond", COLOR_WARN);
      sound::play(sound::Cue::ERROR);
    }
    agentView.close();
    dirty = true;
  }


  if (ignoreAUntilRelease) {
    if (aUp || !A.isPressed()) ignoreAUntilRelease = false;
    aDown = aUp = false;
  }
  if (swallowB && !B.isPressed()) {  // keep ignoring until its click count is decided
    swallowB = false;
    swallowBUntil = millis() + 900;
  }
  if (swallowB || millis() < swallowBUntil) bDown = bSingle = bDouble = bTriple = bHold = bClick = false;

  // B first (or both in one sample) preserves the immediate A dictation press.
  // Consume its click decision before the agent screen can interpret it as cancel/close,
  // and both releases before entering a tile. A modal arriving mid-chord discards it.
  bool chordAllowed = mode == Mode::STATUS && !comboDown && !agentTalking && !ignoreAUntilRelease &&
                      !ignoreBUntilRelease && !swallowB && millis() >= swallowBUntil && !hid::pairingCode() &&
                      !buddy::hasPrompt() && !air::active() && !events::active() && !ir::screenActive() && !faces::demoActive();
  auto chordStep = chord.update(chordAllowed, aDown, A.isPressed(), B.isPressed(), B.pressedFor(B_HOLD_MS));
  bool chordFired = chordStep == buttons::ChordStep::FIRE;
  if (chordStep != buttons::ChordStep::PASS) {
    aDown = aUp = bDown = bHold = bClick = bSingle = bDouble = bTriple = false;
    if (chordFired || chordStep == buttons::ChordStep::DISCARD) {
      swallowBUntil = millis() + 900;  // M5's delayed decision for the consumed B click
      mic::agentEnd();
    }
  }

  motion::Event mev = motion::poll();
  if (events::active()) mev = motion::Event::NONE;
  if (mev != motion::Event::NONE) {
    Log.event(diagnostics::Event::Settings);
  }

  // A remote mode (air mouse / presenter / media, air.h) owns the buttons, the motion and
  // the screen. Pairing and stick confirmations take priority, even if they arrive after entry.
  {
    static bool airWas = false;
    if (air::active() && (hid::pairingCode() || buddy::hasPrompt())) {
      air::suspendInput();
    } else if (air::active()) {
      if (!airWas && events::active()) events::finish();
      if (!airWas) {  // starting (from the menu or @mode): it takes over from whatever else is open
        if (mode == Mode::GAME) games::close();  // the CPU back to 80 MHz, the speaker released
        if (mode == Mode::MENU) ui::setBrightness(settings::brightnessPct());  // the menu's drafts are dropped
        if (mode == Mode::GAME || mode == Mode::MENU || mode == Mode::LAUNCHER) mode = Mode::STATUS;
        ir::screenClose();  // a learn from the Mac carries on and shows once the mode ends
      }
      if (comboDown) comboRelease();
      if (keyUpAt) comboUp();
      airWas = true;
      if (air::loop()) {
        delay(1);
        return;
      }
    }
    if (airWas && !air::active()) {  // ended: back to Home; the buttons still down don't count
      airWas = false;
      ui::setOrientation(shownScreen.flipped, shownScreen.side);  // as the stick is held (like games / IR)
      ignoreAUntilRelease = A.isPressed();
      swallowB = B.isPressed();
      aDown = aUp = bDown = bSingle = bDouble = bTriple = bHold = bClick = false;
      lastInput = millis();
      page = ui::Page::HOME;
      lastFrame = 0;
      dirty = true;
    }
  }

  // Escape: on an agent screen, a click of B (or a shake) dismisses it and cancels
  // the request; back to Home. That click doesn't send Enter.
  // (2.6.0: what B and a shake do comes from the screen's action map, logic/actions.cpp)
  const bool agentScreen = mode == Mode::STATUS && !events::active() && !ir::screenActive() && !air::active() &&
                           agentView.until && millis() < agentView.until && !agentTalking;
  const bool agentBusy = agentScreen && !agentView.recalled && (agentSeenAt < talkEndedAt || buddy::agent().state == "thinking" ||
                                         buddy::agent().state == "working");
  const bool replyView = agentScreen && !agentBusy && !comboDown && !docked && (agentView.recalled || buddy::agent().state == "done");
  actions::Do agentAct = actions::Do::NONE;
  if (agentScreen) {
    const actions::Screen& scr = actions::screen(replyView ? actions::Id::REPLY : actions::Id::AGENT);
    const uint8_t flags = replyView ? replyFlags() : agentBusy ? actions::BUSY : 0;
    if (bSingle) agentAct = actions::lookup(scr, actions::In::B_CLICK, flags);
    else if (mev == motion::Event::SHAKE && settings::shakeEscapes()) agentAct = actions::lookup(scr, actions::In::SHAKE, flags);
    if (mev == motion::Event::FLICK_LEFT || mev == motion::Event::FLICK_RIGHT) mev = motion::Event::NONE;  // pages: not here
  }
  if (agentAct == actions::Do::CLOSE || agentAct == actions::Do::CANCEL) {
    const bool busy = agentAct == actions::Do::CANCEL;
    if (busy) buddy::agentCancel();
    if (replyView && buddy::agentSpeaking()) buddy::agentSpeak(false);  // closing the reply stops reading it
    Log.event(diagnostics::Event::Display);
    agentView.close();
    talkEndedAt = 0;
    page = ui::Page::HOME;
    bSingle = false;
    mev = motion::Event::NONE;
    dirty = true;
  }
  // Toys for the faces (StickyWorld, Aquarium), on Home only; the gestures still do their jobs
  const bool onHome = mode == Mode::STATUS && page == ui::Page::HOME && !docked && !comboDown && !agentTalking &&
                      millis() >= agentView.until;
  if (onHome && mev == motion::Event::SHAKE) faces::toy(world::Kick::SHAKE);
  if (onHome && mev == motion::Event::LIFT) faces::toy(world::Kick::LIFT);
  if ((mev == motion::Event::FLICK_LEFT || mev == motion::Event::FLICK_RIGHT) && mode == Mode::STATUS && !comboDown) {
    // through the user's pages, in their order (Settings → Buttons & gestures → Pages); Apps is
    // the Launcher itself, not a picture of it
    page = (ui::Page)pages::next(settings::pageOrder(), (pages::Id)page, mev == motion::Event::FLICK_RIGHT ? 1 : -1);
    if (page == ui::Page::APPS) {
      launcher::open();
      mode = Mode::LAUNCHER;
      launcherAsPage = true;
    }
    if (page == ui::Page::HOME) faces::toy(world::Kick::FLICK);  // flicked back to Home: a backflip
    pageAt = millis();
    lastInput = millis();
    ui::wake(B_SCREEN_MS);
    dirty = true;
  }
  // Which way the screens face: the manual flip, or with auto-rotate the motion sensor
  // (held sideways, the reading screens turn landscape). A turn redraws whatever is shown.
  bool turned = false;
  {
    orientation::Screen sc =
        orientation::choose(motion::facing(), settings::autoRotate(), settings::landscape(), settings::flipped());
    if (sc != shownScreen && mode == Mode::GAME) {
      shownScreen = sc;  // a game keeps its own orientation; this one applies when it closes
    } else if (sc != shownScreen) {
      if (sc.flipped && !shownScreen.flipped && sc.side == 0) faces::toy(world::Kick::UPSIDE_DOWN);  // turned over
      shownScreen = sc;
      ui::setOrientation(sc.flipped, sc.side);
      turned = true;
      dirty = true;
      lastFrame = 0;  // an event redraws right away
      if (messageUntil && millis() < messageUntil) ui::drawMessage(msgTitle.c_str(), msgHasSub ? msgSub.c_str() : nullptr, msgBg);
    }
  }
  {  // upside down without auto-rotate (the screen doesn't follow): the bot panics
    static int lastUp = 1;
    int up = motion::upright();
    if (!settings::autoRotate() && up == -1 && lastUp != -1) faces::toy(world::Kick::UPSIDE_DOWN);
    if (up) lastUp = up;
  }
  if (mev == motion::Event::LIFT && settings::liftWakes()) {
    lastInput = millis();
    if (ui::wake(B_SCREEN_MS)) dirty = true;
  }

  // Pairing request: show the code, A accepts, B rejects
  uint32_t code = hid::pairingCode();
  if (code) {
    if (events::active()) {
      events::finish();  // the opening press belongs to the displaced notification
      aDown = bDown = false;
      ignoreAUntilRelease = A.isPressed();
      swallowB = B.isPressed();
    }
    if (!showingPairing) {
      showingPairing = true;
      ui::wake(35000);
      Log.event(diagnostics::Event::PairingRequested);
    }
    ui::drawPairing(code);
    ui::keepAwake();
    if (aDown) { hid::confirmPairing(true); ignoreAUntilRelease = true; }
    if (bDown) { hid::confirmPairing(false); swallowB = true; }
    delay(20);
    return;
  }
  if (showingPairing) {
    showingPairing = false;
    dirty = true;
  }

  // Claude permission prompt: A approves, B denies
  static String shownPrompt;
  if (buddy::hasPrompt()) {
    if (events::active()) events::finish();  // a prompt cannot leave an armed notification gesture
    const buddy::Prompt& p = buddy::prompt();
    bool fresh = shownPrompt != p.from + ":" + p.id;
    if (fresh) {
      shownPrompt = p.from + ":" + p.id;
      promptAt = millis();
      lastPing = 0;
      ui::wake(60000);
      Log.event(diagnostics::Event::Prompt);
    }
    if (fresh || turned) {  // turning the stick redraws it; its timers carry on
      if (p.ask) ui::drawAsk(p.q.length() ? p.q : p.hint, p.from, p.a, p.b);
      else ui::drawPrompt(p.tool, p.hint, p.from);
      if (settings::sharedHosts()) ui::drawHostLabel(buddy::activeHostLabel());
    }
    ui::keepAwake();
    if (comboDown) comboRelease();
    if (millis() - promptAt < PROMPT_GUARD_MS) aDown = bDown = false;  // a press already on its way
    if (!lastPing || millis() - lastPing > 15000) {  // ping when it appears, then every 15 s
      lastPing = millis();
      sound::play(sound::Cue::APPROVAL);
    }
    bool ask = p.ask;  // (p is gone once answered)
    bool shake = mev == motion::Event::SHAKE && settings::shakeEscapes() && millis() - promptAt >= PROMPT_GUARD_MS;
    if (aDown) {
      ignoreAUntilRelease = true;
      buddy::answer(prompt::decision(ask, prompt::Input::A));
      Log.event(diagnostics::Event::PromptAnswered);
      sound::play(sound::Cue::APPROVED);
    } else if (bDown || shake) {
      if (bDown) swallowB = true;
      buddy::answer(prompt::decision(ask, bDown ? prompt::Input::B : prompt::Input::SHAKE));
      Log.event(diagnostics::Event::PromptAnswered);
      sound::play(sound::Cue::DENIED);
    }
    delay(20);
    return;
  }
  if (shownPrompt.length()) {
    shownPrompt = "";
    dirty = true;
  }

  // Event screens from the agent (celebrate / nice / headsup), one at a time,
  // never over dictation, talking, the menu or a press in progress
  {
    bool canShow = (mode == Mode::STATUS || mode == Mode::WEB) && !comboDown && !agentTalking &&
                   !ir::screenActive() && !faces::demoActive() && !A.isPressed() && !B.isPressed();
    if (!events::active() && events::pending() && canShow) {
      events::start();
      const events::Event& e = events::current();
      buddy::eventShown(e);
      ui::wake(e.level == events::Level::HEADSUP ? 61000 : 8000);
      // its own sound; one this firmware doesn't have: the level's default (silent with sound off)
      event_sound::play(e.sound.c_str(), events::defaultSound(e.level),
                          [](const char* n) { return sound::play(String(n)); });
      Log.event(diagnostics::Event::Event);
      lastFrame = 0;
    }
    if (events::active()) {
      const events::Event& e = events::current();
      auto& detail = events::detail();
      bool available = buddy::eventActions(e) && events::actionsLive(e);
      bool canOpen = available && e.url.length();
      auto input = events::expired() ? events::InputResult::CLOSE :
          detail.input(aDown, aUp, A.wasHold() || (aUp && !A.wasClicked()), bDown, canOpen, available);
      if (input == events::InputResult::CLOSE) {
        // closing the page also stops its read-aloud: it mustn't carry on under the next screen
        if (detail.read && buddy::agentSpeaking()) buddy::agentSpeak(false);
        events::finish();
        ignoreAUntilRelease = A.isPressed();
        swallowB = B.isPressed();
        dirty = true;
      } else {
        if (input == events::InputResult::DETAIL) {
          events::detailStarted();
          detailTop = detailTotal = detailVisible = 0;
          detailTilt.begin();  // tilt from how it's held now
          detailTiltAt = 0;
        }
        if (detail.shown && detailTotal > detailVisible && !A.isPressed()) {  // tilt scrolls a long message
          float ax, ay, az, gx, gy;
          motion::accel(ax, ay, az);
          ui::setTilt(ax, ay);
          ui::gravity(gx, gy);
          const uint32_t now = millis();
          const float dt = detailTiltAt ? (now - detailTiltAt) / 1000.0f : 0;
          detailTiltAt = now;
          const int n = detailTilt.feed(dt, reader::pitchDeg(gy, az));
          const int next = max(0, min(detailTop + n, detailTotal - detailVisible));
          if (next != detailTop) { detailTop = next; lastFrame = 0; }
        }
        if (input == events::InputResult::OPEN || input == events::InputResult::READ)
          buddy::eventAction(e, input == events::InputResult::OPEN);
        ui::keepAwake();
        if (input != events::InputResult::NONE || millis() - lastFrame >= (detail.shown ? 250u : 40u)) {
          lastFrame = millis();
          if (detail.shown) {
            ui::drawEventDetail(e.title, e.sub, e.actor, e.body, canOpen && !detail.opened, available && !detail.read,
                                detailTop, detailTotal, detailVisible);
          } else {
            ui::drawEvent((uint8_t)e.level, e.title, e.sub, e.icon, events::elapsed());
            if (settings::sharedHosts()) ui::drawHostLabel(buddy::activeHostLabel());
          }
        }
      }
      delay(10);
      return;
    }
  }

  // A face demo ("screens faces", the dashboard's Preview): it owns the screen; A or B ends it
  {
    static bool demoWas = false;
    if (faces::demoActive() && (aDown || bDown || mode != Mode::STATUS || comboDown || agentTalking)) {
      faces::demoStop();
      if (aDown || bDown) {
        ignoreAUntilRelease = A.isPressed();
        swallowB = B.isPressed();
        aDown = bDown = false;
      }
    }
    if (faces::demoActive()) {
      demoWas = true;
      ui::wake(B_SCREEN_MS);
      ui::keepAwake();
      if (millis() - lastFrame >= 40) {
        lastFrame = millis();
        { float ax, ay, az; motion::accel(ax, ay, az); ui::setTilt(ax, ay); }
        ui::Dash dd;
        int side = 0;
        String caption;
        if (faces::demoFrame(readDash(), dd, side, caption)) {
          ui::setOrientation(shownScreen.flipped, side);
          ui::drawFaceDemo(dd, caption);
        }
      }
      if (faces::demoActive()) {
        delay(10);
        return;
      }
    }
    if (demoWas) {  // over: back to how the stick is held
      demoWas = false;
      ui::setOrientation(shownScreen.flipped, shownScreen.side);
      lastInput = millis();
      dirty = true;
    }
  }

  // The IR remote screen (menu: Remote) or a learn started from the Mac: it owns the screen and buttons
  if (mode == Mode::STATUS && !comboDown && !agentTalking && ir::screenActive()) {
    float ax, ay, az;
    motion::accel(ax, ay, az);
    if (ir::screenLoop({aDown, aUp, A.isPressed(), bSingle, bDouble, bTriple, bHold, ax})) {
      if (aDown || bDown) lastInput = millis();
      delay(10);
      return;
    }
    ui::setOrientation(shownScreen.flipped, shownScreen.side);
    ignoreAUntilRelease = A.isPressed();
    swallowB = B.isPressed();
    page = ui::Page::HOME;
    dirty = true;
  }

  // The reply view: A pages / reads aloud (not the key combo), tilting scrolls
  if (replyView && millis() < agentView.until) {
    const actions::Screen& scr = actions::screen(actions::Id::REPLY);
    auto touch = [] {
      agentView.until = millis() + REPLY_IDLE_MS;
      ui::wake(REPLY_IDLE_MS);
      lastInput = millis();
      dirty = true;
    };
    auto run = [&](actions::Do act) {
      if (act == actions::Do::NONE) return;
      Log.event(diagnostics::Event::Reply);
      if (act == actions::Do::NEXT_PAGE) replyPager.next();
      else if (act == actions::Do::LISTEN) buddy::agentSpeak(true);
      else if (act == actions::Do::STOP_LISTEN) buddy::agentSpeak(false);
      replyTilt.begin();  // tilt from how it's held now
      touch();
    };
    if (aDown) replyA = true;  // this press is the reader's
    if (replyA) {
      if (A.wasHold()) run(actions::lookup(scr, actions::In::A_HOLD, replyFlags()));
      else if (A.wasClicked()) run(actions::lookup(scr, actions::In::A_CLICK, replyFlags()));
      if (!A.isPressed()) replyA = false;
      aDown = aUp = false;
    }
    if (actions::lookup(scr, actions::In::TILT, replyFlags()) == actions::Do::SCROLL && !A.isPressed()) {
      float ax, ay, az, gx, gy;
      motion::accel(ax, ay, az);
      ui::setTilt(ax, ay);
      ui::gravity(gx, gy);
      uint32_t now = millis();
      float dt = replyTiltAt ? (now - replyTiltAt) / 1000.0f : 0;
      replyTiltAt = now;
      int n = replyTilt.feed(dt, reader::pitchDeg(gy, az));
      if (n && replyPager.scroll(n)) touch();
    }
    if (buddy::agentSpeaking()) {  // reading aloud: the reply stays
      agentView.until = max(agentView.until, millis() + 5000);
      ui::keepAwake();
    }
  } else if (replyA) {
    if (!A.isPressed()) replyA = false;
    aDown = aUp = false;  // the rest of a press that began on the reply view
  }

  if (mev == motion::Event::SHAKE && settings::shakeEscapes() && mode != Mode::MENU && mode != Mode::GAME &&
      mode != Mode::LAUNCHER && hid::connected()) {
    hid::tapEscape();
    Log.event(diagnostics::Event::Input);
  }
  // Face-down = standby, also on USB and with developer-mode Wi-Fi in the
  // background; only skipped while a menu / settings screen / key is in use.
  if (mev == motion::Event::FACE_DOWN && settings::faceDownSleeps() && mode == Mode::STATUS && !comboDown &&
      !web::shown() && !ota::pendingVerify()) {
    Log.event(diagnostics::Event::Power);
    standby();
  }

  switch (mode) {
    case Mode::STATUS:
    case Mode::WEB:
      if (chordFired) { mappedGesture(buttons::Slot::CHORD); break; }
      if (agentTalking || bDictating) break;
      if (aDown) comboPress();  // works with the screen off; doesn't wake it
      if (aUp) comboRelease();
      if (bSingle && mode == Mode::STATUS && page == ui::Page::APPS && ui::awake()) {
        // the Apps page: B opens the Launcher on it (elsewhere B is Enter)
        launcher::open();
        mode = Mode::LAUNCHER;
        ui::wake(B_SCREEN_MS);
        dirty = true;
      } else if (bSingle) sendEnter("button B");
      if (comboDown || chord.pending) break;
      if (bDown && settings::buttonMap()[buttons::Slot::HOLD].action == actions::Do::TALK) mic::preRoll();
      if (bHold) mappedGesture(buttons::Slot::HOLD);
      if (!B.isPressed() && !agentTalking) mic::agentEnd();  // a click: drop the pre-roll
      if (bDouble) mappedGesture(buttons::Slot::DOUBLE);
      if (bTriple) {
        if (ui::wake(B_SCREEN_MS)) dirty = true;  // asleep: triple B only wakes it
        else if (mode == Mode::WEB) {  // this screen owns triple B: close web settings
          leaveWebSettings();
        } else mappedGesture(buttons::Slot::TRIPLE);
      }
      break;

    case Mode::MENU:
      ui::keepAwake();
      if (aDown) onMenu(menu::next());
      if (bDown) {
        onMenu(menu::select());
        lastRepeat = millis();
      }
      if (B.isPressed() && B.pressedFor(REPEAT_DELAY_MS) && millis() - lastRepeat > REPEAT_EVERY_MS) {
        onMenu(menu::repeat());
        lastRepeat = millis();
      }
      if (mode == Mode::MENU && menu::timedOut()) onMenu(menu::Action::CANCEL);
      break;

    case Mode::LAUNCHER: {  // A next, B open / change, hold B back, flick: the next page
      ui::keepAwake();
      launcher::Action la = launcher::Action::NONE;
      if (aDown) la = launcher::pressA();
      else if (bClick) la = launcher::clickB();
      else if (bHold) la = launcher::holdB();
      else if ((mev == motion::Event::FLICK_RIGHT || mev == motion::Event::FLICK_LEFT) && launcherAsPage &&
               launcher::onGrid()) {
        // opened as the Apps page: a flick moves on through the pages (A already goes round every tile)
        const int dir = mev == motion::Event::FLICK_RIGHT ? 1 : -1;
        page = (ui::Page)pages::next(settings::pageOrder(), pages::Id::APPS, dir);
        launcherAsPage = false;
        mode = Mode::STATUS;
        pageAt = millis();
        lastInput = millis();
        ui::wake(B_SCREEN_MS);
        if (page == ui::Page::HOME) faces::toy(world::Kick::FLICK);
        dirty = true;
        break;
      } else if (mev == motion::Event::FLICK_RIGHT || mev == motion::Event::FLICK_LEFT)
        la = launcher::flick(mev == motion::Event::FLICK_RIGHT ? 1 : -1);
      if (la == launcher::Action::NONE && launcher::timedOut()) la = launcher::Action::HOME;
      onLauncher(la, bHold);
      break;
    }

    case Mode::GAME: {
      games::Input in{};
      in.aDown = A.wasPressed();
      in.aUp = A.wasReleased();
      in.aHeld = A.isPressed();
      in.aChangedAt = A.lastChange();
      in.bClick = B.wasClicked();
      in.bHold = B.wasHold();
      in.bHeld = B.isPressed();
      float az;
      motion::accel(in.ax, in.ay, az);
      if (!games::loop(in)) {  // closed: back to Home, as the stick is held
        mode = Mode::STATUS;
        ignoreAUntilRelease = A.isPressed();
        ignoreBUntilRelease = B.isPressed();
        page = ui::Page::HOME;
        ui::setOrientation(shownScreen.flipped, shownScreen.side);
        lastInput = millis();
        dirty = true;
      }
      delay(2);  // (a short pause: the games pace their own frames)
      return;
    }
  }

  // Dock: on USB power and untouched for a while, the stick becomes a desk clock.
  // Any input (button, lift, flick) ends it — and the button still does its job.
  {
    bool want = battery::usbPower() && mode == Mode::STATUS && !comboDown && !agentTalking &&
                millis() >= agentView.until && !events::active() && !events::pending() && !messageUntil &&
                millis() - lastInput >= DOCK_IDLE_MS;
    if (want != docked) {
      docked = want;
      if (!docked) ui::dockEnd();
      else page = ui::Page::HOME;
      Log.event(diagnostics::Event::Display);
      dirty = true;
    }
    if (docked) {
      if (!ui::awake()) ui::wake(60000);
      ui::keepAwake();
      static int drawnSide = 0;  // turned over while docked: redraw at once (not just each minute)
      if (dockSide() != drawnSide) { drawnSide = dockSide(); dirty = true; }
    }
  }

  // Live screens animate (mic level, eyes): redraw them ~25 times a second
  {
    const String& st = buddy::agent().state;
    bool agentBusy = millis() < agentView.until && (agentSeenAt < talkEndedAt || st == "thinking" || st == "working");
    bool speaking = mode == Mode::STATUS && !docked && st == "done" && millis() < agentView.until && buddy::agentSpeaking();
    bool live = mode == Mode::STATUS && !docked && (comboDown || agentTalking || agentBusy);
    bool calm = mode == Mode::STATUS && !live && !docked && millis() >= agentView.until;
    bool homeAnim = calm && page == ui::Page::HOME && ui::homeAnimating();  // card fade / eyes peeking
    bool idleEyes = calm && page == ui::Page::AGENT;                          // blinking, glancing
    // the face on Home asks for its own pace (0 = Classic: only on change); slower on battery
    uint32_t faceMs = calm && page == ui::Page::HOME ? faces::frameMs(!battery::usbPower(), millis() - lastInput) : 0;
    uint32_t every = live || homeAnim ? 40 : idleEyes ? 80 : speaking ? 130 : faceMs ? faceMs : docked && battery::charging() ? 150 : 0;
    if (every && ui::awake() && millis() - lastFrame >= every) {
      lastFrame = millis();
      ui::setLevel(mic::live() ? mic::peak() : 0);
      { float ax, ay, az; motion::accel(ax, ay, az); ui::setTilt(ax, ay); }
      dirty = true;
    }
  }

  // What the screens show changed without a new state (the full reply, speech, the agent's bye /
  // return): redraw now, not at the next poll
  {
    static uint32_t seenView = 0;
    uint32_t v = buddy::viewChanges();
    if (v != seenView) {
      seenView = v;
      dirty = true;
    }
  }
  // Home's hint bar for a moment after the screen wakes
  {
    static bool wasAwake = false;
    if (ui::awake() && !wasAwake) {
      homeHintsUntil = millis() + HOME_HINTS_MS;
      dirty = true;
    }
    wasAwake = ui::awake();
    if (homeHintsUntil && millis() >= homeHintsUntil) {
      homeHintsUntil = 0;
      dirty = true;
    }
  }

  if (messageUntil) {
    if (millis() < messageUntil) dirty = false;
    else { messageUntil = 0; dirty = true; }
  }
  if (dirty && ui::awake()) {
    render();
    dirty = false;
  }
  if (mode == Mode::WEB) ui::keepAwake();
  ui::tick(!messageUntil);

  if (mode != Mode::LAUNCHER) {
    launcherAsPage = false;
    if (page == ui::Page::APPS && mode == Mode::STATUS) page = ui::Page::HOME;  // the Launcher closed
  }
  if (!ui::awake()) page = ui::Page::HOME;  // waking the screen starts on Home
  // a page taken out of the list while shown goes back Home
  if (page != ui::Page::HOME && settings::pageOrder().indexOf((pages::Id)page) < 0) { page = ui::Page::HOME; dirty = true; }
  // reading a page (any press on it) keeps it up; 10 s without input goes back Home
  if (page != ui::Page::HOME && (A.isPressed() || B.isPressed())) pageAt = millis();
  if (page != ui::Page::HOME && millis() - pageAt > PAGE_RETURN_MS) {
    page = ui::Page::HOME;
    dirty = true;
  }
  if (canStandby()) standby();
  delay(10);
}
