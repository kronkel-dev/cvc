// Tests of the OpenCode capture plugin (cvc-capture.js), against stand-ins
// for OpenCode 1.x's and 2.x's plugin APIs as OpenCode's source defines them
// (1.x packages/plugin/src/index.ts `Hooks`; 2.x packages/plugin/src/promise
// `Plugin.define({ id, setup })`). The cvc binary is a stand-in script that
// records the payload it was started with. Run: node --test cvc-core/src/opencode/plugin/cvc-capture.test.mjs
import { after, test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync, chmodSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import { execFileSync } from "node:child_process";

const here = new URL(".", import.meta.url);
const template = readFileSync(new URL("cvc-capture.js", here), "utf8");
const DEBOUNCE_MS = 1500;
const SESSION = "ses_0000000000000000000000000a";
const made = [];
after(() => {
  for (const dir of made) rmSync(dir, { recursive: true, force: true });
});

/** The plugin as cvc installs it, its binary a script writing each payload to `out`. */
async function load(binary) {
  const dir = mkdtempSync(join(tmpdir(), "cvc-opencode-plugin-"));
  made.push(dir);
  const out = join(dir, "out");
  const fake = binary ?? join(dir, "cvc");
  if (!binary) {
    writeFileSync(
      fake,
      `#!/bin/sh\n[ "$*" = "ingest opencode --hook" ] || exit 1\nenv > "${dir}/env.$$"\ncat > "${out}.$$.part" && mv "${out}.$$.part" "${out}.$$"\n`,
    );
    chmodSync(fake, 0o755);
  }
  const file = join(dir, "cvc-capture.js");
  writeFileSync(file, template.replace("__CVC_BINARY__", JSON.stringify(fake)));
  const plugin = (await import(pathToFileURL(file).href)).default;
  return { plugin, payloads: () => readPayloads(dir), dir, file };
}

function readPayloads(dir) {
  return readdirSync(dir)
    .filter((name) => name.startsWith("out.") && !name.endsWith(".part"))
    .map((name) => JSON.parse(readFileSync(join(dir, name), "utf8")));
}

const wait = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

async function settled(payloads, count) {
  for (let tries = 0; tries < 100; tries++) {
    if (payloads().length >= count) break;
    await wait(20);
  }
  await wait(100);
  return payloads();
}

test("one file serves both plugin APIs", async () => {
  const { plugin } = await load();
  // 1.x: a default export with `server` (and no `tui`).
  assert.equal(typeof plugin.server, "function");
  assert.equal(plugin.tui, undefined);
  // 2.x: a default export with an `id` and `setup`.
  assert.equal(typeof plugin.id, "string");
  assert.equal(typeof plugin.setup, "function");
});

test("1.x: a session going idle starts one ingest, after the bursts settle", async () => {
  const { plugin, payloads } = await load();
  const hooks = await plugin.server({ directory: "/work/repo" });
  for (let i = 0; i < 3; i++) {
    assert.equal(await hooks.event({ event: { type: "session.idle", properties: { sessionID: SESSION } } }), undefined);
  }
  await hooks.event({ event: { type: "message.updated", properties: { sessionID: SESSION } } });
  assert.deepEqual(payloads(), []);
  await wait(DEBOUNCE_MS);
  assert.deepEqual(await settled(payloads, 1), [
    { session_id: SESSION, hook_event_name: "idle", cwd: "/work/repo" },
  ]);
});

test("1.x: a shell command that commits starts an ingest at once; others do not", async () => {
  const { plugin, payloads } = await load();
  const hooks = await plugin.server({ directory: "/work/repo" });
  const output = { title: "t", output: "o", metadata: {} };
  const before = JSON.stringify(output);
  for (const [tool, command] of [
    ["bash", "git status"],
    ["read", "git commit -m x"],
    ["bash", "echo commit"],
  ]) {
    await hooks["tool.execute.after"]({ tool, sessionID: SESSION, callID: "c", args: { command } }, output);
  }
  assert.equal(
    await hooks["tool.execute.after"](
      { tool: "bash", sessionID: SESSION, callID: "c", args: { command: "git add . && git commit -qm 'x'" } },
      output,
    ),
    undefined,
  );
  assert.equal(JSON.stringify(output), before, "a tool's result is never changed");
  assert.deepEqual(await settled(payloads, 1), [
    { session_id: SESSION, hook_event_name: "commit", cwd: "/work/repo" },
  ]);
});

test("1.x: the agent's shell gets the session id, and nothing else changes", async () => {
  const { plugin } = await load();
  const hooks = await plugin.server({ directory: "/work/repo" });
  const output = { env: {} };
  await hooks["shell.env"]({ cwd: "/work/repo", sessionID: SESSION }, output);
  assert.deepEqual(output.env, { OPENCODE_SESSION_ID: SESSION });
  const set = { env: { OPENCODE_SESSION_ID: "ses_other" } };
  await hooks["shell.env"]({ cwd: "/work/repo", sessionID: SESSION }, set);
  assert.deepEqual(set.env, { OPENCODE_SESSION_ID: "ses_other" });
  for (const sessionID of [undefined, "not-a-session", "ses_x; rm -rf /"]) {
    const none = { env: {} };
    await hooks["shell.env"]({ cwd: "/work/repo", sessionID }, none);
    assert.deepEqual(none.env, {});
  }
});

test("2.x: a turn's end and a commit start ingests; cleanup stops listening", async () => {
  const { plugin, payloads } = await load();
  let afterHook;
  let signal;
  const events = [
    { type: "session.text.delta", data: { sessionID: SESSION } },
    { type: "session.execution.succeeded", data: { sessionID: SESSION } },
  ];
  const context = {
    location: { directory: "/work/repo" },
    event: {
      subscribe(options) {
        signal = options.signal;
        assert.ok(options.types.includes("session.execution.succeeded"));
        return (async function* () {
          for (const event of events) yield event;
          await new Promise((resolve) => signal.addEventListener("abort", resolve));
        })();
      },
    },
    tool: {
      hook: async (name, callback) => {
        assert.equal(name, "execute.after");
        afterHook = callback;
        return { dispose: async () => {} };
      },
    },
  };
  const cleanup = await plugin.setup(context);
  assert.equal(typeof cleanup, "function");
  afterHook({ tool: "bash", sessionID: SESSION, input: { command: "git commit -m x" }, status: "completed", result: {} });
  afterHook({ tool: "bash", sessionID: SESSION, input: { command: "ls" }, status: "completed", result: {} });
  await wait(DEBOUNCE_MS + 100);
  const seen = (await settled(payloads, 2)).map((payload) => payload.hook_event_name).sort();
  assert.deepEqual(seen, ["commit", "idle"]);
  cleanup();
  assert.equal(signal.aborted, true);
});

test("a cvc that is not there, or a payload that is not OpenCode's, never throws", async () => {
  const { plugin, payloads } = await load(join(tmpdir(), "cvc-missing", "cvc"));
  const hooks = await plugin.server({ directory: "/work/repo" });
  await hooks["tool.execute.after"]({ tool: "bash", sessionID: SESSION, args: { command: "git commit" } }, {});
  await hooks.event({ event: null });
  await hooks.event({});
  await hooks["tool.execute.after"](null, null);
  await hooks["shell.env"](null, null);
  const cleanup = await plugin.setup({});
  cleanup();
  await wait(100);
  assert.deepEqual(payloads(), []);
});

for (const ending of ["returns", "calls process.exit"]) {
  test(`an OpenCode that exits right after a session goes idle (${ending}) starts exactly one ingest`, async () => {
    const { payloads, dir, file } = await load();
    const script = join(dir, "opencode-run.mjs");
    writeFileSync(
      script,
      `const { default: plugin } = await import(${JSON.stringify(pathToFileURL(file).href)});
const hooks = await plugin.server({ directory: "/work/repo" });
await hooks.event({ event: { type: "session.idle", properties: { sessionID: ${JSON.stringify(SESSION)} } } });
if (process.argv[2] === "exit") process.exit(0);
`,
    );
    execFileSync(process.execPath, [script, ending === "returns" ? "return" : "exit"]);
    assert.deepEqual(await settled(payloads, 1), [
      { session_id: SESSION, hook_event_name: "idle", cwd: "/work/repo" },
    ]);
    assert.deepEqual(
      readdirSync(tmpdir()).filter((name) => name.startsWith("cvc-opencode-exit-")),
      [],
      "the private directory and its payload file are removed",
    );
  });
}

test("cvc is started with only the environment it needs", async () => {
  const { plugin, payloads, dir } = await load();
  const secret = ["fixture", "provider", "value"].join("-");
  process.env.OPENAI_API_KEY = secret;
  process.env.OPENCODE_SERVER_PASSWORD = secret;
  process.env.XDG_DATA_HOME = "/data";
  const username = process.env.USERNAME;
  process.env.USERNAME = "someone";
  try {
    const hooks = await plugin.server({ directory: "/work/repo" });
    await hooks["tool.execute.after"]({ tool: "bash", sessionID: SESSION, args: { command: "git commit" } }, {});
    await settled(payloads, 1);
    const [envFile] = readdirSync(dir).filter((name) => name.startsWith("env."));
    const env = readFileSync(join(dir, envFile), "utf8");
    assert.ok(!env.includes(secret), "no provider key or server password");
    assert.ok(!env.includes("OPENAI_API_KEY"));
    assert.ok(env.includes("XDG_DATA_HOME=/data"));
    assert.ok(env.includes(`HOME=${process.env.HOME}`));
    // Consent is recorded for the user: USERNAME names them on Windows.
    assert.ok(env.includes("USERNAME=someone"), "USERNAME is passed");
  } finally {
    delete process.env.OPENAI_API_KEY;
    delete process.env.OPENCODE_SERVER_PASSWORD;
    delete process.env.XDG_DATA_HOME;
    if (username === undefined) delete process.env.USERNAME;
    else process.env.USERNAME = username;
  }
});

test("the exit path writes its payload only inside a private directory", async () => {
  const { dir, file } = await load();
  const traced = join(dir, "trace.mjs");
  // Records every directory the plugin creates and every file it writes.
  writeFileSync(
    traced,
    `import fs from "node:fs";
import { syncBuiltinESMExports } from "node:module";
const made = [];
const mkdtemp = fs.mkdtempSync;
fs.mkdtempSync = (prefix, options) => { const dir = mkdtemp(prefix, options); made.push(["dir", dir, fs.statSync(dir).mode & 0o777]); return dir; };
const write = fs.writeFileSync;
fs.writeFileSync = (path, data, options) => { made.push(["file", String(path)]); return write(path, data, options); };
syncBuiltinESMExports();
const { default: plugin } = await import(${JSON.stringify(pathToFileURL(file).href)});
const hooks = await plugin.server({ directory: "/work/repo" });
await hooks.event({ event: { type: "session.idle", properties: { sessionID: ${JSON.stringify(SESSION)} } } });
process.on("exit", () => { process.stdout.write(JSON.stringify(made)); });
`,
  );
  const made = JSON.parse(execFileSync(process.execPath, [traced]).toString());
  const dirs = made.filter(([kind]) => kind === "dir");
  const files = made.filter(([kind]) => kind === "file");
  assert.equal(dirs.length, 1, JSON.stringify(made));
  if (process.platform !== "win32") assert.equal(dirs[0][2], 0o700);
  assert.equal(files.length, 1, JSON.stringify(made));
  assert.ok(files[0][1].startsWith(dirs[0][1]), JSON.stringify(made));
});
