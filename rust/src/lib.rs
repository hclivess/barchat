//! barchat: ICQ-style chat for the Beyond All Reason lobby (SpringRTS lobby protocol).
//! The library holds everything; `main.rs` only opens the window or runs the self-test.

pub mod client;
pub mod desktop;
pub mod gui;
pub mod history;
pub mod protocol;
pub mod selftest;
pub mod single;
pub mod state;
pub mod store;
