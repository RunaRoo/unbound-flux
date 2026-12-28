//! TCP through the Java host (`jvm/host/fluxjvm/Network.java`).
//!
//! `accept` and `read` wait a few milliseconds in Java and then answer
//! `WAITING`. Every task has its own thread (`executor.rs`), so this delays
//! nobody, and data is handed over the moment it arrives.

use futures_lite::{
    future,
    io::{AsyncRead, AsyncWrite},
};
use std::{
    io,
    net::{Ipv6Addr, SocketAddr},
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
};

const WAITING: i32 = -1;
const ADDRESS_IN_USE: i32 = -2;

/// An address as IPv6 bytes (IPv4 mapped) and port.
type RawAddress = [u8; 18];

#[link(wasm_import_module = "flux_net")]
unsafe extern "C" {
    fn listen(address: *const u8, length: usize, bound: *mut RawAddress) -> i32;
    fn accept(listener: i32, remote: *mut RawAddress) -> i32;
    fn read(stream: i32, buffer: *mut u8, length: usize) -> i32;
    fn write(stream: i32, data: *const u8, length: usize) -> i32;
    fn set_nodelay(stream: i32, enabled: i32) -> i32;
    fn close(handle: i32);
}

/// Handles and byte counts are >= 0, failures negative.
fn check(result: i32) -> io::Result<usize> {
    match result {
        0.. => Ok(result as usize),
        WAITING => Err(io::ErrorKind::WouldBlock.into()),
        ADDRESS_IN_USE => Err(io::ErrorKind::AddrInUse.into()),
        _ => Err(io::ErrorKind::ConnectionReset.into()),
    }
}

fn poll(context: &mut Context<'_>, result: i32) -> Poll<io::Result<usize>> {
    match check(result) {
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
            context.waker().wake_by_ref();
            Poll::Pending
        }
        done => Poll::Ready(done),
    }
}

fn address(raw: &RawAddress) -> SocketAddr {
    let ip: [u8; 16] = raw[..16].try_into().expect("16 bytes");
    SocketAddr::new(Ipv6Addr::from(ip).to_canonical(), u16::from_be_bytes([raw[16], raw[17]]))
}

/// A Java socket, closed with its last user.
struct Handle(i32);
impl Drop for Handle {
    fn drop(&mut self) { unsafe { close(self.0) } }
}

pub struct TcpListener {
    handle: Handle,
    address: SocketAddr,
}

impl TcpListener {
    pub async fn bind(at: &str) -> io::Result<Self> {
        let mut bound = [0; 18];
        let handle = check(unsafe { listen(at.as_ptr(), at.len(), &mut bound) })?;
        Ok(Self { handle: Handle(handle as i32), address: address(&bound) })
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> { Ok(self.address) }

    pub async fn accept(&self) -> io::Result<(TcpStream, SocketAddr)> {
        let mut remote = [0; 18];
        let handle = future::poll_fn(|context| poll(context, unsafe { accept(self.handle.0, &mut remote) })).await?;
        Ok((TcpStream { handle: Arc::new(Handle(handle as i32)) }, address(&remote)))
    }
}

#[derive(Clone)]
pub struct TcpStream {
    handle: Arc<Handle>,
}

impl TcpStream {
    pub fn set_nodelay(&self, enabled: bool) -> io::Result<()> {
        check(unsafe { set_nodelay(self.handle.0, i32::from(enabled)) }).map(drop)
    }
}

impl AsyncRead for TcpStream {
    fn poll_read(self: Pin<&mut Self>, context: &mut Context<'_>, buffer: &mut [u8]) -> Poll<io::Result<usize>> {
        poll(context, unsafe { read(self.handle.0, buffer.as_mut_ptr(), buffer.len()) })
    }
}

impl AsyncWrite for TcpStream {
    fn poll_write(self: Pin<&mut Self>, context: &mut Context<'_>, buffer: &[u8]) -> Poll<io::Result<usize>> {
        poll(context, unsafe { write(self.handle.0, buffer.as_ptr(), buffer.len()) })
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> { Poll::Ready(Ok(())) }

    fn poll_close(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        unsafe { close(self.handle.0) };
        Poll::Ready(Ok(()))
    }
}
