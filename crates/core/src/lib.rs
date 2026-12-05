//! Data layer of e3code. `model` is the contract the UI is written against.
pub mod model;
pub use model::*;

mod auth;
mod citations;
mod client;
mod operations;
mod rpc;
mod server;
mod state;
mod subagents;
mod terminal;
mod usage;

pub use client::{connect, connect_with_status};
