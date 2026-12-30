// Checks that the Windows pointer, hidden while Claude's computer tool works, always comes back:
// at a turn's end, when idle, and however the helper, its parents or its guard are ended.
// Runs the bridge's real desktop helper and the real guard with mouse and keyboard input swapped
// for stand-ins, so nothing is clicked or typed; the user's pointer turns orange for moments.
// Usage: node scripts/test-computer-cursor.mjs [dvz.exe] [bridge file]
import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import { copyFileSync, mkdtempSync, readFileSync, readdirSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { fileURLToPath } from "node:url";

if (process.platform !== "win32") {
  console.log("skipped: Windows only");
  process.exit(0);
}

const options = process.argv.slice(2).filter((arg) => arg.startsWith("--"));
const [dvz = fileURLToPath(new URL("../target/debug/dvz.exe", import.meta.url)),
  bridgeFile = fileURLToPath(new URL("../npm/bridge/claude-agent-sdk-bridge.mjs", import.meta.url))] =
  process.argv.slice(2).filter((arg) => !arg.startsWith("--"));
const bridge = readFileSync(bridgeFile, "utf8").replaceAll("\r\n", "\n");
const raw = (name) => bridge.split(`const ${name} = String.raw\``)[1].split("`;")[0];
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

function swap(source, from, to) {
  assert.equal(source.split(from).length, 2, `expected once in the helper: ${from}`);
  return source.replace(from, () => to);
}

function helperSource(idleMs) {
  const user32 = '[DllImport("user32.dll")] static extern ';
  let source = raw("DESKTOP_SOURCE");
  source = swap(source, `${user32}bool GetCursorPos(out CursorPoint point);`,
    `[DllImport("user32.dll", EntryPoint = "GetCursorPos")] static extern bool RealCursorPos(out CursorPoint point);
    static volatile bool secure;
    static bool GetCursorPos(out CursorPoint point)
    {
        if (!RealCursorPos(out point)) point = new CursorPoint { x = 50, y = 50 };
        return !secure;
    }`);
  source = swap(source, `${user32}bool SetCursorPos(int x, int y);`, "static bool SetCursorPos(int x, int y) { return true; }");
  source = swap(source, `${user32}uint SendInput(uint count, Input[] inputs, int size);`,
    "static uint SendInput(uint count, Input[] inputs, int size) { return count; }");
  source = swap(source, "Interval = 60000", `Interval = ${idleMs}`);
  source = swap(source, 'case "hide":', 'case "secure": secure = args[1] == "1"; return "";\n            case "hide":');
  return source.replace(/^ *(?:\/\/.*)?\n/gm, "").replace(/^ +/gm, "");   // as desktopSource() does
}

function powershell(script, env = {}, stdin = "pipe") {
  return spawn("powershell.exe", ["-NoProfile", "-NonInteractive", "-EncodedCommand", Buffer.from(script, "utf16le").toString("base64")],
    { windowsHide: true, stdio: [stdin, "pipe", "inherit"], env: { ...process.env, ...env } });
}

function talk(child) {
  const lines = createInterface({ input: child.stdout })[Symbol.asyncIterator]();
  const read = async () => (await lines.next()).value ?? "err it stopped";
  return { read, ask: (command) => { child.stdin.write(`${command}\n`); return read(); } };
}

function startHelper({ idleMs = 60_000, guard = process.env.DEVEZ_CURSOR_GUARD } = {}) {
  const source = helperSource(idleMs);
  const child = powershell(raw("DESKTOP_HELPER"),
    { DEVEZ_CURSOR_GUARD: guard, DEVEZ_DESKTOP_SOURCE: source.slice(0, 30_000), DEVEZ_DESKTOP_SOURCE_2: source.slice(30_000) });
  const { ask } = talk(child);
  const send = async (command) => {
    const reply = await ask(command);
    assert.ok(reply.startsWith("ok "), `${command}: ${reply}`);
    return reply.slice(3);
  };
  return { child, send };
}

if (options.includes("--parent")) {
  // Stands in for the bridge: it owns a helper and is ended from outside.
  const { child, send } = startHelper();
  await send("move 1 1");
  console.log(`ready ${child.pid}`);
  await new Promise(() => {});
}

// Answers "dialog <title>" with whether that message box is up, and any other line with one
// signature for each system cursor, "blank" for one that draws nothing.
const eyes = talk(powershell(`$ErrorActionPreference = 'Stop'
Add-Type -ReferencedAssemblies System.Drawing -TypeDefinition @'
using System; using System.Drawing; using System.Runtime.InteropServices;
public static class Eyes {
  [DllImport("user32.dll")] static extern IntPtr LoadCursor(IntPtr module, IntPtr kind);
  [DllImport("user32.dll")] static extern bool DrawIconEx(IntPtr dc, int x, int y, IntPtr icon, int width, int height, uint step, IntPtr brush, uint flags);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern IntPtr FindWindow(string kind, string title);
  [DllImport("user32.dll")] public static extern bool SystemParametersInfo(uint action, uint value, IntPtr data, uint flags);
  public static string See() {
    var seen = new System.Collections.Generic.List<string>();
    foreach (int kind in new[] { 32512, 32513, 32514, 32515, 32516, 32642, 32643, 32644, 32645, 32646, 32648, 32649, 32650, 32651 }) {
      uint sum = 17; bool blank = true;
      foreach (var back in new[] { Color.White, Color.Black }) using (var picture = new Bitmap(64, 64)) {
        using (var graphics = Graphics.FromImage(picture)) {
          graphics.Clear(back);
          IntPtr dc = graphics.GetHdc();
          DrawIconEx(dc, 0, 0, LoadCursor(IntPtr.Zero, new IntPtr(kind)), 0, 0, 0, IntPtr.Zero, 3);
          graphics.ReleaseHdc(dc);
        }
        for (int y = 0; y < 64; y++) for (int x = 0; x < 64; x++) {
          int pixel = picture.GetPixel(x, y).ToArgb();
          if (pixel != back.ToArgb()) blank = false;
          sum = unchecked(sum * 31 + (uint)pixel);
        }
      }
      seen.Add(blank ? "blank" : sum.ToString("x"));
    }
    return string.Join(",", seen);
  }
}
'@
while ($null -ne ($line = [Console]::In.ReadLine())) {
  if ($line -eq 'restore') { [void][Eyes]::SystemParametersInfo(0x57, 0, [IntPtr]::Zero, 0) }
  if ($line -like 'dialog *') { [Console]::Out.WriteLine([Eyes]::FindWindow('#32770', $line.Substring(7)) -ne 0) } else { [Console]::Out.WriteLine([Eyes]::See()) }
}`));
const HIDDEN = Array(14).fill("blank").join(",");
const own = await eyes.ask("look");
assert.ok(!own.includes("blank") && own.split(",").length === 14, `something hides the pointer already, or it cannot be read: ${own}`);

async function until(state, limitMs, what) {
  const started = performance.now();
  for (;;) {
    const now = await eyes.ask("look");
    const took = Math.round(performance.now() - started);
    if (now === state) return took;
    assert.ok(took < limitMs, `${what}: after ${took} ms the cursors are ${now}`);
    await sleep(5);
  }
}

async function stays(state, ms, what) {
  for (const started = performance.now(); performance.now() - started < ms; await sleep(20)) assert.equal(await eyes.ask("look"), state, what);
}

const folder = mkdtempSync(join(tmpdir(), "devez-cursor-"));
const guard = join(folder, "devez-cursor-guard.exe");
copyFileSync(dvz, guard);
process.env.DEVEZ_CURSOR_GUARD = guard;
const kill = (pid) => process.kill(pid, "SIGKILL");
const helpers = [];
const notes = join(process.env.LOCALAPPDATA, "DevezVibe");
const guards = () => spawnSync("powershell.exe", ["-NoProfile", "-Command",
  `Get-CimInstance Win32_Process -Filter "Name='devez-cursor-guard.exe'" | Where-Object ExecutablePath -eq '${guard}' | ForEach-Object { $_.ProcessId.ToString() + ' ' + $_.CommandLine.Split(' ')[-1] }`],
{ encoding: "utf8", windowsHide: true }).stdout.trim().split(/\r?\n/).filter(Boolean).map((line) => line.split(" ").map(Number));

const report = [];
async function check(name, work) {
  const took = await work();
  report.push(`${name}${took === undefined ? "" : ` ${took} ms`}`);
  assert.equal(await eyes.ask("look"), own, `${name}: the pointer is not what it was`);
}

async function hidden(options) {
  const helper = startHelper(options);
  helpers.push(helper.child.pid);
  await helper.send("move 1 1");
  await until(HIDDEN, 6000, "hiding");
  return helper;
}

try {
  await check("turn end", async () => {
    const { child, send } = await hidden();
    // Claude's screenshot shows the user's own pointer all the while; the screen or the mouse may move in between.
    for (let left = 5; ; left -= 1) {
      const [x, y] = (await send("cursor")).split(" ").map((part) => Math.max(0, part - 32));
      const during = await send(`shot ${x} ${y} 64 64 64 64`);
      await send("hide");
      // The reply says that it is back already.
      assert.equal(await eyes.ask("look"), own, "hide was answered before the pointer was back");
      if (await send(`shot ${x} ${y} 64 64 64 64`) === during) break;
      assert.ok(left, "the hidden pointer is missing from Claude's screenshot");
      await send("move 1 1");
      await until(HIDDEN, 300, "hiding again");
    }
    await stays(own, 300, "after the turn's end");
    for (const input of ["mouse 4 0", "key 65 2"]) {
      await send(input);
      await until(HIDDEN, 300, input);
      await send("hide");
    }
    child.stdin.end();
  });
  await check("idle", async () => {
    const { child } = await hidden({ idleMs: 1200 });
    const took = await until(own, 2500, "idle");
    child.stdin.end();
    return took;
  });
  await check("helper's input closed", async () => {
    const { child } = await hidden();
    child.stdin.end();
    return until(own, 2000, "input closed");
  });
  await check("helper killed", async () => {
    const { child } = await hidden();
    kill(child.pid);
    return until(own, 2000, "helper killed");
  });
  await check("bridge killed", async () => {
    const parent = spawn(process.execPath, [fileURLToPath(import.meta.url), "--parent", dvz, bridgeFile], { windowsHide: true, stdio: ["pipe", "pipe", "inherit"] });
    assert.match(await talk(parent).read(), /^ready/);
    await until(HIDDEN, 6000, "hiding under a bridge");
    kill(parent.pid);
    return until(own, 2000, "bridge killed");
  });
  await check("dvz killed with its job", async () => {
    // Everything started from here is in a job that ends with the one handle this process holds, as under dvz.
    const owner = powershell(`Add-Type -TypeDefinition @'
using System; using System.Runtime.InteropServices;
public static class Job {
  [DllImport("kernel32.dll")] static extern IntPtr CreateJobObject(IntPtr security, IntPtr name);
  [DllImport("kernel32.dll")] static extern bool SetInformationJobObject(IntPtr job, int kind, IntPtr info, int size);
  [DllImport("kernel32.dll")] static extern bool AssignProcessToJobObject(IntPtr job, IntPtr process);
  public static bool Enter() {
    IntPtr job = CreateJobObject(IntPtr.Zero, IntPtr.Zero), info = Marshal.AllocHGlobal(144);
    for (int index = 0; index < 144; index++) Marshal.WriteByte(info, index, 0);
    Marshal.WriteInt32(info, 16, 0x2000);
    return SetInformationJobObject(job, 9, info, 144) && AssignProcessToJobObject(job, new IntPtr(-1));
  }
}
'@
if (-not [Job]::Enter()) { 'no job'; exit }
& $env:JOB_NODE $env:JOB_SCRIPT --parent $env:JOB_DVZ $env:JOB_BRIDGE`,
    { JOB_NODE: process.execPath, JOB_SCRIPT: fileURLToPath(import.meta.url), JOB_DVZ: dvz, JOB_BRIDGE: bridgeFile });
    const ready = await talk(owner).read();
    assert.match(ready, /^ready/);
    await until(HIDDEN, 6000, "hiding under a job");
    kill(owner.pid);
    const took = await until(own, 2000, "job ended");
    assert.throws(() => process.kill(Number(ready.split(" ")[1]), 0), "the helper outlived its job, so this checked nothing");
    return took;
  });
  await check("guard killed", async () => {
    const { child, send } = await hidden();
    const [[pid]] = guards().filter(([, helper]) => helper === child.pid);
    kill(pid);
    const took = await until(own, 500, "guard killed");
    // What it leaves behind has the next dvz check the pointer once more.
    rmSync(join(notes, `cursor-guard-${child.pid}`));
    // Without a guard nothing is hidden any more, and the helper goes on.
    await send("move 1 1");
    await stays(own, 500, "without its guard");
    child.stdin.end();
    return took;
  });
  await check("secure desktop", async () => {
    const { child, send } = await hidden();
    await send("secure 1");
    const took = await until(own, 500, "secure desktop");
    await send("secure 0");
    await until(HIDDEN, 500, "after the secure desktop");
    child.stdin.end();
    await until(own, 2000, "closed after the secure desktop");
    return took;
  });
  await check("two helpers", async () => {
    const [first, second] = await Promise.all([hidden(), hidden()]);
    await first.send("hide");
    await second.send("move 1 1");
    await until(HIDDEN, 300, "the second still works");
    kill(second.child.pid);
    const took = await until(own, 2000, "the second killed");
    first.child.stdin.end();
    return took;
  });
  await check("no guard, no hiding", async () => {
    const missing = join(folder, "missing.exe");
    const helpers = ["", missing, process.execPath].map((guard) => startHelper({ guard }));
    await Promise.all(helpers.map(({ send }) => send("move 1 1")));
    await stays(own, 2000, "without a guard");
    assert.equal(await eyes.ask(`dialog ${missing}`), "False", "Explorer told the user that the guard is missing");
    for (const { child } of helpers) child.stdin.end();
  });
  await sleep(500);
  assert.deepEqual(guards(), [], "a guard outlived its helper");
  assert.deepEqual(readdirSync(notes).filter((name) => helpers.some((pid) => name === `cursor-guard-${pid}`)), [], "a guard's note was left behind");
  console.log(`ok: ${report.join(", ")}`);
} catch (error) {
  console.error(`failed after ${report.join(", ") || "nothing"}\n${error.stack}`);
  process.exitCode = 1;
}
await eyes.ask("restore");
// A guard of a failed check can still hold its file for a moment.
try { rmSync(folder, { recursive: true, force: true, maxRetries: 20, retryDelay: 100 }); } catch (error) { console.error(error.message); }
process.exit();
