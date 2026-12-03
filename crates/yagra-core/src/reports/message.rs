// SPDX-License-Identifier: AGPL-3.0-only
//! **What a sent report says** — the down-node list and the chat message (ADR-279).
//!
//! Pure, like `render.rs`, and for the same reason: which node counts as down, why, and how the
//! message reads are the parts worth testing, and `super::guards` keeps them where a unit test can
//! reach them. Sending is `deliver.rs`.
//!
//! The reasons are only what Yagra observes (decision 2): no ping reply, or rolled up behind
//! another node (ADR-236). Nothing here guesses at power or cabling.

use super::*;

use std::collections::HashMap;
use std::fmt::Write as _;

use yagra_alert::Alert;
use yagra_common::{Node, NodeId, NodeState};

/// How many down nodes a message names before it says "and N more".
pub(super) const MESSAGE_ROW_CAP: usize = 20;

/// The WebUI path that opens one saved report. The WebUI side is
/// `web/src/reports/runLink.ts::REPORT_RUN_PARAM`, and `the_run_link_is_the_one_the_webui_reads`
/// pins the two together: a link that drifts does not fail, it opens the wrong page.
pub(super) const REPORT_RUN_PATH: &str = "/dashboard/reports?run=";

/// Why a node is down, as far as Yagra can tell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum DownReason {
    /// Its liveness check stopped answering (`__liveness__`).
    NoPing,
    /// Its outage was rolled up behind this node (ADR-236): it sits inside an outage whose border
    /// is that node.
    Behind(String),
    /// Unreachable with no open down alert to say why (the liveness rule was deleted, say).
    Unknown,
}

/// One down node, ready to print.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DownNode {
    pub(super) id: NodeId,
    pub(super) name: String,
    pub(super) address: String,
    /// When its down alert fired, Unix ms; `None` when there is no such alert.
    pub(super) since_ms: Option<i64>,
    pub(super) reason: DownReason,
}

/// The nodes the engine currently holds `unreachable`, each with the reason its open liveness
/// alert gives. Oldest outage first, so the line a reader sees first is the one that has been
/// down longest; ties by name.
pub(super) fn down_nodes(
    nodes: &[Node],
    states: &HashMap<NodeId, NodeState>,
    alerts: &[Alert],
) -> Vec<DownNode> {
    let names: HashMap<NodeId, &str> = nodes.iter().map(|n| (n.id, n.name.as_str())).collect();
    let mut out: Vec<DownNode> = nodes
        .iter()
        .filter(|n| states.get(&n.id) == Some(&NodeState::Unreachable))
        .map(|n| {
            let liveness = alerts
                .iter()
                .find(|a| a.node() == Some(n.id) && a.metric == yagra_alert::rules::LIVENESS);
            let reason = match liveness {
                None => DownReason::Unknown,
                Some(a) => match a.root_cause {
                    Some(border) if border != n.id => DownReason::Behind(
                        names
                            .get(&border)
                            .map_or_else(|| border.as_uuid().to_string(), |s| (*s).to_owned()),
                    ),
                    _ => DownReason::NoPing,
                },
            };
            DownNode {
                id: n.id,
                name: n.name.clone(),
                address: n.address.to_string(),
                since_ms: liveness.map(|a| a.at_unix_ms),
                reason,
            }
        })
        .collect();
    out.sort_by(|a, b| {
        a.since_ms
            .unwrap_or(i64::MAX)
            .cmp(&b.since_ms.unwrap_or(i64::MAX))
            .then_with(|| a.name.cmp(&b.name))
    });
    out
}

/// "3 h 12 min" (or its Japanese form): how long ago `since_ms` was, at the coarsest two units.
pub(super) fn elapsed(lang: MessageLanguage, since_ms: i64, now_ms: i64) -> String {
    let mins = ((now_ms - since_ms).max(0)) / 60_000;
    let (d, h, m) = (mins / 1440, (mins % 1440) / 60, mins % 60);
    match lang {
        MessageLanguage::En if d > 0 => format!("{d} d {h} h"),
        MessageLanguage::En if h > 0 => format!("{h} h {m} min"),
        MessageLanguage::En => format!("{m} min"),
        MessageLanguage::Ja if d > 0 => format!("{d} 日 {h} 時間"),
        MessageLanguage::Ja if h > 0 => format!("{h} 時間 {m} 分"),
        MessageLanguage::Ja => format!("{m} 分"),
    }
}

