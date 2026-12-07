import { spawnSync } from "node:child_process";
import { copyFileSync, mkdirSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const root = fileURLToPath(new URL("../../", import.meta.url));

function execute(command, args) {
  const result = spawnSync(command, args, { cwd: root, encoding: "utf8", windowsHide: true, stdio: ["ignore", "pipe", "inherit"] });
  if (result.error) throw result.error;
  if (result.status !== 0) process.exit(result.status ?? 1);
  return result.stdout;
}

const host = execute("rustc", ["-vV"]).split(/\r?\n/).find((line) => line.startsWith("host: "))?.slice(6);
if (!host) throw new Error("无法确定 Rust 主机架构");
const target = process.env.TAURI_ENV_TARGET_TRIPLE || host;
const args = ["build", "--release", "--locked", "-p", "quota-cli", "--message-format=json-render-diagnostics"];
if (target !== host) args.push("--target", target);
const messages = execute("cargo", args).trim().split(/\r?\n/).map((line) => JSON.parse(line));
const executable = messages.find((entry) => entry.reason === "compiler-artifact" && entry.target.name === "ai-quota-cli" && entry.executable)?.executable;
if (!executable) throw new Error("Cargo 未生成 ai-quota-cli");
const output = path.join(root, "target", "desktop-sidecar");
mkdirSync(output, { recursive: true });
const binary = "ai-quota-cli-" + target + path.extname(executable);
copyFileSync(executable, path.join(output, binary));
console.log("已准备打包组件 " + binary);
