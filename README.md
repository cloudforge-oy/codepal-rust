# CodePal in Rust

A native version of [CodePal](https://github.com/cloudforge-oy/codepal) 0.3.0: a desktop coding
agent that talks to the cloudcode.one gateway, with a file explorer and an editor beside the
chat. The window is drawn by [Rune](https://github.com/anomalyco/rune); there is no Electron,
Node or pi.

Developed on Linux. The Windows and macOS builds come from GitHub Actions.

## Install

Download the file for your system from the
[latest release](https://github.com/cloudforge-oy/codepal-rust/releases/latest):

| System | File |
| --- | --- |
| Windows | `CodePal-Rust-Setup-<version>.exe`, or `CodePal-Rust-<version>-win.zip` to run it without installing |
| Mac | `CodePal-Rust-<version>-arm64.dmg` for Apple Silicon, `-x86_64.dmg` for Intel |
| Ubuntu, Debian | `codepal-rust_<version>_amd64.deb`, then `sudo apt install ./codepal-rust_*_amd64.deb` |

Nothing is signed, so Windows and macOS warn at the first start:

- **Windows:** choose *More info*, then *Run anyway*. Smart App Control, where it is on, blocks the app.
  The agent's `bash` also needs [Git for Windows](https://git-scm.com).
- **macOS:** allow it in System Settings, Privacy & Security, *Open Anyway*.

CodePal in Rust can be installed beside the Electron version. It needs a key from
[cloudcode.one](https://cloudcode.one), which the first start asks for: approve CodePal in the portal, or
paste a token. A key from the portal is kept in the system's own store of passwords; a pasted one lasts
until CodePal closes.

## Run from source

```bash
cargo run --release                      # the last folder, or your home folder
cargo run --release -- ~/src/my-project  # a specific folder
```

Rust 1.99 or newer (see `rust-toolchain.toml`). Rune is a pre-release, pinned to one commit in
`Cargo.toml`: bump both Rune crates together.

| Variable | Meaning |
| --- | --- |
| `CLOUDCODE_TOKEN` | Use this key. Hidden from commands and MCP servers. |
| `CLOUDCODE_MODEL` | Start with this model. |
| `CLOUDCODE_BASE_URL`, `CLOUDCODE_PORTAL_URL` | Another gateway or portal. |

Settings, trusted folders, your skills and `mcp.json` are in `~/.config/codepal-rust` (`%APPDATA%` on
Windows, `~/Library/Application Support` on macOS), apart from the Electron app's.

## What the agent may do

`read` runs at once inside the open folder and asks for files outside it. `write`, `edit` and
`bash` ask first, every time, until you choose "don't ask again" for that tool, which lasts for
the conversation. MCP tools ask too, except those marked read-only by servers you added yourself.
A folder's own MCP servers (`.pi/mcp.json`) and skills are used only after you trust the folder, and
you are asked again when they change. Commands are not sandboxed, so read them before you approve.

In the browser, commands that only look (snapshot, screenshot, console…) run at once; those that act
ask, and "don't ask again" covers one command, such as `browser click`.

## The browser

The agent's `browser` tool drives your Chrome or Edge, in a window you can watch, with a temporary
profile: your own cookies and logins are not in it. Without either browser CodePal offers to download
Chrome for Testing. There is no Playwright and no Node; `src/browser` speaks Chrome's DevTools protocol
itself. Only web pages can be opened, uploads come from the open folder, and downloads are blocked.

The record button above the chat records what you do in that window and opens it as a Playwright test.
Password fields are recorded as `process.env.TEST_PASSWORD`; look the code over for other secrets.

On Windows Chrome is reached over a local port, which other programs on the computer could use too. On
Linux a downloaded browser runs without Chrome's sandbox where the system does not allow one (Ubuntu).

## Skills and codemode

Skills are Markdown instructions the agent reads when they fit: `~/.agents/skills`, `skills` in
CodePal's folder, and a trusted project's `.pi/skills` and `.agents/skills`. `/skill:name` uses one.

With MCP servers connected, the agent calls their tools from short JavaScript programs (*codemode*)
instead of having every tool described to it. The scripts run in a sandbox that reaches nothing but the
tools, and each call asks like any other. `"exposure": "direct"` on a server in `mcp.json` turns that
off for it; `"hidden"` hides it, and `toolExposure` sets it per tool.

## Privacy

CodePal has no telemetry. It sends:

- to cloudcode.one, your prompts and the files, command output and images that the agent reads or you
  attach, so that the AI models can answer. Signing in, the list of models and your balance come from there
  too. What cloudcode.one does with them is in its [privacy policy](https://cloudcode.one/privacy);
- to the MCP servers you add and the web pages you let the agent open, what the agent sends them;
- to Google and GitHub, which host Chrome for Testing, a download request, only if you accept the offer to
  download it.

Your settings stay on your computer, and a key from the portal in the system's own store of passwords.
Conversations are not saved; long command output is kept in your temp folder. Questions:
hello@cloudcode.one.

## Differences from the Electron version

- No pi, so no pi extensions. The agent loop, retries, compaction, skills and codemode are written
  here.
- No Playwright, so no commands beyond those the browser tool lists.
- Tools run one at a time.
- Images are sent as they are, up to 4.5 MB, and shown as a name instead of a thumbnail.
- Files that are not UTF-8 are not opened.
- `CLOUDCODE_TOKEN` is not passed on to commands and MCP servers.
- As before, MCP servers that need a browser sign-in are not supported.

## Develop

```bash
./check.sh   # tests, clippy, format, the gateway smoke test, and screenshots
./snap.sh    # only the screenshots, to screenshots/
CLOUDCODE_TOKEN=sk-... cargo run --example smoke   # a real conversation; uses credit
```

- `src/agent` — the session: gateway streaming, tools, approvals, compaction
- `src/browser` — the browser tool: finding and starting Chrome, its protocol, snapshots, recording
- `src/codemode`, `src/skills.rs` — scripts that call tools, and skills
- `src/mcp` — `mcp.json` and the MCP client (stdio and streamable HTTP)
- `src/ui` — the window; `demo.rs` holds the scenes that the screenshots show
- `src/{catalog,portal,store,workspace,platform}.rs` — models and balance, sign-in, saved state,
  files, and what differs between systems
- `tests` — each part against a scripted gateway, the browser tool against the installed Chrome, and
  the whole window driven headless

### Packages and releases

`scripts/deb.sh` builds the package for Debian and Ubuntu, `scripts/windows.sh` the installer and the zip,
`scripts/mac.sh` the disk image, each on its own system and into `dist/`. The *Build and release*
workflow runs all three. A `v*` tag also makes a release, with the notes in
`.github/release-notes/<tag>.md`.

For the Microsoft Store, run the *Store package* workflow by hand after a release. It packs that release's
Windows program with `packaging/store`, installs and starts it, and takes the listing's screenshots. Upload
the `.msix` in Partner Center, with the text in `packaging/store/listing.md`; the Store signs it.

## Licence and credits

[MIT](LICENSE), © CloudForge Oy. The agent's tools, prompt and compaction follow
[pi](https://github.com/earendil-works/pi). Icons are [Lucide](https://lucide.dev), the font is
Instrument Sans. Their licences are in `THIRD_PARTY.md`.
