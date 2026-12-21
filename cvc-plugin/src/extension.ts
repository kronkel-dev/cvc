import * as vscode from "vscode";
import * as path from "path";
import { VoluteLanguageClient } from "./lsp/client";
import { ChatSessionWatcher } from "./watcher/chatSessionWatcher";
import { TimelineTreeProvider } from "./timeline/provider";
import { ThoughtDetailPanel } from "./webview/thoughtDetailPanel";
import { PrivacyStatus } from "./lsp/protocol";
import { isSafeInteractionId, PassiveWatcherGate } from "./privacy";
import {
  detectDependencies,
  promptForMissingDependencies,
} from "./setup/dependencyManager";
import { getActiveWorkspaceRoot } from "./setup/workspaceRoot";
import { getTrustedGitPath } from "./setup/gitPath";
import { BindingToken } from "./setup/bindingToken";
import { resolveShareFlow } from "./setup/shareFlow";
import { PRIVACY_STEP_ID, walkthroughStepId, WELCOME_WALKTHROUGH_ID } from "./walkthrough";

let client: VoluteLanguageClient | undefined;
let chatSessionWatcher: ChatSessionWatcher | undefined;
const watcherGate = new PassiveWatcherGate<ChatSessionWatcher>();
let timelineProvider: TimelineTreeProvider | undefined;
let privacyStatus: PrivacyStatus | undefined;
let privacyStatusBar: vscode.StatusBarItem | undefined;
let repositoryActionsEnabled = false;
let boundWorkspaceRoot: vscode.WorkspaceFolder | undefined;
let bindingToken: BindingToken | undefined;
let cvcBinary: string | undefined;

async function disableRepositoryActions(outputChannel: vscode.OutputChannel): Promise<void> {
  bindingToken?.cancel();
  if (!repositoryActionsEnabled) {
    return;
  }
  repositoryActionsEnabled = false;
  watcherGate.dispose();
  chatSessionWatcher = undefined;
  privacyStatus = undefined;
  const activeClient = client;
  client = undefined;
  if (activeClient) {
    await activeClient.stop();
  }
  updatePrivacyIndicator(undefined);
  outputChannel.appendLine("CVC repository binding was removed; reload after changing workspace folders.");
}

function repositoryActionsAvailable(): boolean {
  if (repositoryActionsEnabled && bindingToken?.isActive() && vscode.workspace.isTrusted) {
    return true;
  }
  void vscode.window.showWarningMessage("CVC is inactive for this workspace. Reload with one trusted repository folder.");
  return false;
}

function updatePrivacyIndicator(status: PrivacyStatus | undefined): void {
  if (!privacyStatusBar) {
    return;
  }
  if (status?.passiveCaptureAllowed) {
    privacyStatusBar.text = "$(shield) CVC: local capture enabled";
    privacyStatusBar.tooltip = `${status.privateDefaultStatement} ${status.sharingSummary}`;
  } else {
    privacyStatusBar.text = "$(shield) CVC: capture not acknowledged";
    privacyStatusBar.tooltip = "Passive chat capture is off until you acknowledge it in the CVC CLI.";
  }
  privacyStatusBar.show();
}

async function showPrivacyNotice(extensionId: string): Promise<void> {
  const choice = await vscode.window.showInformationMessage(
    "CVC records this workspace’s VS Code chats, and Claude Code sessions started in this repository, only after you acknowledge capture.",
    { modal: true, detail: "VS Code: the extension reads the GitHub Copilot chat session files VS Code keeps for this workspace and records each chat request: your prompt, Copilot’s response, the reasoning the chat exposes and the model’s name. It records no tool executions or context items. Claude Code: the acknowledgement also covers Claude Code capture in this repository and all its worktrees, and turns on Claude Code hooks that are already installed (the cvc plugin, or cvc harness install claude-code), which record from their next event. Acknowledging installs nothing. The terminal shows what each records before you type the phrase. Data is stored in this repository’s Git common directory under cvc/index.db and is private by default. Sharing uses the hidden refs/cvc/main Git ref only after separate remote consent/share. Scrubbing helps detect secrets but cannot guarantee removal; Git sharing can be permanent." },
    "Not now",
    "Learn more",
    "Open terminal to acknowledge",
  );
  if (choice === "Learn more") {
    await vscode.commands.executeCommand("workbench.action.openWalkthrough", walkthroughStepId(extensionId, WELCOME_WALKTHROUGH_ID, PRIVACY_STEP_ID));
  } else if (choice === "Open terminal to acknowledge") {
    await vscode.commands.executeCommand("volute.acknowledgePrivacyCapture");
  }
  // "Not now" intentionally leaves passive capture disabled without recording a choice.
}

