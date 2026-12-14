// Run an app from the staging area under a logged-in macOS desktop.
// The launcher owns only this child process and the private test directory.
import { execFileSync, spawn } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";

if (process.platform !== "darwin" || !process.argv[2]) {
  throw new Error("请在 Mac 上通过 AI_QUOTA_SMOKE=1 bash scripts/package-macos.sh 运行");
}
const binary = process.argv[2];
const home = mkdtempSync(join(tmpdir(), "ai-quota-smoke-"));
const log = join(home, "ai-quota-gpui.log");
const env = {
  ...process.env,
  HOME: home,
  TMPDIR: home,
  AI_QUOTA_DATA_DIR: home,
  AI_QUOTA_CONFIG: join(home, "config.toml"),
  AI_QUOTA_GPUI_LOG: "1",
};
let child;
try {
  writeFileSync(env.AI_QUOTA_CONFIG, `[desktop]
showPill = true
pillHideFullscreen = false
globalHotkey = ""
[antigravity]
enabled = false
[codex]
enabled = false
[alerts]
enabled = false
[webServer]
enabled = false
`);
  writeFileSync(log, "");
  child = spawn(binary, [], { env, stdio: "inherit" });
  let failure;
  child.on("error", (error) => { failure = error; });
  const deadline = Date.now() + 20000;
  while (true) {
    if (failure) throw failure;
    const output = readFileSync(log, "utf8");
    if (child.exitCode !== null || child.signalCode || output.includes("[ERROR]") || Date.now() >= deadline) {
      throw new Error("Mac 启动检查失败\n" + output);
    }
    if (output.includes("macOS tray and pill ready")) break;
    await delay(200);
  }
  execFileSync(binary, [], { env, timeout: 5000 });
  await delay(500);
  if (!readFileSync(log, "utf8").includes("another instance is already running") ||
      child.exitCode !== null || child.signalCode) {
    throw new Error("单实例检查失败");
  }
  console.log("菜单栏、胶囊和单实例检查通过");
} finally {
  if (child?.pid && child.exitCode === null && !child.signalCode) {
    const exited = new Promise((resolve) => child.once("exit", resolve));
    child.kill("SIGTERM");
    const timeout = setTimeout(() => child.kill("SIGKILL"), 3000);
    await exited;
    clearTimeout(timeout);
  }
  rmSync(home, { recursive: true, force: true });
}
