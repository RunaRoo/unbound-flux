use serde::{Deserialize, Serialize};

macro_rules! id_type {
    ($name:ident, $inner:ty) => {
        #[derive(
            Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
        )]
        #[serde(transparent)]
        pub struct $name(pub $inner);

        impl From<$inner> for $name {
            fn from(value: $inner) -> Self { Self(value) }
        }

        impl From<$name> for $inner {
            fn from(value: $name) -> Self { value.0 }
        }
    };
}

id_type!(EntityId, i32);
id_type!(ClientId, u16);
id_type!(DungeonId, u16);
id_type!(WorldStep, u64);

impl EntityId {
    pub const NULL: Self = Self(0);
    pub const MIN_SERVER: Self = Self(1);
    pub const MAX_SERVER: Self = Self(i32::MAX);

    pub const fn is_null(self) -> bool { self.0 == 0 }
}

impl ClientId {
    pub const SERVER: Self = Self(0);
    pub const MIN_CLIENT: Self = Self(1);
    pub const MAX_CLIENT: Self = Self(32_767);

    pub const fn is_server(self) -> bool { self.0 == 0 }
    pub const fn is_valid_client(self) -> bool {
        self.0 >= Self::MIN_CLIENT.0 && self.0 <= Self::MAX_CLIENT.0
    }
}

impl DungeonId {
    pub const FIRST_META: Self = Self(65_520);
    pub const DESTROYED_BLOCK: Self = Self(65_531);
    pub const CONSTRUCTION: Self = Self(65_532);
    pub const BIOME_MICRO_DUNGEON: Self = Self(65_533);
    pub const SPAWN: Self = Self(65_534);
    pub const NONE: Self = Self(65_535);

    pub const fn is_real(self) -> bool {
        self.0 < Self::FIRST_META.0
    }
}
