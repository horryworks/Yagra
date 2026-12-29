// SPDX-License-Identifier: AGPL-3.0-only
//! PEM checks shared by the places that take a pasted certificate (ADR-202 Inc.5).

pub use yagra_common::secret_scan::contains_private_key_block;
