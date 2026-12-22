// Live Windows regression check after cargo build. Uses only a temporary profile.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { mkdtemp, realpath, rm } from "node:fs/promises";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { createInterface } from "node:readline";
import { fileURLToPath } from "node:url";
import { setTimeout as delay } from "node:timers/promises";

const exe = fileURLToPath(new URL("../target/debug/dvz.exe", import.meta.url));
const temp = await realpath(tmpdir());
const root = await mkdtemp(join(temp, "dvz-tab-test-"));
const clients = new Set();

async function connect() {
  const child = spawn(exe, ["chrome-mcp"], {
    cwd: root, windowsHide: true, stdio: ["pipe", "pipe", "inherit"],
    env: { ...process.env, LOCALAPPDATA: root, APPDATA: root,
      npm_config_cache: join(process.env.LOCALAPPDATA, "npm-cache") },
  });
  const exited = once(child, "exit");
  const stop = async () => {
    child.stdin.end();
    await exited;
    clients.delete(stop);
  };
  clients.add(stop);
  const lines = createInterface({ input: child.stdout })[Symbol.asyncIterator]();
  let id = 0;
  const send = (message) => child.stdin.write(JSON.stringify({ jsonrpc: "2.0", ...message }) + "\n");
  async function rpc(method, params) {
    send({ id: ++id, method, params });
    for (;;) {
      const line = await lines.next();
      assert(!line.done, "크롬 중계가 응답 전에 종료됐습니다.");
      const reply = JSON.parse(line.value);
      if (reply.id !== id) continue;
      assert(!reply.error, reply.error?.message);
      return reply.result;
    }
  }
  await rpc("initialize", { protocolVersion: "2025-06-18", capabilities: {}, clientInfo: { name: "test", version: "1" } });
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

function selected(text) {
  const id = Number(/^(\d+):.*\[selected\]/m.exec(text)?.[1]);
  assert(Number.isSafeInteger(id), text);
  return id;
}

const server = createServer((req, res) => {
  if (req.url === "/broken") return req.socket.destroy();
  res.setHeader("Content-Type", "text/html");
  res.end('<title>' + req.url + '</title><button onclick="window.onbeforeunload=e=>{e.preventDefault();e.returnValue=true};this.textContent=\'Unsaved\'">Edit</button><button onclick="window.onbeforeunload=null">Save</button>');
});
try {
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  const base = "http://127.0.0.1:" + server.address().port;
  const a = await connect();
  const b = await connect();
  await a.call("new_page", { url: base + "/broken" }, true);
  // An isolated context would open a second window, so it is refused and leaves no tab.
  assert.match(await a.call("new_page", { url: base + "/isolated", isolatedContext: "x" }, true), /isolatedContext is not available/);
  assert.doesNotMatch(await a.call("list_pages"), /^\d+:/m);
  const first = selected(await a.call("new_page", { url: base + "/first" }));
  const old = selected(await b.call("new_page", { url: base + "/second" }));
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
  console.log("탭 재연결, 접속 실패 정리, 별도 창 차단, 미저장 확인과 마지막 탭 닫기 검증을 통과했습니다.");
} finally {
  server.close();
  await Promise.all([...clients].map(stop => stop()));
  await delay(500);
  if (dirname(root) === temp && await realpath(root) === root) await rm(root, { recursive: true, maxRetries: 3 });
}
