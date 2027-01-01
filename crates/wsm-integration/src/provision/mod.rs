//! Building blocks of the unattended macOS install (`wsm install-os`) and of `wsm repair`:
//! reading the screen ([`screen`]), the lines typed into Recovery ([`guest_shell`]), the
//! setup stick and its payload ([`payload`]), the decisions of the long waits ([`policy`]) and
//! the prebuilt orchard-agent ([`agent_asset`]). The driver that combines them with QMP, the
//! VNC screen and wsmd lives in `wsm-cli` (`provision.rs`).
//!
//! The overall design (drive Recovery by keyboard and read a colour verdict from the screen,
//! erase the target by exclusion, `startosinstall`, then an offline first-boot setup from the
//! installed disk's Recovery) follows WSM (https://github.com/mxhm11cr/WSM, Copyright 2026
//! mxhm11cr and WSM contributors, Apache-2.0). See THIRD_PARTY_NOTICES.md.

pub mod account;
pub mod agent_asset;
pub mod guest_shell;
pub mod payload;
pub mod policy;
pub mod screen;
