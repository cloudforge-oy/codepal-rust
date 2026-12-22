# Brief: CodePal in Rust, on Rune

Date: 2026-12-22. Answers given by the user in chat.

## The user's solution

A Rust version of CodePal, built with Rune (https://github.com/anomalyco/rune).

- **Agent:** native Rust. The agent loop, gateway streaming, read/bash/edit/write tools,
  approvals and the MCP client are rewritten; no Node and no pi.
- **Source:** CodePal 0.2.0, the copy in `codepal/`.

## Who it is for

The user, on Linux.

## Out of scope

- The 0.3.0 browser feature (`~/codepal`).
- Windows, macOS, installers and Store packaging.
- pi's skills, extensions and codemode (follows from the native agent).
- MCP servers that need an OAuth sign-in (as in 0.2.0).

## Done, in measurable terms

1. Automated tests pass: agent loop against a mock gateway, approval gate, workspace
   confinement, and an MCP test like `codepal/test/mcp-smoke.ts`.
2. Headless screenshots of the main window, approval card, diff and MCP panel, light and dark.
3. A real conversation against api.cloudcode.one (needs `CLOUDCODE_TOKEN`).
