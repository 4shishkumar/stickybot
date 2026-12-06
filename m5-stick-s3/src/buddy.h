// Mac link — a Nordic UART service next to the keyboard, on the same
// Bluetooth connection. Used by:
//   - the Mac agent (tools/mac-agent): hold B to talk, status back on screen;
//     audio goes over an extra notify characteristic (see mic.cpp)
//   - the Claude Code hook (tools/claude-hook): permission prompts, A/B
//   - Claude's "Hardware Buddy" protocol, which the hook reuses:
//     https://github.com/anthropics/claude-desktop-buddy/blob/main/REFERENCE.md
//     (the Claude desktop app itself only lists devices named "Claude...", so
//     it only finds the stick if you give it such a name)
// Writes need an encrypted (paired) link, so only your own Mac can use it.
#pragma once
#include <Arduino.h>
#include "logic/clock.h"
#include <string>

namespace events { struct Event; }

namespace buddy {

// Prompts come from two sources: the Claude desktop app (its heartbeat
// snapshots) and the Claude Code terminal hook (messages tagged "src":"cli").
// Each source can only set or clear its own prompt.
struct Prompt {
  String id, tool, hint;
  String from;  // "" = desktop app, otherwise e.g. the terminal project name
  // A question from a Claude session (the agent's stick tools, "kind":"ask"; 1.7.2+):
  // the question and the A / B labels. Approvals leave these empty.
  bool ask = false;
  String q, a, b;
};

String deviceId();
bool forgetHosts(const String& id); // explicit recovery; caller restarts after acknowledgement
String hostState();             // bounded JSON, no secrets
String activeHostLabel();
String activeHostName();
String macPassword();           // only the focused host in shared mode
bool setMacPassword(const String& password);
bool hostBusy();
bool nextHost();                // physical menu selection; refuses while busy
void peerDisconnected(uint16_t handle);
void attach();          // call after the keyboard has started, before advertising
void loop();
bool takeWisprBusy(uint16_t& id);
bool linked();          // heard from the desktop app in the last 30 s
int  running();
int  waiting();
int  total();          // open sessions
long tokensToday();
String lastMessage();  // latest status line from the desktop app
bool hasPrompt();
const Prompt& prompt();
void decide(bool approve);  // answer the current prompt
void answer(const char* decision);  // ... with "once" | "deny" | "dismiss" (see logic/prompt.h)

// --- Mac agent ---------------------------------------------------------------
struct Agent {
  String state;  // listening / thinking / working / done / error ("" = none yet)
  String heard;  // what the agent understood
  String text;   // its reply or progress line
};
bool   agentLinked();              // agent heartbeat seen recently
const  Agent& agent();
const  Agent& lastAnswer();        // the last successful exchange ("done"), for the Agent page
uint32_t agentUpdated();           // millis() of the last status, 0 = none
void   agentTalkEvent(bool start); // tell the agent a talk press started / ended
bool   buttonAction(const char* gesture, const char* action);
void   agentCancel();              // dismissed on the stick: the agent drops the request
// The reply view (2.6.0): after "done" the agent sends the whole answer in parts
// ({"src":"agent","reply":{...}}); empty until all of them are in (the 300 characters of
// "done" show meanwhile).
const std::string& replyFull();
bool   agentSpeaks();              // the agent reads the last reply aloud on request ("speak" in its hello)
void   agentSpeak(bool start);     // ... start / stop: {"src":"agent","evt":"speak","what":"last"|"stop"}
bool   agentSpeaking();            // it's reading aloud now ({"speech":"on"}; asked and not yet heard back: true for a while)
uint32_t viewChanges();            // goes up when what the screens show changed without a new state
                                   // (the full reply arrived, speech started / stopped, the agent said bye or came back)
bool   agentWirelessMic();         // the agent can play the mic into Wispr ("wmic" in its hello)
void   wisprEvent(bool start);     // tell the agent a Wispr stream started (1.7.0 agents) / ended
bool   agentPreparesMic();         // ... and makes the stick-mic-bluetooth device on "prepare" ("wready")
void   wisprPrepare(uint16_t id);  // A down: "make the mic device" (the stream follows at once)
bool   takeWisprReady(uint16_t& id);  // the agent's "ready" arrived since (once per message)
void   setUsbMounted(bool on);     // plugged into a computer by USB: tell the agent (on change)
size_t audioPayloadMax();          // largest audio frame one notification can carry
bool   sendAudio(const uint8_t* data, size_t len);  // safe from any task
bool   eventActions(const events::Event& e);
void   eventAction(const events::Event& e, bool open);
void   eventShown(const events::Event& e);  // ack: {"src":"agent","evt":"event_shown","id":...}
void   fastLink();                 // ask the Mac for a quick connection interval (audio coming)
void   fastData();                 // ... plus long packets + the 2M PHY (firmware update coming)
void   sendLine(const String& json, bool log = true);  // one JSON line to the Mac (TX notify, split as needed)
String linkInfo();                 // "MTU 256, 15 ms" (for logs)
String clock();                    // local time "3:25" (24-hour setting: "15:25") from the agent's clock, "" until it has sent it
String ampm();                     // "AM" / "PM" ("" with the 24-hour setting)
bool   localTime(clockfmt::Local& t);  // the agent's clock in local time; false until it has sent it
int    hour();                     // local hour 0-23, -1 until the agent has sent the time
int    minuteOfDay();              // local minutes since midnight 0-1439, -1 until then
String longDate();                 // "Tuesday 20 October", "" until then
String date();                     // local "Tue 20 Oct", "" until then
// The card at the bottom of the home screen, chosen by the agent
struct HomeCard {
  String kind;    // approval | reply | claude | fact | news | history | hello | meeting
  String a, b;    // first line, second line
  bool   urgent = false;
  int    index = 0, count = 0;  // position in the agent's rotation (for the source dots)
};
HomeCard homeCard();               // kind "" when the agent is offline

// The Today page (firmware 2.10.0): the Mac's meetings for today, the next first.
// {"today":[{"t":"10:30","title":"Standup","now":true}, ...]} (up to 4)
struct TodayItem { String time, title; bool now = false; };
struct Today { TodayItem items[4]; uint8_t n = 0; bool valid = false; };
const Today& today();              // valid false when the agent is offline or hasn't sent it

// The Work page: GitHub at a glance. {"work":{"r":2,"m":5,"ci":1,"items":[{"t":"#12 Fix login","k":"review"}]}}
// r: reviews waiting for you, m: your open PRs, ci: of those with CI failing; k: review|ci|changes|approved|open
struct WorkItem { String text, kind; };
struct Work { int reviews = 0, mine = 0, red = 0; WorkItem items[4]; uint8_t n = 0; bool valid = false; };
const Work& work();

struct Weather {
  bool   valid = false;
  int    temp = 0, hi = 0, lo = 0;  // °C
  String icon;                      // clear | partly | cloudy | fog | rain | snow | storm
  String cond;                      // "light rain"
  bool   day = true;
  String place;
  uint32_t at = 0;                  // millis() when received
};
const Weather& weather();           // from the agent (Open-Meteo), stale after 2 h


}  // namespace buddy
