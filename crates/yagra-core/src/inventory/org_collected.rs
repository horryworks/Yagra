// SPDX-License-Identifier: AGPL-3.0-only
//! Which nodes an **organization collector** answers for (ADR-299): a cloud service is asked about a
//! whole organization at once, so no pool poller polls these nodes one by one.
//!
//! 🚨 **One place, because each reader that forgot would be wrong in silence.** The sweep and "poll
//! now" would ping a node whose address is `0.0.0.0` and raise a false outage; pool coverage would
//! blame a pool that never polled it; the stale-check sweep would close alerts of a node whose
//! readings may be days apart. Nothing the compiler checks says so, and each used to name the
//! Meraki table itself. A second service is added to [`OrgCollected`], and every reader has it.
//!
//! An imported wireless AP (ADR-064) is **not** here: its controller, itself a polled node, answers
//! for it, so it does depend on a pool, and only the sweep and "poll now" treat it alike.

use std::collections::HashSet;
use std::sync::Arc;

use uuid::Uuid;
use yagra_cloud::devices::CloudDeviceRepo;
use yagra_meraki::MerakiDeviceRepo;

/// The bindings that make a node an organization's. Cheap to clone.
#[derive(Clone)]
pub struct OrgCollected {
    meraki: Arc<MerakiDeviceRepo>,
    cloud: Arc<CloudDeviceRepo>,
}

impl OrgCollected {
    #[must_use]
    pub const fn new(meraki: Arc<MerakiDeviceRepo>, cloud: Arc<CloudDeviceRepo>) -> Self {
        Self { meraki, cloud }
    }

    /// Every such node.
    ///
    /// 🚨 A failed read is an error, never a shorter set: every caller reads "not in it" as "a
    /// pool poller polls this node".
    pub async fn node_ids(&self) -> anyhow::Result<HashSet<Uuid>> {
        let mut ids = self.meraki.node_ids().await?;
        ids.extend(self.cloud.node_ids().await?);
        Ok(ids)
    }

    /// Which of `node_ids` are such nodes. Fails as [`Self::node_ids`] does.
    pub async fn subset(&self, node_ids: &[Uuid]) -> anyhow::Result<HashSet<Uuid>> {
        let mut ids = self.meraki.filter_meraki(node_ids).await?;
        ids.extend(self.cloud.bindings(node_ids).await?.into_keys());
        Ok(ids)
    }

    /// Whether this one node is.
    pub async fn contains(&self, node: Uuid) -> anyhow::Result<bool> {
        Ok(self.meraki.get(node).await?.is_some()
            || self.cloud.bindings(&[node]).await?.contains_key(&node))
    }
}

#[cfg(test)]
mod tests {
    use yagra_common::NodeKind;

    /// Whether [`super::OrgCollected`] reads the binding of this kind. Exhaustive, so a new kind has
    /// to be answered here.
    const fn read_here(kind: NodeKind) -> bool {
        match kind {
            NodeKind::Meraki | NodeKind::Cloud => true,
            NodeKind::Device | NodeKind::Url | NodeKind::Dns | NodeKind::WirelessAp => false,
        }
    }

    /// 🚨 A kind the scheduler must not poll per node is read here, or is the AP its controller
    /// answers for. A new cloud service whose kind says "not per node" while this set does not hold
    /// it would be pinged at `0.0.0.0`.
    #[test]
    fn every_kind_not_polled_per_node_is_in_the_set_or_is_an_ap() {
        for kind in NodeKind::ALL {
            assert_eq!(
                !kind.is_polled_per_node(),
                read_here(kind) || kind == NodeKind::WirelessAp,
                "{kind:?}"
            );
        }
    }
}