/**
 * Start the language client and the views that depend on it, unless one is
 * already running. Called at activation and again from Check Setup, so a CLI
 * installed after activation is picked up without a window reload.
 */
async function ensureLanguageClient(
  context: vscode.ExtensionContext,
  outputChannel: vscode.OutputChannel,
): Promise<boolean> {
  if (client) {
    return true;
  }
  const workspaceRoot = boundWorkspaceRoot;
  const token = bindingToken;
  if (!workspaceRoot || !token?.isActive() || !vscode.workspace.isTrusted) {
    return false;
  }
  const localClient = new VoluteLanguageClient(context, outputChannel, workspaceRoot);
  client = localClient;
  try {
    await localClient.start(() => token.isActive() && vscode.workspace.isTrusted);
    if (!token.isActive() || !vscode.workspace.isTrusted) {
      await localClient.stop();
      if (client === localClient) {client = undefined;}
      return false;
    }
    outputChannel.appendLine("Kronkel Language Server started successfully");
  } catch {
    await localClient.stop();
    if (client === localClient) {client = undefined;}
    outputChannel.appendLine("Failed to start Kronkel Language Server");
    vscode.window.showErrorMessage(
      "Kronkel CVC: Failed to start language server. See the output channel for status.",
    );
    return false;
  }

  // The Cognitive Timeline tree view is only functional with the LSP.
  timelineProvider = new TimelineTreeProvider(outputChannel, localClient);
  const treeView = vscode.window.createTreeView("volute.timeline", {
    treeDataProvider: timelineProvider,
    showCollapseAll: true,
  });
  context.subscriptions.push(treeView);
  context.subscriptions.push(
    localClient.onTimelineRefresh(() => {
      timelineProvider?.refresh();
    }),
  );
  timelineProvider.refresh();
  return true;
}