/// Device-supplied text made inert in a chat message. Slack and Google Chat both read `<…>` as a
/// link or a mention (`<!channel>`, `<users/all>`, `<https://…|…>`), and a node's name comes from
/// its sysName, so a device could otherwise notify a whole room or dress up a link. The brackets
/// become lookalikes; nothing else is markup in a plain-text message.
pub(super) fn inert(s: &str) -> String {
    s.replace('<', "‹").replace('>', "›")
}

fn reason_text(lang: MessageLanguage, reason: &DownReason) -> String {
    match (lang, reason) {
        (MessageLanguage::En, DownReason::NoPing) => "no ping reply".to_owned(),
        (MessageLanguage::En, DownReason::Behind(b)) => format!("behind {b}"),
        (MessageLanguage::En, DownReason::Unknown) => "no open down alert".to_owned(),
        (MessageLanguage::Ja, DownReason::NoPing) => "ping に応答なし".to_owned(),
        (MessageLanguage::Ja, DownReason::Behind(b)) => format!("{b} の先で落ちた"),
        (MessageLanguage::Ja, DownReason::Unknown) => "理由不明（落ちたアラートが無い）".to_owned(),
    }
}

/// The report section listing the down nodes. English, like every other section of a report.
pub(super) fn down_nodes_section(id: String, down: &[DownNode], now_ms: i64) -> Section {
    let rows: Vec<Vec<String>> = down
        .iter()
        .map(|d| {
            vec![
                d.name.clone(),
                d.address.clone(),
                d.since_ms.map_or_else(String::new, |s| {
                    format!("{} ago", elapsed(MessageLanguage::En, s, now_ms))
                }),
                reason_text(MessageLanguage::En, &d.reason),
            ]
        })
        .collect();
    Section {
        id,
        kind: "down-nodes".to_owned(),
        title: "Down nodes".to_owned(),
        summary: Some(if down.is_empty() {
            "No nodes are down.".to_owned()
        } else {
            format!("{} nodes are down.", down.len())
        }),
        table: (!down.is_empty()).then(|| Table {
            columns: vec![
                "Name".to_owned(),
                "Address".to_owned(),
                "Down for".to_owned(),
                "Reason".to_owned(),
            ],
            rows,
        }),
        ..Section::default()
    }
}

/// The window a message names, as a wall time in the schedule's zone: `12/02 09:00 → 12/03 09:00 JST`.
pub(super) fn window_label(tz: &yagra_base::wall_clock::Tz, from_s: i64, to_s: i64) -> String {
    let at = |s: i64| {
        chrono::DateTime::<chrono::Utc>::from_timestamp(s, 0)
            .map(|t| {
                yagra_base::wall_clock::to_local(tz, t)
                    .format("%m/%d %H:%M")
                    .to_string()
            })
            .unwrap_or_default()
    };
    let zone = chrono::DateTime::<chrono::Utc>::from_timestamp(to_s, 0)
        .map(|t| yagra_base::wall_clock::abbreviation(tz, t))
        .unwrap_or_default();
    format!("{} → {} {zone}", at(from_s), at(to_s))
}

/// What one sent report says (ADR-279 decision 5). Plain text with no markup, so it reads the same
/// in Google Chat, Slack and a mail.
pub(super) struct MessageInput<'a> {
    pub(super) lang: MessageLanguage,
    pub(super) title: &'a str,
    pub(super) window: &'a str,
    /// `None` when the report could not be generated (decision 6).
    pub(super) down: Option<&'a [DownNode]>,
    pub(super) link: Option<&'a str>,
    pub(super) now_ms: i64,
}

