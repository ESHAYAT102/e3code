//! Data layer of e3code. `model` is the contract the UI is written against.
pub mod model;
pub use model::*;

mod auth;
mod citations;
mod client;
mod hub;
mod operations;
mod private_fs;
mod rpc;
mod server;
mod ssh;
mod state;
mod subagents;
mod terminal;
mod usage;

pub use client::{connect, connect_with_status};
pub use hub::connect_hub;
