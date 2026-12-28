//! Runtime-neutral async TCP types: `async-net`, or the Java host's sockets
//! in the experimental `jvm-dist` build.

use anyhow::Result;

#[cfg(not(feature = "jvm-dist"))]
pub use async_net::{TcpListener, TcpStream};
#[cfg(feature = "jvm-dist")]
pub use crate::jvmcompat::{TcpListener, TcpStream};

pub async fn bind(address: &str) -> Result<TcpListener> {
    Ok(TcpListener::bind(address).await?)
}
