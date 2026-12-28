use anyhow::{bail, Result};

/// Exact Vanilla Starbound 1.4.4 packet identifiers.
///
/// Values are wire-compatible with `Star::PacketType` and must never be
/// reordered. New protocol variants must be appended only under an explicit
/// compatibility profile.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PacketType {
    ProtocolRequest = 0,
    ProtocolResponse = 1,
    ServerDisconnect = 2,
    ConnectSuccess = 3,
    ConnectFailure = 4,
    HandshakeChallenge = 5,
    ChatReceive = 6,
    UniverseTimeUpdate = 7,
    CelestialResponse = 8,
    PlayerWarpResult = 9,
    PlanetTypeUpdate = 10,
    Pause = 11,
    ServerInfo = 12,
    ClientConnect = 13,
    ClientDisconnectRequest = 14,
    HandshakeResponse = 15,
    PlayerWarp = 16,
    FlyShip = 17,
    ChatSend = 18,
    CelestialRequest = 19,
    ClientContextUpdate = 20,
    WorldStart = 21,
    WorldStop = 22,
    WorldLayoutUpdate = 23,
    WorldParametersUpdate = 24,
    CentralStructureUpdate = 25,
    TileArrayUpdate = 26,
    TileUpdate = 27,
    TileLiquidUpdate = 28,
    TileDamageUpdate = 29,
    TileModificationFailure = 30,
    GiveItem = 31,
    EnvironmentUpdate = 32,
    UpdateTileProtection = 33,
    SetDungeonGravity = 34,
    SetDungeonBreathable = 35,
    SetPlayerStart = 36,
    FindUniqueEntityResponse = 37,
    Pong = 38,
    ModifyTileList = 39,
    DamageTileGroup = 40,
    CollectLiquid = 41,
    RequestDrop = 42,
    SpawnEntity = 43,
    ConnectWire = 44,
    DisconnectAllWires = 45,
    WorldClientStateUpdate = 46,
    FindUniqueEntity = 47,
    WorldStartAcknowledge = 48,
    Ping = 49,
    EntityCreate = 50,
    EntityUpdateSet = 51,
    EntityDestroy = 52,
    EntityInteract = 53,
    EntityInteractResult = 54,
    HitRequest = 55,
    DamageRequest = 56,
    DamageNotification = 57,
    EntityMessage = 58,
    EntityMessageResponse = 59,
    UpdateWorldProperties = 60,
    StepUpdate = 61,
    SystemWorldStart = 62,
    SystemWorldUpdate = 63,
    SystemObjectCreate = 64,
    SystemObjectDestroy = 65,
    SystemShipCreate = 66,
    SystemShipDestroy = 67,
    SystemObjectSpawn = 68,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    ClientToServer,
    ServerToClient,
    Bidirectional,
}

impl PacketType {
    pub const COUNT: u8 = 69;

    pub fn from_u8(value: u8) -> Result<Self> {
        if value >= Self::COUNT {
            bail!("unknown Starbound packet type {value}");
        }
        // SAFETY: all values 0..COUNT are represented exactly once above.
        Ok(unsafe { std::mem::transmute::<u8, Self>(value) })
    }

    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    pub const fn direction(self) -> Direction {
        use Direction::*;
        use PacketType::*;
        match self {
            ProtocolRequest | ClientConnect | ClientDisconnectRequest | HandshakeResponse
            | PlayerWarp | FlyShip | ChatSend | CelestialRequest | ModifyTileList
            | DamageTileGroup | CollectLiquid | RequestDrop | SpawnEntity | ConnectWire
            | DisconnectAllWires | WorldClientStateUpdate | FindUniqueEntity
            | WorldStartAcknowledge | Ping | SystemObjectSpawn => ClientToServer,

            ProtocolResponse | ServerDisconnect | ConnectSuccess | ConnectFailure
            | HandshakeChallenge | ChatReceive | UniverseTimeUpdate | CelestialResponse
            | PlayerWarpResult | PlanetTypeUpdate | Pause | ServerInfo | WorldStart
            | WorldStop | WorldLayoutUpdate | WorldParametersUpdate
            | CentralStructureUpdate | TileArrayUpdate | TileUpdate | TileLiquidUpdate
            | TileDamageUpdate | TileModificationFailure | GiveItem | EnvironmentUpdate
            | UpdateTileProtection | SetDungeonGravity | SetDungeonBreathable
            | SetPlayerStart | FindUniqueEntityResponse | Pong | SystemWorldStart
            | SystemWorldUpdate | SystemObjectCreate | SystemObjectDestroy
            | SystemShipCreate | SystemShipDestroy => ServerToClient,

            ClientContextUpdate | EntityCreate | EntityUpdateSet | EntityDestroy
            | EntityInteract | EntityInteractResult | HitRequest | DamageRequest
            | DamageNotification | EntityMessage | EntityMessageResponse
            | UpdateWorldProperties | StepUpdate => Bidirectional,
        }
    }

