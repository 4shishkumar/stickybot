#include "pages.h"
#include <string.h>

namespace pages {

static const Info INFO[COUNT] = {
    {"home", "Home"}, {"agent", "Agent"}, {"status", "Status"},
    {"apps", "Apps"}, {"today", "Today"}, {"work", "Work"},
};

const Info& info(Id p) { return INFO[(int)p < COUNT ? (int)p : 0]; }

bool fromId(const char* s, size_t n, Id& out) {
  for (int i = 0; i < COUNT; ++i) {
    if (strlen(INFO[i].id) == n && !strncmp(INFO[i].id, s, n)) {
      out = (Id)i;
      return true;
    }
  }
  return false;
}

int Order::indexOf(Id p) const {
  for (int i = 0; i < n; ++i) if (ids[i] == p) return i;
  return -1;
}

bool Order::operator==(const Order& o) const {
  if (n != o.n) return false;
  for (int i = 0; i < n; ++i) if (ids[i] != o.ids[i]) return false;
  return true;
}

Order defaults() {
  Order o;
  o.ids[o.n++] = Id::HOME;
  o.ids[o.n++] = Id::AGENT;
  o.ids[o.n++] = Id::APPS;
  return o;
}

bool parse(const char* s, size_t n, Order& out) {
  Order o;
  size_t start = 0;
  while (start <= n) {
    size_t end = start;
    while (end < n && s[end] != ',') ++end;
    Id p;
    if (end == start || !fromId(s + start, end - start, p) || o.indexOf(p) >= 0 || o.n >= COUNT) return false;
    o.ids[o.n++] = p;
    if (end == n) break;
    start = end + 1;
    if (start == n) return false;  // a trailing comma
  }
  if (o.indexOf(Id::HOME) < 0) return false;
  out = o;
  return true;
}

std::string pack(const Order& o) {
  std::string out;
  for (int i = 0; i < o.n; ++i) {
    if (i) out += ',';
    out += info(o.ids[i]).id;
  }
  return out;
}

Id next(const Order& o, Id current, int step) {
  const int i = o.indexOf(current);
  if (i < 0 || !o.n) return Id::HOME;
  return o.ids[((i + step) % o.n + o.n) % o.n];
}

}  // namespace pages
