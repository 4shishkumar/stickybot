// Global gestures belong to the physical stick. Capture the dashboard's device when entering
// Settings and discard late state / save replies on navigation, disconnection or device switch.
import {h, card, field, proto, store, deviceApi, deviceId} from "../lib.js";
import {TILES} from "./stick_layout.js";

export const title = "Buttons & gestures";
export const subtitle = "Choose what the buttons do on this stick, and which pages a flick shows.";

// The status screen's pages (firmware 2.10.0, logic/pages.h): which, and in what order. Home stays.
export const PAGES = [["home", "Home", "The face and the card"], ["agent", "Agent", "The last answer"],
  ["apps", "Apps", "The Launcher, one flick away"], ["today", "Today", "Today's meetings (Calendar connection)"],
  ["work", "Work", "Reviews waiting, your PRs, failing CI"], ["status", "Status", "Battery, Bluetooth, Wi-Fi"]];

// The saved list ("home,agent,apps") -> the editor's rows: shown ones first in their order, then the rest.
export function pageRows(saved) {
  const shown = String(saved || "").split(",").filter(id => PAGES.some(([p]) => p === id));
  const rest = PAGES.map(([id]) => id).filter(id => !shown.includes(id));
  return [...shown.map(id => ({id, on: true})), ...rest.map(id => ({id, on: false}))];
}
export const pageList = rows => rows.filter(r => r.on || r.id === "home").map(r => r.id).join(",");
export const actions = () => [h("a", {class: "btn", href: "#settings"}, "Back to Settings")];

const GESTURES = [["b2", "Double-press B"], ["b3", "Triple-press B"], ["ab", "A + B"], ["bh", "Hold B"]];
const DISCRETE = [["unlock", "Unlock Mac"], ["launcher", "Launcher"], ["reply", "Reopen last reply"],
  ...TILES.map(([, id, name]) => ["tile:" + id, name]), ["app", "Open a Mac app…"],
  ["quick", "Run a quick command…"], ["talk", "Talk"], ["none", "Nothing"]];
const HOLD = [["talk", "Talk"], ["dictation", "Dictation"]];
const named = kind => kind === "app" || kind === "quick";
const choices = key => key === "bh" ? HOLD : DISCRETE;

function split(value) {
  for (const kind of ["app", "quick"]) {
    if (value.startsWith(kind + ":")) return [kind, value.slice(kind.length + 1)];
  }
  return [value, ""];
}

function nameError(name) {
  if (!name.trim()) return "Enter a name.";
  if (/[\p{Cc}\p{Cs}/\\]/u.test(name)) return "Use a name without slashes or control characters.";
  if (new TextEncoder().encode(name.trim()).length > 32) return "The name must fit in 32 UTF-8 bytes.";
  return "";
}

function readBindings(reply) {
  const bindings = reply?.buttons;
  for (const [key] of GESTURES) {
    if (typeof bindings?.[key] !== "string") return null;
    if (!bindings[key]) return null;
  }
  return Object.fromEntries(GESTURES.map(([key]) => [key, bindings[key]]));
}

function watchBindings(target, changed) {
  let active = true, sequence = 0, link = store.status.link, address = store.status.stick?.address;
  let online = store.online;
  // The Rust dashboard chooses an explicit device. Only the single-stick Python API uses
  // the unscoped route. Its /api/devices returns 404.
  const canRoute = target.id ? Promise.resolve(true) : target.get("/api/devices").then(r => r.missing === true);
  const current = () => active && deviceId() === target.id;
  async function read() {
    const version = ++sequence;
    if (!online || link !== "connected") { changed(null); return; }
    const routable = await canRoute;
    if (!current() || version !== sequence) return;
    if (!routable) { changed(null); return; }
    const r = await proto("state", null, target);
    if (!current() || version !== sequence) return;
    // A generic @state request can fall back to USB. Button writes are Bluetooth-only
    // so a fallback reply must never enable the editor.
    const source = r.device_address;
    const ok = r.ok && r.via === "ble" && typeof source === "string" && source;
    changed(ok ? readBindings(r.reply) : null, source, ok ? r.reply : null);
  }
  function reset() {
    ++sequence;
    changed(null);
    if (online) read();
  }
  const off = store.on((type, data) => {
    if (!current()) return;
    if (type === "event" && data.kind === "link" && data.state !== link) {
      link = data.state;
      reset();
    } else if (type === "status") {
      if (link !== data.link || online !== store.online || address !== data.stick?.address) {
        link = data.link; online = store.online; address = data.stick?.address;
        reset();
      }
    }
  });
  read();
  return {invalidate() { ++sequence; }, leave() { active = false; off(); }};
}

