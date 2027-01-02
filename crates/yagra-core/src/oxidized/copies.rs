// SPDX-License-Identifier: AGPL-3.0-only
//! Keeps a blanked copy of every backed-up node's newest configuration, which is what the search
//! across the fleet reads (ADR-301).
//!
//! Once a minute it copies the nodes whose newest version, or the blanking rules, moved since their
//! copy was written. The first run after an upgrade is the same work for every node. Leader-only:
//! two cores would read the same versions and write the same rows.

use std::sync::Arc;
use std::time::Duration;

use yagra_alert::action::AlertSink;
use yagra_base::config_backup::ConfigBackupRepo;
use yagra_base::config_rule::ConfigRuleRepo;

use super::client::OxidizedClient;
use crate::alerts::AlertManager;
use crate::mcp::config_text::{redact_lines, RULES_REVISION};

const TICK: Duration = Duration::from_secs(60);

/// A configuration as it is stored for the search: every line kept in its place, secrets blanked.
pub(crate) fn searchable(text: &str) -> String {
    let lines: Vec<String> = redact_lines(text.lines())
        .into_iter()
        .map(|(line, _)| line)
        .collect();
    lines.join("\n")
}

/// Timeouts in a row after which oxidized itself is taken to be stuck. One node alone must not end
/// the pass: the nodes after it would never be copied.
const STUCK_AFTER: u32 = 3;

/// Whether a failed read says oxidized is out of reach rather than something about one node.
fn out_of_reach(e: &anyhow::Error, timeouts: &mut u32) -> bool {
    let http = e.downcast_ref::<reqwest::Error>();
    if http.is_some_and(reqwest::Error::is_timeout) {
        *timeouts += 1;
    } else {
        *timeouts = 0;
    }
    http.is_some_and(reqwest::Error::is_connect) || *timeouts >= STUCK_AFTER
}

/// Copy what is due. Stops when oxidized or the database is out of reach; the next tick starts
/// again. A node oxidized has no such version of is passed over, and stays "not searched".
pub(crate) async fn tick(client: &OxidizedClient, repo: &ConfigBackupRepo) -> anyhow::Result<()> {
    repo.drop_unused_copies().await?;
    let (mut gone, mut timeouts) = (0u32, 0u32);
    for due in repo.copies_due(RULES_REVISION).await? {
        match client.version_text(due.node_id, &due.oid).await {
            Ok(Some(text)) => {
                timeouts = 0;
                // Blanking reads every word of a configuration, which can be megabytes.
                let body = tokio::task::spawn_blocking(move || searchable(&text)).await?;
                repo.store_copy(&due, RULES_REVISION, &body).await?;
            }
            Err(e) if out_of_reach(&e, &mut timeouts) => return Err(e),
            Ok(None) | Err(_) => gone += 1,
        }
    }
    if gone > 0 {
        tracing::debug!(
            nodes = gone,
            "config search: oxidized did not give the newest version of some nodes"
        );
    }
    Ok(())
}

/// Runs until cancelled: the copies, then the saved rules over them ([`super::rules`]). One loop, so a
/// new version is checked as soon as it is copied. A changed rule is checked without waiting for the
/// minute, and a failure to copy does not hold the rules back.
pub(crate) async fn run_copy_loop(
    client: Arc<OxidizedClient>,
    repo: Arc<ConfigBackupRepo>,
    rules: Arc<ConfigRuleRepo>,
    alerts: Arc<AlertManager>,
    sink: Arc<dyn AlertSink>,
) {
    let mut every = tokio::time::interval(TICK);
    every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        let copy = tokio::select! {
            _ = every.tick() => true,
            () = super::rules::changed() => false,
        };
        if copy {
            if let Err(e) = tick(&client, &repo).await {
                tracing::warn!(error = %e, "config search: the newest configurations could not be copied");
                metrics::counter!("yagra_oxidized_errors_total", "op" => "copy").increment(1);
            }
        }
        if let Err(e) = super::rules::tick(&rules, &alerts, sink.as_ref()).await {
            tracing::warn!(error = %e, "config rules: the configurations could not be checked");
            metrics::counter!("yagra_oxidized_errors_total", "op" => "rules").increment(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One slow node does not end the pass; an address where nothing listens does.
    #[tokio::test]
    async fn only_an_unreachable_oxidized_ends_the_pass() {
        let slow = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let get = |addr: String| async move {
            let client = reqwest::Client::builder()
                .timeout(Duration::from_millis(50))
                .build()
                .expect("client");
            let e = client.get(format!("http://{addr}/")).send().await;
            anyhow::Error::from(e.expect_err("no answer"))
        };
        let timeout = get(slow.local_addr().expect("addr").to_string()).await;
        let mut n = 0;
        assert!(!out_of_reach(&timeout, &mut n));
        assert!(!out_of_reach(&anyhow::anyhow!("no such node"), &mut n));
        assert!(!out_of_reach(&timeout, &mut n));
        assert!(!out_of_reach(&timeout, &mut n));
        assert!(out_of_reach(&timeout, &mut n));
        let refused = get("127.0.0.1:9".to_owned()).await;
        assert!(out_of_reach(&refused, &mut 0));
    }

    /// Line numbers must be the ones the Config tab shows, and no secret may be stored — a private
    /// key spread over lines included.
    #[test]
    fn a_copy_keeps_every_line_in_place_and_no_secret() {
        let text = "hostname sw-01\r\nsnmp-server community hunter2 RO\n\
                    -----BEGIN RSA PRIVATE KEY-----\nMIIabc\n-----END RSA PRIVATE KEY-----\nend\n";
        let copy = searchable(text);
        assert_eq!(copy.lines().count(), text.lines().count());
        assert_eq!(copy.lines().nth(5), Some("end"));
        assert!(
            !copy.contains("hunter2") && !copy.contains("MIIabc"),
            "{copy}"
        );
    }
}