    pub const fn name(self) -> &'static str {
        use PacketType::*;
        match self {
            ProtocolRequest => "ProtocolRequest", ProtocolResponse => "ProtocolResponse",
            ServerDisconnect => "ServerDisconnect", ConnectSuccess => "ConnectSuccess",
            ConnectFailure => "ConnectFailure", HandshakeChallenge => "HandshakeChallenge",
            ChatReceive => "ChatReceive", UniverseTimeUpdate => "UniverseTimeUpdate",
            CelestialResponse => "CelestialResponse", PlayerWarpResult => "PlayerWarpResult",
            PlanetTypeUpdate => "PlanetTypeUpdate", Pause => "Pause", ServerInfo => "ServerInfo",
            ClientConnect => "ClientConnect", ClientDisconnectRequest => "ClientDisconnectRequest",
            HandshakeResponse => "HandshakeResponse", PlayerWarp => "PlayerWarp",
            FlyShip => "FlyShip", ChatSend => "ChatSend", CelestialRequest => "CelestialRequest",
            ClientContextUpdate => "ClientContextUpdate", WorldStart => "WorldStart",
            WorldStop => "WorldStop", WorldLayoutUpdate => "WorldLayoutUpdate",
            WorldParametersUpdate => "WorldParametersUpdate", CentralStructureUpdate => "CentralStructureUpdate",
            TileArrayUpdate => "TileArrayUpdate", TileUpdate => "TileUpdate",
            TileLiquidUpdate => "TileLiquidUpdate", TileDamageUpdate => "TileDamageUpdate",
            TileModificationFailure => "TileModificationFailure", GiveItem => "GiveItem",
            EnvironmentUpdate => "EnvironmentUpdate", UpdateTileProtection => "UpdateTileProtection",
            SetDungeonGravity => "SetDungeonGravity", SetDungeonBreathable => "SetDungeonBreathable",
            SetPlayerStart => "SetPlayerStart", FindUniqueEntityResponse => "FindUniqueEntityResponse",
            Pong => "Pong", ModifyTileList => "ModifyTileList", DamageTileGroup => "DamageTileGroup",
            CollectLiquid => "CollectLiquid", RequestDrop => "RequestDrop", SpawnEntity => "SpawnEntity",
            ConnectWire => "ConnectWire", DisconnectAllWires => "DisconnectAllWires",
            WorldClientStateUpdate => "WorldClientStateUpdate", FindUniqueEntity => "FindUniqueEntity",
            WorldStartAcknowledge => "WorldStartAcknowledge", Ping => "Ping", EntityCreate => "EntityCreate",
            EntityUpdateSet => "EntityUpdateSet", EntityDestroy => "EntityDestroy",
            EntityInteract => "EntityInteract", EntityInteractResult => "EntityInteractResult",
            HitRequest => "HitRequest", DamageRequest => "DamageRequest",
            DamageNotification => "DamageNotification", EntityMessage => "EntityMessage",
            EntityMessageResponse => "EntityMessageResponse", UpdateWorldProperties => "UpdateWorldProperties",
            StepUpdate => "StepUpdate", SystemWorldStart => "SystemWorldStart",
            SystemWorldUpdate => "SystemWorldUpdate", SystemObjectCreate => "SystemObjectCreate",
            SystemObjectDestroy => "SystemObjectDestroy", SystemShipCreate => "SystemShipCreate",
            SystemShipDestroy => "SystemShipDestroy", SystemObjectSpawn => "SystemObjectSpawn",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_wire_values_round_trip() {
        for value in 0..PacketType::COUNT {
            let ty = PacketType::from_u8(value).unwrap();
            assert_eq!(ty.as_u8(), value);
            assert!(!ty.name().is_empty());
        }
        assert!(PacketType::from_u8(PacketType::COUNT).is_err());
    }
}
