//! The macOS account Orchard created, stored privately on the host.

use std::path::Path;

use anyhow::Result;
use wsm_core::setup_state;

use super::payload;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AccountFile {
    pub user: String,
    pub password: String,
}

/// Read the account created at setup. Signing in must never generate a new password.
pub fn load_account(data_dir: &Path) -> Option<AccountFile> {
    let text = std::fs::read(setup_state::account_file_path(data_dir)).ok()?;
    let acc: AccountFile = serde_json::from_slice(&text).ok()?;
    (payload::is_valid_user_name(&acc.user) && !acc.password.is_empty()).then_some(acc)
}

/// Write the account file, readable only by the user. A write that fails leaves the old one.
pub fn save_account(data_dir: &Path, account: &AccountFile) -> Result<()> {
    let path = setup_state::account_file_path(data_dir);
    if let Some(dir) = path.parent() {
        wsm_core::create_private_dir(dir)?;
    }
    let new = path.with_extension("json.new");
    let written = crate::write_private_file(&new, &serde_json::to_vec_pretty(account)?)
        .and_then(|()| std::fs::rename(&new, &path));
    if written.is_err() {
        let _ = std::fs::remove_file(&new);
    }
    Ok(written?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_saved_account_replaces_the_old_one_and_stays_private() {
        let dir = std::env::temp_dir().join(format!("wsm-save-account-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for password in ["a-long-first-password", "short"] {
            let account = AccountFile { user: "orchard".into(), password: password.into() };
            save_account(&dir, &account).unwrap();
            assert_eq!(load_account(&dir), Some(account));
        }
        let path = setup_state::account_file_path(&dir);
        assert_eq!(std::fs::read_dir(path.parent().unwrap()).unwrap().count(), 1, "no copy is left");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
