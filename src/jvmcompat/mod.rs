//! Experimental Java distribution (`jvm/README.md`): Flux built for
//! wasm32-wasip1-threads and translated to class files.
//!
//! WASI gives threads, clocks, files and the console through std. This module
//! holds what it lacks: sockets, supplied by the Java host, and an executor.

mod executor;
mod file;
mod transport;

pub use executor::{run, shutdown_signal, sleep, spawn_detached};
pub use file::read_exact_at;
pub use transport::{TcpListener, TcpStream};