/// The subject line (mail) and the text (every channel).
pub(super) fn report_message(m: &MessageInput<'_>) -> (String, String) {
    let ja = m.lang == MessageLanguage::Ja;
    let title = inert(m.title);
    let subject = if ja {
        format!("{title}（{}）", m.window)
    } else {
        format!("{title} ({})", m.window)
    };
    let mut text = format!("📋 {subject}\n");
    match m.down {
        None => {
            text.push_str(if ja {
                "レポートを作れませんでした。\n"
            } else {
                "The report could not be generated.\n"
            });
        }
        Some([]) => {
            text.push_str(if ja {
                "落ちている機器はありません。\n"
            } else {
                "No nodes are down.\n"
            });
        }
        Some(down) => {
            let _ = writeln!(
                text,
                "{}",
                if ja {
                    format!("落ちている機器: {} 台", down.len())
                } else {
                    format!("Down nodes: {}", down.len())
                }
            );
            for d in down.iter().take(MESSAGE_ROW_CAP) {
                let since = d.since_ms.map(|s| elapsed(m.lang, s, m.now_ms));
                // Everything taken from a device goes through `inert`; the reason carries the
                // border node's name.
                let reason = inert(&reason_text(m.lang, &d.reason));
                let (name, address) = (inert(&d.name), inert(&d.address));
                let _ = writeln!(
                    text,
                    "{}",
                    match (ja, since) {
                        (true, Some(t)) => format!("• {name}（{address}） {t}前から {reason}"),
                        (true, None) => format!("• {name}（{address}） {reason}"),
                        (false, Some(t)) => format!("• {name} ({address}) — down {t} — {reason}"),
                        (false, None) => format!("• {name} ({address}) — {reason}"),
                    }
                );
            }
            if down.len() > MESSAGE_ROW_CAP {
                let more = down.len() - MESSAGE_ROW_CAP;
                let _ = writeln!(
                    text,
                    "{}",
                    if ja {
                        format!("ほか {more} 台")
                    } else {
                        format!("…and {more} more")
                    }
                );
            }
        }
    }
    if let Some(link) = m.link {
        let _ = writeln!(text, "{} {link}", if ja { "全文:" } else { "Full report:" });
    }
    (subject, text.trim_end().to_owned())
}

