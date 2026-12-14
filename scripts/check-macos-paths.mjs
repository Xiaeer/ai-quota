// Read the exact executable bytes, including embedded Metal libraries.
// Never print matched paths or neighbouring bytes in a public build log.
import { readFileSync } from "node:fs";
import { join } from "node:path";

const directory = process.argv[2];
if (!directory) throw new Error("缺少待检查的二进制目录");

const home = process.env.HOME;
const roots = [
  ["项目目录", process.cwd()],
  ["Cargo 目录", process.env.CARGO_HOME || (home && join(home, ".cargo"))],
  ["Rust 工具链目录", process.env.RUSTUP_HOME || (home && join(home, ".rustup"))],
  ["构建用户主目录", home],
];

function pathCategory(data) {
  for (const encoding of ["utf8", "utf16le"]) {
    for (const [label, root] of roots) {
      if (root && root !== "/" && data.includes(Buffer.from(root, encoding))) {
        return label;
      }
    }

    // A standalone "/Users/" literal has no account component. Check every
    // occurrence, including names with spaces and non-ASCII characters.
    const prefix = Buffer.from("/Users/", encoding);
    let offset = 0;
    while ((offset = data.indexOf(prefix, offset)) !== -1) {
      offset += prefix.length;
      if (offset >= data.length) break;
      if (encoding === "utf16le" && offset + 1 >= data.length) break;
      const first = encoding === "utf16le" ? data.readUInt16LE(offset) : data[offset];
      if (first !== 0) return "用户目录";
    }
  }
  return null;
}

for (const file of ["ai-quota-cli", "ai-quota-gpui"]) {
  let data;
  try {
    data = readFileSync(join(directory, file));
  } catch (error) {
    console.error("无法读取 %s (%s)", file, error.code);
    process.exitCode = 1;
    break;
  }
  const category = pathCategory(data);
  if (category) {
    console.error("%s 命中路径检查（%s，已隐藏具体路径）", file, category);
    // Only the GUI embeds GPUI shaders. Never retry a CLI or read failure.
    process.exitCode = file === "ai-quota-gpui" ? 2 : 1;
    break;
  }
}
