//! Self-updates on Windows (architecture §12.2; plan
//! `docs/plan/2026-11-06-m6-gap-audit.md` §4.3):
//!
//! - [`check`] (PK-win-upd-1): the scheduled and manual signed checks and
//!   the notification, in the service or the portable build, with the
//!   same window, policy, check request and trust file as on Unix, and
//!   which artifact this installation would take (the MSI or the portable
//!   zip).
//! - [`msi`] and [`helper`] (PK-win-upd-2, PK-win-upd-3): the MSI install
//!   through the update helper, its probation, rollback ([`rollback`]) and
//!   resume; [`history`] records the helper's outcomes.
//! - [`signer`]: which key signed an installed version, for a notice.
//! - [`portable`] (PK-win-portable-upd): the portable build's own install
//!   and rollback.
//!
//! Installing automatically (X-win-auto-install) runs in [`check`]'s loop,
//! through the same install steps. A manual Roll back of the MSI
//! (X-win-upd-manual-rollback-2) is a `rollback` request to the helper.
//! Not built yet (`not_built_yet`): the portable build's manual Roll back,
//! and Install at the next window, its own follow-up.
//!
//! It compiles and is tested on every OS; only the system side of
//! [`check::signals`] is Windows-only.

pub mod check;
pub mod helper;
pub mod history;
pub mod msi;
pub mod portable;
pub mod rollback;
pub mod signer;
