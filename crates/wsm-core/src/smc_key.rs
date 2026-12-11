//! The Apple SMC "OSK" key that macOS checks at boot.
//!
//! Apple's System Management Controller holds a 64-character key (SMC keys `OSK0` and
//! `OSK1`, 32 characters each). macOS refuses to boot unless the virtual SMC returns it.
//! The key is Apple's text, so Orchard does not ship it: each user supplies their own,
//! read from a Mac they own. See `docs/apple-smc-key.md`.

use std::path::PathBuf;

use sha2::{Digest, Sha256};

/// File (next to `wsm.toml`) that holds the key on one line.
pub const SMC_KEY_FILE_NAME: &str = "apple-smc-key.txt";

/// Environment variable that overrides the key file (handy for CI and containers).
pub const SMC_KEY_ENV: &str = "WSM_APPLE_SMC_KEY";

/// SHA-256 of the key macOS expects. Lets Orchard tell a typo from the real key
/// without containing the key itself.
const EXPECTED_SHA256: &str = "5c0caad0974db5850bfcff8f1ce4839216cac63eea42e33f0b332bbf26f9c443";

/// Placeholder used in previews when no key is configured. QEMU starts with it, but
/// macOS would not boot, so `wsm start` refuses instead.
pub const SMC_KEY_PLACEHOLDER: &str = "MISSING-APPLE-SMC-KEY-SEE-docs-apple-smc-key-md";

#[derive(Debug, thiserror::Error)]
pub enum SmcKeyError {
    #[error(
        "the Apple SMC key is not set up.\n\
         macOS needs the 64-character key from a Mac's SMC (keys OSK0 + OSK1) to boot, and \
         Orchard does not ship it.\n\
         Put it on one line in {path}\n\
         (or set {env}). Where to get it, with or without a Mac: https://christophervr.github.io/wsm-rs/apple-smc-key/",
        path = .0.display(),
        env = SMC_KEY_ENV
    )]
    Missing(PathBuf),
    #[error(
        "the Apple SMC key in {source_name} is not the key macOS expects ({reason}). \
         See https://christophervr.github.io/wsm-rs/apple-smc-key/"
    )]
    Invalid { source_name: String, reason: String },
}

/// Where `wsm` looks for the key file: next to the default `wsm.toml`.
pub fn smc_key_path() -> PathBuf {
    let cfg = crate::config::default_config_path();
    cfg.parent()
        .map(|d| d.join(SMC_KEY_FILE_NAME))
        .unwrap_or_else(|| PathBuf::from(SMC_KEY_FILE_NAME))
}

/// Load and check the key: `WSM_APPLE_SMC_KEY` first, then the key file.
pub fn load_apple_smc_key() -> Result<String, SmcKeyError> {
    if let Ok(v) = std::env::var(SMC_KEY_ENV)
        && !v.trim().is_empty()
    {
        return validate(v.trim(), SMC_KEY_ENV);
    }
    let path = smc_key_path();
    match std::fs::read_to_string(&path) {
        Ok(text) => {
            let key = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
            if key.is_empty() {
                return Err(SmcKeyError::Missing(path));
            }
            validate(key, &path.display().to_string())
        }
        Err(_) => Err(SmcKeyError::Missing(path)),
    }
}

/// Check a candidate key. Accepts the 64 characters as text, or as the 128 hex digits that
/// SMC tools print (spaces allowed), and returns the text form.
pub fn validate(candidate: &str, source_name: &str) -> Result<String, SmcKeyError> {
    let invalid = |reason: &str| SmcKeyError::Invalid {
        source_name: source_name.to_string(),
        reason: reason.to_string(),
    };
    let compact: String = candidate.chars().filter(|c| !c.is_whitespace()).collect();
    let key = if compact.len() == 128 && compact.chars().all(|c| c.is_ascii_hexdigit()) {
        let bytes: Vec<u8> = (0..128)
            .step_by(2)
            .map(|i| u8::from_str_radix(&compact[i..i + 2], 16).unwrap_or(0))
            .collect();
        String::from_utf8(bytes).map_err(|_| invalid("hex digits do not decode to text"))?
    } else {
        candidate.to_string()
    };
    if key.len() != 64 || !key.chars().all(|c| c.is_ascii_graphic()) {
        return Err(invalid(&format!(
            "expected 64 printable characters, got {}",
            key.chars().count()
        )));
    }
    let digest = Sha256::digest(key.as_bytes());
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    if hex != EXPECTED_SHA256 {
        return Err(invalid("checksum mismatch, check for typos"));
    }
    Ok(key)
}

/// One line for `wsm doctor`.
pub fn smc_key_status() -> String {
    match load_apple_smc_key() {
        Ok(_) => "READY".into(),
        Err(SmcKeyError::Missing(p)) => format!("MISSING (put it in {}; see https://christophervr.github.io/wsm-rs/apple-smc-key/)", p.display()),
        Err(e @ SmcKeyError::Invalid { .. }) => format!("INVALID ({e})"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_wrong_length_and_wrong_key() {
        assert!(matches!(validate("short", "t"), Err(SmcKeyError::Invalid { .. })));
        let wrong = "x".repeat(64);
        let err = validate(&wrong, "t").unwrap_err().to_string();
        assert!(err.contains("checksum mismatch"), "{err}");
    }

    #[test]
    fn hex_form_is_decoded_before_checking() {
        // 64 'x' characters as hex: decodes fine, then fails only the checksum.
        let hex = "78".repeat(64);
        let err = validate(&hex, "t").unwrap_err().to_string();
        assert!(err.contains("checksum mismatch"), "{err}");
        let spaced = "78 ".repeat(64);
        let err = validate(&spaced, "t").unwrap_err().to_string();
        assert!(err.contains("checksum mismatch"), "{err}");
    }

    #[test]
    fn missing_message_points_to_the_guide() {
        let msg = SmcKeyError::Missing(PathBuf::from("/cfg/apple-smc-key.txt")).to_string();
        assert!(msg.contains("christophervr.github.io/wsm-rs/apple-smc-key/"));
        assert!(msg.contains(SMC_KEY_ENV));
    }
}
