import fs from "node:fs";
import net from "node:net";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { once } from "node:events";
import { spawn, spawnSync } from "node:child_process";
import { createHash, randomUUID } from "node:crypto";
import { setTimeout as delay } from "node:timers/promises";

async function until(label, check, ms = 12000) {
  const end = Date.now() + ms;
  let last;
  while (Date.now() < end) {
    try {
      const value = await check();
      if (value) return value;
    } catch (err) { last = err; }
    await delay(80);
  }
  throw new Error("Waiting for " + label + (last ? ": " + last.message : ""));
}

async function connect(target) {
  const socket = new WebSocket(target.webSocketDebuggerUrl);
  let seq = 0;
  const calls = new Map();
  const listeners = new Map();
  await new Promise((resolve, reject) => {
    socket.addEventListener("open", resolve, { once: true });
    socket.addEventListener("error", reject, { once: true });
  });
  socket.addEventListener("message", ({ data }) => {
    const message = JSON.parse(data);
    if (message.id) {
      const call = calls.get(message.id);
      if (call) {
        calls.delete(message.id);
        if (message.error) call.reject(new Error(message.error.message));
        else call.resolve(message.result);
      }
    } else {
      for (const listener of listeners.get(message.method) ?? []) listener(message.params);
    }
  });
  const send = (method, params) => new Promise((resolve, reject) => {
    const id = ++seq;
    calls.set(id, { resolve, reject });
    socket.send(JSON.stringify({ id, method, params }));
  });
  const evaluate = async (expression) => {
    const response = await send("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true });
    if (response.exceptionDetails) throw new Error(response.exceptionDetails.exception?.description ?? response.exceptionDetails.text);
    return response.result.value;
  };
  return {
    send, evaluate, close: () => socket.close(),
    on(method, fn) { listeners.set(method, [...(listeners.get(method) ?? []), fn]); },
  };
}

async function closeProcessTree(child) {
  if (!child?.pid || child.exitCode !== null || child.signalCode !== null) return;
  const exited = once(child, "exit");
  const stop = spawn("taskkill.exe", ["/PID", String(child.pid), "/T", "/F"], {
    windowsHide: true, stdio: "ignore",
  });
  await once(stop, "exit").catch(() => {});
  if (child.exitCode === null && child.signalCode === null) child.kill();
  await Promise.race([exited, delay(5000)]);
}

function windowProbe(file, pid, options = "") {
  if (!Number.isSafeInteger(pid) || pid < 1) throw new Error("Missing desktop test process ID");
  const script = fs.readFileSync(new URL(file, import.meta.url), "utf8");
  const command = "$ProgressPreference = 'SilentlyContinue'\n& {\n" + script + "\n} -DesktopPid " + pid + options;
  const encoded = Buffer.from(command, "utf16le").toString("base64");
  const result = spawnSync("powershell.exe", ["-NoProfile", "-NonInteractive", "-EncodedCommand", encoded], {
    windowsHide: true, encoding: "utf8", timeout: 12000,
  });
  if (result.error) throw result.error;
  if (result.status !== 0) throw new Error(result.stderr.trim());
  return result.stdout.trim();
}

function taskbarHitTest(pid, placeBehindTaskbar = false) {
  return windowProbe("taskbar-hit-test.ps1", pid, placeBehindTaskbar ? " -PlaceBehindTaskbar" : "");
}


if (process.platform !== "win32") throw new Error("Desktop integration verification requires Windows and Edge.");
const repo = fileURLToPath(new URL("../../", import.meta.url));
const outDir = path.join(repo, "target");
fs.mkdirSync(outDir, { recursive: true });
const scratch = fs.realpathSync(outDir);
const root = fs.mkdtempSync(path.join(scratch, "desktop-run-"));
const edgeExe = process.env.AI_QUOTA_TEST_EDGE ?? path.join(process.env["ProgramFiles(x86)"] ?? "C:/Program Files (x86)", "Microsoft/Edge/Application/msedge.exe");
const desktopExe = path.join(root, "ai-quota-e2e.exe");
const cliExe = path.join(scratch, "debug", "ai-quota-cli.exe");
const webview = path.join(root, "webview");
const edgeProfile = path.join(root, "edge");
const config = path.join(root, "config.toml");
const codex = path.join(root, "codex");
const sessions = path.join(codex, "sessions");
const agy = path.join(root, "agy");
const assert = (condition, message) => { if (!condition) throw new Error(message); };
const literal = (item) => JSON.stringify(item.replaceAll("\\", "/"));

async function boundPort() {
  const server = net.createServer((socket) => socket.end());
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  return { server, port: server.address().port };
}

const selected = await boundPort();
const port = selected.port;
await new Promise((resolve) => selected.server.close(resolve));
const url = "http://127.0.0.1:" + port;
fs.mkdirSync(sessions, { recursive: true });
fs.mkdirSync(agy);
fs.writeFileSync(config, [
  "usdToCny = 6.8", "[codex]", "enabled = true", "codexHome = " + literal(codex),
  "idleRescanSeconds = 30", "[antigravity]", "enabled = false", "cliDir = " + literal(path.join(agy, "cli")),
  "appDir = " + literal(path.join(agy, "app")), "liveFile = " + literal(path.join(agy, "live.json")),
  "[desktop]", "showPill = true", "pillHideFullscreen = false", 'globalHotkey = ""', "autostart = false",
  "[alerts]", "enabled = false", "[webServer]", "enabled = true", "port = " + port,
].join("\n"));

function rollout(id, model, serviceTier, tokens, age = 0) {
  const timestamp = Date.now() - 1000 - age;
  const turns = { turn_id: "turn-" + id, model, service_tier: serviceTier };
  const usage = { input_tokens: tokens, cached_input_tokens: Math.floor(tokens / 3), output_tokens: 1000 };
  const line = (type, payload, delta) => ({ timestamp: new Date(timestamp + delta).toISOString(), type, payload });
  const rows = [
    line("session_meta", { id, source: "cli" }, -10000),
    line("turn_context", turns, -9000),
    line("response_item", {
      type: "message", role: "assistant", id: "message-" + id,
      internal_chat_message_metadata_passthrough: { create_time: (timestamp - 5000)/1000, turn_id: turns.turn_id },
    }, -1000),
    line("event_msg", {
      type: "token_count", info: { last_token_usage: usage, total_token_usage: usage },
      rate_limits: { limit_id: "codex", plan_type: "plus",
        primary: { used_percent: 100, window_minutes: 300, resets_at: Math.floor(timestamp/1000)-1 },
        secondary: { used_percent: 92, window_minutes: 10080, resets_at: Math.floor(timestamp/1000)+86400 },
      },
    }, 0),
  ];
  fs.writeFileSync(path.join(sessions, "rollout-" + id + ".jsonl"), rows.map((row) => JSON.stringify(row)).join("\n") + "\n");
}
rollout("costly-standard", "gpt-6.2-sol", "standard", 120000, 5000);
rollout("costly-fast", "gpt-6.2-sol", "fast", 90000, 3000);
rollout("large-cheap", "unpriced-audit-model", "standard", 1000000, 2000);
rollout("secondary-model", "gpt-5.6-sol", "standard", 100000, 1000);
rollout("old-50-day", "gpt-6.2-sol", "standard", 50000, 50 * 86400000);

const browserFlags = ["--disable-background-networking", "--disable-component-update", "--disable-sync", "--no-proxy-server", "--disable-gpu", "--no-sandbox", "--remote-debugging-port=0"];
const env = {
  ...process.env, TMP: root, TEMP: root, AI_QUOTA_DATA_DIR: path.join(root, "state"), AI_QUOTA_CONFIG: config,
  CODEX_HOME: codex, AGY_QUOTA_LIVE_FILE: path.join(agy, "live.json"),
  WEBVIEW2_USER_DATA_FOLDER: webview, WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: browserFlags.join(" "),
};
const desktopLog = path.join(root, "desktop.log");
let logfile;
let desktop;
const clients = [];
let edge;
let browser;
let conflict;
try {
  fs.accessSync(edgeExe);
  const runId = randomUUID().replaceAll("-", "");
  const build = {
    identifier: "dev.aiquota.e2e." + runId,
    productName: "AI Quota E2E",
    build: { devUrl: null },
    app: {
      security: { capabilities: [
        "default", "dashboard", "pill", "popover",
        { identifier: "e2e-dashboard-window", windows: ["dashboard"], permissions: [
          "core:window:allow-close", "core:window:allow-is-focused", "core:window:allow-set-focus",
        ] },
        { identifier: "e2e-pill-controls", windows: ["pill"], permissions: [
          "core:window:allow-is-focused", "core:window:allow-set-focus", "core:window:allow-outer-position",
          "core:window:allow-outer-size", "core:window:allow-current-monitor",
        ] },
        { identifier: "e2e-popover-focus", windows: ["popover"], permissions: ["core:window:allow-is-focused"] },
      ] },
      appDirectoriesOverride: {
        config: path.join(root, "app-config"),
        data: path.join(root, "app-data"),
        localData: webview,
        cache: path.join(root, "app-cache"),
        log: path.join(root, "app-log"),
      },
    },
  };
  const binaries = spawnSync("cargo", ["build", "--locked", "--offline", "-p", "quota-desktop", "-p", "quota-cli"], {
    cwd: repo, windowsHide: true, stdio: "inherit",
    env: { ...env, CARGO_NET_OFFLINE: "true", npm_config_offline: "true", TAURI_CONFIG: JSON.stringify(build) },
  });
  if (binaries.error) throw binaries.error;
  assert(binaries.status === 0, "Unable to build the isolated desktop host");
  fs.copyFileSync(path.join(scratch, "debug", "ai-quota-desktop.exe"), desktopExe);
  logfile = fs.openSync(desktopLog, "w");
  desktop = spawn(desktopExe, [], { cwd: repo, env, windowsHide: true, stdio: ["ignore", logfile, logfile] });
  const openCdp = async (profile, matcher) => {
    const debugPort = await until("DevToolsActivePort", () => fs.readFileSync(path.join(profile, "DevToolsActivePort"), "utf8").split(/\r?\n/)[0], 22000);
    const page = await until("runtime page in " + path.basename(profile), async () => {
      const endpoint = "http://127.0.0.1:" + debugPort + "/json/list";
      try {
        const response = await fetch(endpoint, { signal: AbortSignal.timeout(1500) });
        return (await response.json()).find(matcher);
      } catch (error) {
        throw new Error(endpoint + " " + (error.cause?.code ?? error.message));
      }
    });
    const client = await connect(page);
    clients.push(client);
    return client;
  };
  const native = async (label) => {
    const client = await openCdp(path.join(webview, "EBWebView"), (page) => page.type === "page" && page.url.endsWith("#" + label));
    await until(label + " Tauri IPC", () => client.evaluate(
      "document.readyState !== 'loading' && typeof window.__TAURI_INTERNALS__?.invoke === 'function'"
    ));
    return client;
  };
  const invoke = (client, command, params = {}) => client.evaluate("(async()=>{try{return {ok:true,data:await window.__TAURI_INTERNALS__.invoke(" + JSON.stringify(command) + "," + JSON.stringify(params) + ")}}catch(err){return {ok:false,error:String(err)}}})()");
  const requireCall = async (client, command, params) => {
    const result = await invoke(client, command, params);
    assert(result.ok, command + ": " + result.error);
    return result.data;
  };
  const button = async (client, label) => {
    await client.evaluate("[...document.querySelectorAll('button')].find(b=>b.innerText.trim()===" + JSON.stringify(label) + ").click()");
    await delay(100);
  };
  const select = async (client, label, value) => {
    await client.evaluate("(()=>{const el=document.querySelector(" + JSON.stringify('select[aria-label="' + label + '"]') + ");el.value=" + JSON.stringify(value) + ";el.dispatchEvent(new Event('change',{bubbles:true}));})()");
    await delay(100);
  };
  const textInput = async (client, selector, value) => {
    await client.evaluate("(()=>{const el=document.querySelector(" + JSON.stringify(selector) + ");Object.getOwnPropertyDescriptor(HTMLInputElement.prototype,'value').set.call(el," + JSON.stringify(value) + ");el.dispatchEvent(new Event('input',{bubbles:true}));})()");
    await delay(100);
  };
  const providerLogos = (client, scope, size, providers) => client.evaluate(`(() => {
    const icons = [...document.querySelectorAll(${JSON.stringify(scope + " img[data-provider-logo]")})];
    return icons.map(icon => icon.dataset.providerLogo).sort().join(',') === ${JSON.stringify(providers.join(","))}
      && icons.every(icon => icon.complete && icon.naturalWidth > 0 && icon.offsetWidth === ${size} && icon.offsetHeight === ${size});
  })()`);

  const pill = await native("pill");
  const hover = (client, inside) => client.evaluate(`document.querySelector('#root > div').dispatchEvent(
    new PointerEvent(${JSON.stringify(inside ? "pointerover" : "pointerout")}, { bubbles: true, pointerType: 'mouse', isPrimary: true })
  )`);
  const clickPill = async (whilePressed) => {
    const [width, height] = await pill.evaluate("[window.innerWidth, window.innerHeight]");
    const click = { x: width / 2, y: height / 2, button: "left", clickCount: 1 };
    await pill.send("Input.dispatchMouseEvent", { x: click.x, y: click.y, type: "mouseMoved" });
    await pill.send("Input.dispatchMouseEvent", { ...click, type: "mousePressed", buttons: 1 });
    await whilePressed?.();
    await pill.send("Input.dispatchMouseEvent", { ...click, type: "mouseReleased", buttons: 0 });
  };
  await until("pill is rendered", () => pill.evaluate("Boolean(document.querySelector('.pill-window'))"));
  await until("pill shows the active weekly quota and its reset countdown", () => pill.evaluate(
    "/周\\s+8%\\s+\\d+h\\d+m/.test(document.querySelector('.pill-body')?.innerText ?? '')"
  ));
  const { root: pillDocument } = await pill.send("DOM.getDocument");
  const { nodeId: pillNode } = await pill.send("DOM.querySelector", { nodeId: pillDocument.nodeId, selector: ".pill-window" });
  const { nodes: pillAccessibility } = await pill.send("Accessibility.getPartialAXTree", { nodeId: pillNode, fetchRelatives: false });
  assert(pillAccessibility.some(node => node.role?.value === "button" && node.name?.value === "打开 AI Quota 快查"),
    "pill accessible button name is missing");
  assert(await pill.evaluate("!document.querySelector('.pill-window[title], .pill-window [title]')"),
    "the pill still exposes a native tooltip");
  assert((await requireCall(pill, "get_desktop_preferences")).pillHoverPopover, "old config did not enable hover by default");
  await hover(pill, true);
  const popover = await native("popover");
  const popoverVisible = () => requireCall(popover, "plugin:window|is_visible", { label: "popover" });
  const popoverFocused = () => requireCall(popover, "plugin:window|is_focused", { label: "popover" });
  const popoverPageFocused = () => popover.evaluate("document.hasFocus()");
  const movePopoverPointer = (inside) => popover.send("Input.dispatchMouseEvent", {
    type: "mouseMoved", x: inside ? 24 : -1, y: inside ? 24 : -1,
  });
  const pressNativePopoverKey = (key) =>
    windowProbe("quick-view-key.ps1", desktop.pid, " -Key " + key);
  const verifyQuickViewRefresh = async (label, press) => {
    const { revision } = await requireCall(popover, "get_dashboard_snapshot");
    await press();
    await until(label + " refreshes the quick view", async () =>
      (await requireCall(popover, "get_dashboard_snapshot")).revision > revision);
  };
  const pressPopoverKey = async (key, code, windowsVirtualKeyCode) => {
    const params = { key, code, windowsVirtualKeyCode };
    await popover.send("Input.dispatchKeyEvent", { ...params, type: "keyDown" });
    await popover.send("Input.dispatchKeyEvent", { ...params, type: "keyUp" });
  };
  await until("hover opens the quick view", popoverVisible);
  assert(await pill.evaluate("getComputedStyle(document.querySelector('.pill-window')).cursor === 'default'"),
    "the stationary pill should use the arrow cursor");
  assert(!await popoverFocused(), "hover took keyboard focus");
  await until("popover shows cycle valuation and its provider", () => popover.evaluate(`
    document.querySelector('header')?.innerText.includes('本周期用量估值') &&
    [...document.querySelectorAll('header dl dt')].map(label => label.textContent).join(',') === 'Codex' &&
    [...document.querySelectorAll('main section span')].some(label => label.textContent === '模型')
  `));
  const quickView = await requireCall(popover, "get_dashboard_snapshot");
  const codexWeek = quickView.providers.find((provider) => provider.provider === "codex").windows.thisWeek;
  await button(popover, "$/¥");
  assert(await popover.evaluate(`
    document.querySelector('header div[title]').textContent === ${JSON.stringify("$" + quickView.combined.weeklyCostUsd.toFixed(2))} &&
    document.querySelector('header dl dd').textContent === ${JSON.stringify("$" + codexWeek.totalCostUsd.toFixed(2))}
  `), "the quick view total or provider subtotal uses the wrong value or currency");
  await hover(pill, false);
  await delay(60);
  await movePopoverPointer(true);
  await verifyQuickViewRefresh("Windows R after pointer entry", () => pressNativePopoverKey("R"));
  await delay(440);
  assert(await popoverVisible(), "popover closed while the pointer crossed into it");
  await movePopoverPointer(false);
  await until("leaving both windows closes the preview", async () => !await popoverVisible());
  await hover(pill, true);
  await delay(50);
  await hover(pill, false);
  await delay(360);
  assert(!await popoverVisible(), "a passing pointer opened the popover");
  await requireCall(pill, "toggle_popover");
  assert(!await popoverVisible(), "the pill click command opened the popover in hover mode");
  await hover(pill, true);
  await clickPill();
  await until("click leaves the pending hover intact", popoverVisible);
  await clickPill();
  await requireCall(pill, "toggle_popover");
  assert(await popoverVisible() && !await popoverFocused(), "click changed the open hover preview");
  assert(await pill.evaluate("getComputedStyle(document.querySelector('.pill-window')).outlineStyle === 'none'"),
    "mouse click drew a focus outline on the capsule");
  await pill.send("CSS.enable");
  await pill.send("CSS.forcePseudoState", { nodeId: pillNode, forcedPseudoClasses: ["focus", "focus-visible"] });
  assert(await pill.evaluate(`(() => {
    const { outlineStyle, outlineOffset } = getComputedStyle(document.querySelector('.pill-window'));
    return outlineStyle === 'solid' && parseFloat(outlineOffset) < 0;
  })()`), "keyboard focus did not draw a styled outline inside the capsule");
  await pill.send("CSS.forcePseudoState", { nodeId: pillNode, forcedPseudoClasses: [] });
  await hover(pill, false);
  await until("click leaves the preview dismissible by pointer exit", async () => !await popoverVisible());
  const touch = (type, touchPoints) => pill.send("Input.dispatchTouchEvent", { type, touchPoints });
  const [tapWidth, tapHeight] = await pill.evaluate("[window.innerWidth, window.innerHeight]");
  await touch("touchStart", [{ x: tapWidth / 2, y: tapHeight / 2, id: 1 }]);
  await touch("touchEnd", []);
  await until("a touch tap opens the quick view in hover mode", popoverVisible);
  await requireCall(popover, "hide_popover");
  await pill.evaluate("document.querySelector('.pill-window').dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }))");
  await until("keyboard opens a focused popover in hover mode", async () => {
    assert(await popoverVisible(), "the popover is hidden");
    assert(await popoverFocused(), "the visible popover has no keyboard focus");
    assert(await popoverPageFocused(), "the quick view page did not receive keyboard focus");
    return true;
  });
  await requireCall(popover, "hide_popover");
  await until("closing the keyboard quick view releases focus", async () =>
    !await popoverVisible() && !await popoverFocused() && !await popoverPageFocused());
  await hover(pill, true);
  await until("hover reopens the preview", popoverVisible);
  assert(!await popoverFocused() && !await popoverPageFocused(), "the reopened preview took keyboard focus");
  await requireCall(pill, "toggle_popover", { keyboard: true });
  await until("keyboard focuses the open preview", async () => await popoverFocused() && await popoverPageFocused());
  await hover(pill, false);
  await delay(440);
  assert(await popoverVisible() && await popoverFocused(), "leaving the pill dismissed the promoted preview");
  await pressPopoverKey("Escape", "Escape", 27);
  await until("Escape closes the focused quick view and releases focus", async () =>
    !await popoverVisible() && !await popoverFocused() && !await popoverPageFocused());
  await hover(pill, true);
  await until("hover opens preview for pointer activation", popoverVisible);
  assert(!await popoverPageFocused(), "preview took focus before the pointer entered");
  await hover(pill, false);
  await movePopoverPointer(true);
  pressNativePopoverKey("Escape");
  await until("Windows Escape closes the quick view after pointer entry", async () =>
    !await popoverVisible() && !await popoverFocused() && !await popoverPageFocused());
  await hover(pill, true);
  await until("hover opens preview for click promotion", popoverVisible);
  assert(!await popoverFocused() && !await popoverPageFocused(), "preview took focus before clicking inside");
  const [popWidth] = await popover.evaluate("[window.innerWidth, window.innerHeight]");
  const popClick = { x: Math.min(24, popWidth / 2), y: 24, button: "left", clickCount: 1 };
  await popover.send("Input.dispatchMouseEvent", { x: popClick.x, y: popClick.y, type: "mouseMoved" });
  await popover.send("Input.dispatchMouseEvent", { ...popClick, type: "mousePressed", buttons: 1 });
  await popover.send("Input.dispatchMouseEvent", { ...popClick, type: "mouseReleased", buttons: 0 });
  await verifyQuickViewRefresh("Windows R after clicking", () => pressNativePopoverKey("R"));
  await verifyQuickViewRefresh("IME KeyR", () => pressPopoverKey("Process", "KeyR", 229));
  await hover(pill, false);
  await movePopoverPointer(false);
  await delay(440);
  assert(await popoverVisible() && await popoverPageFocused(), "leaving the pill dismissed the click-promoted preview");
  pressNativePopoverKey("Escape");
  await until("Escape closes the click-promoted quick view", async () =>
    !await popoverVisible() && !await popoverFocused() && !await popoverPageFocused());
  await requireCall(popover, "open_dashboard");
  const dash = await native("dashboard");
  const call = (command, params) => requireCall(dash, command, params);
  const getCurrent = () => call("get_config");
  const save = (baseConfig, newConfig) => invoke(dash, "save_config", { baseConfig, newConfig });
  await until("native dashboard loads", () => dash.evaluate("document.body.innerText.includes('近 30 天 API 等效消耗趋势')"));
  assert(await dash.evaluate("parseFloat(getComputedStyle(document.querySelector('aside nav button')).fontSize) >= 14"), "dashboard nav font too small");
  assert(await pill.evaluate("parseFloat(getComputedStyle(document.querySelector('.pill-window')).fontSize) >= 12"), "pill font too small");
  assert(await popover.evaluate("parseFloat(getComputedStyle(document.querySelector('header span')).fontSize) >= 14"), "popover header font too small");
  assert(await dash.evaluate("document.documentElement.dataset.theme === 'dark'"), "dashboard did not default to dark theme");
  await button(dash, "浅色");
  await until("dashboard light theme applies", () => dash.evaluate(
    "document.documentElement.dataset.theme === 'light' && getComputedStyle(document.querySelector('#root > div')).backgroundColor === 'rgb(241, 245, 249)'"
  ));
  await until("pill and popover sync light theme", async () =>
    await pill.evaluate("document.documentElement.dataset.theme === 'light'")
    && await popover.evaluate("document.documentElement.dataset.theme === 'light'"));
  assert(fs.readFileSync(config, "utf8").includes('theme = "light"'), "light theme was not persisted");
  const dashboardPageFocused = () => dash.evaluate("document.hasFocus()");
  await until("the dashboard receives keyboard focus", dashboardPageFocused);
  await hover(pill, true);
  await until("preview opens after a manual close", popoverVisible);
  assert(!await popoverFocused(), "hover took focus after a manually opened popover");
  assert(await dashboardPageFocused() && !await popoverPageFocused(), "the dashboard lost keyboard input to the hover preview");
  await button(dash, "价格表与设置");
  await until("statusLine settings display the Antigravity logo", () => providerLogos(dash, "main h3", 20, ["antigravity"]));
  const themeSelect = "[...document.querySelectorAll('label')].find(label => label.innerText.includes('界面主题'))?.querySelector('select')";
  await until("settings theme select reflects light theme", () => dash.evaluate(themeSelect + "?.value === 'light'"));
  await button(dash, "深色");
  await until("theme switches back to dark across windows", async () =>
    await dash.evaluate("document.documentElement.dataset.theme === 'dark' && " + themeSelect + "?.value === 'dark'")
    && await pill.evaluate("document.documentElement.dataset.theme === 'dark'")
    && await popover.evaluate("document.documentElement.dataset.theme === 'dark'"));
  const hoverCheckbox = "[...document.querySelectorAll('label')].find(label => label.innerText.trim() === '鼠标悬停时打开快查弹窗')?.querySelector('input')";
  await until("hover setting defaults on", () => dash.evaluate(hoverCheckbox + "?.checked === true"));
  await dash.evaluate(hoverCheckbox + ".click()");
  await button(dash, "保存设置并应用");
  await until("hover setting is saved", async () => !(await getCurrent()).desktop.pillHoverPopover);
  assert(fs.readFileSync(config, "utf8").includes("pillHoverPopover = false"), "hover setting was not persisted");
  await until("disabling hover closes the preview", async () => !await popoverVisible());
  await hover(pill, false);
  await hover(pill, true);
  await delay(440);
  assert(!await popoverVisible(), "disabled hover opened the popover");
  const focusPill = async () => {
    await requireCall(pill, "plugin:window|set_focus", { label: "pill" });
    await until("focus transfers from the popover to the pill", async () =>
      await requireCall(pill, "plugin:window|is_focused", { label: "pill" }) && !await popoverFocused());
  };
  await clickPill();
  await until("click opens a focused popover when hover is disabled", async () => await popoverVisible() && await popoverFocused());
  let visibleBeforeRelease;
  await clickPill(async () => {
    await focusPill();
    await delay(250);
    visibleBeforeRelease = await popoverVisible();
  });
  await delay(250);
  const visibleAfterRelease = await popoverVisible();
  assert(visibleBeforeRelease && !visibleAfterRelease,
    `one pill click should close on release (visible before ${visibleBeforeRelease}, after ${visibleAfterRelease})`);
  await clickPill();
  await until("a later click opens the popover again", async () => await popoverVisible() && await popoverFocused());
  await focusPill();
  await requireCall(dash, "plugin:window|set_focus", { label: "dashboard" });
  await until("focusing outside the pill and popover dismisses it", async () => !await popoverVisible());
  const capsuleVisible = () => requireCall(pill, "plugin:window|is_visible", { label: "pill" });
  await until("dashboard takes focus before hiding the pill", dashboardPageFocused);
  await call("toggle_pill", { visible: false });
  await until("pill hides while another window holds focus", async () => !await capsuleVisible());
  await call("toggle_pill", { visible: true });
  await until("pill returns without taking focus", capsuleVisible);
  assert(await dashboardPageFocused(), "restoring the pill stole keyboard focus from the dashboard");
  assert(await pill.evaluate("getComputedStyle(document.querySelector('.pill-window')).outlineStyle === 'none'"),
    "restoring the pill drew a keyboard focus outline");
  await focusPill();
  await requireCall(dash, "plugin:window|set_focus", { label: "dashboard" });
  const pillPosition = () => requireCall(pill, "plugin:window|outer_position", { label: "pill" });
  const [dragWidth, dragHeight] = await pill.evaluate("[window.innerWidth, window.innerHeight]");
  const touchPoint = { x: dragWidth / 2, y: dragHeight / 2, id: 1 };
  const movePillByTouch = async () => {
    const beforeTouch = await pillPosition();
    await touch("touchStart", [touchPoint]);
    await touch("touchMove", [{ ...touchPoint, x: touchPoint.x - 60 }]);
    await until("touch moves the pill window", async () => (await pillPosition()).x < beforeTouch.x - 20);
  };
  const matchesSavedPosition = async () => {
    const { x, y } = await pillPosition();
    const { desktop } = await getCurrent();
    return desktop.pillX === x && desktop.pillY === y;
  };
  for (const terminal of ["touchEnd", "touchCancel"]) {
    await movePillByTouch();
    await touch(terminal, []);
    await until(terminal + " saves the pill position", matchesSavedPosition);
    assert(!await popoverVisible(), terminal + " toggled the popover");
  }
  // Native Windows touch can report screen coordinates relative to WebView2.
  await pill.evaluate(`(() => {
    window.localTouchCoordinates = new AbortController();
    const options = { capture: true, signal: window.localTouchCoordinates.signal };
    const useClientCoordinates = event => {
      if (event.pointerType !== "touch") return;
      Object.defineProperties(event, {
        screenX: { value: event.clientX },
        screenY: { value: event.clientY },
      });
    };
    document.addEventListener("pointerdown", useClientCoordinates, options);
    document.addEventListener("pointermove", useClientCoordinates, options);
  })()`);
  const dragOrigin = await pillPosition();
  const dragScale = await pill.evaluate("window.devicePixelRatio");
  const tolerance = Math.ceil(dragScale);
  const moveContactTo = async (target) => {
    const current = await pillPosition();
    await touch("touchMove", [{
      ...touchPoint,
      x: touchPoint.x + (target.x - current.x) / dragScale,
      y: touchPoint.y + (target.y - current.y) / dragScale,
    }]);
    await delay(45);
  };
  await touch("touchStart", [touchPoint]);
  const targets = [[-20, -8], [-40, -16], [-60, -24]].map(([dx, dy]) => ({
    x: dragOrigin.x + Math.round(dx * dragScale) - 1,
    y: dragOrigin.y + Math.round(dy * dragScale) - 1,
  }));
  for (const target of targets) {
    await moveContactTo(target);
    await until("the pill tracks screen movement with window-relative touch coordinates", async () => {
      const actual = await pillPosition();
      return Math.abs(actual.x - target.x) <= tolerance && Math.abs(actual.y - target.y) <= tolerance;
    });
  }
  const held = await pillPosition();
  for (let i = 0; i < 3; i++) {
    await moveContactTo(targets.at(-1));
    const actual = await pillPosition();
    assert(actual.x === held.x && actual.y === held.y, "holding a touch moved the pill");
  }
  await touch("touchEnd", []);
  await until("the corrected drag position is saved", matchesSavedPosition);
  await pill.evaluate("window.localTouchCoordinates.abort()");
  await movePillByTouch();
  await clickPill();
  await until("mouse input recovers an interrupted touch drag", matchesSavedPosition);
  await until("mouse click still opens the popover after touch", popoverVisible);
  await touch("touchCancel", []);
  await requireCall(popover, "open_dashboard");

  const monitor = await requireCall(pill, "plugin:window|current_monitor", { label: "pill" });
  assert(monitor, "the pill has no current monitor");
  const screenBottom = monitor.position.y + monitor.size.height;
  const workBottom = monitor.workArea.position.y + monitor.workArea.size.height;
  const hasBottomTaskbar = workBottom < screenBottom;
  let checkedTaskbarHit = false;
  if (hasBottomTaskbar) {
    const original = await pillPosition();
    const { height } = await requireCall(pill, "plugin:window|outer_size", { label: "pill" });
    const taskbarY = screenBottom - height;
    const movePillToY = async (targetY) => {
      const { y } = await pillPosition();
      await requireCall(pill, "update_pill_drag", { update: { phase: "move", dx: 0, dy: targetY - y } });
      await until("the pill reaches the drag position", async () => (await pillPosition()).y === targetY);
      await requireCall(pill, "update_pill_drag", { update: { phase: "finish" } });
    };
    const pillIsOnTaskbar = async () => {
      const { x, y } = await pillPosition();
      return x === original.x && y === taskbarY;
    };
    await movePillToY(taskbarY);
    assert(await pillIsOnTaskbar() && await matchesSavedPosition(), "the taskbar drop was not saved");
    const saved = fs.readFileSync(config, "utf8").split(/\r?\n/);
    assert(saved.includes(`pillX = ${original.x}`) && saved.includes(`pillY = ${taskbarY}`),
      "the taskbar position was not written to disk");
    await delay(2250);
    assert(await pillIsOnTaskbar(), "the scheduled sync moved the pill off the taskbar");
    await focusPill();
    const hitWithPillBehind = taskbarHitTest(desktop.pid, true);
    await requireCall(dash, "plugin:window|set_focus", { label: "dashboard" });
    if (hitWithPillBehind !== "no-overlapping-taskbar") {
      assert(hitWithPillBehind === "taskbar", "the isolated pill could not be placed behind the taskbar");
      await until("the dashboard takes keyboard focus after the pill", () =>
        requireCall(dash, "plugin:window|is_focused", { label: "dashboard" }));
      assert(taskbarHitTest(desktop.pid) === "pill", "the taskbar still receives input at the pill after switching windows");
      assert(await requireCall(dash, "plugin:window|is_focused", { label: "dashboard" }),
        "the pill stole keyboard focus when restoring its order");
      checkedTaskbarHit = true;
    }
    const pillIsVisible = () => requireCall(pill, "plugin:window|is_visible", { label: "pill" });
    await call("toggle_pill", { visible: false });
    assert(!await pillIsVisible(), "the pill did not hide");
    await call("toggle_pill", { visible: true });
    assert(await pillIsVisible() && await pillIsOnTaskbar(), "the pill did not return to the taskbar after showing again");
    await movePillToY(original.y);
  }

  const info = await call("get_web_server_status");
  assert(info.running && info.port === port, "WebUI autostart failed");

  edge = spawn(edgeExe,
    ["--headless=new", ...browserFlags, "--no-first-run", "--window-size=1400,930", "--user-data-dir=" + edgeProfile, "about:blank"],
    { cwd: repo, windowsHide: true, stdio: "ignore" });
  browser = await openCdp(edgeProfile, (page) => page.type === "page");
  const errors = [];
  const requests = [];
  browser.on("Runtime.exceptionThrown", (e) => errors.push(e.exceptionDetails.exception?.description ?? e.exceptionDetails.text));
  browser.on("Network.requestWillBeSent", (e) => requests.push([e.request.method, e.request.url]));
  await browser.send("Runtime.enable");
  await browser.send("Network.enable");
  await browser.send("Page.enable");
  await browser.send("Page.addScriptToEvaluateOnNewDocument", { source: "window.auditFrames=[];const OriginalSource=window.EventSource;window.EventSource=class extends OriginalSource{constructor(...args){super(...args);window.auditSource=this;this.addEventListener('dashboard',e=>auditFrames.push(JSON.parse(e.data)));}};" });
  await browser.send("Page.navigate", { url: url + "/#dashboard" });
  await until("browser initial SSE and content", () => browser.evaluate("auditFrames.length>0 && document.body.innerText.includes('近 30 天 API 等效消耗趋势')"));
  assert(await browser.evaluate("!('__TAURI_INTERNALS__' in window)"), "browser unexpectedly has IPC");
  const diagnostic = (view) => {
    const codex = view.providers.find(p=>p.provider==="codex");
    return [codex.windows.allTime.totalInputTokens, view.combined.weeklyCostUsd, view.usdToCny];
  };
  const dashboard = await call("get_dashboard_snapshot");
  const httpState = async () => (await fetch(url + "/api/v1/snapshot")).json();
  assert(JSON.stringify(diagnostic(dashboard)) === JSON.stringify(diagnostic(await httpState())), "initial IPC/HTTP mismatch");
  assert(diagnostic(dashboard)[0] === 1360000, "incorrect fixture input total");

  const browserThemeLabel = "浏览器主题";
  const setSystemTheme = (value) => browser.send("Emulation.setEmulatedMedia", {
    features: [{ name: "prefers-color-scheme", value }],
  });
  const matchesBrowserTheme = (preference, resolved = preference) => browser.evaluate(`
    document.querySelector('select[aria-label="${browserThemeLabel}"]')?.value === ${JSON.stringify(preference)}
    && document.documentElement.dataset.theme === ${JSON.stringify(resolved)}
  `);
  await setSystemTheme("dark");
  await until("browser initially follows the system", () => matchesBrowserTheme("system", "dark"));
  await select(browser, browserThemeLabel, "light");
  await until("browser can select light theme", () => matchesBrowserTheme("light"));
  const [foreground, background] = await browser.evaluate(`(() => {
    const style = getComputedStyle(document.documentElement);
    const swatch = document.createElement("canvas").getContext("2d");
    return ["--text-good", "--bg-card"].map(name => {
      swatch.fillStyle = style.getPropertyValue(name).trim();
      const color = swatch.fillStyle;
      const linearChannel = (offset) => {
        const value = Number.parseInt(color.slice(offset, offset + 2), 16) / 255;
        return value <= 0.04045 ? value / 12.92 : ((value + 0.055) / 1.055) ** 2.4;
      };
      return 0.2126 * linearChannel(1) + 0.7152 * linearChannel(3) + 0.0722 * linearChannel(5);
    });
  })()`);
  const statusContrast = (Math.max(foreground, background) + 0.05) / (Math.min(foreground, background) + 0.05);
  assert(statusContrast >= 4.5, `light-theme positive status text contrast ${statusContrast.toFixed(2)}:1 is below 4.5:1`);
  await select(browser, browserThemeLabel, "dark");
  await setSystemTheme("light");
  await until("browser manual theme stays dark", () => matchesBrowserTheme("dark"));
  await browser.send("Page.reload");
  await until("browser keeps its manual theme after reload", () => matchesBrowserTheme("dark"));
  await select(browser, browserThemeLabel, "system");
  await until("browser returns to the current system theme", () => matchesBrowserTheme("system", "light"));
  await setSystemTheme("dark");
  await until("browser follows a subsequent system change", () => matchesBrowserTheme("system", "dark"));
  await until("browser content after reloading theme", () => browser.evaluate("auditFrames.length>0 && document.body.innerText.includes('近 30 天 API 等效消耗趋势')"));

  for (const width of [760, 520, 360]) {
    await browser.send("Emulation.setDeviceMetricsOverride", { width, height: 800, deviceScaleFactor: 1, mobile: false });
    await until(`dashboard toolbar fits at ${width}px`, () => browser.evaluate(`(() => {
      if (innerWidth !== ${width}) return false;
      const controls = [...document.querySelectorAll('header button, header select')];
      const refreshLabel = controls.find((control) => control.textContent.trim() === '立即刷新')?.querySelector('span');
      if (controls.length !== 5 || !refreshLabel) return false;
      const range = document.createRange();
      range.selectNodeContents(refreshLabel);
      return range.getClientRects().length === 1 && controls.every((control) => {
        const rect = control.getBoundingClientRect();
        return rect.width > 0 && rect.left >= 0 && rect.right <= document.documentElement.clientWidth;
      });
    })()`));
  }
  await browser.send("Emulation.clearDeviceMetricsOverride");

  await button(browser, "CNY");
  assert(await browser.evaluate("document.body.innerText.includes('趋势 (CNY)') && document.body.innerText.includes('预测月等值 ¥')"), "inconsistent CNY");
  await button(browser, "14 天");
  assert(await browser.evaluate("document.body.innerText.includes('近 14 天 API 等效消耗趋势')"), "14 day switch failed");
  await button(browser, "防降额 & 防限速");
  await until("365 daily cells", () => browser.evaluate("document.querySelector('[aria-label^=\"365 天用量\"]').querySelectorAll('[title]').length===365"));
  assert(await browser.evaluate("document.body.innerText.includes('自然周账单与环比') && ![...document.querySelectorAll('main button')].some(b=>b.innerText==='Antigravity')"), "calendar or single-platform handling");
  await select(browser, "TPS 模型", "gpt-6.2-sol");
  await select(browser, "TPS 档位", "fast");
  assert(await browser.evaluate("document.querySelector('[aria-label=\"TPS 档位\"]').value==='fast' && document.body.innerText.includes('近 5 次加权均值')"), "Fast timeline missing");
  await select(browser, "TPS 模型", "gpt-5.6-sol");
  assert(await browser.evaluate("document.querySelector('[aria-label=\"TPS 档位\"]').value==='standard'"), "stale tier after model switch");
  await button(browser, "平台与会话明细");
  await select(browser, "会话排序", "tokens");
  assert(await browser.evaluate("[...document.querySelectorAll('main table')].at(-1).querySelector('tbody tr').innerText.includes('large-cheap')"), "wrong token rank");
  await textInput(browser, 'input[aria-label="搜索会话排行"]', "secondary-model");
  assert(await browser.evaluate("[...document.querySelectorAll('main table')].at(-1).querySelector('tbody tr').innerText.includes('secondary-model')"), "search does not filter ranked candidates");
  await browser.evaluate("document.querySelector('main button[aria-expanded=false]').click()");
  await until("model price drilldown", () => browser.evaluate("document.body.innerText.includes('历史调价周期')"));
  const requestTable = "document.querySelector('table[aria-label=\"请求明细\"]')";
  const expandSession = async (client, name) => client.evaluate(`[...document.querySelectorAll('button[aria-label^="展开请求明细"]')]
    .find(element => element.getAttribute('aria-label').includes(${JSON.stringify(name)})).click()`);
  const codexSession = dashboard.providers.find(view => view.provider === "codex").sessions
    .find(session => session.sessionId.includes("secondary-model"));
  const codexQuery = { provider: "codex", sessionId: codexSession.sessionId };
  const requestUrl = (query) => url + "/api/v1/session-requests?" + new URLSearchParams(query);
  const ipcRequests = await call("get_session_requests", { query: codexQuery });
  const httpRequests = await (await fetch(requestUrl(codexQuery))).json();
  assert(JSON.stringify(ipcRequests) === JSON.stringify(httpRequests), "Codex request details disagree between IPC and HTTP");
  assert(ipcRequests.items.length === 1 && ipcRequests.nextCursor === null &&
    ipcRequests.items[0].totalInputTokens === 100000 && ipcRequests.items[0].cacheReadTokens === 33333 &&
    !("sourcePath" in ipcRequests.items[0]), "unexpected Codex request data");
  await expandSession(browser, "secondary-model");
  await until("web dashboard shows the Codex request's tokens and timing", () => browser.evaluate(`(() => {
    const text = ${requestTable}?.innerText ?? '';
    return ['100,000', '未缓存 66,667', '读取 33,333', '33.3%', '1,000', '8.00 s', '输出 4.00 s', '250.0 t/s']
      .every(value => text.includes(value));
  })()`));
  await button(browser, "价格表与设置");
  assert(await browser.evaluate("document.querySelector('main').innerText.includes('浏览器只读模式') && !document.querySelector('main input,main button,main select')"), "browser has config controls");

  await browser.send("Fetch.enable", { patterns: [{ urlPattern: "*/api/v1/snapshot" }] });
  browser.on("Fetch.requestPaused", ({ requestId }) => {
    void browser.send("Fetch.fulfillRequest", { requestId, responseCode: 503, body: Buffer.from("local test").toString("base64") });
  });
  await button(browser, "立即刷新");
  await until("visible refresh failure", () => browser.evaluate("document.querySelector('[role=alert]')?.innerText.includes('HTTP 503')"));
  await browser.send("Fetch.disable");
  await button(browser, "立即刷新");
  await until("successful retry", () => browser.evaluate("!document.querySelector('[role=alert]')"));
  const clockOrder = await browser.evaluate("(()=>{const old=auditFrames.at(-1);const generatedAtMs=old.generatedAtMs-3600000;const snapshot={...old,revision:old.revision+1,generatedAtMs,catalogDate:'clock-order-test'};auditSource.dispatchEvent(new MessageEvent('dashboard',{data:JSON.stringify(snapshot)}));return old.streamId;})()");
  await until("higher revision despite older clock", () => browser.evaluate("document.body.innerText.includes('clock-order-test')"));

  await button(dash, "价格表与设置");
  const editId = 'input[placeholder*="模型 ID"]';
  await until("native edit form", () => dash.evaluate("Boolean(document.querySelector(" + JSON.stringify(editId) + "))"));
  await textInput(dash, editId, "gpt-6.2-sol");
  await button(dash, "保存自定义覆盖");
  assert(!(await getCurrent()).pricing.overrides["gpt-6.2-sol"], "blank rates were saved");
  const negative = await invoke(dash, "save_pricing_override", { modelId: "gpt-6.2-sol", priceOverride: { inputPerM: -1, cacheReadPerM: 0, outputPerM: 999999 } });
  assert(!negative.ok, "invalid rates persisted");

  const base = await getCurrent();
  const layer = structuredClone(base);
  layer.pricing.overrides["models/gpt-6.2-sol"] = { inputPerM: 2, cacheReadPerM: 0.1, cacheWritePerM: 3, outputPerM: 10, longContextThreshold: 272000, longInputPerM: 6, displayName: "audit custom" };
  assert((await save(base, layer)).ok, "failed to seed legacy override");
  const edit = await call("save_pricing_override", { modelId: "gpt-6.2-sol", priceOverride: {inputPerM: 3, cacheReadPerM: 0.2, outputPerM: 10} });
  const stored = (await getCurrent()).pricing.overrides["gpt-6.2-sol"];
  assert(stored.cacheWritePerM === 3 && stored.longInputPerM === 6 && stored.inputPerM === 3 && stored.displayName === "audit custom", "price edit lost hidden fields");
  assert(edit.revision > dashboard.revision, "price edit did not recompute dashboard");
  const beforeFx = structuredClone(base);
  beforeFx.usdToCny = 6.95;
  assert((await save(base, beforeFx)).ok, "unrelated stale config patch did not merge");
  assert((await getCurrent()).pricing.overrides["gpt-6.2-sol"], "stale config save erased price override");
  const conflictFx = structuredClone(base);
  conflictFx.usdToCny = 6.23;
  assert(!(await save(base, conflictFx)).ok, "stale same-field settings accepted");

  const persisted = await getCurrent();
  const shadow = structuredClone(persisted);
  shadow.pricing.overrides["models/gpt-6.2-sol"] = shadow.pricing.overrides["gpt-6.2-sol"];
  delete shadow.pricing.overrides["gpt-6.2-sol"];
  assert((await save(persisted, shadow)).ok, "failed to set test alias");
  await call("delete_pricing_override", { modelId: "gpt-6.2-sol" });
  assert(!Object.hasOwn((await getCurrent()).pricing.overrides, "models/gpt-6.2-sol"), "delete did not remove normalized alias");


  const aliasBase = await getCurrent();
  const aliasDraft = structuredClone(aliasBase);
  aliasDraft.pricing.overrides["gpt-5.6"] = { inputPerM: 8, cacheReadPerM: 0.2, outputPerM: 10 };
  assert((await save(aliasBase, aliasDraft)).ok, "failed to set actual catalog alias");
  const rates = () => call("get_effective_pricing");
  assert((await rates()).some(row => row.modelId === "gpt-5.6-sol" && row.inputPerM === 8), "catalog alias override missing");
  await call("delete_pricing_override", { modelId: "gpt-5.6-sol" });
  assert(!Object.hasOwn((await getCurrent()).pricing.overrides, "gpt-5.6"), "catalog alias was not removed");

  await requireCall(dash, "get_dashboard_snapshot");
  const beforePrice = await httpState();
  await dash.evaluate(`(async () => {
    window.testVisibility = [];
    window.testPushedRevisions = [];
    for (const [event, log] of [["quota:window-visibility", testVisibility], ["quota:dashboard-updated", testPushedRevisions]]) {
      const args = { event, target: { kind: "WebviewWindow", label: "dashboard" }, handler: window.__TAURI_INTERNALS__.transformCallback(e => log.push(e.payload)) };
      await window.__TAURI_INTERNALS__.invoke("plugin:event|listen", args);
    }
  })()`);
  await requireCall(dash, "plugin:window|close", { label: "dashboard" });
  await until("native dashboard hides", () => dash.evaluate("testVisibility.includes(false)"));

  const cache = path.join(env.AI_QUOTA_DATA_DIR, "pricing.fetched.toml");
  const today = new Date().toISOString().slice(0, 10);
  const fixtureCatalog = `catalog_date = "${today}"
[[models]]
id = "gpt-5.6-sol"
display_name = "Fixture GPT-5.6"
vendor = "OpenAI"
match_mode = "exact_or_dated"
[[models.periods]]
version = "offline-e2e-price"
effective_from = "${new Date(Date.now() - 86400000).toISOString().slice(0, 10)}T00:00:00Z"
input_per_m = 50.0
cache_read_per_m = 0.5
cache_write_per_m = 50.0
output_per_m = 4.0
`;
  // Catch up through the same watched cache path the CLI writes. Files here
  // contain only synthetic rates, so verification needs no pricing requests.
  fs.writeFileSync(cache + ".tmp", fixtureCatalog);
  fs.renameSync(cache + ".tmp", cache);
  const afterPrice = await until("hot price update arrives through HTTP", async () => {
    const latest = await httpState();
    return latest.pricingRevision > beforePrice.pricingRevision ? latest : null;
  }, 15000);
  assert(afterPrice.combined.weeklyCostUsd > beforePrice.combined.weeklyCostUsd, "watched price update did not revalue usage");
  await until("browser receives the repriced snapshot",
    () => browser.evaluate("auditFrames.at(-1).revision>=" + afterPrice.revision));
  assert(await dash.evaluate("testPushedRevisions.every(s=>s.revision<" + afterPrice.revision + ")"), "hidden dashboard received a usage broadcast");
  await requireCall(popover, "open_dashboard");
  await until("reopened dashboard fetches current pricing", async () => {
    const result = await rates();
    return result.some(row => row.modelId === "gpt-5.6-sol" && row.inputPerM === 50);
  });
  await until("reopened settings display the repriced row", () => dash.evaluate(
    "[...document.querySelectorAll('tr')].some(row=>row.innerText.includes('gpt-5.6-sol') && row.innerText.includes('$50.000'))"
  ));
  const cli = spawnSync(cliExe, ["--json", "--once"], { cwd: root, env, windowsHide: true, encoding: "utf8" });
  assert(cli.status === 0, cli.stderr);
  const cliPrice = JSON.parse(cli.stdout);
  assert(cliPrice.catalogDate === afterPrice.catalogDate && JSON.stringify(diagnostic(cliPrice)) === JSON.stringify(diagnostic(afterPrice)), "CLI, IPC and HTTP disagree on repricing");

  const finalCatalog = fixtureCatalog.replace("input_per_m = 50.0", "input_per_m = 55.0");
  const applied = await call("apply_pricing_update", {
    proposedToml: finalCatalog,
    fileVersion: createHash("sha256").update(fixtureCatalog).digest("hex"),
  });
  assert(applied.pricingRevision > afterPrice.pricingRevision && applied.combined.weeklyCostUsd > afterPrice.combined.weeklyCostUsd, "IPC price application did not revalue the dashboard");
  await until("browser receives applied prices", () => browser.evaluate("auditFrames.at(-1).revision>=" + applied.revision));

  conflict = await boundPort();
  const failedBind = await invoke(dash, "toggle_web_server", { enabled: true, port: conflict.port });
  assert(!failedBind.ok && (await getCurrent()).webServer.port === port && (await call("get_web_server_status")).port === port, "failed port change persisted or stopped previous service");
  assert(!fs.readFileSync(config, "utf8").includes("port = " + conflict.port), "failed port on disk");
  assert(!(await invoke(dash, "toggle_web_server", { enabled: true, port: 0 })).ok, "zero port accepted");
  await call("toggle_web_server", { enabled: false, port });
  await until("browser sees SSE shutdown", () => browser.evaluate("document.body.innerText.includes('连接已断开')"));
  assert(!(await call("get_web_server_status")).running, "stop not reflected in IPC");
  await call("toggle_web_server", { enabled: true, port });
  await until("browser reconnects to new service instance", () => browser.evaluate("auditFrames.at(-1).streamId!==" + JSON.stringify(clockOrder) + " && !document.querySelector('[role=alert]')"));

  const agyRequestLogs = path.join(agy, "cli", "agy-requests", ".system_generated", "logs");
  fs.mkdirSync(agyRequestLogs, { recursive: true });
  const agyRequestFile = path.join(agyRequestLogs, "transcript.jsonl");
  const agyStart = Date.now() - 300_000;
  const agyRequest = (index) => ({
    type: "PLANNER_RESPONSE", step_index: index * 2 + 1, created_at: new Date(agyStart + index * 5000).toISOString(),
    model: "gemini-4-neon", input_tokens: 100 + index, cache_read_tokens: 900,
    cache_write_tokens: 20, output_tokens: 97 + index,
  });
  const agyNextStep = (index) => ({
    type: "GENERIC", step_index: index * 2 + 2, created_at: new Date(agyStart + index * 5000 + 3000).toISOString(),
  });
  const lines = (entries) => entries.map((entry) => JSON.stringify(entry)).join("\n") + "\n";
  fs.writeFileSync(agyRequestFile, lines(Array.from({ length: 52 }, (_, index) => index === 51
    ? [agyRequest(index)] : [agyRequest(index), agyNextStep(index)]).flat()));
  fs.writeFileSync(path.join(agy, "live.json"), JSON.stringify({
    captured_at: new Date().toISOString(),
    buckets: {
      gemini: { id: "gemini", label: "Gemini", window: "five_hour", remaining_fraction: 0.04, reset_in_seconds: 7200, disabled: false },
    },
  }));
  const beforeAgy = await getCurrent();
  const withAgy = structuredClone(beforeAgy);
  withAgy.antigravity.enabled = true;
  assert((await save(beforeAgy, withAgy)).ok, "could not enable the AGY fixture");
  const bothProviders = ["antigravity", "codex"];
  await until("both provider logos and quotas fit in the pill", async () =>
    await providerLogos(pill, ".pill-body", 20, bothProviders) && await pill.evaluate(String.raw`(() => {
      const groups = [...document.querySelectorAll('.pill-body > div')];
      return /5h\s+4%\s+\d+h\d+m/.test(groups[0]?.innerText ?? '') && /周\s+8%\s+\d+h\d+m/.test(groups[1]?.innerText ?? '')
        && groups.every(group => [...group.children].every(child => {
          const bounds = child.getBoundingClientRect();
          const parent = group.getBoundingClientRect();
          return bounds.left >= parent.left && bounds.right <= parent.right && child.scrollWidth <= child.clientWidth;
        }));
    })()`));
  await requireCall(pill, "toggle_popover", { keyboard: true });
  await until("quick view displays both provider logos", async () => await popoverVisible() &&
    await providerLogos(popover, "header dl", 18, bothProviders) && await providerLogos(popover, "main", 22, bothProviders));
  await requireCall(popover, "hide_popover");
  const agyQuery = { provider: "antigravity", sessionId: "agy-requests" };
  const agyPage = await call("get_session_requests", { query: agyQuery });
  assert(agyPage.items.length === 50 && agyPage.nextCursor && agyPage.items[0].tps === null &&
    agyPage.items[1].tps === 49 && agyPage.items[1].cacheWriteTokens === 20, "unexpected AGY request data");
  const webNext = await (await fetch(requestUrl({ ...agyQuery, before: agyPage.nextCursor }))).json();
  assert(webNext.items.map((item) => item.outputTokens).join(",") === "98,97" && webNext.nextCursor === null,
    "the WebUI cursor did not retrieve the final AGY page");
  await button(dash, "平台与会话明细");
  await button(dash, "Antigravity");
  await expandSession(dash, "agy-requests");
  const requestRows = `${requestTable}?.tBodies[0].rows`;
  await until("native request page shows missing and estimated AGY timing", () => dash.evaluate(`(() => {
    const rows = ${requestRows};
    return rows?.length === 50 && rows[0].cells[5].innerText.trim() === '—'
      && rows[0].cells[6].innerText.trim() === '—' && rows[1].cells[6].innerText.includes('49.0 t/s')
      && rows[1].cells[3].innerText.includes('写入 20');
  })()`));
  await button(dash, "下一页");
  await until("native detail pagination shows the remaining requests", () =>
    dash.evaluate(`${requestRows}?.length === 2 && ${requestRows}[0].cells[4].innerText.trim() === '98'`));
  await button(dash, "上一页");
  await until("request details return to the newest page", () =>
    dash.evaluate(`${requestRows}?.length === 50 && ${requestRows}[0].cells[4].innerText.trim() === '148'`));
  fs.appendFileSync(agyRequestFile, lines([agyNextStep(51), agyRequest(52), agyNextStep(52)]));
  await call("force_refresh");
  await until("open request detail refreshes when the ledger changes", () =>
    dash.evaluate(`${requestRows}?.[0].cells[4].innerText.trim() === '149'`));

  await button(browser, "总览 Overview");
  await until("browser overview displays both provider logos", () => providerLogos(browser, "main", 24, bothProviders));
  await browser.evaluate(`(() => {
    const view = auditFrames.at(-1);
    const now = Date.now();
    const providers = view.providers.map(provider => {
      if (provider.provider !== "codex") return provider;
      const card = provider.weeklyQuota;
      return {
        ...provider,
        weeklyQuota: {
          ...card,
          freshness: "live",
          remainingPercent: 60,
          observedAtMs: now,
          resetAtMs: now + 4 * 3_600_000,
          forecast: {
            ...card.forecast,
            status: "estimated",
            percentagePointsPerHour: 180,
            estimatedExhaustedAtMs: now + 20 * 60_000,
            summaryText: "Imminent depletion fixture",
          },
        },
      };
    });
    const snapshot = { ...view, revision: view.revision + 1, providers };
    auditSource.dispatchEvent(new MessageEvent("dashboard", { data: JSON.stringify(snapshot) }));
  })()`);
  await until("dashboard flags imminent depletion at 60% remaining", () => browser.evaluate(`(() => {
    const warning = document.querySelector('main [title="Imminent depletion fixture"]');
    return warning?.classList.contains("text-quota-danger") && warning.textContent.includes("预计耗尽")
      && warning.parentElement.textContent.includes("60.0%");
  })()`));
  assert(errors.length === 0, "browser exceptions " + JSON.stringify(errors));
  assert(requests.every(([method, target]) => method === "GET" && new URL(target).origin === url), "browser attempted an unexpected request");
  console.log(JSON.stringify({
    ipcAndHttp: diagnostic(dashboard), browser: ["narrow toolbar", "manual and system themes", "status text contrast", "imminent depletion warning", "14/30", "365", "TPS model/tier", "weekly bill", "session ordering/search", "price-period details", "CNY", "read-only write controls"],
    resilient: ["503 error and retry", "clock rollback", "SSE stop/reconnect"],
    quickView: ["cycle total and provider subtotal", "currency switching", "model label", "Windows R and Escape after pointer entry", "Windows R and Escape after clicking a preview", "IME KeyR"],
    providerLogos: ["dual-provider pill layout", "quick view values and cards", "dashboard overview", "statusLine settings"],
    hover: ["accessible button name", "mouse and keyboard capsule focus styles", "no native tooltip", "default on", "focus stays put over the pill", "pointer handoff", "delayed close", "click and hover modes", "touch tap opens", "keyboard opens", "setting persists"],
    pillDrag: [
      "touch move and drop", "touch cancellation", "window-relative touch coordinates", "mouse recovery after interrupted touch",
      ...(hasBottomTaskbar ? ["taskbar drop and position restore"] : []),
      ...(checkedTaskbarHit ? ["native taskbar hit test after foreground switch"] : []),
    ],
    requestDetails: ["Codex IPC/HTTP parity", "AGY timestamps and missing timing", "native and browser rendering", "pagination", "live refresh"],
    config: ["invalid port", "failed bind", "concurrent edits", "blank/invalid rates", "hidden rate fields", "legacy alias deletion"],
    pricing: ["alias edit and delete", "cache-triggered repricing", "IPC confirm/apply", "CLI/HTTP parity", "hidden dashboard catch-up"],
    errors, localRequests: requests.length,
  }));
} catch (error) {
  console.error(error.stack ?? error);
  if (fs.existsSync(desktopLog)) console.error(fs.readFileSync(desktopLog, "utf8").slice(-4000));
  process.exitCode = 1;
} finally {
  if (conflict) conflict.server.close();
  if (browser) {
    await Promise.race([browser.send("Browser.close").catch(() => {}), delay(1000)]);
  }
  for (const client of clients) client.close();
  await closeProcessTree(edge);
  await closeProcessTree(desktop);
  if (logfile !== undefined) fs.closeSync(logfile);
  const resolved = fs.realpathSync(root);
  if (path.dirname(resolved) !== scratch || !path.basename(resolved).startsWith("desktop-run-")) {
    throw new Error("Unexpected desktop verification directory " + resolved);
  }
  await until("test processes to release their files", () => {
    fs.rmSync(resolved, { recursive: true, force: true });
    return true;
  }, 15000);
}
