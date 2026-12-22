# Report: CodePal in Rust, on Rune

Brief: `.claude/briefs/rust-port.md`. Raw check output: run `./check.sh`.

## Decisions

Each line: what was chosen — the alternatives — why.

1. **Data folder `~/.config/codepal-rust`, own keyring entry** — share the Electron app's. The two can be installed side by side; the user signs in once more.
2. **`CLOUDCODE_TOKEN` is removed from the environment of bash and MCP servers** — pass it on, as the original does. A command or server could otherwise read the key.
3. **Tools of one reply run one at a time** — in parallel, as pi can. Simpler, and one approval card at a time; slower for many reads.
4. **Images are not resized; over 4.5 MB is refused** — resize like pi. No image library is needed.
5. **Attachments show as names, not thumbnails** — decode them. Rune has no simple way to show decoded bytes.
6. **codemode, skills and extensions are left out** — follows from the native agent; tools pi would expose through codemode are offered directly.
7. **Thinking without a signature is dropped when history is sent back** — send it as text. The gateway rejects unsigned thinking.
8. **Files that are not UTF-8 are not opened** — replace bad bytes. Saving would damage the file.
9. **Small local file reads happen on the UI thread** — background threads. Simpler; a slow network drive would stall the window.
10. **A project's own MCP servers always ask, even for tools they mark read-only** — trust the mark. The server's author would choose what skips approval.
11. **Keyring through the pure-Rust Secret Service client** — libdbus, which needs a system package to build. If no keyring runs, the key lasts for the session and the app says so.
12. **Rune is pinned to one commit** — a released version; its API is still changing.
13. **Port of 0.2.0** — 0.3.0 with the browser feature exists and is out of scope by the brief.
14. **Edit approval cards show the whole old and new text** — shortened, as the original does. A short form can hide the change being approved.
15. **The default model is the first in the portal's list** — a fixed one. Same as the original.

16. **`read` asks for files outside the open folder and for CodePal's own files; `/proc` and `/sys` are refused** — the original reads anything without asking. Otherwise the agent could read the gateway key or SSH keys unseen.
17. **Trust in a folder ends when its `.pi/mcp.json` changes** — remember the folder only.
18. **Cache writes, and cached reads without a price, are counted at the input price** — count them as free, as the original does. The balance shown comes from the portal either way.
19. **`write` refuses a file that is not UTF-8** — overwrite it. `bash` can still do it.

Tests changed to fit the code: the "keep all" case in `src/agent/compact.rs` uses `keep` 500 instead of 50, because the fix stops keeping an oversized older message. `a_long_conversation_is_compacted` uses a 36k window and a longer reply, because the reserve grew from 16k to 32k tokens. The mock model in `tests/common` now has vision, because images are left out for models without it.

## Review

The reviewer's verdict was **reject**, for two reasons: no real conversation has been shown, and `read` could return the gateway key. The second is fixed. The first still needs a run with `CLOUDCODE_TOKEN`.

Fixed after the two reviews, with tests unless noted:

- `read` of the app's own environment, of devices, pipes and huge files
- `mcp.json` offered to the model when the open folder is the home folder
- editing a server lost its `cwd` and `type`; `${NAME}` in a URL was escaped
- `${CLOUDCODE_TOKEN}` in `mcp.json` handed the key to a server
- the compaction reserve was smaller than the largest reply
- MCP over HTTP: message order, and a first test of that transport
- mixed line endings were rewritten by an edit
- a one-line MCP result over 50 KB was dropped; MCP images were not checked
- a chatty background job held `bash` open
- edit approval cards hid changes late in a line and in indentation
- images sent to models without vision
- `CLOUDCODE_MODEL` was saved as the user's choice (no test)
- a conversation begun before the model list arrived kept another model than the picker (no test)
- a project's server that replaces one of the user's was shown as the user's (no test)

Not covered by tests: the 300 s stall limit, failed compaction, sign-in denied or timed out, the keyring, attachments, folder switching, quitting, and the MCP form's and trust dialog's buttons. Native file dialogs and Wayland were not tried.

"Have we missed anything?" (reviewer): two running copies share one settings folder without a lock; MCP servers may outlive a crash.

## Open for the user

- The real conversation: `CLOUDCODE_TOKEN=sk-... cargo run --example smoke`
- The screenshots: `./snap.sh`, then look in `screenshots/`
- The skeptic's strongest open points: attachments without thumbnails (5), no skills or codemode (6), dropped thinking (7) checked only against a mock, and 0.3.0 may hold fixes besides the browser (13).
