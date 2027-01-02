// SPDX-License-Identifier: AGPL-3.0-only
//! **Yagra-base — the database layer under `yagra-core`** (ADR-202 Inc.5).
//!
//! What every part of core stands on: the PostgreSQL repositories (`repo`), the folder tree
//! (`groups`), the outbound HTTP client (`http`) and TLS configuration (`tls`), sealed monitoring credentials (`secrets`, `sealed_row`), how an enum is stored
//! (`stored_enum`), the reserved seed ids (`seed_ids`), and the two process-wide signals a write
//! raises (`config_gen`, `change_feed`).
//!
//! **It names nothing above it, and the compiler holds that.** It used to be a folder in core,
//! where `repo/guards.rs` searched the text for an upward import; as its own crate it cannot
//! depend on `yagra-core`, so the import does not compile. A type a repository needs lives here
//! and its domain module imports it from here (`repo::adjacency_settings`,
//! `groups::org_group_id`).
//!
//! ⚠️ **The checks that speak for the whole program live in core**, in
//! `yagra-core/src/program_guards.rs`, and read this crate's sources beside core's. A check that
//! reads only one crate quietly stops seeing the other — which is exactly what splitting a crate
//! does to a check written before the split. A check about one module of this crate stays here
//! and reads through this crate's own `module_source`.
//!
//! Behind the `test-util` feature: the real-PostgreSQL convention (`pgtest`), the table
//! vocabulary (`sql_tables`) and the test-only reads callers' tests use (`repo::MIGRATIONS` and
//! the ordered readers). Core enables it from dev-dependencies only.

/// Replacing a file so that no reader ever sees half of it (ADR-184).
pub mod atomic_file;
pub mod change_feed;
pub mod config_backup;
pub mod config_copy;
pub mod config_gen;
pub mod config_remote;
pub mod config_rule;
pub mod config_save;
/// What every integration that imports devices from a cloud service decides the same way (ADR-299).
pub mod device_import;
pub mod groups;
/// The outbound HTTP client core and its integrations build (ADR-184). Apart from
/// `yagra-transport`, whose clients talk to monitored devices under the operator's TLS policy.
pub mod http;
#[cfg(any(test, feature = "test-util"))]
pub mod httpfake;
#[cfg(test)]
mod module_source;
/// CDP/LLDP adjacency: the current neighbour set per node and its append-on-change history.
pub mod neighbors;
pub mod pem;
#[cfg(any(test, feature = "test-util"))]
pub mod pgtest;
pub mod repo;
pub mod sealed_row;
pub mod secrets;
pub mod seed_ids;
#[cfg(any(test, feature = "test-util"))]
pub mod sql_tables;
pub mod stored_enum;
pub mod tag_catalog;
/// The TLS client configuration for the outbound connections that are not HTTP: syslog over TLS
/// and directory sign-in. Beside `http` for the same reason.
pub mod tls;
pub mod wall_clock;

/// What `token_enum!` expands to needs, reachable from a crate that does not name it.
#[doc(hidden)]
pub mod __private {
    pub use tracing;
}
