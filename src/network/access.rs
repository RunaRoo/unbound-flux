//! Server-owned admission and moderation; client identity is not authentication.
use crate::{config::NetworkConfig, session::SessionSnapshot};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    net::IpAddr,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Selector {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uuid: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nickname: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ip: Option<IpAddr>,
}
impl Selector {
    pub fn parse(value: &str) -> Result<Self> {
        let value = value.trim();
        if let Some(v) = value.strip_prefix("uuid:") {
            return Self::validate(Self {
                uuid: Some(v.into()),
                ..Self::default()
            });
        }
        if let Some(v) = value.strip_prefix("ip:") {
            return Self::validate(Self {
                ip: Some(v.parse()?),
                ..Self::default()
            });
        }
        if let Some(v) = value.strip_prefix("nickname:") {
            return Self::validate(Self {
                nickname: Some(v.into()),
                ..Self::default()
            });
        }
        if let Ok(ip) = value.parse() {
            return Self::validate(Self {
                ip: Some(ip),
                ..Self::default()
            });
        }
        if uuid(value).is_ok() {
            return Self::validate(Self {
                uuid: Some(value.into()),
                ..Self::default()
            });
        }
        Self::validate(Self {
            nickname: Some(value.into()),
            ..Self::default()
        })
    }
    fn validate(mut value: Self) -> Result<Self> {
        if let Some(v) = &value.uuid {
            value.uuid = Some(uuid(v)?);
        }
        if let Some(v) = &value.nickname {
            let v = v.trim();
            if v.is_empty() || v.len() > 256 || v.chars().any(char::is_control) {
                bail!("invalid nickname selector");
            }
            value.nickname = Some(v.to_owned());
        }
        value.ip = value.ip.map(canonical_ip);
        if value.uuid.is_none() && value.nickname.is_none() && value.ip.is_none() {
            bail!("empty identity selector");
        }
        Ok(value)
    }
    /// `ip` is absent for the host's own player.
    pub fn matches(&self, id: &str, name: &str, ip: impl Into<Option<IpAddr>>) -> bool {
        let ip = ip.into();
        self.uuid
            .as_ref()
            .is_none_or(|v| uuid(id).is_ok_and(|id| &id == v))
            && self
                .nickname
                .as_ref()
                .is_none_or(|v| v.eq_ignore_ascii_case(name))
            && self.ip.is_none_or(|v| ip.is_some_and(|ip| canonical_ip(v) == canonical_ip(ip)))
    }
    pub fn from_session(s: &SessionSnapshot) -> Result<Self> {
        Self::validate(Self {
            uuid: s.player_uuid.clone(),
            ..Self::default()
        })
    }
}
fn canonical_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v) => v.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(ip),
        _ => ip,
    }
}
pub fn uuid(value: &str) -> Result<String> {
    let value = value.replace('-', "").to_ascii_lowercase();
    if value.len() != 32 || !value.bytes().all(|v| v.is_ascii_hexdigit()) {
        bail!("UUID must contain 32 hexadecimal digits");
    }
    Ok(value)
}
pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ban {
    pub selector: Selector,
    #[serde(default)]
    pub nickname: Option<String>,
    pub reason: String,
    pub issued_by: String,
    pub issued_at: u64,
    pub expires_at: Option<u64>,
}
impl Ban {
    pub fn active(&self, time: u64) -> bool {
        self.expires_at.is_none_or(|end| end > time)
    }
    pub fn message(&self, time: u64) -> String {
        let reason = if self.reason.is_empty() {
            "No reason specified"
        } else {
            &self.reason
        };
        match self.expires_at {
            Some(end) => format!(
                "You are temporarily banned for {}. Reason: {reason}",
                format_duration(end.saturating_sub(time))
            ),
            None => format!("You are banned. Reason: {reason}"),
        }
    }
}
struct Lists {
    whitelist: Vec<Selector>,
    blocklist: Vec<Selector>,
    bans: Vec<Ban>,
}
pub struct AccessStore {
    directory: PathBuf,
    whitelist: bool,
    blacklist: bool,
    lists: Mutex<Lists>,
}
impl AccessStore {
    pub fn load(config: &NetworkConfig) -> Result<Self> {
        if config.enable_whitelist && config.enable_blacklist {
            bail!("enable_whitelist and enable_blacklist cannot both be true");
        }
        let directory = PathBuf::from(&config.access_directory);
        fs::create_dir_all(&directory)?;
        let lists = load_lists(&directory)?;
        Ok(Self {
            directory,
            whitelist: config.enable_whitelist,
            blacklist: config.enable_blacklist,
            lists: Mutex::new(lists),
        })
    }
    pub fn reload(&self) -> Result<()> {
        let lists = load_lists(&self.directory)?;
        *self
            .lists
            .lock()
            .map_err(|_| anyhow::anyhow!("access registry poisoned"))? = lists;
        Ok(())
    }
    pub fn check(&self, id: &str, name: &str, ip: impl Into<Option<IpAddr>>, time: u64) -> Result<()> {
        let ip = ip.into();
        let lists = self
            .lists
            .lock()
            .map_err(|_| anyhow::anyhow!("access registry poisoned"))?;
        if let Some(b) = lists
            .bans
            .iter()
            .find(|b| b.active(time) && b.selector.matches(id, name, ip))
        {
            bail!("{}", b.message(time));
        }
        if self.blacklist && lists.blocklist.iter().any(|v| v.matches(id, name, ip)) {
            bail!("Connection denied by blocklist");
        }
        if self.whitelist && !lists.whitelist.iter().any(|v| v.matches(id, name, ip)) {
            bail!("Player is not on the whitelist");
        }
        Ok(())
    }
    pub fn ban(&self, mut ban: Ban) -> Result<()> {
        ban.selector = Selector::validate(ban.selector)?;
        single_selector(&ban.selector)?;
        validate_reason(&ban.reason)?;
        if ban.expires_at.is_some_and(|end| end <= ban.issued_at) {
            bail!("ban expiry must follow issue time");
        }
        let mut lists = self
            .lists
            .lock()
            .map_err(|_| anyhow::anyhow!("access registry poisoned"))?;
        let mut next = lists.bans.clone();
        next.retain(|v| v.selector != ban.selector);
        next.push(ban);
        self.persist(&next)?;
        lists.bans = next;
        Ok(())
    }
    pub fn pardon(&self, selector: &Selector) -> Result<usize> {
        let mut lists = self
            .lists
            .lock()
            .map_err(|_| anyhow::anyhow!("access registry poisoned"))?;
        let mut next = lists.bans.clone();
        // Pardon removes entries containing the requested field(s), including
        // combined UUID/name records. Admission list membership stays separate.
        next.retain(|b| {
            !((selector.uuid.is_none() || selector.uuid == b.selector.uuid)
                && (selector.nickname.is_none()
                    || selector
                        .nickname
                        .as_ref()
                        .zip(b.selector.nickname.as_ref().or(b.nickname.as_ref()))
                        .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b)))
                && (selector.ip.is_none() || selector.ip == b.selector.ip))
        });
        let removed = lists.bans.len() - next.len();
        if selector.nickname.is_some() && removed > 1 {
            bail!("Ambiguous banned nickname; use uuid:<uuid> to pardon one identity");
        }
        if removed > 0 {
            self.persist(&next)?;
            lists.bans = next;
        }
        Ok(removed)
    }
    fn persist(&self, bans: &[Ban]) -> Result<()> {
        crate::world::w2::repository::write_json_atomic(
            &self.directory.join("banned.json"),
            &bans,
            4 * 1024 * 1024,
        )
    }
}
fn selectors(path: &Path) -> Result<Vec<Selector>> {
    let values: Vec<serde_json::Value> = read(path)?;
    values
        .into_iter()
        .map(|v| {
            if let Some(s) = v.as_str() {
                Selector::parse(s)
            } else {
                Selector::validate(serde_json::from_value(v)?)
            }
        })
        .collect()
}
fn read<T: serde::de::DeserializeOwned + Default>(path: &Path) -> Result<T> {
    if !path.exists() {
        return Ok(T::default());
    }
    if fs::metadata(path)?.len() > 4 * 1024 * 1024 {
        bail!("access file exceeds 4 MiB: {}", path.display());
    }
    serde_json::from_slice(&fs::read(path)?).with_context(|| format!("parse {}", path.display()))
}
fn load_lists(directory: &Path) -> Result<Lists> {
    if directory.join("admins.json").exists() {
        tracing::warn!(path = %directory.join("admins.json").display(),
            "admins.json is ignored; Vanilla admin eligibility comes from network.server_users / anonymous_connections_are_admin");
    }
    let mut bans: Vec<Ban> = read(&directory.join("banned.json"))?;
    for b in &mut bans {
        b.selector = Selector::validate(b.selector.clone())?;
        single_selector(&b.selector)?;
        validate_reason(&b.reason)?;
        if b.expires_at.is_some_and(|end| end <= b.issued_at) {
            bail!("ban expiry must follow issue time");
        }
    }
    let whitelist = selectors(&directory.join("whitelist.json"))?;
    let blocklist = selectors(&directory.join("blocklist.json"))?;
    for entry in whitelist.iter().chain(&blocklist) {
        single_selector(entry)?;
    }
    Ok(Lists {
        whitelist,
        blocklist,
        bans,
    })
}
fn single_selector(s: &Selector) -> Result<()> {
    if usize::from(s.uuid.is_some())
        + usize::from(s.nickname.is_some())
        + usize::from(s.ip.is_some())
        != 1
    {
        bail!(
            "admission/ban entries must contain exactly one selector; use separate entries for alternatives"
        );
    }
    Ok(())
}
pub fn format_duration(mut seconds: u64) -> String {
    let mut value = String::new();
    for (unit, factor) in [("d", 86400), ("h", 3600), ("m", 60), ("s", 1)] {
        let amount = seconds / factor;
        seconds %= factor;
        if amount > 0 {
            value.push_str(&format!("{amount}{unit}"));
        }
    }
    if value.is_empty() {
        "0s".into()
    } else {
        value
    }
}
pub fn validate_reason(reason: &str) -> Result<()> {
    if reason.len() > 512 || reason.chars().any(char::is_control) {
        bail!("reason must contain at most 512 bytes and no control characters");
    }
    Ok(())
}
pub fn duration(input: &str) -> Result<u64> {
    let mut amount = 0u64;
    let mut total = 0u64;
    let mut digits = false;
    for c in input.chars() {
        if let Some(d) = c.to_digit(10) {
            amount = amount
                .checked_mul(10)
                .and_then(|v| v.checked_add(u64::from(d)))
                .context("duration overflow")?;
            digits = true;
            continue;
        }
        let factor = match c {
            's' => 1,
            'm' => 60,
            'h' => 3600,
            'd' => 86400,
            _ => bail!("duration units: s, m, h, d"),
        };
        if !digits {
            bail!("missing duration amount");
        }
        total = total
            .checked_add(amount.checked_mul(factor).context("duration overflow")?)
            .context("duration overflow")?;
        amount = 0;
        digits = false;
    }
    if digits || total == 0 || total > 366 * 86400 {
        bail!("duration must be positive, use e.g. 10m or 1h30m; maximum 366d");
    }
    Ok(total)
}
pub fn challenge_hash(password: &str, account: &str, salt: &[u8]) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    hash.update(password.as_bytes());
    hash.update(account.as_bytes());
    hash.update(salt);
    hash.finalize().into()
}
pub fn digest_equal(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |v, (a, b)| v | (a ^ b)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> (PathBuf, NetworkConfig) {
        let dir = std::env::temp_dir().join(format!(
            "flux-access-{}-{}",
            crate::runtime::process_id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let config = NetworkConfig {
            access_directory: dir.to_string_lossy().into(),
            ..NetworkConfig::default()
        };
        (dir, config)
    }
    fn ban() -> Ban {
        Ban {
            selector: Selector::parse("uuid:00112233445566778899aabbccddeeff").unwrap(),
            nickname: Some("Alice".into()),
            reason: "Testing".into(),
            issued_by: "console-root".into(),
            issued_at: 100,
            expires_at: Some(200),
        }
    }
    #[test]
    fn temporary_ban_survives_reload_and_expires_at_exact_deadline() {
        let (dir, cfg) = fixture();
        let store = AccessStore::load(&cfg).unwrap();
        store.ban(ban()).unwrap();
        drop(store);
        let store = AccessStore::load(&cfg).unwrap();
        let ip = "127.0.0.1".parse::<IpAddr>().unwrap();
        assert!(store
            .check("00112233445566778899aabbccddeeff", "Renamed", ip, 199)
            .unwrap_err()
            .to_string()
            .contains("1s"));
        assert!(store
            .check("00112233445566778899aabbccddeeff", "Renamed", ip, 200)
            .is_ok());
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn offline_nickname_pardon_removes_uuid_ban_without_touching_whitelist() {
        let (dir, mut cfg) = fixture();
        cfg.enable_whitelist = true;
        fs::write(dir.join("whitelist.json"), br#"["Alice"]"#).unwrap();
        let store = AccessStore::load(&cfg).unwrap();
        store.ban(ban()).unwrap();
        assert!(store
            .check(
                "00112233445566778899aabbccddeeff",
                "Alice",
                "127.0.0.1".parse::<IpAddr>().unwrap(),
                150
            )
            .is_err());
        assert_eq!(store.pardon(&Selector::parse("alice").unwrap()).unwrap(), 1);
        let store = AccessStore::load(&cfg).unwrap();
        assert!(store
            .check(
                "00112233445566778899aabbccddeeff",
                "Alice",
                "127.0.0.1".parse::<IpAddr>().unwrap(),
                150
            )
            .is_ok());
        assert!(store
            .check(
                "00112233445566778899aabbccddeeff",
                "Bob",
                "127.0.0.1".parse::<IpAddr>().unwrap(),
                150
            )
            .is_err());
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn ambiguous_historical_nickname_requires_uuid() {
        let (dir, cfg) = fixture();
        let store = AccessStore::load(&cfg).unwrap();
        let first = ban();
        let mut second = first.clone();
        second.selector.uuid = Some("ffeeddccbbaa99887766554433221100".into());
        store.ban(first.clone()).unwrap();
        store.ban(second).unwrap();
        assert!(store.pardon(&Selector::parse("alice").unwrap()).is_err());
        assert_eq!(store.pardon(&first.selector).unwrap(), 1);
        assert_eq!(store.pardon(&Selector::parse("alice").unwrap()).unwrap(), 1);
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn malformed_reload_preserves_previous_admission_policy() {
        let (dir, mut cfg) = fixture();
        cfg.enable_blacklist = true;
        fs::write(dir.join("blocklist.json"), br#"["Alice"]"#).unwrap();
        let store = AccessStore::load(&cfg).unwrap();
        fs::write(dir.join("blocklist.json"), b"garbage").unwrap();
        assert!(store.reload().is_err());
        assert!(store
            .check(
                "00112233445566778899aabbccddeeff",
                "Alice",
                "127.0.0.1".parse::<IpAddr>().unwrap(),
                150
            )
            .is_err());
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn ambiguous_policies_are_rejected_and_admins_json_is_ignored() {
        let (dir, mut cfg) = fixture();
        cfg.enable_blacklist = true;
        cfg.enable_whitelist = true;
        assert!(AccessStore::load(&cfg).is_err());
        cfg.enable_blacklist = false;
        cfg.enable_whitelist = false;
        fs::write(dir.join("admins.json"), br#"["Alice"]"#).unwrap();
        assert!(AccessStore::load(&cfg).is_ok(), "legacy admins.json no longer gates startup");
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn combined_selector_requires_both_fields_and_ipv4_mapped_addresses_match() {
        let selector = Selector::validate(Selector {
            uuid: Some("00112233-4455-6677-8899-aabbccddeeff".into()),
            nickname: Some("Alice".into()),
            ip: None,
        })
        .unwrap();
        let ip = "127.0.0.1".parse::<IpAddr>().unwrap();
        assert!(selector.matches("00112233445566778899AABBCCDDEEFF", "alice", ip));
        assert!(!selector.matches("00112233445566778899aabbccddeeff", "Bob", ip));
        assert!(Selector::parse("ip:127.0.0.1").unwrap().matches(
            "",
            "",
            "::ffff:127.0.0.1".parse::<IpAddr>().unwrap()
        ));
    }
    #[test]
    fn duration_rejects_overflows_and_invalid_units() {
        assert_eq!(duration("1h30m").unwrap(), 5400);
        assert_eq!(duration("2d10m").unwrap(), 173400);
        assert_eq!(format_duration(5401), "1h30m1s");
        for value in [
            "",
            "0s",
            "1",
            "1y",
            "-1h",
            "99999999999999999999999h",
            "367d",
        ] {
            assert!(duration(value).is_err(), "{value}");
        }
    }
    #[test]
    fn vanilla_password_hash_is_utf8_password_account_salt_and_not_replayable() {
        let expected = "2129d00ed778a069ce79f49b6f4cf89eb42290d54949c853bc7ab06052aed0f1";
        let hash = challenge_hash("test-password", "Admin", b"salt");
        let actual = hash.iter().map(|b| format!("{b:02x}")).collect::<String>();
        // Expected digest independently computed with Python hashlib and checked against Vanilla.
        assert_eq!(actual, expected);
        assert!(!digest_equal(
            &hash,
            &challenge_hash("test-password", "Admin", b"new-salt")
        ));
        assert!(!digest_equal(
            &hash,
            &challenge_hash("wrong", "Admin", b"salt")
        ));
    }
    #[test]
    fn malformed_selectors_and_control_characters_are_rejected() {
        assert!(Selector::parse("uuid:../../player").is_err());
        assert!(Selector::parse("nickname:").is_err());
        assert!(validate_reason("reason\nOK").is_err());
    }
}