export function buttonSettingsLink() {
  const el = h("a", {class: "btn", href: "#settings/buttons", hidden: true}, title);
  const watch = watchBindings(deviceApi(), values => { el.hidden = !values; });
  return {el, leave: watch.leave};
}

let stop;
export function leave() { stop?.(); stop = null; }

export function render(root) {
  leave();
  const target = deviceApi();
  const content = h("div", {class: "empty"}, "Reading the stick’s buttons…");
  root.appendChild(content);
  let saved, savedAddress, savedPages = null, revision = 0;
  const current = version => revision === version && deviceId() === target.id;
  function show(values, source, reply) {
    if (savedAddress === source && JSON.stringify(saved) === JSON.stringify(values) &&
        savedPages === (reply?.pages ?? null)) return;
    savedPages = reply?.pages ?? null;
    savedAddress = source;
    saved = values;
    const version = ++revision;
    if (!values) {
      content.className = "empty";
      content.textContent = "Connect a stick with configurable buttons over Bluetooth to edit its gestures.";
      return;
    }
    content.className = "";
    const fields = new Map();
    const save = h("button", {class: "btn primary", type: "button", onclick: submit}, "Save to stick");
    const message = h("span", {role: "status", class: "small dim", "aria-live": "polite"});
    const names = h("datalist", {id: "button-quick-names"});
    target.get("/api/commands").then(doc => {
      if (!current(version)) return;
      for (const cmd of doc.commands || []) {
        if (typeof cmd.name === "string" && !nameError(cmd.name)) names.appendChild(h("option", {value: cmd.name}));
      }
    });
    let busy = false;
    for (const [key, label] of GESTURES) {
      const selector = h("select", {id: "gesture-" + key});
      const name = h("input", {type: "text", autocomplete: "off", id: "gesture-name-" + key});
      const help = h("span", {}, "Choose a saved command that needs no arguments.");
      const extra = field("", name, help);
      fields.set(key, {selector, name, extra, help, label});
      selector.addEventListener("change", () => { name.value = ""; adjust(); });
      name.addEventListener("input", adjust);
    }
    function adjust() {
      let error = "", dirty = false;
      for (const [key, {selector, name, extra, help, label}] of fields) {
        const kind = selector.value;
        extra.hidden = !named(kind);
        help.hidden = kind !== "quick";
        extra.firstChild.textContent = kind === "app" ? "Mac app name" : "Quick command name";
        if (kind === "quick") name.setAttribute("list", names.id);
        else name.removeAttribute("list");
        const invalid = named(kind) && nameError(name.value);
        if (invalid) error ||= label + " — " + invalid;
        dirty ||= binding(kind, name.value, key) !== saved[key];
        selector.disabled = name.disabled = busy;
      }
      const reachable = ["b2", "b3", "ab"].some(key => ["launcher", "tile:settings"].includes(fields.get(key).selector.value));
      if (!reachable) error ||= "Keep one gesture for Launcher or Settings so you can reach the stick’s settings.";
      save.disabled = busy || !dirty || !!error;
      message.textContent = error;
    }
    function binding(kind, name, key) { return kind === "" ? saved[key] : named(kind) ? kind + ":" + name.trim() : kind; }
    function display(bindings) {
      saved = bindings;
      for (const [key, {selector, name}] of fields) {
        selector.replaceChildren(...choices(key).map(([value, text]) => h("option", {value}, text)));
        const [kind, arg] = split(saved[key]);
        if (choices(key).some(([id]) => id === kind) && (!named(kind) || (saved[key].includes(":") && !nameError(arg)))) {
          selector.value = kind;
          name.value = arg;
        } else {
          selector.appendChild(h("option", {value: ""}, "Other (set on the stick)"));
          selector.value = "";
          name.value = "";
        }
      }
      adjust();
    }
    async function submit() {
      if (!current(version) || save.disabled) return;
      const requested = Object.fromEntries([...fields].map(([key, {selector, name}]) => [key, binding(selector.value, name.value, key)]));
      watch.invalidate();
      busy = true;
      adjust();
      message.textContent = "Saving…";
      const r = await proto("buttons", requested, target, source);
      if (!current(version)) return;
      watch.invalidate();
      busy = false;
      const confirmed = r.ok && r.device_address === source && readBindings(r.reply);
      if (!confirmed) {
        adjust();
        message.textContent = r.error || "The stick did not confirm the new bindings. Try again.";
        return;
      }
      display(confirmed);
      message.textContent = GESTURES.every(([key]) => confirmed[key] === requested[key]) ?
        "Saved to stick." : "The stick reported different bindings. Its current settings are shown.";
    }
    const rows = [...fields].flatMap(([key, {selector, extra, label}]) => [
      field(label, selector, key === "ab" ? "Press together, or press B first and add A before B becomes a hold." :
        key === "b3" ? "When the screen is asleep, the first triple press wakes it. Triple-press again to run this action." : null), extra]);
    display(values);
    content.replaceChildren(card(store.status.stick?.name || "Stick buttons", ...rows, names,
      h("p", {class: "small dim"}, "Talk on a click starts recording. Press B again to send."),
      h("div", {class: "row"}, save, message)),
      ...(typeof savedPages === "string" ? [pagesCard(savedPages)] : []));
    function pagesCard(initial) {
      let rows = pageRows(initial), saving = false;
      const list = h("div", {class: "page-list"});
      const savePages = h("button", {class: "btn primary", type: "button"}, "Save pages");
      const status = h("span", {role: "status", class: "small dim", "aria-live": "polite"});
      function draw() {
        list.replaceChildren(...rows.map((r, i) => {
          const [, label, about] = PAGES.find(([id]) => id === r.id);
          const box = h("input", {type: "checkbox", checked: r.on || r.id === "home", disabled: r.id === "home" || saving,
            "aria-label": "Show " + label});
          box.addEventListener("change", () => { r.on = box.checked; draw(); });
          const up = h("button", {class: "btn small", type: "button", disabled: i === 0 || saving, "aria-label": "Move " + label + " up"}, "↑");
          up.addEventListener("click", () => { [rows[i - 1], rows[i]] = [rows[i], rows[i - 1]]; draw(); });
          const down = h("button", {class: "btn small", type: "button", disabled: i === rows.length - 1 || saving,
            "aria-label": "Move " + label + " down"}, "↓");
          down.addEventListener("click", () => { [rows[i + 1], rows[i]] = [rows[i], rows[i + 1]]; draw(); });
          return h("div", {class: "page-row"}, h("label", {class: "switch"}, box, h("span", null, label)),
            h("span", {class: "small dim"}, about), up, down);
        }));
        savePages.disabled = saving || pageList(rows) === initial;
      }
      savePages.addEventListener("click", async () => {
        if (savePages.disabled) return;
        saving = true; draw(); status.textContent = "Saving…";
        const wanted = pageList(rows);
        const r = await proto("pages", {list: wanted}, target, source);
        if (!current(version)) return;
        saving = false;
        if (!(r.ok && r.device_address === source && r.reply?.pages === wanted)) {
          status.textContent = r.error || "The stick did not confirm the pages. Try again.";
          draw();
          return;
        }
        initial = wanted;
        savedPages = wanted;
        status.textContent = "Saved to stick.";
        draw();
      });
      draw();
      return card("Pages", h("p", {class: "small dim"}, "Flick the stick to move between these pages. Home is always there."),
        list, h("div", {class: "row"}, savePages, status));
    }
  }
  const watch = watchBindings(target, show);
  stop = () => { ++revision; watch.leave(); };
}
