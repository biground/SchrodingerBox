//! Pure, GPUI-free core logic for Pocket4D (哆啦A梦的四次元口袋).
//!
//! Keeps layout geometry, theme token tables, and future persistence/protocol
//! logic strictly decoupled from the GPUI presentation layer.

pub mod command;
pub mod control;
pub mod delegation;
pub mod harness;
pub mod layout;
pub mod lifecycle;
pub mod mcp_bridge;
pub mod model;
pub mod peer;
pub mod process;
pub mod replay;
pub mod schedule;
pub mod store;
pub mod theme;
pub mod updater;
pub mod usage_analytics;
pub mod watch;
