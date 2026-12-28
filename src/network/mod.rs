//! Rust-owned asynchronous Starbound network front door.
//!
//! In the default build every socket, handshake, session packet, World packet,
//! and entity packet terminates in Rust. No native library is compiled or
//! loaded.

pub mod link;
pub mod protocol;
pub mod rust_world;
pub mod server;
pub mod system_world;
pub mod transport;
pub mod warp;
#[cfg(feature = "debug")]
pub(crate) mod selftest;
pub mod world_parameters;

pub use server::NetworkServer;

pub(crate) mod access;
