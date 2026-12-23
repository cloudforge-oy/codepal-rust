# Brief: the features of CodePal 0.3.0 in the Rust version

Date: 2026-12-23. The user asked for "all the features in rust version that latest codepal
version has, including playwright", then answered these questions in chat.

## The user's solution

- **Browser:** native Rust. The agent gets 0.3.0's `browser` tool with the same commands,
  approvals and recording, driving Chrome directly. No Node and no Playwright; snapshots,
  element refs and recording are written here.
- **pi features:** skills and codemode, both native.
- **Platforms:** a Linux .deb installer, and builds and installers for Windows and macOS.

## Who it is for

The user, on Linux; now also people on Windows and macOS.

## Out of scope

- pi extensions (not chosen).
- Image parity (not chosen): no thumbnails for attached images, no pictures inside tool cards,
  no resizing. The model still sees browser screenshots.
- Saved logins and a browser inside the CodePal window (out of scope in 0.3.0 too).

## Done, in measurable terms

A live run with a real model: the user asks the running app to open a page and take a
screenshot.

The user did not choose a ported browser test, a comparison table or screenshots as conditions.
Automated tests are still written, because the project's rules ask for a defined check.

## Known risks

- Windows and macOS can't be tried on this computer: only builds on GitHub's runners can show
  that they compile and pass tests.
- Text from web pages reaches the model without approval and may hold instructions aimed at it.
