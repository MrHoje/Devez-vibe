// Checks that the Claude computer-use pointer window stays on the mouse pointer.
// Runs the bridge's real desktop helper with the mouse calls swapped for stand-ins,
// so the user's mouse never moves and no input is sent; the orange pointer shows briefly.
// Usage: node scripts/test-computer-pointer.mjs [bridge file]
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { readFileSync } from "node:fs";
import { createInterface } from "node:readline";
import { fileURLToPath } from "node:url";

if (process.platform !== "win32") {
  console.log("skipped: Windows only");
  process.exit(0);
}

const bridge = readFileSync(process.argv[2] ?? fileURLToPath(new URL("../npm/bridge/claude-agent-sdk-bridge.mjs", import.meta.url)), "utf8").replaceAll("\r\n", "\n");
const raw = (name) => bridge.split(`const ${name} = String.raw\``)[1].split("`;")[0];

function swap(source, from, to) {
  assert.equal(source.split(from).length, 2, `expected once in the helper: ${from}`);
  return source.replace(from, () => to);
}

function helperSource(idleMs) {
  const user32 = '[DllImport("user32.dll")] static extern ';
  let source = raw("DESKTOP_SOURCE");
  source = swap(source, `${user32}bool GetCursorPos(out CursorPoint point);`,
    `static volatile int fakeX, fakeY;
    static bool GetCursorPos(out CursorPoint point) { point = new CursorPoint { x = fakeX, y = fakeY }; return true; }
    ${user32}bool GetWindowRect(IntPtr window, out Edges edges);
    ${user32}bool GetWindowDisplayAffinity(IntPtr window, out uint affinity);`);
  source = swap(source, `${user32}bool SetCursorPos(int x, int y);`,
    "static bool SetCursorPos(int x, int y) { fakeX = x; fakeY = y; return true; }");
  source = swap(source, `${user32}uint SendInput(uint count, Input[] inputs, int size);`,
    "static uint SendInput(uint count, Input[] inputs, int size) { return count; }");
  source = swap(source, "Interval = 60000", `Interval = ${idleMs}`);
  return swap(source, 'case "hide":', `case "user": SetCursorPos(Number(args, 1), Number(args, 2)); return "";
            case "window":
            {
                Edges edges; uint affinity; CursorPoint point;
                IntPtr window = pointerWindow.Handle;
                GetWindowRect(window, out edges);
                GetWindowDisplayAffinity(window, out affinity);
                GetCursorPos(out point);
                return string.Join(" ", new object[] { edges.left, edges.top, edges.right - edges.left, edges.bottom - edges.top,
                    IsWindowVisible(window) ? 1 : 0, affinity, WindowFromPoint(point) == window || GetForegroundWindow() == window ? 1 : 0,
                    (int)System.Diagnostics.Process.GetCurrentProcess().TotalProcessorTime.TotalMilliseconds });
            }
            case "hide":`).replace(/^ *(?:\/\/.*)?\n/gm, "").replace(/^ +/gm, "");   // as desktopSource() does
}

function startHelper(idleMs) {
  const source = helperSource(idleMs);
  const child = spawn("powershell.exe", [
    "-NoProfile", "-NonInteractive", "-EncodedCommand", Buffer.from(raw("DESKTOP_HELPER"), "utf16le").toString("base64"),
  ], { windowsHide: true, stdio: ["pipe", "pipe", "inherit"], env: { ...process.env, DEVEZ_CURSOR_GUARD: "", DEVEZ_DESKTOP_SOURCE: source.slice(0, 30_000), DEVEZ_DESKTOP_SOURCE_2: source.slice(30_000) } });
  const lines = createInterface({ input: child.stdout })[Symbol.asyncIterator]();
  const send = async (command) => {
    child.stdin.write(`${command}\n`);
    const { value = "err the helper stopped" } = await lines.next();
    assert.ok(value.startsWith("ok "), `${command}: ${value}`);
    return value.slice(3);
  };
  const look = async () => {
    const [left, top, width, height, visible, affinity, inTheWay, cpu] = (await send("window")).split(" ").map(Number);
    return { left, top, width, height, visible: visible === 1, affinity, inTheWay: inTheWay === 1, cpu };
  };
  return { send, look, stop: () => child.stdin.end() };
}

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

async function follows() {
  const helper = startHelper(60_000);
  const { send, look } = helper;
  try {
    const displays = (await send("displays")).split(";").map((entry) => entry.split(",").map(Number));
    const [firstX, firstY] = displays[0];
    await send(`move ${firstX + 50} ${firstY + 50}`);
    await sleep(100);
    const first = await look();
    const tip = firstX + 50 - first.left;
    let slowest = 0;
    // On the pointer, at one size, whichever display it is on.
    const reach = async (x, y, how) => {
      const started = performance.now();
      for (;;) {
        const now = await look();
        if (now.visible && now.left === x - tip && now.top === y - tip && now.width === first.width && now.height === first.height) {
          assert.equal(now.affinity, 0x11, "the pointer window shows in screen captures");
          assert.ok(!now.inTheWay, "the pointer window takes clicks or focus");
          slowest = Math.max(slowest, performance.now() - started);
          return;
        }
        assert.ok(performance.now() - started < 500, `${how} to ${x},${y}: the pointer window is at ${now.left + tip},${now.top + tip}, visible ${now.visible}`);
        await sleep(2);
      }
    };
    for (const [x, y, width, height] of displays) {
      await send(`move ${x + (width >> 1)} ${y + (height >> 1)}`);
      await reach(x + (width >> 1), y + (height >> 1), "Claude's move");
      for (let step = 0; step <= 15; step += 1) {
        const at = [x + Math.round((width - 1) * step / 15), y + Math.round((height - 1) * step / 15)];
        await send(`user ${at.join(" ")}`);
        await reach(...at, "the user's move");
      }
    }
    // A turn's end hides it for good; the next input brings it back, following again.
    await send("hide");
    await sleep(100);
    await send(`user ${firstX + 200} ${firstY + 200}`);
    await sleep(100);
    assert.equal((await look()).visible, false, "a mouse move brought the hidden pointer back");
    for (const input of ["mouse 4 0", "key 65 2"]) {
      await send("hide");
      await send(input);
      await reach(firstX + 200, firstY + 200, input);
    }
    await send(`user ${firstX + 300} ${firstY + 260}`);
    await reach(firstX + 300, firstY + 260, "the user's move after an input");
    const before = await look();
    await sleep(3000);
    const cpu = (await look()).cpu - before.cpu;
    return `${displays.length} displays, slowest follow ${Math.round(slowest)} ms, ${cpu} ms CPU in 3 s at rest`;
  } finally {
    helper.stop();
  }
}

async function hidesWhenIdle() {
  const helper = startHelper(1000);
  try {
    const [x, y] = (await helper.send("displays")).split(";")[0].split(",").map(Number);
    await helper.send(`move ${x + 400} ${y + 400}`);
    await sleep(300);
    assert.equal((await helper.look()).visible, true);
    // The user's own moves do not count as Claude still working.
    for (let step = 0; step < 14; step += 1) {
      await helper.send(`user ${x + 400 + step} ${y + 400}`);
      await sleep(100);
    }
    assert.equal((await helper.look()).visible, false, "the pointer outlived the idle limit");
  } finally {
    helper.stop();
  }
}

const [report] = await Promise.all([follows(), hidesWhenIdle()]);
console.log(`ok: ${report}`);
