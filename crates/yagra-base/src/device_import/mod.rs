// SPDX-License-Identifier: AGPL-3.0-only
//! What every integration that imports devices from a cloud service decides the same way (ADR-299).
//!
//! These rules were written for Cisco Meraki (ADR-164) and each one was paid for there: a listing
//! that did not finish may not make a device missing, a device an operator deleted is not brought
//! back, an IP range that could not be read is an error and not "no match". A second service gets
//! them by calling them, not by copying them.
//!
//! ⚠️ **Only what does not depend on the service is here.** How a service's API is read, and the
//! tables an integration keeps, stay in that integration's own crate.

pub mod filing;
pub mod state;
pub mod sync;
/// The two rows an import writes for every service: a folder and a node.
pub mod write;
