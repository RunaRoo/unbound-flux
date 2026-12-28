use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FluxErrorCode {
    Panic,
    Fatal,
    Configuration,
    LuaBackend,
    ModApi,
    Plugin,
    Network,
    Assets,
    World,
    NativeBridge,
    SpinApi,
}

impl FluxErrorCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Panic => "FLX-CORE-0001",
            Self::Fatal => "FLX-CORE-0002",
            Self::Configuration => "FLX-CFG-1001",
            Self::LuaBackend => "FLX-LUA-2001",
            Self::ModApi => "FLX-MOD-3001",
            Self::Plugin => "FLX-PLG-4001",
            Self::Network => "FLX-NET-5001",
            Self::Assets => "FLX-AST-5501",
            Self::World => "FLX-WLD-6001",
            Self::NativeBridge => "FLX-NAT-7001",
            Self::SpinApi => "FLX-SPIN-8001",
        }
    }
}

impl fmt::Display for FluxErrorCode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

pub fn classify_fatal(error: &anyhow::Error) -> FluxErrorCode {
    let text = format!("{error:#}").to_ascii_lowercase();
    if text.contains("config") || text.contains("toml") {
        FluxErrorCode::Configuration
    } else if text.contains("lua") || text.contains("luau") || text.contains("luars") {
        FluxErrorCode::LuaBackend
    } else if text.contains("mod api") || text.contains("modapi") {
        FluxErrorCode::ModApi
    } else if text.contains("plugin") {
        FluxErrorCode::Plugin
    } else if text.contains("network") || text.contains("packet") || text.contains("connection") {
        FluxErrorCode::Network
    } else if text.contains("asset") || text.contains("sbasset6") || text.contains("packed") {
        FluxErrorCode::Assets
    } else if text.contains("world") || text.contains("sector") || text.contains("tile") {
        FluxErrorCode::World
    } else if text.contains("vanilla") || text.contains("native") || text.contains("ffi") {
        FluxErrorCode::NativeBridge
    } else if text.contains("spin") {
        FluxErrorCode::SpinApi
    } else {
        FluxErrorCode::Fatal
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_subsystem_context() {
        assert_eq!(
            classify_fatal(&anyhow::anyhow!("world sector commit failed")),
            FluxErrorCode::World,
        );
        assert_eq!(
            classify_fatal(&anyhow::anyhow!("packet decoder failed")),
            FluxErrorCode::Network,
        );
        assert_eq!(
            classify_fatal(&anyhow::anyhow!("packed asset index failed")),
            FluxErrorCode::Assets,
        );
    }
}