export async function activate(
  context: vscode.ExtensionContext,
): Promise<void> {
  const outputChannel = vscode.window.createOutputChannel("Kronkel CVC");
  outputChannel.appendLine("Activating Kronkel CVC extension...");
  privacyStatusBar = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Left, 100);
  privacyStatusBar.command = "volute.refreshPrivacyStatus";
  context.subscriptions.push(privacyStatusBar);
  updatePrivacyIndicator(undefined);

  if (!vscode.workspace.isTrusted) {
    outputChannel.appendLine("CVC is inactive because this workspace is not trusted.");
    context.subscriptions.push(outputChannel);
    return;
  }

  // ── Dependency Check (greenfield entrypoint) ───────────────────────────
  const workspaceRoot = getActiveWorkspaceRoot(outputChannel);
  if (!workspaceRoot) {
    context.subscriptions.push(outputChannel);
    return;
  }
  boundWorkspaceRoot = workspaceRoot;
  bindingToken = new BindingToken();
  repositoryActionsEnabled = true;
  context.subscriptions.push(vscode.workspace.onDidChangeWorkspaceFolders(() => {
    void disableRepositoryActions(outputChannel);
  }));
  const gitPath = await getTrustedGitPath();
  if (!bindingToken.isActive()) { return; }
  const status = await detectDependencies(outputChannel, workspaceRoot.uri.fsPath, gitPath);
  if (!bindingToken.isActive()) { return; }
  cvcBinary = status.cvcCli.path;
  await promptForMissingDependencies(
    context,
    status,
    outputChannel,
    workspaceRoot,
    () => bindingToken?.isActive() === true && vscode.workspace.isTrusted,
  );
  if (!bindingToken.isActive() || !vscode.workspace.isTrusted) { return; }

  if (!status.cvcCli.found || !status.cvcLsp.found) {
    const missing = [];
    if (!status.cvcCli.found) {
      missing.push("CVC CLI");
    }
    if (!status.cvcLsp.found) {
      missing.push("CVC LSP");
    }

    outputChannel.appendLine(
      `Critical dependencies missing (${missing.join(", ")}) — running in degraded mode`,
    );
  }

  // ── Initialize and start the LSP client (only if LSP binary exists) ────
  if (status.cvcLsp.found && workspaceRoot && bindingToken.isActive()) {
    await ensureLanguageClient(context, outputChannel);
    if (!bindingToken.isActive() || !vscode.workspace.isTrusted) {
      return;
    }
  }

  // Register commands
  context.subscriptions.push(
    vscode.commands.registerCommand("volute.refreshPrivacyStatus", async () => {
      if (!repositoryActionsAvailable()) {
        return;
      }
      privacyStatus = await client?.getPrivacyStatus() ?? undefined;
      if (!repositoryActionsEnabled) {
        return;
      }
      if (!privacyStatus?.passiveCaptureAllowed) {
        // A refresh is a revocation boundary. Stop and discard the existing
        // observer before showing any UI that could prompt for re-acknowledgement.
        watcherGate.reconcile(privacyStatus, () => {
          throw new Error("Watcher creation is not permitted without acknowledgement");
        });
        chatSessionWatcher = undefined;
        updatePrivacyIndicator(privacyStatus);
        await showPrivacyNotice(context.extension.id);
        return;
      }
      updatePrivacyIndicator(privacyStatus);
      // Construct and read chat-session storage only after the read-only LSP
      // status has confirmed the current acknowledgement.
      if (client) {
        const previousWatcher = chatSessionWatcher;
        chatSessionWatcher = watcherGate.reconcile(
          privacyStatus,
          () => new ChatSessionWatcher(outputChannel, client!, boundWorkspaceRoot!),
        );
        if (chatSessionWatcher && chatSessionWatcher !== previousWatcher) {
        try {
          await chatSessionWatcher.start(context);
          outputChannel.appendLine("Chat Session Watcher started after privacy acknowledgement");
        } catch {
          outputChannel.appendLine("Failed to start Chat Session Watcher");
          watcherGate.dispose();
          chatSessionWatcher = undefined;
        }
        }
      }
    }),

    vscode.commands.registerCommand("volute.acknowledgePrivacyCapture", async () => {
      if (!repositoryActionsAvailable() || !boundWorkspaceRoot) {
        return;
      }
      if (runCvcTask("Acknowledge Privacy", ["privacy", "acknowledge-capture"])) {
        vscode.window.showInformationMessage("Complete the terminal challenge, then run ‘Kronkel: Refresh Privacy Status’.");
      }
    }),

    vscode.commands.registerCommand("volute.shareRemote", async () => {
      if (!repositoryActionsAvailable() || !boundWorkspaceRoot) {
        return;
      }
      // Where the CLI's interactive view can share (Linux and macOS, CLI 0.7.1
      // or later), the view replaces the two input boxes: it picks the
      // conversation and the remote, and every typed phrase is still asked by
      // the CLI itself. Elsewhere, and whenever the CLI's version cannot be
      // read, the input boxes below stay as they were.
      const { flow, cliVersion } = await resolveShareFlow(process.platform, cvcBinary);
      outputChannel.appendLine(`Share with Remote: ${flow} (${process.platform}, cvc ${cliVersion ?? "version not read"})`);
      if (flow === "conversations-view") {
        // A full-screen view needs the keyboard at once, so the terminal takes focus.
        runCvcTask("Conversations", ["conversations"], { focus: true });
        return;
      }
      const conversationId = await vscode.window.showInputBox({ prompt: "Conversation ID to share" });
      if (!conversationId) {
        return;
      }
      const remote = await vscode.window.showInputBox({ prompt: "Remote name to share with", value: "origin" });
      if (!remote) {
        return;
      }
      runCvcTask("Share", ["share", conversationId, "--remote", remote]);
    }),

    vscode.commands.registerCommand("volute.restartServer", async () => {
      if (!repositoryActionsAvailable()) {
        return;
      }
      const localClient = client;
      if (localClient) {
        outputChannel.appendLine("Restarting Kronkel Language Server...");
        await localClient.restart(() => bindingToken?.isActive() === true && vscode.workspace.isTrusted);
        if (!bindingToken?.isActive() || !vscode.workspace.isTrusted) {
          await localClient.stop();
          if (client === localClient) {client = undefined;}
          return;
        }
        outputChannel.appendLine("Kronkel Language Server restarted");
        // Refresh timeline after server restart
        timelineProvider?.refresh();
      } else {
        // No client yet (the server binary was missing at activation): try now.
        await ensureLanguageClient(context, outputChannel);
      }
    }),

    vscode.commands.registerCommand("volute.refreshTimeline", () => {
      if (!repositoryActionsAvailable()) {
        return;
      }
      outputChannel.appendLine("Timeline refresh requested");
      timelineProvider?.refresh();
    }),

    vscode.commands.registerCommand(
      "volute.openThoughtDetail",
      (interactionId: string) => {
        if (!repositoryActionsAvailable()) {
          return;
        }
        if (!isSafeInteractionId(interactionId)) {
          outputChannel.appendLine("Thought detail request rejected: invalid interaction ID");
          return;
        }

        outputChannel.appendLine(`Opening thought detail: ${interactionId}`);

        if (client) {
          ThoughtDetailPanel.createOrShow(
            context.extensionUri,
            outputChannel,
            client,
            interactionId,
          );
        }
      },
    ),

    vscode.commands.registerCommand("volute.checkSetup", async () => {
      if (!repositoryActionsAvailable() || !boundWorkspaceRoot) {
        return;
      }
      const gitPath = await getTrustedGitPath();
      if (!bindingToken?.isActive()) { return; }
      const freshStatus = await detectDependencies(outputChannel, boundWorkspaceRoot.uri.fsPath, gitPath);
      if (!bindingToken?.isActive() || !vscode.workspace.isTrusted) { return; }
      // A CLI installed after activation is picked up here, so the consent
      // and share commands work without a window reload.
      cvcBinary = freshStatus.cvcCli.path;
      await promptForMissingDependencies(context, freshStatus, outputChannel, boundWorkspaceRoot, () => bindingToken?.isActive() === true && vscode.workspace.isTrusted);

      if (freshStatus.cvcCli.found && freshStatus.cvcLsp.found) {
        const wasRunning = client !== undefined;
        const running = await ensureLanguageClient(context, outputChannel);
        if (!bindingToken?.isActive() || !vscode.workspace.isTrusted || !running) { return; }
        vscode.window.showInformationMessage(
          "Kronkel CVC: All required components are installed! ✓",
        );
        if (!wasRunning) {
          // The server just came up: continue with the privacy status and,
          // if capture is not yet acknowledged, the acknowledgement notice.
          await vscode.commands.executeCommand("volute.refreshPrivacyStatus");
        }
      }
    }),
  );

  // This is the sole activation path for passive observation. It queries the
  // LSP first; an unacknowledged installation never constructs the watcher.
  await vscode.commands.executeCommand("volute.refreshPrivacyStatus");

  // Add output channel to subscriptions for cleanup
  context.subscriptions.push(outputChannel);
}