/// The link to one run, from the WebUI address an administrator set (ADR-260).
pub(super) fn run_link(webui_url: Option<&str>, run: uuid::Uuid) -> Option<String> {
    webui_url.map(|base| format!("{}{REPORT_RUN_PATH}{run}", base.trim_end_matches('/')))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reports::testkit;
    use yagra_alert::Subject;
    use yagra_common::Severity;

    fn node(n: u128, name: &str) -> Node {
        let mut node = testkit::node(n, name);
        node.address = format!("192.0.2.{n}").parse().unwrap();
        node
    }

    fn liveness(n: u128, at: i64, root: Option<u128>) -> Alert {
        Alert {
            subject: Subject::Node(NodeId::from(testkit::uid(n))),
            state: NodeState::Unreachable,
            at_unix_ms: at,
            root_cause: root.map(|r| NodeId::from(testkit::uid(r))),
            metric: yagra_alert::rules::LIVENESS.to_owned(),
            ..testkit::alert(Severity::Critical)
        }
    }

    const NOW: i64 = 1_765_000_000_000;

    #[test]
    fn a_down_node_says_no_ping_and_one_behind_it_names_the_border() {
        let nodes = vec![node(10, "sw-01"), node(21, "ap-01"), node(30, "rt-01")];
        let states = HashMap::from([
            (nodes[0].id, NodeState::Unreachable),
            (nodes[1].id, NodeState::Unreachable),
            (nodes[2].id, NodeState::Ok),
        ]);
        let alerts = vec![
            liveness(10, NOW - 3 * 3_600_000 - 12 * 60_000, Some(10)),
            liveness(21, NOW - 3 * 3_600_000, Some(10)),
        ];
        let down = down_nodes(&nodes, &states, &alerts);
        assert_eq!(down.len(), 2, "a node that is up is not listed");
        assert_eq!(down[0].name, "sw-01", "the longest outage comes first");
        assert_eq!(down[0].reason, DownReason::NoPing);
        assert_eq!(down[1].reason, DownReason::Behind("sw-01".to_owned()));

        let (_, text) = report_message(&MessageInput {
            lang: MessageLanguage::Ja,
            title: "毎朝",
            window: "12/02 09:00 → 12/03 09:00 JST",
            down: Some(&down),
            link: Some("https://yagra.example.com/dashboard/reports?run=x"),
            now_ms: NOW,
        });
        assert!(text.contains("落ちている機器: 2 台"), "{text}");
        assert!(
            text.contains("• sw-01（192.0.2.10） 3 時間 12 分前から ping に応答なし"),
            "{text}"
        );
        assert!(
            text.contains("• ap-01（192.0.2.21） 3 時間 0 分前から sw-01 の先で落ちた"),
            "{text}"
        );
        assert!(
            text.ends_with("全文: https://yagra.example.com/dashboard/reports?run=x"),
            "{text}"
        );
    }

    #[test]
    fn a_node_held_down_with_no_alert_says_so_rather_than_guessing() {
        let nodes = vec![node(10, "sw-01")];
        let states = HashMap::from([(nodes[0].id, NodeState::Unreachable)]);
        let down = down_nodes(&nodes, &states, &[]);
        assert_eq!(down[0].reason, DownReason::Unknown);
        assert_eq!(down[0].since_ms, None);
    }

    #[test]
    fn no_down_nodes_is_said_rather_than_left_silent() {
        let (_, text) = report_message(&MessageInput {
            lang: MessageLanguage::En,
            title: "Morning",
            window: "w",
            down: Some(&[]),
            link: None,
            now_ms: NOW,
        });
        assert_eq!(text, "📋 Morning (w)\nNo nodes are down.");
    }

    #[test]
    fn a_failed_report_is_still_sent_and_says_it_failed() {
        let (subject, text) = report_message(&MessageInput {
            lang: MessageLanguage::En,
            title: "Morning",
            window: "w",
            down: None,
            link: None,
            now_ms: NOW,
        });
        assert_eq!(subject, "Morning (w)");
        assert!(text.contains("could not be generated"), "{text}");
    }

    #[test]
    fn the_message_names_twenty_nodes_and_counts_the_rest() {
        let nodes: Vec<Node> = (1..=23).map(|i| node(i, &format!("n{i:02}"))).collect();
        let states: HashMap<_, _> = nodes
            .iter()
            .map(|n| (n.id, NodeState::Unreachable))
            .collect();
        let alerts: Vec<Alert> = (1..=23).map(|i| liveness(i, NOW - 60_000, None)).collect();
        let down = down_nodes(&nodes, &states, &alerts);
        let (_, text) = report_message(&MessageInput {
            lang: MessageLanguage::En,
            title: "t",
            window: "w",
            down: Some(&down),
            link: None,
            now_ms: NOW,
        });
        assert_eq!(text.matches("\n• ").count(), MESSAGE_ROW_CAP);
        assert!(text.ends_with("…and 3 more"), "{text}");
    }

    #[test]
    fn a_device_name_cannot_mention_the_room_or_make_a_link() {
        let nodes = vec![
            node(10, "<!channel>"),
            node(21, "<https://evil.example|ok>"),
        ];
        let states = HashMap::from([
            (nodes[0].id, NodeState::Unreachable),
            (nodes[1].id, NodeState::Unreachable),
        ]);
        let alerts = vec![liveness(10, NOW, None), liveness(21, NOW, Some(10))];
        let down = down_nodes(&nodes, &states, &alerts);
        let (_, text) = report_message(&MessageInput {
            lang: MessageLanguage::En,
            title: "<@here>",
            window: "w",
            down: Some(&down),
            link: None,
            now_ms: NOW,
        });
        assert!(!text.contains('<') && !text.contains('>'), "{text}");
        assert!(text.contains("behind ‹!channel›"), "{text}");
    }

    #[test]
    fn elapsed_keeps_the_two_coarsest_units() {
        assert_eq!(elapsed(MessageLanguage::En, NOW - 5 * 60_000, NOW), "5 min");
        assert_eq!(
            elapsed(MessageLanguage::En, NOW - 26 * 3_600_000, NOW),
            "1 d 2 h"
        );
        assert_eq!(
            elapsed(MessageLanguage::Ja, NOW - 61 * 60_000, NOW),
            "1 時間 1 分"
        );
        // A clock that steps back never prints a negative duration.
        assert_eq!(elapsed(MessageLanguage::En, NOW + 60_000, NOW), "0 min");
    }

    #[test]
    fn the_window_is_read_on_the_schedules_clock() {
        let tokyo = yagra_base::wall_clock::parse_zone("Asia/Tokyo").unwrap();
        // 2026-12-02 00:00Z is 09:00 on the 2nd in Tokyo.
        assert_eq!(
            window_label(&tokyo, 1_796_169_600, 1_796_256_000),
            "12/02 09:00 → 12/03 09:00 JST"
        );
    }

    #[test]
    fn the_run_link_is_the_one_the_webui_reads() {
        let web = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../web/src/reports/runLink.ts"),
        )
        .expect("web/src/reports/runLink.ts");
        assert!(
            web.contains("export const REPORT_RUN_PARAM = 'run';"),
            "the WebUI reads a different query parameter than the link core sends"
        );
        assert!(REPORT_RUN_PATH.ends_with("?run="));
        let id = uuid::Uuid::from_u128(5);
        assert_eq!(
            run_link(Some("https://yagra.example.com/"), id).as_deref(),
            Some(format!("https://yagra.example.com/dashboard/reports?run={id}").as_str())
        );
        assert_eq!(run_link(None, id), None);
    }
}
