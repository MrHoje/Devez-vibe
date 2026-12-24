// Live Windows regression check after cargo build. Uses only a temporary profile.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { existsSync } from "node:fs";
import { mkdir, mkdtemp, readdir, readFile, realpath, rm, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { createInterface } from "node:readline";
import { fileURLToPath, pathToFileURL } from "node:url";
import { setTimeout as delay } from "node:timers/promises";

const exe = fileURLToPath(new URL("../target/debug/dvz.exe", import.meta.url));
const temp = await realpath(tmpdir());
const root = await mkdtemp(join(temp, "dvz-tab-test-"));
const scratch = join(root, "temp");
await mkdir(scratch);
const clients = new Set();

async function connect(folder) {
  const child = spawn(exe, ["chrome-mcp"], {
    cwd: root, windowsHide: true, stdio: ["pipe", "pipe", "inherit"],
    env: { ...process.env, LOCALAPPDATA: root, APPDATA: root, TEMP: scratch, TMP: scratch,
      npm_config_cache: join(process.env.LOCALAPPDATA, "npm-cache") },
  });
  const exited = once(child, "exit");
  const stop = async () => {
    child.stdin.end();
    await exited;
    clients.delete(stop);
  };
  clients.add(stop);
  const pending = new Map();
  let id = 0;
  const send = (message) => child.stdin.write(JSON.stringify({ jsonrpc: "2.0", ...message }) + "\n");
  createInterface({ input: child.stdout }).on("line", (line) => {
    const reply = JSON.parse(line);
    if (reply.method === "roots/list") send({ id: reply.id, result: { roots: [{ uri: pathToFileURL(folder).href }] } });
    else if (!reply.method) pending.get(reply.id)?.(reply);
  }).on("close", () => {
    for (const settle of pending.values()) settle({ error: { message: "크롬 중계가 응답 전에 종료됐습니다." } });
  });
  async function rpc(method, params) {
    const own = ++id;
    const reply = await new Promise((settle) => {
      pending.set(own, settle);
      send({ id: own, method, params });
    });
    pending.delete(own);
    assert(!reply.error, reply.error?.message);
    return reply.result;
  }
  await rpc("initialize", { protocolVersion: "2025-06-18", capabilities: folder ? { roots: {} } : {}, clientInfo: { name: "test", version: "1" } });
  send({ method: "notifications/initialized" });
  const tools = await rpc("tools/list", {});
  assert.match(tools.tools.find((tool) => tool.name === "close_page").description, /including the last tab/);
  assert.deepEqual(Object.keys(tools.tools.find((tool) => tool.name === "new_page").inputSchema.properties).sort(), ["background", "timeout", "url"]);
  const call = async (name, args = {}, expectError = false) => {
    const result = await rpc("tools/call", { name, arguments: args });
    const text = result.content.map((item) => item.text).join("\n");
    assert.equal(Boolean(result.isError), expectError, text);
    return text;
  };
  return { stop, call };
}

// Asks the shared Chrome itself for the state of its window, after setting it if one is given.
async function windowState(state) {
  const [port, path] = (await readFile(join(root, "DevezVibe", "chrome-profile", "DevToolsActivePort"), "utf8")).trim().split(/\s+/);
  const socket = new WebSocket("ws://127.0.0.1:" + port + path);
  await once(socket, "open");
  let id = 0;
  const send = async (method, params) => {
    socket.send(JSON.stringify({ id: ++id, method, params }));
    for (;;) {
      const reply = JSON.parse((await once(socket, "message"))[0].data);
      if (reply.id === id) return reply.result;
    }
  };
  const { targetInfos } = await send("Target.getTargets");
  const { windowId } = await send("Browser.getWindowForTarget", { targetId: targetInfos.find((target) => target.type === "page").targetId });
  if (state) await send("Browser.setWindowBounds", { windowId, bounds: { windowState: state } });
  const { bounds } = await send("Browser.getWindowBounds", { windowId });
  socket.close();
  return bounds.windowState;
}

const inTime = (work) => Promise.race([work,
  delay(20_000, undefined, { ref: false }).then(() => { throw new Error("화면 캡처가 멈췄습니다."); })]);

function selected(text) {
  const id = Number(/^(\d+):.*\[selected\]/m.exec(text)?.[1]);
  assert(Number.isSafeInteger(id), text);
  return id;
}

// Screenshots of a short page rarely hung.
const long = ("<p>" + "확인할 문장입니다. ".repeat(12) + "</p>").repeat(60);
const server = createServer((req, res) => {
  if (req.url === "/broken") return req.socket.destroy();
  res.setHeader("Content-Type", "text/html; charset=utf-8");
  res.end('<title>' + req.url + '</title><button onclick="window.onbeforeunload=e=>{e.preventDefault();e.returnValue=true};this.textContent=\'Unsaved\'">Edit</button><button onclick="window.onbeforeunload=null">Save</button>' + long);
});
try {
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  const base = "http://127.0.0.1:" + server.address().port;

  // A local file loads headless and its tab works like any other, while Chrome's shared
  // window is never started: not by the file, a wrong path or a call on the tab.
  const work = join(root, "작업 폴더");
  await mkdir(work);
  await writeFile(join(work, "초안.html"), '<title>draft</title><button onclick="this.textContent=\'Pressed\'">Press</button>');
  const draftUrl = pathToFileURL(join(work, "초안.html")).href;
  const writer = await connect(work);
  await writer.call("new_page", { url: pathToFileURL(join(work, "missing.html")).href }, true);
  const opened = await writer.call("new_page", { url: draftUrl.replace("file:", "FILE:") });
  assert.match(opened, /headless Chrome the user can't see/);
  const draft = selected(opened);
  const button = (await writer.call("take_snapshot", { pageId: draft })).match(/uid=(\S+) button "Press"/)?.[1];
  await writer.call("click", { pageId: draft, uid: button });
  assert.match(await writer.call("take_snapshot", { pageId: draft }), /button "Pressed"/);
  // The folder the client allows holds for the headless Chrome too, and nothing beyond it.
  await writer.call("take_screenshot", { pageId: draft, filePath: join(work, "draft.png") });
  assert(existsSync(join(work, "draft.png")));
  assert.match(await writer.call("take_screenshot", { pageId: draft, filePath: join(root, "outside.png") }, true), /Access denied/);
  assert.match(await writer.call("take_snapshot", { pageId: 1 }, true), /expired pageId/);
  // Several files at once, here by their bare path: those behind another tab never
  // returned a full-page screenshot.
  await writeFile(join(work, "긴 문서.html"), "<title>long</title>" + long);
  const several = [];
  while (several.length < 3) {
    const text = await writer.call("new_page", { url: join(work, "긴 문서.html"), background: true });
    assert.match(text, /headless Chrome the user can't see/);
    several.push(selected(text));
  }
  await inTime(Promise.all(several.map(async (pageId) => {
    for (const viewport of ["1280x900x1", "390x844x1,mobile,touch"]) {
      await writer.call("emulate", { pageId, viewport });
      await writer.call("take_screenshot", { pageId, fullPage: true });
    }
  })));
  assert(!existsSync(join(root, "DevezVibe", "chrome-profile", "DevToolsActivePort")), "로컬 문서가 공유 창을 켰습니다.");
  assert((await readdir(scratch)).some((name) => name.startsWith("puppeteer_dev_chrome_profile-")));

  // Only background: false shows the user a file. Other tabs of the shared window take
  // none, and only this session lists its draft.
  const shown = selected(await writer.call("new_page", { url: draftUrl, background: false }));
  assert(shown >= 2 ** 32 && draft < 2 ** 32);
  for (const url of [draftUrl, join(work, "초안.html")]) {
    assert.match(await writer.call("navigate_page", { pageId: shown, url }, true), /Call new_page/);
  }
  const both = await writer.call("list_pages");
  assert(both.includes(shown + ":") && both.includes(draft + ":"), both);
  const reader = await connect();
  const others = await reader.call("list_pages");
  assert(others.includes("draft") && !others.includes(draft + ":") && !others.includes("headless"), others);
  await reader.stop();
  await writer.call("close_page", { pageId: shown });
  await writer.stop();
  assert.deepEqual((await readdir(scratch)).filter((name) => name.startsWith("puppeteer_dev_chrome_profile-")), []);

  const a = await connect();
  const b = await connect();
  await a.call("new_page", { url: base + "/broken" }, true);
  // An isolated context would open a second window, so it is refused and leaves no tab.
  assert.match(await a.call("new_page", { url: base + "/isolated", isolatedContext: "x" }, true), /isolatedContext is not available/);
  assert.doesNotMatch(await a.call("list_pages"), /^\d+:/m);
  const first = selected(await a.call("new_page", { url: base + "/first" }));
  const old = selected(await b.call("new_page", { url: base + "/second" }));
  // Neither did a tab of the shared window while it was minimized, nor a plain one after
  // the tab had moved on. Both sessions get theirs now, and the window stays down.
  assert.equal(await windowState("minimized"), "minimized");
  await inTime(Promise.all([[a, first, "/first?again"], [b, old, "/second?again"]].map(async ([session, pageId, path]) => {
    await session.call("navigate_page", { pageId, url: base + path });
    await session.call("evaluate_script", { pageId, function: "() => scrollTo(0, 900)" });
    await delay(700);
    await session.call("take_screenshot", { pageId });
    await session.call("take_screenshot", { pageId, fullPage: true });
    const uid = (await session.call("take_snapshot", { pageId })).match(/uid=(\S+) button "Save"/)?.[1];
    await session.call("take_screenshot", { pageId, uid });
  })));
  assert.equal(await windowState(), "minimized");
  await windowState("normal");
  await a.call("close_page", { pageId: first });
  await b.stop();
  const resumed = await connect();
  const current = selected(await resumed.call("list_pages"));
  assert.notEqual(old, current);
  const last = selected(await a.call("new_page", { url: base + "/last" }));
  assert.match(await resumed.call("take_snapshot", { pageId: old }, true), /expired pageId/);
  assert.match(await resumed.call("take_snapshot", { pageId: current }), /\/second/);
  await resumed.call("close_page", { pageId: current });
  const click = async (label) => {
    const snapshot = await a.call("take_snapshot", { pageId: last });
    const uid = snapshot.split("\n").find(line => line.includes('button "' + label + '"'))?.match(/uid=([^ ]+)/)?.[1];
    assert(uid, snapshot);
    await a.call("click", { uid, pageId: last });
  };
  await click("Edit");
  assert.match(await a.call("close_page", { pageId: last }, true), /still open/);
  assert.match(await a.call("close_page", { pageId: last }, true), /open dialog/);
  await a.call("handle_dialog", { pageId: last, action: "dismiss" });
  assert.match(await a.call("take_snapshot", { pageId: last }), /Unsaved/);
  await click("Save");
  await a.call("close_page", { pageId: last });
  assert.doesNotMatch(await a.call("list_pages"), /^\d+:/m);
  console.log("로컬 문서의 헤드리스 열기, 최소화된 창의 캡처, 탭 재연결, 접속 실패 정리, 별도 창 차단, 미저장 확인과 마지막 탭 닫기 검증을 통과했습니다.");
} finally {
  server.close();
  await Promise.all([...clients].map(stop => stop()));
  await delay(500);
  // A folder still in use must not replace the failure that left it so.
  if (dirname(root) === temp && await realpath(root) === root) await rm(root, { recursive: true, maxRetries: 3 }).catch((error) => console.error(error.message));
}
