# CodePal's Microsoft Store listing

What Partner Center holds, kept here so that it changes together with the app. The Store rejects a
listing that promises what the app does not do.

## Short description

A desktop coding agent with a built-in editor. Ask for a change, review it, approve it. Works with a cloudcode.one account.

## Description

CodePal needs an account at cloudcode.one, which provides the AI models, and Git for Windows (https://git-scm.com), which the agent uses to run commands. It uses live generative AI: answers and code are written by AI models as you ask, and they can be wrong, so review them.

CodePal is a desktop coding agent: an AI agent that works in your project folder, next to a code editor.

Open a folder and ask for what you need: explain this function, fix this bug, add a feature. The agent reads your code, proposes changes, and asks before it acts. It writes no file and runs no command until you approve it.

- Review before approving: open any file edit as a diff first.
- A built-in editor: tabs and syntax highlighting, beside the chat.
- Undo the agent: a change the agent makes to an open file is one undo step.
- Context from the editor: the open file and your selection are sent with your question, so "explain this" just works.
- Steer while it works: send a correction mid-run, or queue a follow-up for when it finishes.
- Switch the model at any point in a conversation.
- A browser tool: the agent can open and use web pages in your Chrome or Edge, in a window you can watch and with a profile of its own. Record your own clicks there as a Playwright test.
- MCP servers: give the agent extra tools, from ready-made presets or your own. Their tool calls ask for your approval too, except read-only tools of servers you added yourself.
- File explorer with the files the agent changed marked.

CodePal is free. Some models are free with a daily limit; the others use prepaid credit, from $2, bought at cloudcode.one.

Your prompts and the files the agent reads are sent to cloudcode.one. Web pages and MCP servers get what the agent sends them.

To report a harmful answer or any other problem, write to hello@cloudcode.one. CodePal is open source (MIT): https://github.com/cloudforge-oy/codepal-rust

## What's new in this version

CodePal is rewritten as a native Windows app, without the web browser engine it carried before, so the download is much smaller.

- New: a browser tool, and recording what you do in it as a Playwright test.
- The editor is now CodePal's own. It has no IntelliSense, find and replace, or multi-cursor editing.
- Connect to cloudcode.one again after the update, and add your MCP servers again: the settings of the earlier version are not carried over.

## Product features

- AI coding agent that works in your own project folder
- Approve every file change and shell command before it happens
- Review each proposed change as a diff
- Built-in editor with tabs and syntax highlighting
- Browser tool: watch the agent use web pages in Chrome or Edge
- MCP servers: extra tools for the agent, from presets or your own
- Open source (MIT)

## Why it needs runFullTrust

CodePal is a native Win32 desktop application written in Rust and packaged as MSIX, so it requires runFullTrust to start at all. It is a coding tool: it reads and writes files in the project folder the user explicitly opens, and runs shell commands in that folder only after the user approves each one in the app, or approves that tool for the rest of the conversation. It does not use the capability for anything beyond running as a normal desktop application.

## In Partner Center

- Properties: the privacy policy is https://github.com/cloudforge-oy/codepal-rust/blob/main/README.md#privacy, and the box for generative AI stays ticked.
- Screenshots: from the `store-checks` artifact of the *Store package* workflow.
- Additional Testing Information: a key for the reviewer, to paste under "Or paste a token manually" at the first start, and that running commands needs Git for Windows. The key is not kept in this repository.
