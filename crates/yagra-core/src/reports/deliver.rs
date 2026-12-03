// SPDX-License-Identifier: AGPL-3.0-only
//! **Sending a finished report** to its schedule's notification channels (ADR-279).
//!
//! A webhook gets `{"text": …}` and nothing else (decision 4): Google Chat refuses a key it does
//! not know with a 400, and Slack and Google Chat both read `text`, so one shape reaches both. A
//! mail gets the same text with the subject line. PagerDuty and JSM are refused before this file
//! sees them (`seams.rs::LiveChannels`): a report must not open an incident.
//!
//! Each channel is tried up to three times (decision 8). What happened is written to the run, not
//! to the alert delivery log, whose rows are shaped around an alert.

use super::*;

use std::time::Duration;

use uuid::Uuid;
use yagra_alert::{DedupKey, Notification, Subject};
use yagra_common::{CheckId, NodeId, Severity};

use super::message::{report_message, run_link, window_label, DownNode, MessageInput};
use super::seams::{ChannelProblem, OutChannel};
use crate::alerts::notifications::ChannelKind;

/// Where one run goes: what the schedule says about sending it.
#[derive(Debug, Clone)]
pub struct DeliveryPlan {
    pub schedule_id: Uuid,
    pub channel_ids: Vec<Uuid>,
    pub language: MessageLanguage,
    /// The schedule's zone, for the window the message prints. `None` is UTC.
    pub time_zone: Option<String>,
}

impl DeliveryPlan {
    /// The plan a schedule carries.
    #[must_use]
    pub fn of(schedule: &ReportSchedule) -> Self {
        Self {
            schedule_id: schedule.id,
            channel_ids: schedule.channel_ids.clone(),
            language: schedule.message_language,
            time_zone: schedule.time_zone.clone(),
        }
    }
}

/// The waits before each attempt: at once, then 10 s, then 60 s. None in a test.
#[cfg(not(test))]
const RETRY_DELAYS: [Duration; 3] = [
    Duration::ZERO,
    Duration::from_secs(10),
    Duration::from_secs(60),
];
#[cfg(test)]
const RETRY_DELAYS: [Duration; 3] = [Duration::ZERO; 3];

/// `delivery_error` is shown in a table cell; a long remote answer is cut.
const ERROR_MAX: usize = 500;

fn problem_text(p: ChannelProblem) -> &'static str {
    match p {
        ChannelProblem::Missing => "channel no longer exists",
        ChannelProblem::Disabled => "channel is switched off",
        ChannelProblem::NotAllowed => "PagerDuty and JSM channels do not take reports",
        ChannelProblem::Unusable => "channel settings could not be read",
    }
}

/// The notification one channel is handed. The dedup key names the run, so nothing a channel
/// keeps about alerts can fold a report into one.
fn notification_for(kind: ChannelKind, run: Uuid, subject: &str, text: &str) -> Notification {
    let payload = match kind {
        ChannelKind::Webhook => serde_json::json!({ "text": text }).to_string(),
        ChannelKind::Email | ChannelKind::PagerDuty | ChannelKind::Jsm => text.to_owned(),
    };
    Notification {
        dedup_key: DedupKey {
            subject: Subject::Node(NodeId::from(run)),
            check: CheckId::from(run),
            severity: Severity::Info,
        },
        severity: Severity::Info,
        summary: subject.to_owned(),
        payload,
        tags: Vec::new(),
        details: Vec::new(),
        link: None,
    }
}

/// Try one channel up to three times; the last failure's message when it never took it.
async fn send_one(channel: &OutChannel, n: &Notification) -> Result<(), String> {
    let mut last = String::new();
    for wait in RETRY_DELAYS {
        tokio::time::sleep(wait).await;
        match channel.channel.deliver(n).await {
            Ok(()) => return Ok(()),
            Err(e) => last = e.into_failure().message,
        }
    }
    Err(last)
}

