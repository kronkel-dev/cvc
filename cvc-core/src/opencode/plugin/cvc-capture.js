// CVC capture for OpenCode. Written by `cvc harness install opencode`;
// removed by `cvc harness uninstall opencode`. Do not edit: cvc recognises
// this file only while it is exactly what it wrote.
//
// It observes and never steers. It starts `cvc ingest opencode --hook` when a
// session goes idle and after a shell command that ran `git commit`, without
// waiting for it, and it gives OpenCode 1.x's shell commands the session's id
// (OPENCODE_SESSION_ID, which OpenCode 2.x sets itself), so that CVC's
// post-commit hook can tell a commit came from an OpenCode session. It reads
// no session data: cvc reads OpenCode's database, read-only. Every handler
// returns nothing, never throws and never changes a tool's input or output.
//
// One file serves both plugin APIs: OpenCode 1.x calls `server`, 2.x calls
// `setup`.
import { spawn } from "node:child_process";

const CVC = __CVC_BINARY__;
const IDLE_DEBOUNCE_MS = 1500;
const SESSION_ID = /^ses_[A-Za-z0-9]{1,200}$/;
const COMMIT = /\bgit\b[^\n]*\bcommit\b/;

const idle = new Map();

function ingest(event, sessionID, directory) {
  if (typeof sessionID !== "string" || !SESSION_ID.test(sessionID)) return;
  const payload = { session_id: sessionID, hook_event_name: event };
  if (typeof directory === "string" && directory.length > 0) payload.cwd = directory;
  try {
    const child = spawn(CVC, ["ingest", "opencode", "--hook"], {
      detached: true,
      stdio: ["pipe", "ignore", "ignore"],
      windowsHide: true,
    });
    child.on("error", () => {});
    child.stdin.on("error", () => {});
    child.stdin.end(JSON.stringify(payload));
    child.unref();
  } catch {
    // cvc is not where it was installed: nothing to do.
  }
}

function idleSoon(sessionID, directory) {
  if (typeof sessionID !== "string") return;
  clearTimeout(idle.get(sessionID));
  const timer = setTimeout(() => {
    idle.delete(sessionID);
    ingest("idle", sessionID, directory);
  }, IDLE_DEBOUNCE_MS);
  timer.unref?.();
  idle.set(sessionID, timer);
}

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
