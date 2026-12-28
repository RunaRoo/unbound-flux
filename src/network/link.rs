//! One client connection, whatever carries it: a TCP stream (framed and
//! compressed like Vanilla's TcpPacketSocket) or the in-process bus of a
//! host program (Vanilla's LocalPacketSocket: whole packet groups change
//! hands, nothing is framed or compressed and no socket is opened).
//!
//! The session loops in `server.rs` only see `LinkReader`/`LinkWriter`.

use super::{
    protocol::{encode_group, FrameDecoder, PacketGroup, PacketType},
    transport::TcpStream,
};
use crate::config::NetworkConfig;
use anyhow::{bail, Context, Result};
use async_channel::{Receiver, Sender};
use futures_lite::io::{AsyncReadExt, AsyncWriteExt};
use std::{fmt, net::{IpAddr, SocketAddr}, str::FromStr};

/// `ServerClientContext::remoteAddress`: absent for the host's own player.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientAddress {
    Local,
    Network(SocketAddr),
}

impl ClientAddress {
    /// `UniverseServer::isLocal`.
    pub fn is_local(self) -> bool { self == Self::Local }

    pub fn ip(self) -> Option<IpAddr> {
        match self {
            Self::Local => None,
            Self::Network(address) => Some(address.ip()),
        }
    }
}

impl From<SocketAddr> for ClientAddress {
    fn from(address: SocketAddr) -> Self { Self::Network(address) }
}

impl FromStr for ClientAddress {
    type Err = std::net::AddrParseError;
    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        value.parse().map(Self::Network)
    }
}

impl fmt::Display for ClientAddress {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Local => formatter.write_str("local"),
            Self::Network(address) => address.fmt(formatter),
        }
    }
}

pub(super) enum LinkReader {
    Tcp { stream: TcpStream, buffer: Vec<u8>, decoder: FrameDecoder },
    Local(Receiver<PacketGroup>),
}

pub(super) enum LinkWriter {
    Tcp(TcpStream),
    Local(Sender<PacketGroup>),
}

pub(super) fn tcp(stream: TcpStream, config: &NetworkConfig) -> (LinkReader, LinkWriter) {
    let reader = LinkReader::Tcp {
        stream: stream.clone(),
        buffer: vec![0u8; config.read_buffer_bytes.max(1024)],
        decoder: FrameDecoder::new(config.max_wire_packet_bytes, config.max_decompressed_packet_bytes),
    };
    (reader, LinkWriter::Tcp(stream))
}

/// Both ends of a new in-process connection. Like Vanilla's local pipes the
/// queues have no limit: neither side may block the other's frame.
pub(super) fn local() -> (LinkReader, LinkWriter, LocalClient) {
    let (to_server, from_client) = async_channel::unbounded();
    let (to_client, from_server) = async_channel::unbounded();
    (
        LinkReader::Local(from_client),
        LinkWriter::Local(to_client),
        LocalClient { outgoing: to_server, incoming: from_server },
    )
}

impl LinkReader {
    /// The next packet group; `None` once the client is gone. `received`
    /// grows by the bytes taken off the link. Dropping the future between
    /// calls loses nothing.
    pub(super) async fn next(&mut self, received: &mut u64) -> Result<Option<PacketGroup>> {
        match self {
            Self::Tcp { stream, buffer, decoder } => loop {
                if let Some(group) = decoder.next_group().context("invalid Starbound frame")? {
                    return Ok(Some(group));
                }
                let amount = stream.read(buffer).await.context("socket read failed")?;
                if amount == 0 { return Ok(None); }
                *received = received.saturating_add(amount as u64);
                decoder.push(&buffer[..amount]).context("frame buffer rejected input")?;
            },
            Self::Local(incoming) => {
                let Ok(group) = incoming.recv().await else { return Ok(None) };
                *received = received.saturating_add(group.payload.len() as u64);
                Ok(Some(group))
            }
        }
    }

    pub(super) async fn close(&mut self) {
        match self {
            Self::Tcp { stream, .. } => { let _ = stream.close().await; }
            Self::Local(incoming) => { incoming.close(); }
        }
    }
}

