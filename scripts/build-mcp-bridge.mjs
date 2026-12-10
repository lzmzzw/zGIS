import { execFileSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";

const root = path.resolve(import.meta.dirname, "..");
const manifest = path.join(root, "crates", "zgis-mcp-bridge", "Cargo.toml");
const targetTriple = process.env.TAURI_ENV_TARGET_TRIPLE || process.env.CARGO_BUILD_TARGET || "";

const args = ["build", "--release", "--locked", "--manifest-path", manifest];
if (targetTriple) {
  args.push("--target", targetTriple);
}

execFileSync("cargo", args, { cwd: root, stdio: "inherit" });

const binName = process.platform === "win32" ? "zgis-mcp.exe" : "zgis-mcp";
const built = targetTriple
  ? path.join(root, "crates", "zgis-mcp-bridge", "target", targetTriple, "release", binName)
  : path.join(root, "crates", "zgis-mcp-bridge", "target", "release", binName);
const stagedDir = path.join(root, "src-tauri", "resources", "mcp-bridge");
const staged = path.join(stagedDir, binName);

fs.mkdirSync(stagedDir, { recursive: true });
fs.copyFileSync(built, staged);
if (process.platform !== "win32") {
  fs.chmodSync(staged, 0o755);
}
console.log(`Staged MCP bridge binary: ${staged} (${fs.statSync(staged).size} bytes)`);
