#include <unity.h>
#include <string.h>
#include "logic/pages.h"

using pages::Id;

void setUp() {}
void tearDown() {}

static bool parse(const char* s, pages::Order& o) { return pages::parse(s, strlen(s), o); }

void defaults_are_home_agent_apps() {
  const auto o = pages::defaults();
  TEST_ASSERT_EQUAL_STRING("home,agent,apps", pages::pack(o).c_str());
  TEST_ASSERT_EQUAL(-1, o.indexOf(Id::STATUS));
}

void parse_accepts_known_unique_ids_with_home() {
  pages::Order o;
  TEST_ASSERT_TRUE(parse("today,home,work,status", o));
  TEST_ASSERT_EQUAL_STRING("today,home,work,status", pages::pack(o).c_str());
  TEST_ASSERT_TRUE(parse("home", o));
  TEST_ASSERT_EQUAL(1, o.n);
}

void parse_rejects_bad_lists_and_keeps_the_old_one() {
  pages::Order o = pages::defaults();
  for (const char* bad : {"", "agent,apps", "home,home", "home,", ",home", "home,,agent", "home,h", "home,appsx",
                          "home,a", "home,agent,status,apps,today,work,home"}) {
    TEST_ASSERT_FALSE_MESSAGE(parse(bad, o), bad);
  }
  TEST_ASSERT_TRUE(o == pages::defaults());
}

void next_wraps_both_ways_and_falls_back_home() {
  pages::Order o;
  parse("home,agent,apps", o);
  TEST_ASSERT_TRUE(pages::next(o, Id::HOME, 1) == Id::AGENT);
  TEST_ASSERT_TRUE(pages::next(o, Id::APPS, 1) == Id::HOME);
  TEST_ASSERT_TRUE(pages::next(o, Id::HOME, -1) == Id::APPS);
  TEST_ASSERT_TRUE(pages::next(o, Id::STATUS, 1) == Id::HOME);  // removed while shown
}

int main() {
  UNITY_BEGIN();
  RUN_TEST(defaults_are_home_agent_apps);
  RUN_TEST(parse_accepts_known_unique_ids_with_home);
  RUN_TEST(parse_rejects_bad_lists_and_keeps_the_old_one);
  RUN_TEST(next_wraps_both_ways_and_falls_back_home);
  return UNITY_END();
}