impl LinkWriter {
    /// Send one group; returns the bytes put on the link.
    pub(super) async fn send(&mut self, group: &PacketGroup, config: &NetworkConfig) -> Result<usize> {
        match self {
            Self::Tcp(stream) => {
                let frame = encode_group(group, config.max_wire_packet_bytes, config.max_decompressed_packet_bytes)?;
                stream.write_all(&frame).await?;
                Ok(frame.len())
            }
            Self::Local(outgoing) => {
                if group.payload.is_empty() {
                    bail!("cannot send an empty {} packet group", group.packet_type.name());
                }
                if outgoing.send(group.clone()).await.is_err() { bail!("the local client is gone"); }
                Ok(group.payload.len())
            }
        }
    }

    /// Everything already sent is still delivered.
    pub(super) async fn close(&mut self) {
        match self {
            Self::Tcp(stream) => { let _ = stream.close().await; }
            Self::Local(outgoing) => { outgoing.close(); }
        }
    }
}

/// The host program's end of the in-process bus. Dropping it closes the
/// connection, as closing a socket would.
pub struct LocalClient {
    outgoing: Sender<PacketGroup>,
    incoming: Receiver<PacketGroup>,
}

impl LocalClient {
    /// Queue packets of one type (their bodies back to back). Never blocks.
    pub fn send(&self, packet_type: u8, payload: Vec<u8>) -> Result<()> {
        let packet_type = PacketType::from_u8(packet_type)?;
        if payload.is_empty() { bail!("cannot send an empty {} packet group", packet_type.name()); }
        if self.outgoing.try_send(PacketGroup { packet_type, payload }).is_err() { bail!("the Flux core closed the connection"); }
        Ok(())
    }

    /// The next waiting group as (type, bodies). Never blocks.
    pub fn try_receive(&self) -> Option<(u8, Vec<u8>)> {
        self.incoming.try_recv().ok().map(|group| (group.packet_type.as_u8(), group.payload))
    }

    /// False once the core closed the connection and everything it sent
    /// before has been received.
    pub fn is_open(&self) -> bool {
        !(self.incoming.is_closed() && self.incoming.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_lite::future::block_on;

    #[test]
    fn local_groups_cross_unframed_and_the_last_ones_survive_a_close() {
        let (mut reader, mut writer, client) = local();
        let config = NetworkConfig::default();
        client.send(PacketType::ProtocolRequest.as_u8(), vec![1, 2, 3, 4]).unwrap();
        let mut received = 0;
        let group = block_on(reader.next(&mut received)).unwrap().unwrap();
        assert_eq!((group.packet_type, group.payload, received), (PacketType::ProtocolRequest, vec![1, 2, 3, 4], 4));

        let large = PacketGroup { packet_type: PacketType::ServerDisconnect, payload: vec![7; 4096] };
        assert_eq!(block_on(writer.send(&large, &config)).unwrap(), 4096);
        block_on(writer.close());
        assert!(client.is_open(), "a queued disconnect reason must still arrive");
        assert_eq!(client.try_receive(), Some((PacketType::ServerDisconnect.as_u8(), vec![7; 4096])));
        assert!(!client.is_open());
    }

    #[test]
    fn a_dropped_client_ends_both_directions() {
        let (mut reader, mut writer, client) = local();
        drop(client);
        assert!(block_on(reader.next(&mut 0)).unwrap().is_none());
        let group = PacketGroup { packet_type: PacketType::Pong, payload: vec![0] };
        assert!(block_on(writer.send(&group, &NetworkConfig::default())).is_err());
    }

    #[test]
    fn only_the_host_player_has_no_address() {
        assert!(ClientAddress::Local.is_local() && ClientAddress::Local.ip().is_none());
        let remote: ClientAddress = "127.0.0.1:21025".parse().unwrap();
        assert!(!remote.is_local(), "a loopback socket is a network client, as in Vanilla");
        assert_eq!(remote.to_string(), "127.0.0.1:21025");
    }
}
