// The status screen's pages, flicked through in the order the user chose in the app
// (firmware 2.10.0): which pages, in what order. Home is always there. Pure C++ (native-tested).
//
// Wire form (`@pages list=home,agent,apps`, `@state` "pages"): page ids, comma-separated.
#pragma once
#include <stddef.h>
#include <stdint.h>
#include <string>

namespace pages {

enum class Id : uint8_t { HOME, AGENT, STATUS, APPS, TODAY, WORK, COUNT };
constexpr int COUNT = (int)Id::COUNT;

struct Info {
  const char* id;     // "today" on the wire
  const char* title;  // "Today" in the app
};
const Info& info(Id p);
bool fromId(const char* s, size_t n, Id& out);  // an exact id, never a prefix or a letter

struct Order {
  Id      ids[COUNT];
  uint8_t n = 0;
  int  indexOf(Id p) const;  // -1 if not shown
  bool operator==(const Order& o) const;
};

Order defaults();  // Home, Agent, Apps (Status is an option since 2.10.0)

// "home,agent,apps": known ids, each once, Home among them. false leaves `out` alone.
bool parse(const char* s, size_t n, Order& out);
std::string pack(const Order& o);

// The page `step` (+1 / -1) away from `current`, wrapping; Home if `current` isn't shown.
Id next(const Order& o, Id current, int step);

}  // namespace pages
