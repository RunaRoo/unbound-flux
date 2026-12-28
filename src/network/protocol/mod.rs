pub mod body;
pub mod damage;
pub mod data_stream;
pub mod frame;
pub mod handshake;
pub mod net_element;
pub mod packet_type;
pub mod packets;
pub mod vlq;

#[allow(unused_imports)]
pub use body::{coverage as codec_coverage, PacketBody};
#[allow(unused_imports)]
pub use damage::{
    DamageNotification, DamageRequest, DamageType, EphemeralStatusEffect, HitType,
    RemoteDamageNotification, RemoteDamageRequest, RemoteHitRequest,
};
pub use frame::{encode_group, FrameDecoder, PacketGroup};
pub use handshake::{HandshakeState, HandshakeTracker, VANILLA_PROTOCOL_VERSION};
pub use packet_type::PacketType;