/**
 * Run the CLI as a VS Code task and report whether it was started. An
 * unresolved CLI is told to the user instead of being a silent no-op.
 * `presentation` overrides how the task's terminal is shown (for example to
 * give it the keyboard focus).
 */
function runCvcTask(name: string, args: string[], presentation?: vscode.TaskPresentationOptions): boolean {
  if (!repositoryActionsAvailable() || !boundWorkspaceRoot) {
    return false;
  }
  if (!cvcBinary || !path.isAbsolute(cvcBinary)) {
    void vscode.window.showWarningMessage(
      "Kronkel CVC: the cvc CLI could not be resolved. Install it or set volute.cvcCliPath, then run ‘Kronkel: Check Setup’.",
    );
    return false;
  }
  const token = bindingToken;
  if (!token?.isActive()) {return false;}
  const task = new vscode.Task({ type: "cvc", task: name }, boundWorkspaceRoot, name, "CVC", new vscode.ProcessExecution(cvcBinary, args, { cwd: boundWorkspaceRoot.uri.fsPath }));
  if (presentation) {
    task.presentationOptions = presentation;
  }
  void vscode.tasks.executeTask(task);
  return true;
}

export async function deactivate(): Promise<void> {
  bindingToken?.cancel();
  repositoryActionsEnabled = false;
  watcherGate.dispose();
  chatSessionWatcher = undefined;
  boundWorkspaceRoot = undefined;
  if (client) {
    await client.stop();
    client = undefined;
  }
}
