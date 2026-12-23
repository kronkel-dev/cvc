# @kronkel/cvc

The `cvc` command-line tool for [Kronkel CVC](https://github.com/kronkel-dev/cvc) (Cognitive Version Control). CVC records AI-assisted development context — prompts, responses, integration-exposed reasoning, and tool metadata — alongside Git history, private by default.

This package is a launcher: it downloads the released CVC binaries for your platform, verifies them, and runs them. It is the same launcher that is published as [`@kronkel/cvc-mcp`](https://www.npmjs.com/package/@kronkel/cvc-mcp), under a name for command-line users.

## Install

```bash
npm install --global @kronkel/cvc
cvc --version
```

Or run it once without installing: `npx @kronkel/cvc --version`.

The first run downloads the release that matches this package's version, so it needs network access once. Supported platforms: Linux x86-64, macOS x86-64, macOS ARM64, and Windows x86-64. Linux ARM64 is not published, and the launcher rejects an unsupported platform before downloading.

Install this package or `@kronkel/cvc-mcp` globally, not both. They provide the same three commands, so npm stops the second install with an `EEXIST` error.

## Commands

- `cvc` — the CVC command-line interface (init, capture, sharing, and the Claude Code harness).
- `cvc-mcp` — the MCP server, for coding agents that speak the Model Context Protocol.
- `cvc-lsp` — the language server that editor integrations use.

## Get started

From a Git working tree:

```bash
cvc init
cvc privacy acknowledge-capture
cvc harness install claude-code
```

Then start a new Claude Code session and run `cvc conversations`. The [repository README](https://github.com/kronkel-dev/cvc#capture-claude-code-sessions) explains each step, including `cvc init`, and the [CLI README](https://github.com/kronkel-dev/cvc/blob/main/cvc-cli/README.md) covers the full command set.

## Where the binaries run from

The launcher keeps `cvc`, `cvc-mcp`, and `cvc-lsp` in `~/.cvc/bin` (`%USERPROFILE%\.cvc\bin` on Windows), the directory the `install.sh` and `install.ps1` installer scripts use, and runs them from there. It downloads and replaces them only when that directory is missing, out of date, or unexecutable, and it never downgrades. `cvc harness install claude-code` records `~/.cvc/bin/cvc` in your Claude Code hooks, so an upgrade reaches the hooks without reinstalling them. What the launcher does when it cannot publish, how it verifies a download, and its configuration variables are in the [launcher README](https://github.com/kronkel-dev/cvc/blob/main/npm/cvc-mcp/README.md).

## Upgrading

```bash
npm install --global @kronkel/cvc@latest
```

The package has no post-install step, so the new release reaches `~/.cvc/bin` only when the npm-installed `cvc` next runs: `"$(npm prefix -g)/bin/cvc" --version` on Linux and macOS, or `& "$(npm prefix -g)\cvc.cmd" --version` in PowerShell. Plain `cvc --version` is not enough if `~/.cvc/bin` comes first on your `PATH`, which is what the PATH setup offered by `install.sh` does: that runs the installed binary, which publishes nothing.

## Moving from `@volute_cvc/cvc`

Up to v0.7.2 this launcher was published as `@volute_cvc/cvc` (and `@volute_cvc/cvc-mcp`). From v0.8.0 it is published only under the `@kronkel` scope, and the old names receive no further releases. The commands are the same:

```bash
npm uninstall --global @volute_cvc/cvc @volute_cvc/cvc-mcp
npm install --global @kronkel/cvc
```

## Using `@kronkel/cvc-mcp` for MCP?

`@kronkel/cvc-mcp` is published with every release. MCP client configurations that run `npx @volute_cvc/cvc-mcp` stay on 0.7.2 and should switch to `npx @kronkel/cvc-mcp`. To move a global install over for the command line:

```bash
npm uninstall --global @kronkel/cvc-mcp
npm install --global @kronkel/cvc
```

## Privacy

Everything is private by default and fail-closed. Capture requires a one-time local acknowledgement, and remote sharing and auto-push each require a separate interactive challenge tied to the destination. See [Privacy.md](https://github.com/kronkel-dev/cvc/blob/main/Privacy.md).

## License

Apache-2.0. Each published archive and this package include `THIRD-PARTY-NOTICES.md`.
