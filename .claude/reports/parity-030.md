# Report: CodePal Rust brought to 0.3.0's features

Brief: `.claude/briefs/parity-030.md`. Date: 2026-12-23.

## Status

Built and tested on Linux. The brief's condition is met: the user did the live run with a real model in
the running app on 2026-12-23 and reported that it works. Windows and macOS were only type-checked when
this was written; their first builds are the GitHub workflow's.

## What was added

- Browser tool on Chrome's DevTools protocol (`src/browser`), no Playwright or Node: 40 commands,
  approvals per command, snapshots with refs, frames, dialogs, uploads, drag and drop, tabs, screenshots,
  PDF, console and requests. Offers to download Chrome for Testing when no browser is installed.
- Recording the user's steps as a Playwright test, opened in a read-only tab.
- Skills and codemode; MCP tools behind codemode by default, as in pi 1.5.0.
- Packages: `.deb`, Windows installer and zip, macOS disk image, and a GitHub workflow for all three.

## Evidence

- `./check.sh`: ALL CHECKS PASSED (59 unit, 32 session and window, 6 browser tests against real Chrome).
- The browser tests also pass with a visible window on a virtual screen.
- The real 209 MB browser download was run once and the downloaded browser used. This test is not part of
  `check.sh`.
- The `.deb` was built, unpacked and its program started; a simulated `apt` install resolves. It has not
  been installed.
- The Windows installer script compiles with a placeholder program.
- `cargo check --all-targets` is clean for Windows (gnu) and macOS (arm64).

## Tests that were changed

- `tests/mcp.rs`: `gone()` used `/proc`; it now asks the system, so that it also means something on macOS
  and Windows. A Unix-only check and a symlink test are skipped on Windows.
- No existing expectation was loosened.

## Independent review: rejected, then fixed

The reviewer rejected the change: no live run, `eval` could run a script twice, and recordings could be
lost. Fixed, with tests: `eval` once only; `close` refused while recording; a recording survives a closed
window; passwords stay out also after "show password"; a skill's scripts count for trust; circular links
in skill folders; multiple selections; CodePal's own files cannot be uploaded; `myhost:8080`.
Fixed without a test of its own: cleaning up after crashes, dropped addresses in recordings.
From the skeptic: commands run by a script now show in the chat; an app started from the macOS Finder gets
the login shell's PATH (the lookup is tested on Linux only); static C runtime on Windows.

The reviewer has not seen the fixes. A second model (agy) then reported four problems: linked folders in
skills now count for trust and `javascript:123` is blocked again; its two about PATH on macOS were checked
and rejected.

## Left open, for the user to decide

1. A downloaded browser is never updated, and on Ubuntu it runs without Chrome's sandbox (as with
   Playwright). README says so; the app does not.
2. On Windows, Chrome is reached over a local port that other programs on the computer can use too.
3. MCP tools behind codemode by default: weaker models may do better with `"exposure": "direct"`.
4. An approval for `click` shows only the ref (`e3`), not the element's name, as in the Electron version.
5. A script's own time limit also runs while it waits for an approval.
6. `request` shows request bodies without asking, as in the Electron version.
7. Nothing is signed or notarized.
