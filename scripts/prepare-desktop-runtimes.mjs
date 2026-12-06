import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { createReadStream, createWriteStream } from "node:fs";
import {
  access,
  mkdir,
  mkdtemp,
  readFile,
  rename,
  rm,
  writeFile,
} from "node:fs/promises";
import path from "node:path";
import { pipeline } from "node:stream/promises";
import { fileURLToPath } from "node:url";

const root = fileURLToPath(new URL("../src-tauri/runtime/", import.meta.url));
const pins = JSON.parse(
  await readFile(
    new URL("../packaging/desktop-runtimes.json", import.meta.url),
  ),
);
const checkOnly = process.argv.includes("--check");

async function digest(file) {
  const hash = createHash("sha256");
  for await (const chunk of createReadStream(file)) hash.update(chunk);
  return hash.digest("hex");
}

async function archive(pin, dir) {
  const file = path.join(dir, pin.archive);
  const existing = await digest(file).catch((err) => {
    if (err.code !== "ENOENT") throw err;
  });
  if (existing === pin.sha256) return file;
  if (checkOnly) throw new Error(`Missing or invalid package: ${file}`);
  await mkdir(dir, { recursive: true });
  const stage = await mkdtemp(path.join(dir, ".download-"));
  try {
    const temp = path.join(stage, pin.archive);
    console.log(`Preparing ${pin.archive}`);
    const response = await fetch(pin.url, {
      signal: AbortSignal.timeout(600_000),
    });
    if (!response.ok || !response.body)
      throw new Error(`Download failed: HTTP ${response.status}`);
    await pipeline(response.body, createWriteStream(temp, { flags: "wx" }));
    if ((await digest(temp)) !== pin.sha256)
      throw new Error(`Checksum mismatch: ${pin.archive}`);
    await rename(temp, file);
    return file;
  } finally {
    await rm(stage, { recursive: true, force: true });
  }
}

async function prepareWebView() {
  const runtime = path.join(root, "WebView2");
  const marker = path.join(runtime, ".package-sha256");
  const cab = pins.webview2;
  const installed = await readFile(marker, "utf8").catch(() => "");
  const ready = await access(path.join(runtime, "msedgewebview2.exe")).then(
    () => true,
    () => false,
  );
  if (ready && installed === cab.sha256) return;
  if (checkOnly) throw new Error("Missing packaged WebView2 runtime");
  const cache = path.join(root, "cache");
  const file = await archive(cab, cache);
  const stage = await mkdtemp(path.join(cache, "webview-"));
  try {
    const expand = path.join(process.env.SystemRoot, "System32", "expand.exe");
    execFileSync(expand, [file, "-F:*", stage], {
      stdio: ["ignore", "ignore", "inherit"],
    });
    const extracted = path.join(stage, path.basename(cab.archive, ".cab"));
    await access(path.join(extracted, "msedgewebview2.exe"));
    await writeFile(path.join(extracted, ".package-sha256"), cab.sha256);
    await writeFile(path.join(extracted, ".gitkeep"), "");
    await rm(runtime, { recursive: true, force: true });
    await rename(extracted, runtime);
  } finally {
    await rm(stage, { recursive: true, force: true });
  }
}

async function prepareMacChromium() {
  const pin = pins.chromiumMac;
  const dir = path.join(root, "chromium");
  const file = path.join(dir, pin.archive);
  const cache = path.join(root, "cache", "mac-chromium");
  const receipt = path.join(cache, "seal");
  const recorded = (await readFile(receipt, "utf8").catch(() => ""))
    .trim()
    .split(" ");
  if (
    recorded[0] === pin.sha256 &&
    (await digest(file).catch(() => "")) === recorded[1]
  )
    return;
  if (checkOnly) throw new Error("Missing or damaged signed Chromium bundle");
  const original = await archive(pin, cache);
  const stage = await mkdtemp(path.join(cache, "sign-"));
  try {
    execFileSync("/usr/bin/ditto", ["-x", "-k", original, stage]);
    const payload = path.join(stage, "chrome-mac");
    const app = path.join(payload, "Chromium.app");
    // Upstream snapshots have linker signatures on Mach-O files, but no app resource seal.
    execFileSync("/usr/bin/codesign", [
      "--force",
      "--deep",
      "--sign",
      process.env.APPLE_SIGNING_IDENTITY || "-",
      "--timestamp=none",
      "--preserve-metadata=entitlements,flags",
      app,
    ]);
    execFileSync("/usr/bin/codesign", ["--verify", "--deep", "--strict", app]);
    const signed = path.join(stage, "signed.zip");
    execFileSync("/usr/bin/ditto", [
      "-c",
      "-k",
      "--keepParent",
      payload,
      signed,
    ]);
    const hash = await digest(signed);
    await mkdir(dir, { recursive: true });
    await rename(signed, file);
    await writeFile(receipt, `${pin.sha256} ${hash}\n`);
  } finally {
    await rm(stage, { recursive: true, force: true });
  }
}

if (process.platform === "win32" || process.platform === "darwin") {
  if (process.platform === "win32" && process.arch !== "x64") {
    throw new Error("The Windows desktop release requires an x64 build host");
  }
  await archive(pins[process.platform], path.join(root, "firefox"));
  if (process.platform === "darwin") await prepareMacChromium();
  if (process.platform === "win32") {
    await archive(pins.chromiumWindows, path.join(root, "chromium"));
    await prepareWebView();
    await archive(pins.winfsp, path.join(root, "optional"));
  }
}
