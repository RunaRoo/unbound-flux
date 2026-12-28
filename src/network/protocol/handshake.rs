use super::{
    frame::PacketGroup,
    packet_type::{Direction, PacketType},
    packets::{ClientConnect, ProtocolRequest, ProtocolResponse},
};
use anyhow::{bail, Context, Result};

pub const VANILLA_PROTOCOL_VERSION: u32 = 747;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandshakeState {
    AwaitProtocolRequest,
    AwaitProtocolResponse,
    AwaitClientConnect,
    AwaitServerDecision,
    AwaitHandshakeResponse,
    Connected,
    Rejected,
}

#[derive(Debug)]
pub struct HandshakeTracker {
    state: HandshakeState,
    requested_version: Option<u32>,
    client_connect: Option<ClientConnect>,
}

impl Default for HandshakeTracker {
    fn default() -> Self {
        Self {
            state: HandshakeState::AwaitProtocolRequest,
            requested_version: None,
            client_connect: None,
        }
    }
}

impl HandshakeTracker {
    pub fn state(&self) -> HandshakeState { self.state }
    pub fn requested_version(&self) -> Option<u32> { self.requested_version }
    pub fn client_connect(&self) -> Option<&ClientConnect> { self.client_connect.as_ref() }
    /// Moves the already validated ClientConnect body out of the tracker.
    ///
    /// The pure-Rust server uses this to avoid decoding and retaining large
    /// ship-chunk payloads twice. Legacy bridge builds continue using the
    /// borrowed accessor above.
    pub fn take_client_connect(&mut self) -> Option<ClientConnect> { self.client_connect.take() }

    pub fn observe_inbound(&mut self, group: &PacketGroup) -> Result<()> {
        if matches!(group.packet_type.direction(), Direction::ServerToClient) {
            bail!("client sent server-only packet {}", group.packet_type.name());
        }
        match self.state {
            HandshakeState::AwaitProtocolRequest => {
                if group.packet_type != PacketType::ProtocolRequest {
                    bail!("expected ProtocolRequest, received {}", group.packet_type.name());
                }
                let packet = ProtocolRequest::decode(&group.payload)
                    .context("decode ProtocolRequest")?;
                self.requested_version = Some(packet.version);
                self.state = HandshakeState::AwaitProtocolResponse;
            }
            HandshakeState::AwaitClientConnect => {
                if group.packet_type != PacketType::ClientConnect {
                    bail!("expected ClientConnect, received {}", group.packet_type.name());
                }
                self.client_connect = Some(
                    ClientConnect::decode(&group.payload).context("decode ClientConnect")?,
                );
                self.state = HandshakeState::AwaitServerDecision;
            }
            HandshakeState::AwaitHandshakeResponse => {
                if group.packet_type != PacketType::HandshakeResponse {
                    bail!("expected HandshakeResponse, received {}", group.packet_type.name());
                }
                // The body is a length-prefixed SHA-256 digest. Decode it to
                // reject malformed or concatenated handshake packets early.
                let response = super::packets::ByteArrayPacket::decode(&group.payload)
                    .context("decode HandshakeResponse")?;
                if response.bytes.len() != 32 {
                    bail!("HandshakeResponse hash must be 32 bytes, received {}", response.bytes.len());
                }
                self.state = HandshakeState::AwaitServerDecision;
            }
            HandshakeState::Connected => {}
            HandshakeState::Rejected => bail!("packet received after handshake rejection"),
            other => bail!("client packet {} is invalid during {:?}", group.packet_type.name(), other),
        }
        Ok(())
    }

    pub fn observe_outbound(&mut self, group: &PacketGroup) -> Result<()> {
        if matches!(group.packet_type.direction(), Direction::ClientToServer) {
            bail!("server produced client-only packet {}", group.packet_type.name());
        }
        match self.state {
            HandshakeState::AwaitProtocolResponse => {
                if group.packet_type != PacketType::ProtocolResponse {
                    bail!("expected ProtocolResponse, produced {}", group.packet_type.name());
                }
                let response = ProtocolResponse::decode(&group.payload)
                    .context("decode ProtocolResponse")?;
                self.state = if response.allowed {
                    HandshakeState::AwaitClientConnect
                } else {
                    HandshakeState::Rejected
                };
            }
            HandshakeState::AwaitServerDecision => match group.packet_type {
                PacketType::HandshakeChallenge => {
                    let challenge = super::packets::ByteArrayPacket::decode(&group.payload)
                        .context("decode HandshakeChallenge")?;
                    if challenge.bytes.is_empty() {
                        bail!("HandshakeChallenge salt cannot be empty");
                    }
                    self.state = HandshakeState::AwaitHandshakeResponse;
                }
                PacketType::ConnectSuccess => self.state = HandshakeState::Connected,
                PacketType::ConnectFailure | PacketType::ServerDisconnect => {
                    self.state = HandshakeState::Rejected
                }
                other => bail!("unexpected handshake response {}", other.name()),
            },
            // Vanilla can reject or disconnect while waiting for ClientConnect
            // (for example its native client-wait timeout) before Rust has seen
            // a complete ClientConnect group.
            HandshakeState::AwaitClientConnect | HandshakeState::AwaitHandshakeResponse
                if matches!(group.packet_type, PacketType::ConnectFailure | PacketType::ServerDisconnect) =>
            {
                self.state = HandshakeState::Rejected;
            }
            HandshakeState::Connected => {}
            HandshakeState::Rejected => {}
            other => bail!("server packet {} is invalid during {:?}", group.packet_type.name(), other),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::network::protocol::vlq;

    fn group(packet_type: PacketType, payload: &[u8]) -> PacketGroup {
        PacketGroup { packet_type, payload: payload.to_vec() }
    }

    #[test]
    fn protocol_request_and_response_advance() {
        let mut tracker = HandshakeTracker::default();
        tracker
            .observe_inbound(&group(PacketType::ProtocolRequest, &747u32.to_be_bytes()))
            .unwrap();
        tracker
            .observe_outbound(&group(PacketType::ProtocolResponse, &[1]))
            .unwrap();
        assert_eq!(tracker.state(), HandshakeState::AwaitClientConnect);
        assert_eq!(tracker.requested_version(), Some(VANILLA_PROTOCOL_VERSION));
    }

    #[test]
    fn password_response_requires_sha256_length() {
        let mut tracker = HandshakeTracker {
            state: HandshakeState::AwaitHandshakeResponse,
            requested_version: Some(747),
            client_connect: None,
        };
        let mut payload = Vec::new();
        vlq::encode_u64(32, &mut payload);
        payload.extend([7u8; 32]);
        tracker
            .observe_inbound(&group(PacketType::HandshakeResponse, &payload))
            .unwrap();
        assert_eq!(tracker.state(), HandshakeState::AwaitServerDecision);
    }
}
