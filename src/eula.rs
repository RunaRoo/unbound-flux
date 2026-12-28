//! Optional distribution-time EULA gate.
//!
//! `main.rs` deliberately knows only whether startup may continue. The full
//! canonical documents and all validation/regeneration policy live here.

use anyhow::{Context, Result};
use std::{fs, path::Path};

const EULA_FILE: &str = "eula.txt";
const LICENSE_FILE: &str = "LICENSE.txt";
const CANONICAL_EULA: &str = include_str!("eula.txt");
const CANONICAL_LICENSE: &str = include_str!("../LICENSE.txt");
const FALSE_SETTING: &str = "eula = false";
const TRUE_SETTING: &str = "eula = true";

/// Ensure the distribution EULA is current and accepted.
///
/// Returns `true` only for the exact current template with the single allowed
/// `eula = false` -> `eula = true` mutation. Any other file is replaced with
/// the current unaccepted template, so stale or edited EULAs cannot silently
/// carry acceptance into a different set of terms.
pub fn ensure_accepted() -> Result<bool> {
    ensure_license()?;

    let eula_path = Path::new(EULA_FILE);
    if !eula_path.exists() {
        write_canonical_eula(eula_path)?;
        print_first_startup_notice();
        return Ok(false);
    }

    let actual = fs::read_to_string(eula_path)
        .with_context(|| format!("read {EULA_FILE}"))?;
    let actual = normalize(&actual);
    let canonical_false = normalize(CANONICAL_EULA);
    let canonical_true = canonical_false.replacen(FALSE_SETTING, TRUE_SETTING, 1);

    if actual == canonical_true {
        return Ok(true);
    }
    if actual == canonical_false {
        print_acceptance_notice();
        return Ok(false);
    }

    write_canonical_eula(eula_path)?;
    println!("Invalid or outdated {EULA_FILE}. A fresh copy has been generated.");
    println!("Please review {LICENSE_FILE} and {EULA_FILE}, then set 'eula = true' if you agree.");
    Ok(false)
}

fn ensure_license() -> Result<()> {
    let path = Path::new(LICENSE_FILE);
    let expected = normalize(CANONICAL_LICENSE);
    let current = if path.exists() {
        Some(normalize(&fs::read_to_string(path).with_context(|| format!("read {LICENSE_FILE}"))?))
    } else {
        None
    };
    if current.as_deref() != Some(expected.as_str()) {
        fs::write(path, canonical_bytes(CANONICAL_LICENSE))
            .with_context(|| format!("write canonical {LICENSE_FILE}"))?;
    }
    Ok(())
}

fn write_canonical_eula(path: &Path) -> Result<()> {
    fs::write(path, canonical_bytes(CANONICAL_EULA))
        .with_context(|| format!("write canonical {}", path.display()))
}

fn print_first_startup_notice() {
    println!("Flux requires acceptance of its software license before first startup.");
    println!("Created {LICENSE_FILE} and {EULA_FILE}.");
    print_acceptance_notice();
}

fn print_acceptance_notice() {
    println!("Review {LICENSE_FILE} and {EULA_FILE}, then set 'eula = true' to continue.");
}

fn normalize(text: &str) -> String {
    text.replace("\r\n", "\n")
        .replace('\r', "\n")
        .trim_end_matches('\n')
        .to_owned()
}

fn canonical_bytes(text: &str) -> Vec<u8> {
    let mut normalized = normalize(text);
    normalized.push('\n');
    normalized.into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_eula_has_exactly_one_acceptance_setting() {
        assert_eq!(CANONICAL_EULA.matches(FALSE_SETTING).count(), 1);
        assert_eq!(CANONICAL_EULA.matches(TRUE_SETTING).count(), 0);
    }

    #[test]
    fn newline_normalization_accepts_cross_platform_template() {
        let windows = CANONICAL_EULA.replace('\n', "\r\n");
        assert_eq!(normalize(&windows), normalize(CANONICAL_EULA));
    }
}