impl ReportRunner {
    /// Send run `run` to the plan's channels and record what became of it. `down` is `None` when
    /// the report could not be generated: the message says so rather than staying silent
    /// (decision 6).
    pub(super) async fn deliver(
        &self,
        run: Uuid,
        title: &str,
        (from_s, to_s): (i64, i64),
        plan: &DeliveryPlan,
        down: Option<&[DownNode]>,
    ) {
        if plan.channel_ids.is_empty() {
            return;
        }
        let tz = yagra_base::wall_clock::zone_or_utc(plan.time_zone.as_deref());
        let window = window_label(&tz, from_s, to_s);
        let webui = self.channels.webui_url().await;
        let link = run_link(webui.as_deref(), run);
        let (subject, text) = report_message(&MessageInput {
            lang: plan.language,
            title,
            window: &window,
            down,
            link: link.as_deref(),
            now_ms: now_ms(),
        });

        let mut sent = 0usize;
        let mut failures: Vec<String> = Vec::new();
        for (id, opened) in self.channels.open(&plan.channel_ids).await {
            match opened {
                Err(p) => failures.push(format!("{id}: {}", problem_text(p))),
                Ok(channel) => {
                    let n = notification_for(channel.kind, run, &subject, &text);
                    match send_one(&channel, &n).await {
                        Ok(()) => sent += 1,
                        // By id, never by name: a saved run is read with View, and which channels
                        // carry what is a routing fact only ManageSystem reads (ADR-262 decision 9).
                        Err(why) => failures.push(format!("{id}: {why}")),
                    }
                }
            }
        }
        let state = match (sent, failures.is_empty()) {
            (_, true) => ReportDeliveryState::Sent,
            (0, false) => ReportDeliveryState::Failed,
            (_, false) => ReportDeliveryState::Partial,
        };
        let error = (!failures.is_empty()).then(|| {
            failures
                .join("; ")
                .chars()
                .take(ERROR_MAX)
                .collect::<String>()
        });
        if !failures.is_empty() {
            tracing::warn!(run = %run, sent, failed = failures.len(), "report delivery incomplete");
        }
        if let Err(e) = self
            .runs
            .set_run_delivery(run, state, error.as_deref())
            .await
        {
            tracing::warn!(error = %e, run = %run, "failed to record report delivery");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reports::testkit::{harness, uid, FakeChannel, FakeChannels};
    use std::collections::HashMap;
    use std::sync::Arc;

    fn plan(ids: &[u128]) -> DeliveryPlan {
        DeliveryPlan {
            schedule_id: uid(50),
            channel_ids: ids.iter().map(|n| uid(*n)).collect(),
            language: MessageLanguage::En,
            time_zone: Some("Asia/Tokyo".to_owned()),
        }
    }

    type Entry = (
        u128,
        Result<(ChannelKind, Arc<FakeChannel>), ChannelProblem>,
    );

    fn channels(entries: Vec<Entry>) -> FakeChannels {
        FakeChannels {
            webui: Some("https://yagra.example.com".to_owned()),
            open: entries
                .into_iter()
                .map(|(n, r)| (uid(n), r))
                .collect::<HashMap<_, _>>(),
        }
    }

    #[tokio::test]
    async fn a_webhook_gets_only_text_and_the_run_is_marked_sent() {
        let hook = Arc::new(FakeChannel::default());
        let mail = Arc::new(FakeChannel::default());
        let h = harness()
            .channels(channels(vec![
                (1, Ok((ChannelKind::Webhook, hook.clone()))),
                (2, Ok((ChannelKind::Email, mail.clone()))),
            ]))
            .build();
        h.runner
            .deliver(uid(900), "Morning", (0, 60), &plan(&[1, 2]), Some(&[]))
            .await;

        let got = hook.got.lock().unwrap();
        let body: serde_json::Value = serde_json::from_str(&got[0].payload).unwrap();
        let keys: Vec<&String> = body.as_object().unwrap().keys().collect();
        assert_eq!(keys, vec!["text"], "Google Chat refuses any other key");
        let text = body["text"].as_str().unwrap();
        assert!(text.contains("No nodes are down."), "{text}");
        assert!(
            text.contains(&format!(
                "https://yagra.example.com/dashboard/reports?run={}",
                uid(900)
            )),
            "{text}"
        );
        // A mail carries the same words as plain text, with the subject line.
        let m = &mail.got.lock().unwrap()[0];
        assert_eq!(m.payload, text);
        assert!(m.summary.starts_with("Morning ("), "{}", m.summary);
        assert_eq!(
            h.runs.delivered.lock().unwrap().as_slice(),
            &[(ReportDeliveryState::Sent, None)]
        );
    }

    #[tokio::test]
    async fn a_channel_is_tried_three_times_before_it_counts_as_failed() {
        let flaky = Arc::new(FakeChannel {
            fail_first: 2,
            ..FakeChannel::default()
        });
        let dead = Arc::new(FakeChannel {
            fail_first: 3,
            ..FakeChannel::default()
        });
        let h = harness()
            .channels(channels(vec![
                (1, Ok((ChannelKind::Webhook, flaky.clone()))),
                (2, Ok((ChannelKind::Webhook, dead.clone()))),
            ]))
            .build();
        h.runner
            .deliver(uid(900), "Morning", (0, 60), &plan(&[1, 2]), Some(&[]))
            .await;
        assert_eq!(*flaky.attempts.lock().unwrap(), 3);
        assert_eq!(
            flaky.got.lock().unwrap().len(),
            1,
            "the third try went through"
        );
        assert_eq!(*dead.attempts.lock().unwrap(), 3, "never a fourth try");
        let delivered = h.runs.delivered.lock().unwrap();
        assert_eq!(delivered[0].0, ReportDeliveryState::Partial);
        assert_eq!(
            delivered[0].1.as_deref(),
            Some(format!("{}: connection refused", uid(2)).as_str()),
            "a failure names the channel by id, not by name"
        );
    }

    #[tokio::test]
    async fn a_channel_that_cannot_take_reports_is_named_and_nothing_is_sent() {
        let h = harness()
            .channels(channels(vec![(1, Err(ChannelProblem::NotAllowed))]))
            .build();
        h.runner
            .deliver(uid(900), "Morning", (0, 60), &plan(&[1, 9]), Some(&[]))
            .await;
        let delivered = h.runs.delivered.lock().unwrap();
        assert_eq!(delivered[0].0, ReportDeliveryState::Failed);
        let why = delivered[0].1.as_deref().unwrap();
        assert!(
            why.contains("PagerDuty and JSM channels do not take reports"),
            "{why}"
        );
        assert!(why.contains("channel no longer exists"), "{why}");
    }

    #[tokio::test]
    async fn a_schedule_with_no_channels_sends_and_records_nothing() {
        let hook = Arc::new(FakeChannel::default());
        let h = harness()
            .channels(channels(vec![(
                1,
                Ok((ChannelKind::Webhook, hook.clone())),
            )]))
            .build();
        h.runner
            .deliver(uid(900), "Morning", (0, 60), &plan(&[]), Some(&[]))
            .await;
        assert_eq!(*hook.attempts.lock().unwrap(), 0);
        assert!(h.runs.delivered.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_report_that_failed_to_persist_is_still_sent_and_says_so() {
        let hook = Arc::new(FakeChannel::default());
        let h = harness()
            .started_run()
            .channels(channels(vec![(
                1,
                Ok((ChannelKind::Webhook, hook.clone())),
            )]))
            .build();
        h.runner
            .send_finished(uid(900), "Morning", (0, 60), &plan(&[1]), false)
            .await;
        let got = hook.got.lock().unwrap();
        assert!(
            got[0].payload.contains("could not be generated"),
            "{}",
            got[0].payload
        );
    }
}
