# CodePal in Rust

A native version of [CodePal](https://github.com/cloudforge-oy/codepal) 0.2.0: a desktop coding
agent that talks to the cloudcode.one gateway, with a file explorer and an editor beside the
chat. The window is drawn by [Rune](https://github.com/anomalyco/rune); there is no Electron,
Node or pi.

Built for and tested on Linux.

## Run

```bash
cargo run --release                      # the last folder, or your home folder
cargo run --release -- ~/src/my-project  # a specific folder
```

Rust 1.99 or newer (see `rust-toolchain.toml`). Rune is a pre-release, pinned to one commit in
`Cargo.toml`: bump both Rune crates together.

The first start asks for a key: approve CodePal in the portal, or paste a token. A key from the
portal is kept in the desktop's keyring; a pasted one lasts until CodePal closes.

| Variable | Meaning |
| --- | --- |
| `CLOUDCODE_TOKEN` | Use this key. Hidden from commands and MCP servers. |
| `CLOUDCODE_MODEL` | Start with this model. |
| `CLOUDCODE_BASE_URL`, `CLOUDCODE_PORTAL_URL` | Another gateway or portal. |

Settings, trusted folders and `mcp.json` are in `~/.config/codepal-rust`, apart from the
Electron app's, so both can be installed.

## What the agent may do

`read` runs at once inside the open folder and asks for files outside it. `write`, `edit` and
`bash` ask first, every time, until you choose "don't ask again" for that tool, which lasts for
the conversation. MCP tools ask too, except those marked read-only by servers you added yourself.
A folder's own MCP servers (`.pi/mcp.json`) start only after you trust the folder, and you are
asked again when that file changes. Commands are not sandboxed, so read them before you approve.

## Differences from the Electron version

- No pi, so no pi skills, extensions or codemode. The agent loop, retries and compaction are
  written here (`src/agent`).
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
- `src/mcp` — `mcp.json` and the MCP client (stdio and streamable HTTP)
- `src/ui` — the window; `demo.rs` holds the scenes that the screenshots show
- `src/{catalog,portal,store,workspace}.rs` — models and balance, sign-in, saved state, files
- `tests` — each part against a scripted gateway, and the whole window driven headless

## Credits

MIT, see `LICENSE`. The agent's tools, prompt and compaction follow
[pi](https://github.com/earendil-works/pi). Icons are [Lucide](https://lucide.dev), the font is
Instrument Sans. Their licences are in `THIRD_PARTY.md`.
