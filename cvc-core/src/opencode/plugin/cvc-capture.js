// CVC capture for OpenCode. Written by `cvc harness install opencode`;
// removed by `cvc harness uninstall opencode`. Do not edit: cvc recognises
// this file only while it is exactly what it wrote.
//
// It observes and never steers. It starts `cvc ingest opencode --hook` when a
// session goes idle and after a shell command that ran `git commit`, without
// waiting for it (with only the environment variables cvc needs), and it adds
// one variable to OpenCode 1.x's shell commands, the session's id
// (OPENCODE_SESSION_ID, which OpenCode 2.x sets itself), so that CVC's
// post-commit hook can tell a commit came from an OpenCode session. It reads
// no session data: cvc reads OpenCode's database, read-only. Every handler
// returns nothing, never throws and never changes a tool's input or output.
//
// One file serves both plugin APIs: OpenCode 1.x calls `server`, 2.x calls
// `setup`.
import { spawn } from "node:child_process";
import { closeSync, mkdtempSync, openSync, rmdirSync, unlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const CVC = __CVC_BINARY__;
const IDLE_DEBOUNCE_MS = 1500;
const SESSION_ID = /^ses_[A-Za-z0-9]{1,200}$/;
const COMMIT = /\bgit\b[^\n]*\bcommit\b/;

// What cvc is started with of OpenCode's environment: who the person is (the
// capture acknowledgement is recorded for them: USERNAME on Windows), where
// their home, OpenCode's data and Git's configuration are, and what the
// system needs to start a program. Never provider keys, tokens or
// OpenCode's server password.
const PASSED_ENV = [
  "HOME",
  "USERPROFILE",
  "USERNAME",
  "PROGRAMDATA",
  "HOMEDRIVE",
  "HOMEPATH",
  "XDG_DATA_HOME",
  "XDG_CONFIG_HOME",
  "OPENCODE_DB",
  "PATH",
  "Path",
  "PATHEXT",
  "SystemRoot",
  "SYSTEMROOT",
  "windir",
  "TMPDIR",
  "TEMP",
  "TMP",
  "LANG",
  "LC_ALL",
];

function environment() {
  const env = {};
  for (const name of PASSED_ENV) {
    const value = process.env[name];
    if (typeof value === "string") env[name] = value;
  }
  return env;
}

// Pending idle ingests, by session: the timer and the directory.
const idle = new Map();

function payloadOf(event, sessionID, directory) {
  if (typeof sessionID !== "string" || !SESSION_ID.test(sessionID)) return undefined;
  const payload = { session_id: sessionID, hook_event_name: event };
  if (typeof directory === "string" && directory.length > 0) payload.cwd = directory;
  return JSON.stringify(payload);
}

function ingest(event, sessionID, directory) {
  const payload = payloadOf(event, sessionID, directory);
  if (payload === undefined) return;
  try {
    const child = spawn(CVC, ["ingest", "opencode", "--hook"], {
      detached: true,
      stdio: ["pipe", "ignore", "ignore"],
      windowsHide: true,
      env: environment(),
    });
    child.on("error", () => {});
    child.stdin.on("error", () => {});
    child.stdin.end(payload);
    child.unref();
  } catch {
    // cvc is not where it was installed: nothing to do.
  }
}

// At exit the process cannot wait for a pipe to drain, so the payload goes
// to cvc through a file it reads as its standard input, in a directory of
// its own that only this user can enter; both are removed once cvc holds the
// file open.
function ingestAtExit(event, sessionID, directory) {
  const payload = payloadOf(event, sessionID, directory);
  if (payload === undefined) return;
  let dir;
  let file;
  let fd;
  try {
    dir = mkdtempSync(join(tmpdir(), "cvc-opencode-exit-"));
    file = join(dir, "payload.json");
    writeFileSync(file, payload, { mode: 0o600, flag: "wx" });
    fd = openSync(file, "r");
    const child = spawn(CVC, ["ingest", "opencode", "--hook"], {
      detached: true,
      stdio: [fd, "ignore", "ignore"],
      windowsHide: true,
      env: environment(),
    });
    child.on("error", () => {});
    child.unref();
  } catch {
    // Nothing to do.
  } finally {
    if (fd !== undefined) {
      try {
        closeSync(fd);
      } catch {}
    }
    if (file !== undefined) {
      try {
        unlinkSync(file);
      } catch {}
    }
    if (dir !== undefined) {
      try {
        rmdirSync(dir);
      } catch {}
    }
  }
}

function idleSoon(sessionID, directory) {
  if (typeof sessionID !== "string") return;
  clearTimeout(idle.get(sessionID)?.timer);
  const timer = setTimeout(() => {
    idle.delete(sessionID);
    ingest("idle", sessionID, directory);
  }, IDLE_DEBOUNCE_MS);
  // The timer keeps no process alive; one that exits first starts what was
  // pending as it exits (`opencode run` exits right after its session goes
  // idle).
  timer.unref?.();
  idle.set(sessionID, { timer, directory });
}

process.once?.("exit", () => {
  for (const [sessionID, pending] of idle) {
    clearTimeout(pending.timer);
    ingestAtExit("idle", sessionID, pending.directory);
  }
  idle.clear();
});

function commits(tool, args) {
  return tool === "bash" && typeof args?.command === "string" && COMMIT.test(args.command);
}

// OpenCode 1.x.
async function server({ directory }) {
  return {
    event: async ({ event }) => {
      try {
        if (event?.type === "session.idle") idleSoon(event.properties?.sessionID, directory);
      } catch {}
    },
    "tool.execute.after": async (input) => {
      try {
        if (commits(input?.tool, input?.args)) ingest("commit", input.sessionID, directory);
      } catch {}
    },
    "shell.env": async (input, output) => {
      try {
        const id = input?.sessionID;
        if (typeof id === "string" && SESSION_ID.test(id) && output?.env && !output.env.OPENCODE_SESSION_ID) {
          output.env.OPENCODE_SESSION_ID = id;
        }
      } catch {}
    },
  };
}

// OpenCode 2.x.
const TURN_ENDED = [
  "session.execution.succeeded",
  "session.execution.failed",
  "session.execution.interrupted",
];

async function setup(context) {
  const directory = context?.location?.directory;
  const controller = new AbortController();
  const listen = async () => {
    try {
      const events = context.event.subscribe({ types: TURN_ENDED, signal: controller.signal });
      for await (const event of events) {
        if (!TURN_ENDED.includes(event?.type)) continue;
        idleSoon(event.data?.sessionID ?? event.properties?.sessionID, directory);
      }
    } catch {}
  };
  void listen();
  try {
    await context.tool.hook("execute.after", (input) => {
      try {
        if (commits(input?.tool, input?.input)) ingest("commit", input.sessionID, directory);
      } catch {}
    });
  } catch {}
  return () => controller.abort();
}

export default { id: "cvc-capture", server, setup };
