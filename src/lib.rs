//! CodePal: a desktop coding agent for the cloudcode.one gateway, in Rust on the Rune UI
//! framework. Everything below `ui` is UI-free and covered by `tests/`.
#![forbid(unsafe_code)]

pub mod agent;
pub mod catalog;
pub mod mcp;
pub mod portal;
pub mod store;
pub mod ui;
pub mod workspace;
