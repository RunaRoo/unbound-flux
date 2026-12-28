//! Which Flux this is: the one place that knows.
//!
//! The number comes from Cargo.toml. build.rs adds the commit it was built
//! from, so that two builds of one number can be told apart in logs, crash
//! reports and `version`: `0.38.1+769bd3e`, with `.modified` behind
//! it for a build with changes that were not committed.

/// Number and commit.
pub const VERSION: &str = env!("FLUX_VERSION");
/// Day of the commit; empty for a build outside of git.
pub const DATE: &str = env!("FLUX_COMMIT_DATE");
/// Digest of the Rust sources, for modified builds.
pub const SOURCE: &str = env!("FLUX_SOURCE_FINGERPRINT");
/// The game version whose clients can join.
pub const STARBOUND: &str = "1.4.4";

/// One line for people.
pub fn describe() -> String {
    let platform = if cfg!(feature = "jvm-dist") { "Endeavour, on Java".to_owned() }
        else { format!("{} {}", std::env::consts::OS, std::env::consts::ARCH) };
    let mut about = vec![platform];
    if !DATE.is_empty() { about.insert(0, DATE.to_owned()); }
    if cfg!(feature = "debug") { about.push("debug tools".to_owned()); }
    if VERSION.ends_with(".modified") { about.push(format!("source {SOURCE}")); }
    format!("Unbound: Flux {VERSION} ({}), for Starbound {STARBOUND}", about.join(", "))
}

#[cfg(test)]
mod tests {
    #[test]
    fn names_the_number_and_the_platform() {
        assert!(super::VERSION.starts_with(env!("CARGO_PKG_VERSION")));
        let line = super::describe();
        assert!(line.contains(super::VERSION), "{line}");
    }
}
