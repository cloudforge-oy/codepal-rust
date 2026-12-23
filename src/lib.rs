//! CodePal: a desktop coding agent for the cloudcode.one gateway, in Rust on the Rune UI
//! framework. Everything below `ui` is UI-free and covered by `tests/`.
#![forbid(unsafe_code)]

pub mod agent;
pub mod browser;
pub mod catalog;
pub mod codemode;
pub mod mcp;
pub mod platform;
pub mod portal;
pub mod skills;
pub mod store;
pub mod ui;
pub mod workspace;
