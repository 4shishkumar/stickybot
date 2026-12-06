import test from "node:test";
import assert from "node:assert/strict";

class Element extends EventTarget {
  constructor() { super(); this.children = []; }
  appendChild(node) { this.children.push(node); }
  setAttribute(key, value) { this[key] = value; }
}
globalThis.window = new EventTarget();
globalThis.HTMLElement = globalThis.Node = Element;
globalThis.document = Object.assign(new EventTarget(), {createElement: () => new Element(), createTextNode: s => s});
const {pageRows, pageList, PAGES} = await import("../../stick_agent/static/pages/buttons.js");

test("the editor lists shown pages first, in their order, then the rest", () => {
  const rows = pageRows("home,today,agent");
  assert.deepEqual(rows.map(r => [r.id, r.on]),
    [["home", true], ["today", true], ["agent", true], ["apps", false], ["work", false], ["status", false]]);
  assert.equal(rows.length, PAGES.length);
});

test("saving keeps Home and drops unknown or hidden pages", () => {
  const rows = pageRows("agent,bogus,apps");
  assert.equal(pageList(rows), "agent,apps,home"); // the unknown one is gone; Home is never dropped
  rows.find(r => r.id === "agent").on = false;
  assert.equal(pageList(rows), "apps,home");
  assert.equal(pageList(pageRows("")), "home");
});
