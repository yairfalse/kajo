//! The client core: what any Kajo screen needs to show a persistent terminal and send
//! to it. Frames in, state out; intents in, frames out. It does no input or output of
//! its own and knows nothing of SSH, sockets, processes, terminal devices or screen
//! toolkits, so the same code serves the CLI, a Mac app and a phone
//! (docs/platform-boundary.md).
#![forbid(unsafe_code)]

pub mod earlier;
pub mod protocol;
pub mod reader;
pub mod session;
pub mod submit;
pub mod view;
pub mod wire;
