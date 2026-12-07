import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const ui = fileURLToPath(new URL("../", import.meta.url));
const stampName = ".build-stamp";
const inputs = ["index.html", "package.json", "package-lock.json", "tsconfig.json", "vite.config.ts", "scripts/build-frontend.mjs", "src", "public"];

function fingerprint(root, entries) {
  function collect(relative) {
    const fullPath = path.join(root, relative);
    if (!fs.existsSync(fullPath)) return [];
    if (!fs.statSync(fullPath).isDirectory()) return [relative];
    return fs.readdirSync(fullPath).flatMap((name) => collect(relative === "" ? name : relative + "/" + name));
  }
  const files = entries.flatMap(collect).filter((name) => name !== stampName);
  files.sort((a, b) => Buffer.compare(Buffer.from(a), Buffer.from(b)));
  const hash = createHash("sha256");
  for (const file of files) {
    hash.update(file).update("\0").update(fs.readFileSync(path.join(root, file))).update("\0");
  }
  return hash.digest("hex");
}

function run(tool, args) {
  const result = spawnSync(process.execPath, [path.join(ui, tool), ...args], { cwd: ui, stdio: "inherit", windowsHide: true });
  if (result.error) throw result.error;
  if (result.status !== 0) process.exit(result.status ?? 1);
}

const sourceHash = fingerprint(ui, inputs);
run("node_modules/typescript/bin/tsc", ["--noEmit"]);
run("node_modules/vite/bin/vite.js", ["build"]);
if (sourceHash !== fingerprint(ui, inputs)) throw new Error("前端源码在构建期间变更，请重新运行构建");
const dist = path.join(ui, "dist");
fs.writeFileSync(path.join(dist, stampName), sourceHash + "\n" + fingerprint(dist, [""]) + "\n");
