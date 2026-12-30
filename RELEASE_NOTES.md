# Release Notes

<!-- ## Unreleased is where a shipped behaviour change waits for a version.
     Yagra deploys to the two verification boxes on every push to main, so changes go live long before a
     release is tagged. Add a bullet here in the SAME commit that ships the change — anything an
     operator or an API client could notice: response shapes, status codes, defaults, the meaning of
     a query, removed behaviour. At release time `/docs` folds this section into the new `## v<x>`
     heading and leaves an empty one behind. An empty Unreleased is the normal resting state; a
     missing one means someone deleted the mechanism. -->

## Unreleased

### New Features

- **Settings ▸ Support asks what you need, one question at a time.** Choose from "Something is wrong", "I want a device or a value monitored", "I want a feature" and "I have a question"; the next question depends on the answer.
  - The first two make a support bundle for the developers, described below.
  - A feature or a question is posted on GitHub under your own account. The button opens GitHub's form with your words already in it. Yagra itself sends nothing.
- **Settings ▸ Support makes a support bundle for a problem report.** It replaces the "Support bundle" screen. You choose what is wrong and enter what happened, when it began and, where it matters, whether it is about one node or all of Yagra. The file carries those answers and the logs from one hour before the problem until now.
  - The screen shows what the file holds before you download it, and says what was left out and why. A file is kept for 30 minutes.
  - Each file has a receipt number, also in its name. `public.json` inside holds only the receipt number, the kind of file, the time and the Yagra version, so it can be posted publicly. The rest holds names and IP addresses.
  - "Report a problem…" in a node's menu opens the screen with that node chosen.
  - API: `POST /api/v1/system/support-files`, `GET` and `DELETE …/{id}`, `GET …/{id}/archive`. `GET /api/v1/system/support-bundle` still works.
- **Settings ▸ Support can also ask for better support of a device.** Choose a device and press the button. What kind of device it is, its maker and its model are filled in when Yagra knows them; the model and the values you want monitored are optional. The node's poller then reads what the device answers over SNMP and puts it in one file.
  - "Read more of the device" reads a wider range.
  - Routes, ARP, MAC tables, neighbors and the ranges known to hold passwords are never read. A value that holds a stored credential is left out; if one of the credentials cannot be read, no file is made. Names, addresses and serial numbers are replaced. This is a best effort: a name can remain in a maker's own range, so send the file privately.
  - A read stops at 50,000 values or 10 minutes, and the file and the screen say so. It can be stopped at any time.
  - Here `public.json` also holds the maker, the model, its SNMP model number and the OS version.
  - The node's poller must run this version or later; with an older one the screen says to upgrade it. The message bus gains two subjects, so an upgrade restarts the NATS container once.
- **The Support screen can send the support bundle to the developers.** Download it, check that nothing confidential is in it, tick the two agreements, and press "Agree and send". Yagra sends it to `support.yagra.dev` over HTTPS.
  - It cannot be sent before it has been downloaded. The API answers `409 support_not_downloaded`.
  - Yagra encrypts the file before it leaves. Only the developers can open it. What you wrote, a few facts (such as the version, or a device's maker and model) and the email address are not encrypted; only the developers can read them there. A line of them that holds a stored credential, a token or a private key is taken out. When Yagra cannot read one of its stored credentials, it cannot check these words, so it sends none of them outside the encrypted file.
  - Tick "Publish a summary on GitHub" to publish it, with your own GitHub account or by the developers. The screen shows the text and lets you rewrite it first. A text that holds a stored credential, a token or a private key is refused. The support bundle and the email address are never published.
  - With your own account, press "Allow on GitHub" and enter the code on GitHub. The issue is public as soon as the support bundle has arrived, and everyone can see the account name. The permission covers the issues of `horryworks/Yagra` only. Yagra keeps it in memory, never stores it, and drops it once the issue is posted. If only the issue fails, you can publish it again without sending the support bundle again.
  - For this, core connects to `github.com` and `api.github.com`, and only after somebody presses the button. Where it cannot, choose "Yagra's developers"; they publish it after checking it.
  - The email address is optional. Answers arrive on the Support screen; the address is used only when the developers need to reach you directly.
  - If it does not arrive, the screen says why, and you can try again or download the file.
  - Nothing is sent until someone presses the button. `YAGRA_ENABLE_SUPPORT_SEND=false` removes the button and refuses the API call.
  - It needs the same privileges as making the file, and is written to the audit log. API: `POST /api/v1/system/support-files/{id}/send`, `POST` and `DELETE …/{id}/github`, `POST …/{id}/issue`, `GET /api/v1/system/support-requests`.
- **Empty date and time boxes now show the format (YYYY-MM-DD, HH, MM) instead of an example date.**
- **The Support screen shows what you sent and what the developers answered.** Below the form, "Requests sent" lists each request with its receipt number. Open one to read the answers and to write back.
  - Yagra asks `support.yagra.dev` for answers only while somebody opens the Support screen. It never asks in the background. An answer can take up to five minutes to appear.
  - A message that holds a stored credential, a token or a private key is refused.
  - When a request you made public has been published, its row links to the issue on GitHub.
  - Answers are kept for one year. API: `GET /api/v1/system/support-requests/{id}`, `POST /api/v1/system/support-requests/{id}/messages`.

### Improvements

- **A Cisco wireless controller's CPU and memory are now monitored**, on AireOS and on the Catalyst 9800. A new metric set, "Cisco WLC health", is attached to the "Cisco wireless controller" profile. The node's Overview shows both, and existing controllers start collecting them after the upgrade.
  - Four default alert rules come with it: CPU and the 9800's memory at 80% (Warning) and 90% (Critical), AireOS memory at 90% and 95%. A controller already above them raises an alert after the upgrade.
- **One secret in one log no longer stops the whole support bundle.** Only the file that holds it is left out, and `MANIFEST.json` names the file and the reason, never the value. `GET /api/v1/system/support-bundle` no longer answers `500 support_bundle_redaction_failed`.
  - The bundle's files are now also checked for the credentials stored in Yagra. If one of them cannot be decrypted, every log is left out.
  - More is recognized: a password that holds a `/` inside a URL, stored password hashes, and, in a remote poller's log, URLs with a password and Yagra API tokens.
- **A support bundle now says what happened, not only how things stand.** It also carries the alert history, the notifications that were sent and how each ended, the routing rules, the maintenance windows, config backup's state and login attempts, the state of upgrades, and the state of each Meraki organization. History covers the same time as the logs. A notification channel goes in as its name and kind; its address and key are left out.
- **"Configuration bundle" is now called "Copy settings".** It copies settings to another Yagra; "Move to another server" moves everything. The screen, its address and the file are unchanged.

### Bug Fixes

- **The section tabs of the top bar are no longer cut off in Japanese.** Windows 1181 to 1250 pixels wide, or narrower than 1050, hid the last tab.
- **The weekday beside a date follows the display language.** It was always in English.
- **Flow storage is set up even when ClickHouse starts late.** After a host reboot ClickHouse can take longer to start than Yagra, which stopped trying after about 15 seconds. On a deployment whose flow tables did not exist yet, no flow was stored until Yagra was restarted. Yagra now keeps trying until ClickHouse answers. The retention of ClickHouse's own logs, which was skipped in the same case, is applied then too.
- **The WebUI finds Yagra again after its address changes.** When only the core container was recreated or restarted, the page still opened but every request answered 502 until the web container was restarted. The web container now looks the address up again every few seconds.

## v0.3.116 — Alert notifications that failed are sent again, incidents close when an alert changes severity, and a cleared alert shows when it cleared

### Improvements

- **Boxes on the network map can be placed further left and up.** In Edit layout they used to stop at the edge where the automatic layout starts. Fit now shows every box, whichever side it was put on.
- **Undo on the network map takes back more than one move.** Edit layout has an Undo button, and Ctrl/⌘+Z does the same, for the last 50 moves on each map while the page is open. Only the boxes that move touched go back, so what someone else placed since stays.
- **An alert notification that could not be delivered is sent again later.** It was tried three times within about two seconds and then lost, so a few minutes of trouble at Slack, PagerDuty, JSM or a mail server lost every page sent meanwhile, and a lost resolve left its incident open. Now it is tried again after 30 seconds, 1, 2 and 4 minutes, and then every 5 minutes, also across a restart. A page is given up after 24 hours, a resolve after 7 days.
  - A page is sent later only if its alert is still open, and never after its resolve. While the device is in a maintenance window it waits, and goes out afterwards if the alert is still open. A page sent later may arrive outside its routing rule's hours. After a long outage the most severe go first, at most 20 per channel every 15 seconds.
  - Only failures that may pass are tried again: no answer, HTTP 408, 429 and 5xx, and a mail server's temporary refusal (4xx). A wrong key or address is not.
  - A webhook or an email can arrive twice if the service took it but its answer was lost. PagerDuty and JSM merge the two.
- **Alerts ▸ History ▸ Notifications shows what is waiting.** One delivery stays one row: "Will retry" becomes "Delivered", "Failed", or "Withdrawn" when it was no longer owed, for example because the alert closed first. An opened row shows when each later try was made. In the API and MCP, `result` can now also be `retrying` or `withdrawn`, and each entry of `attempt_log` has `at`.
- **The default route's webhook and email are sent separately.** When both `YAGRA_WEBHOOK_URL` and `YAGRA_SMTP_*` are set, a webhook that is down no longer keeps the email from being sent. Each has its own row in the delivery log, with `channel_kind` filled in. In Yagra's own Prometheus metrics the `route` label `default` is now `default:webhook` or `default:email`.

### Bug Fixes

- **An alert that changes severity no longer leaves its first incident open in PagerDuty or JSM, and no longer loses a later page.** Each severity is its own incident there, and only the last one was closed on recovery. The severity left behind also counted as already sent, so the next time the alert reached it nothing was sent, on webhook and email too, until core restarted. Now the incident for the old severity is closed right after the new one opens.
  - If the new page is held until a routing rule opens, the incident you already have stays open until that page is sent or the alert recovers.
  - An alert that falls to a severity none of your rules take closes its incident.
  - Incidents already left open are not closed by this update; close them by hand.
- **Changing an event rule's severity now reaches an alert that is already open.** It kept the old severity until it closed. Now the next matching message raises it at the new severity, notifies again and closes the old incident. A rule set to Info only records from then on; its open alert closes by the clear message or the TTL.
- **A value that swings from too low to too high, or back, at night is reported in the morning, and its incident closes on recovery.** When a routing rule held that second page, it was not sent when the rule opened, and after a restart in between the incident stayed open.
- **An alert raised by an event rule closes again after Yagra restarts.** After a restart, or an upgrade, an alert from a syslog message, a trap or a webhook that was already open could no longer be closed by its clear pattern or by its TTL. It stayed open, and no recovery was sent. Now the clear message closes it at once, and the TTL counts again from the restart, so it closes up to one TTL later than it would have.
  - Alerts left open by earlier restarts close by themselves one TTL after this update (30 minutes unless the rule says otherwise), and their recovery notifications are sent then.
  - With two cores (`YAGRA_ENABLE_HA`), the one that takes over reads the open alerts again first. Before, it knew only those that were open when it started.
- **A device that did not answer the daily config backup is asked once more an hour later.** It waited until the next day before. Only a device that did not answer gets the second try; a refused login is not sent again.
- **A config backup looks for a login again when a device that did not answer comes back.** The search stopped once a device had been silent for 24 hours (6 on Rapid, 72 on Slow) and never started again by itself, so a device that was off over a weekend stayed without a backup until someone pressed "Search logins again". Now the next try starts within a minute or two of monitoring seeing the device back, or of its maintenance window ending. Logins the device refused are not tried again. A device that was already back before this update needs one press.
- **Moving to another server: the target directory can no longer be `.` or `..`, and neither it nor the host may start with `-`.** `.` and `..` were accepted although the form asks for a plain name, and would have unpacked the archive over the home directory or its parent.
- Moving to another server: an unusual character in what the new server answers no longer makes the progress on the page disappear.
- **Config backups: a long folder path no longer spills over the rows above and below.** The folder is on the first line and the folders above it on the second.
- **The count above a list no longer repeats itself.** API tokens showed the number twice ("3 3 tokens"), and in Japanese the counts on Events, Alerts ▸ History, Discovery, Analysis runs, report schedules and API tokens had their words out of order.
- **Alert history shows when an alert cleared.** A "cleared" row carried the time the alert fired, so an alert of an hour seemed to end the moment it began. This is corrected in Alerts ▸ History, in Recent state changes on the dashboard, in `at_unix_ms` of `GET /api/v1/alerts/transitions`, and over MCP in `get_alert_history` (`at`) and `alert_trends`. Rows already stored are corrected too. In `GET /api/v1/alerts/history`, `at_unix_ms` is still when the alert fired; `recorded_at` says when it cleared.
- **Alert grouping: the "last 7 days" figures count outages that overlapped.** Every finished outage was read as over the moment it began, so each level looked as if it would group almost nothing. Look at the figures again if you chose a level by them.

### Security

- A device login is refused with `400` when its user name, password or enable password contains a line break or another control character, because the text after it would reach the device as a command. The WebUI's form could not enter one; the API could. Logins already saved are not changed.
- A poller can no longer add metrics that are not its own by putting a line break in its ID, its pool or a disk's name.
- Moving to another server: the page links to the new server only when the address it reports is an https one, and otherwise to the host you entered. IPv6 addresses work in that link too.

## v0.3.115 — Alert rules filtered from the column headers, one word for one thing across the WebUI, and no new config backup version when only a date changed

### Improvements

- **The Settings menu has three headings instead of two.** The eleven items under System are split into Monitoring (Yagra health, Pollers, Monitoring settings, Integrations, AI analysis) and System (Upgrade, TLS certificate, Configuration bundle, Support bundle, Move to another server, About). "Monitoring defaults" is now "Monitoring settings", because only the polling interval in it is a default. The addresses are unchanged.
- **One word for one thing across the WebUI.** The boxes in the node tree are called folders everywhere; some screens said group, node group or folder group. A node outside any folder is under **No folder** (it said Ungrouped or No group). In the same pass, a discovery sweep is now a scan, an IP prefix filed on a folder is an IP range, and neighbour is spelled neighbor. The API's error messages use the same words. Paths, field names, error codes, MCP tools and the notification template variable `{{ group }}` are unchanged (ADR-294).
- Nodes ▸ Config backups groups its columns under three headings, Device, Backup and Save, and tints the backup ones. Login moved next to Model, because backups and saves both use it. The column names under the headings are shorter: "Last backup attempt" is now "Last result", and "Last backup" and "Last save" are both "Last success".
- Settings ▸ About has a new look and links to the website (yagra.dev) and the documentation, beside GitHub.
- The active-alerts button in the top bar is a bell, and the public dashboard button is a screen with a graph. They were a filled dial and two rings, which said neither.
- **Threshold rules are filtered from the column headers.** Scope type, Scope, What it measures and Breaches have a filter beside the ones Metric and Direction had, and the row of level tabs above the list is gone. Scope type takes several at once. A link from a profile or a folder shows its target as a chip you can take off. `GET /api/v1/thresholds` and the MCP tool `get_config` (`kind=thresholds`) take `scope_name`, `meaning`, `dwell_min` and `dwell_max`.
- **Event rules are filtered the same way.** Alert rules ▸ Events shows the target in two columns, Scope type and Scope, each with a filter, in place of the Target column and the row of tabs above the list.

### Bug Fixes

- **A config backup no longer makes a new version when only a date changed.** A Huawei firewall that is saved every day writes the save time into its own configuration, so every backup looked like a change. Such a line alone now makes no version, on Huawei, Cisco IOS and the other models oxidized knows it for; when anything else changes, the whole text is stored as before. So the save time inside the latest stored version can be older than the last save. The clock line Huawei devices print above a command's output, which sometimes stayed in the stored text, is always removed; a device that has one stored makes one more version. Versions already stored are kept.

## v0.3.114 — SSH and telnet picked per login for a config backup, every login attempt logged, and a warning when a Cisco access point leaves its static IP address

### New Features

- **Yagra warns when a Cisco access point leaves its static IP address.** An access point that cannot join its wireless controller from its static address restarts as a DHCP client and then works normally, so nothing showed it. The new "AP IP address changed" warning opens on the access point after two polls and closes when it is back on its static address. Changing one static address for another raises nothing. If the static address was switched off, the warning closes by itself after 24 hours. The address on the access point's Overview and in the controller's APs tab reads `192.0.2.10 → 198.51.100.23` meanwhile, and the API and MCP carry the first one as `static_ip_moved_from`. The rule is an ordinary threshold (`wlan_ap_address_changed`) you can edit or delete. An access point already away from its static address when you upgrade is reported too. Huawei controllers and Meraki do not report this.
- **The Config tab shows how each login did over SSH and over telnet, and logs every login attempt.** Connection lists the logins with an SSH and a Telnet column, folded under "Login results" once one works. History has a new view, "Login attempts": the time, the login, SSH or telnet, and the result, successes included, with "Show older" for earlier ones. "Changes" folds a run of failures into one row. The API has `GET /api/v1/nodes/{node_id}/config-backup/attempts`, and MCP's `get_node_config` takes `view=attempts`. In `GET …/config-backup`, `login_results` now has one entry per login and protocol, so a login tried over both appears twice.
- **SSH and telnet are picked per login for a config backup.** The login list has an SSH box and a Telnet box on every row, with the last result beside each, and a box over each column ticks them all. So one password can stay off telnet, which sends it in the clear, while another is tried over both. A login with both boxes off is not tried. The same list is in the Config tab, in Config backups when several nodes are switched on, and in a Discovery import, where it replaces the **SSH only** box. Nodes keep what they were set to. The speed is no longer folded under "Advanced", and the button says how many tries there may be. In the API, `login_protocols` lists the logins tried over one protocol alone, beside `input: "ssh_then_telnet"`; leaving it out means every login over both. If you go back to an older version, a node with such a choice is not backed up until its connection is saved again.

### Improvements

- **The Config tab says what the config backup tries next.** The card names the next login together with SSH or telnet, where it showed a bare "Telnet" that read like a failure, and no longer shows "SSH" or "Telnet" alone. It also says when the try is only waiting for another device's backup to end (`wait_reason` has the new value `other_backup`). While a login is still to be tried, "Search logins again" is in the "⋮" menu, because it starts over from SSH. "Failed, reason unclear" now reads "Failed".

### Bug Fixes

- **The settings card on a wireless controller's APs tab no longer overlaps itself.** Save sat on the folder field, and on a phone the fields were drawn over the list of access points.

## v0.3.113 — Config backup tries telnet when SSH refuses every login, Huawei wireless controllers can be saved to startup, and searches take % and _ as typed

### Improvements

- **The config-backup list says "backup" too.** Its state column reads "Backing up" and "Last backup did not report back" where it said "Fetching" and "Last fetch did not report back", in the words the Config tab already uses.

### Bug Fixes

- **A device whose SSH refuses every login is now tried over telnet.** The config backup's login search went on to telnet only when SSH did not connect, so a device that answers SSH but is entered over telnet, such as an old Cisco switch with a password and no user name, ended in "No login worked" without telnet ever being tried. After SSH has failed every login, the search now goes through them again over telnet, within the same lockout limits. Nodes that had already stopped that way start on telnet by themselves after the upgrade. If telnet does not answer either, the Config tab still says which logins were refused. Telnet carries passwords in the clear: tick **SSH only** before upgrading on any device that must not be reached that way.
- **Huawei wireless controllers can be saved to startup.** They word the save question differently from Huawei switches, so Yagra never answered it, and every save, automatic or by hand, ended in "No confirmation from the device" with nothing saved.
- **A search finds `%` and `_` as they are typed.** They used to stand for "anything" and "any one character", so `sw_01` also found `sw-01`. This covers Alert history, threshold rules, analysis findings, the MIB catalogue, the audit log, and node names in the event log; and the event log's text where events are kept in PostgreSQL. Regular expressions are unchanged. API and MCP answer the same way.
- **Alert history sorted by Node puts a Meraki organization and the config backup's Git destination under their names.** They came after every other row.
- **Alert history no longer shows rows of the old order for a moment after a header is pressed** with the list scrolled to its end.

## v0.3.112 — Sort almost every list, a Geo map that zooms smoothly and shows its scale, a Config tab that says what to do next, and complete alert history for accounts limited to some folders

### Improvements

- **The Geo map shows its scale.** A bar in the bottom right corner gives a distance in kilometres and follows the zoom. It is true east to west at the middle of the map; the map's projection draws north-south distances shorter than that.
- **The Geo map zooms and drags smoothly.** Zooming now runs through the sizes in between instead of jumping, in proportion to how far the wheel turns, and a trackpad pinch no longer zooms the whole browser page. The coastline is a little soft while the map moves and sharp once it stops. The map also appears before the server has answered; the sites follow.
- **Most of the remaining lists can be sorted.** Alert history, the notification delivery log and Troubleshoot's All findings sort by any column, over the whole list rather than the rows already loaded. So do the lists of tags, users, threshold rules, metric sets, MIB entries, reclassification proposals, alert-grouping exceptions, the rules that reach one node, analysis runs and capacity answers. A list too long to arrive whole is not sortable until it is narrowed. The event log and the audit log stay in time order. API and MCP: `sort` and `dir` on alert history, notification deliveries and analysis findings; without them the order is newest first, as before.
- **You can see which columns sort.** Every column header that can sort a list now carries a faint ▲▼ beside its name. Before, an arrow appeared only after the header was pressed. The sorted column shows one arrow in the accent colour, as before.
- **A node's Config tab says what to do next.** The status card at the top holds every action: one button stands out (Try now, Change logins, Search logins again or Save to startup, whichever the state calls for), and the rest are beside it or behind the "⋮" menu. Save to startup is always in sight, and reads "Saving…" while a save runs. The tab now says "backup" throughout: "Fetch now" is "Backup now", "Cancel fetch" is "Cancel backup", "Stop backup" is "Turn off backup", and "Save to startup" is "Save to startup now", as in the config-backup list ("Save N to startup now"). "Try again" is gone, because it did the same as "Search logins again". Before a backup is started the settings are three numbered steps - model, logins, start - and Start waits until a model and a login are picked. Once it runs, the settings are one line with an Edit button, and "Save and try logins" says when a save also tries the logins again.

### Bug Fixes

- **The buttons over the config-backup list keep their labels whole.** With devices selected, on a phone or in Japanese, a label broke over two or three lines and spilled out of its button. The row of buttons now wraps instead.
- **Alert history no longer stops early for an account limited to some folders.** When other folders' alerts filled a page, the list, and the `get_alert_history` MCP tool, came back short or empty and read as the end of the log. The page is now filled with the rows that account can see.
- **An opened Alert history row lists only its own notifications.** When a filter left out the recovery that followed, the row also listed the notifications of later outages of the same check.

## v0.3.111 — A faster config-backup list, screens that wait for a slow server instead of asking again, and lighter reads for node names and search

### Improvements
- **The config-backup list opens faster.** Most of its database time on a large deployment went into PostgreSQL's JIT compiler, not into reading rows. Yagra now turns JIT off for its own connections; the server's setting is not changed.
- **Screens and dashboards no longer pile up refreshes on a slow server.** A timed refresh waits until the one before it has answered, for at most 60 seconds. Reloading by hand and changing a filter still read at once.
- **Node names, the Site column and the node search read less from the database.** They no longer load every folder's IP ranges.

## v0.3.110 — Tell Yagra which device logins an authentication server checks, save a device to startup at any time, and upgrades that clear out old images on every host

### Improvements

- **A CLI login says whether an authentication server checks it, and one that does not no longer waits for other devices.** The login dialog in **Credentials & secrets** has a box, **Checked by an authentication server (TACACS+ / RADIUS)**. Only a login with the box ticked has its failures counted across every device, which is what keeps a shared account from being locked. Without it, a login is held back only by the limits on each device, and five devices are tried at a time. New logins start unticked; the ones you already have start ticked, so untick those that each device checks itself. The CLI tab shows it under **Checked by**, in place of **Type**, which read the same on every row. API: `server_auth` on the credential list, create and update; omitted on create it is `false`.
- **Logins are tried while the daily backup is running.** The search for a login used to wait for the whole run to end, which takes hours on a large fleet, even after **Try now**. The two now take turns, so the daily run takes longer while many devices are looking for a login.
- **The left menu shows its groups more clearly.** Headings are now bold and as large as the items, and the items sit indented under them. The menu on a phone matches.
- **An upgrade also removes the old versions of the parts Yagra runs on.** Old images of oxidized, the Docker CLI, VictoriaMetrics, VictoriaLogs and the rest used to stay on the disk after every upgrade. They now go together with the Yagra release that used them, and an image that is still in use stays. This starts with the upgrade after the one that installs this version, and does not remove parts left by releases that are already gone.
- **A remote poller site removes its old images after an upgrade.** It keeps the new release and the one before it, and removes nothing unless the new poller has stayed up. Each site needs this once, in its deployment directory, after it has taken this version: `docker compose -p yagra-poller -f docker-compose.poller.yml up -d --force-recreate yagra-poller-updater`.
- **A device can be saved to startup from its Config tab at any time.** **Save to startup** now sits beside **Fetch now** and no longer waits for the device to be read as unsaved, so it is there for Cisco IOS too. It still backs the device up first and keeps the startup configuration it replaces. In **Nodes ▸ Config backups**, **Save N now** is now called **Save N to startup**; it does the same as before.
- **Nodes ▸ Config backups groups its columns by backup and by save.** **Last success** is now **Last backup**, and **Last attempt** is **Last backup attempt**. A new **Last save** column says when the device was last saved to startup, by a person or by Yagra; a day with nothing to save does not move it. **Earliest next try** is no longer a column: the time shows under **Backup state**, only for a device that is waiting. API: `last_saved_at` on `GET /api/v1/config-backups`.
- **Labels line up with the icons beside them.** On Windows, text was drawn about 1px low, and Japanese lower still.

## v0.3.109 — Config backup says why a device waits and what each login did, and Try now sends waiting devices on at once

### Improvements

- **The Config tab shows how every login did.** Each login in the list reads **Worked**, **Refused** (the device turned it down), **Failed, reason unclear** (anything else, which includes a wrong password over telnet), **No answer**, **Waiting** or **Not tried**. Before, only the ten latest tries counted, so a device with many logins left most rows blank. API: `login_results` on `GET /api/v1/nodes/{node_id}/config-backup`.
- **"All logins refused" and "No login worked" are one state: No login worked.** Both meant the same thing on Config backups: no login got in. A link that filters on the old state shows every device. The API's `logins_all_refused` is unchanged.
- **Config backup says why a device is waiting, and can be told not to.** When devices wait because a login they share has failed too often in the last hour, a band above **Nodes ▸ Config backups** names the login, how many devices wait, and the earliest next try. **Backup state** says whether the login's limit or the device's own holds it, **Login** names the login tried next, and the Config tab says the same for one device. **Try now** — on the band, on picked devices, and on the Config tab — tries the next login without waiting; the shared limit then leaves those devices alone until a login works or all have failed, while the limits on each device still hold. It asks first, because a wrong password can get a shared account locked. API: `POST /api/v1/config-backups/try-now`, and `wait_reason`, `login_failures` and `due_credential_id` on both config backup reads.
- **Search logins again uses the logins picked on screen and tries the first one at once.** On a device's **Config** tab, it used to restart the search with the saved logins and leave an unsaved choice on screen, then wait for the lockout limits, so nothing seemed to happen. It now saves the choice, restarts the search and tries the first login without waiting. That try still counts toward the limits, and later ones keep to them. The button is off while a fetch is running. **Try again** on the status card does the same.

### Bug Fixes

- **A device that is already backed up no longer shows a next try.** For up to an hour after its login was found, or while that login was failing on other devices, the Config tab named a time to wait for that did not apply: its backup waits for nothing.
- **Starting a backup, or Search logins again, no longer reports an error because another device is being fetched.** The search had started; the first login is tried when that fetch ends.

## v0.3.108 — Save many devices at once, a state column each for the backup and the save, sort config backups by any column, and the real uptime of devices up longer than 497 days

### New Features

- **Save many devices at once.** Under **Nodes ▸ Config backups**, tick devices and press **Save N now**. Yagra fetches each one, then saves its running configuration to startup, as many at a time as the backup schedule allows. Only a device whose login is known to work is saved. The confirm says how many and with which login. It takes the same permission as saving one device. Also `POST /api/v1/config-backups/save`.

### Improvements

- **The bulk buttons say what they switch.** "Turn on N" and "Turn off N" are now **Backup on N** and **Backup off N**. The ones that change a setting come first, and **Back up N now** is filled. **Test auto save N** is gone from this list, because **Save N now** does the same; a device's **Config** tab still has **Test**.
- **Config backups shows the backup and the save in a state column each.** A failed automatic save no longer makes a good backup read "Needs attention". **Backup state** says what happened or what is going on: "All 5 logins refused", "No login worked (5 tried)", "Trying login 2 of 5", "Waiting to try login 2 of 5", "Fetching", "Waiting for its turn" or "Device did not answer". "In progress" is gone. A login refused over Telnet counts under "No login worked", because Yagra cannot tell it from another failure there.
- **Config backups sorts by any column.** Press a header for ascending, again for descending, and again for the list's own order. The two state columns put the worst first.
- **The Backup and Auto save columns narrow to On or Off**, and each state column narrows to its results. A saved link with `?autoSave=failed` no longer narrows the list; use `?saveState=failed`.
- **Turning Auto save on says which login it saves with, and when.** Auto save uses the login the backup works with. For a device with no working login yet, the dialog says it saves once one works, and the list shows "Waiting for a working login". Before, both read as if the save was about to go out.
- **Save state** shows a device's newest save, whether a person or Yagra asked for it.
- **API: `GET /api/v1/config-backups`** carries `logins_total`, `logins_failed`, `logins_all_refused` and `last_save`.

### Bug Fixes

- **A device up longer than 497 days shows its real uptime** where its profile reads the SNMP engine's own clock: Cisco IOS/IOS-XE routers, Catalyst switches and wireless controllers, and Huawei CloudEngine switches and USG firewalls. Some of them, such as a Cisco 2504 controller, stopped at 497 days before. A Nexus still counts from zero again after 497 days, because it reports nothing better. The value is collected as `snmp_engine_time_seconds`, in the new metric set **SNMP engine uptime**.
- **A restart is no longer missed on a device whose uptime had stopped at 497 days.** If it came back within two minutes of the last poll, Yagra took the restart for the counter starting over.

## v0.3.107 — Turn on config backup while importing from Discovery, turn on and test Auto save for many devices at once, back up selected devices now, and a daily backup that carries on after a restart

### New Features

- **Config backup can be turned on while importing from Discovery.** Tick "Back up configs" under the discovered devices, pick the CLI logins to try, and Yagra starts trying them within about a minute; the first login that works backs the device up. The count shows how many of the selected devices have a known model; the others are imported too, and a button lets you pick their model. The switch starts off every time, because it sends logins to devices. Over the API, `POST /api/v1/discovery/import` takes an optional `config_backup`, and `GET /api/v1/profiles` lists each profile's `config_models`.
- **Turn on and test Auto save for many devices at once.** Tick "Turn on auto save too" when you import from Discovery, or when you turn on config backup for several devices. Under Nodes ▸ Config backups, select rows and press "Auto save on" or "Test auto save". The Auto save column shows how each device's last save went, with the reason when it failed, and can be narrowed to failed, waiting or saved. A device's Config tab has a Test button too. Admins with access to every folder only.
- **Back up selected devices now from the list.** Under Nodes ▸ Config backups, select rows and press "Back up … now". Only devices whose login is known to work are fetched, a few at a time, as many as the backup schedule allows. Before, this meant opening each device's Config tab.
- **API: `POST /api/v1/config-backups/fetch`** fetches the nodes you name, up to 5,000, and answers which were asked for and which are not ready. `GET /api/v1/config-backups` carries `fetch_waiting`, and `POST /api/v1/nodes/{node_id}/poll` answers `config_check`.
- **API: `POST /api/v1/config-backups/auto-save/test`** saves the nodes you name once each, up to 5,000. `POST /api/v1/config-backups/switch` and the `config_backup` of `POST /api/v1/discovery/import` take an optional `auto_save`. `GET /api/v1/config-backups` and a node's config backup carry `auto_save_testing`.

### Improvements

- **⚠️ Turning Auto save on now sends the save command to the device right away.** Yagra fetches the device and saves its running configuration to startup once, even when nothing is unsaved, so you learn at once whether the save works. Changes you had left unsaved on purpose go into startup too. Before, nothing was sent until a fetch found unsaved changes. The devices are done a few at a time, as many as the backup schedule allows. A device in a maintenance window waits for it to end, and one whose login is still being looked for waits until it is found. A device that already had Auto save on is not tested by the upgrade: select it and press "Test auto save".
- **Yagra is offered under AGPL-3.0-only.** The note that a separate commercial license may be available is gone from the README, `CONTRIBUTING.md` and `NOTICE`.

### Bug Fixes

- **"Poll now" clears an "Unsaved configuration" alert once you have saved the device.** For devices Yagra compares over the command line (Huawei VRP, Cisco NX-OS), whether the configuration is saved is read only when it is backed up, so polling again never cleared the alert. "Poll now" now backs up a device last seen as unsaved and compares it again, which takes a minute or two. Where Auto save is on it does not, because that backup would save the device; use "Fetch now" there.
- **An "Unsaved configuration" alert closes soon after a backup finds the device saved.** Before, it stayed open for two more polling intervals.
- **A device whose login was refused reads "In progress" while Yagra still has another login to try.** Nodes ▸ Config backups and the mark in the inventory tree used to say "Needs attention" after the first refusal. They now say so once every login has failed, or when the device does not answer. `GET /api/v1/config-backups` carries `logins_left`.
- **A scheduled config backup carries on after Yagra restarts.** If Yagra restarted, or a standby took over, while the daily backup was running, the devices not reached yet were skipped until the next day. The backup now waits up to 90 seconds for the pollers to report in and then continues.
- **A node's Config tab keeps the settings you are editing.** While Yagra was still looking for a login, each refresh of the tab put unsaved changes back to the stored values.
- **An automatic save that could not log in is recorded as failed.** Before, a login or connection failure ahead of the comparison left no record, so the device looked as if nothing had needed saving.

## v0.3.106 — Select table rows by clicking them and several at once with Shift+click, turn on config backup from one device's menu, and a configuration import leaves out metric names Yagra cannot use

### Improvements

- **Importing a configuration bundle leaves out metric names Yagra cannot use.** A threshold rule or collection item with such a name (a space or a hyphen in it, for example) is skipped, and a URL monitor loses only the extraction rule that carries it. Everything else is imported, and the result, dry run included, says what was left out. Before, the import stored them as they were, and they never worked.
- **Config backup can be turned on from one device's own menu in the inventory tree.** Right-click a device that is not backed up and choose "Turn on config backup…". Before, only a selection of nodes or a folder had it.
- **Select rows by clicking them, and several at once with Shift+click.** Clicking anywhere on a row ticks or clears it, and leaves the other rows as they are; before, only its checkbox did. Shift+click takes every row from the last one you pressed, and Shift+click on a ticked box clears the whole run. Selected rows are highlighted in tables. This works on Config backups, Duplicate nodes, Reclassify, a Meraki organization's devices and Discovery's results, and in the checkbox lists for IP ranges, Meraki networks, notification rules and report schedules.

### Bug Fixes

- **The import result says why a row with an invalid value was skipped.** It used to show the internal code `skipped_invalid_value`.

## v0.3.105 — Turn on config backup for many devices at once from the inventory tree, narrow the config backups by node, folder and model, and config backup on hundreds of nodes no longer stops Yagra from answering

### New Features

- **Turn on config backup for many devices from the inventory tree.** Pick several nodes and open "More…", or right-click a folder to take every device under it, and choose "Turn on config backup…". A device whose model Yagra does not know can be given one in the same dialog; before, that meant opening each device's Config tab. Up to 5,000 nodes at a time. The devices are fetched in the next scheduled run.
- **Config backups can be narrowed by node, folder and model.** The list has Folder and Model columns, and a folder's name also finds the devices in the folders under it, so "select all" takes only the devices you mean.
- **API: `POST /api/v1/config-backups/plan`** says where the nodes you name, or a folder's, stand before you switch them on. `POST /api/v1/config-backups/switch` takes `models`, a model per node for those Yagra knows none for, and each row of `GET /api/v1/config-backups` carries `name` and `group_id`.

### Bug Fixes

- **Config backup on several hundred nodes no longer stops Yagra from answering.** Core keeps two ports open for every node with config backup on, and at around 500 nodes it reached the container's default limit of 1,024 open files. The WebUI, the API and the health check then stopped answering, and metrics were not stored. Core now raises that limit to 65,536 when it starts, and logs a warning if the host does not allow it.
- **Setting up config backup on many nodes one by one no longer slows Yagra down.** Each save made Yagra rebuild the polling plan of the whole fleet, which none of these settings affect. On a deployment with 7,000 nodes, a save every few seconds kept the CPU busy and made every screen slow. Saving a node's config backup, switching many nodes at once and searching for a login again no longer do this. Open screens still update.

### Security

- **An imported configuration can no longer change a metrics query.** The check that closes alerts whose data stopped arriving puts the alert's metric name into a query. A configuration bundle could carry a name with special characters in it, and those characters became part of the query. They are now treated as plain text. Importing a bundle needs an Admin.

## v0.3.104 — Open browser tabs move to the new WebUI after an upgrade, a failed bus or flow-reception change no longer leaves alerting paused, and the MAC maker registry is refreshed

### Improvements

- **An open browser tab moves to the new WebUI after an upgrade.** It used to keep running the old screens until someone reloaded the page. Now a "Load new version" button appears in the top bar, and the next move to another screen loads the new version by itself. The sign-in page and the public dashboard reload on their own, and so does a dashboard nobody has touched for five minutes. An automatic reload never cuts off a save, an upload or an open dialog, and the button lets a save that is still being sent finish first. The upgrade that brings this change still needs one manual reload.
- **The maker behind a MAC address knows the newest registrations.** The IEEE registry compiled into Yagra was refreshed (12 more assignments).

### Bug Fixes

- **A failed bus or flow-reception change no longer leaves alerting paused.** Switching remote pollers or flow reception opens a short fleet-wide maintenance window. If the change could not be handed to the updater, Yagra closes that window again, but it did not when core's clock ran ahead of the database's, and alerting stayed paused for up to five minutes.

## v0.3.103 — Yagra alerts when a device restarts, the network map draws nodes with no link, and scripts can read every node's ports and VLANs in bulk

### New Features

- **Yagra now alerts when a device restarts.** Every device polled over SNMP has its uptime compared with the poll before; when it went back, the new alert "Device restarted" (warning) opens, and it closes by itself once the device has been up 30 minutes. **After the upgrade this rule is on for every node.** Change its severity, or narrow or remove it, under Thresholds, where its metric is `device_restarted` (1 from the restart until 30 minutes up, otherwise 0), which can also be charted. Servers and other devices on a profile with the Host resources template also report the host's own uptime, now collected as `hr_system_uptime_ticks`, so restarting only `snmpd` there raises nothing; on other devices, restarting only the SNMP agent looks like a device restart. The 497-day wrap of the uptime counter is not a restart. A device that also sends a `coldStart` trap normally raises one alert, not two. A restart found inside a maintenance window raises none. A restart that happens while Yagra itself is down is missed, and Meraki nodes read from the Dashboard are not covered.
- **Scripts can read every node's ports and VLANs in bulk.** `GET /api/v1/nodes/interfaces` gives each node's interfaces with their name, description, speed, IP addresses, VLANs and link aggregation; `GET /api/v1/nodes/vlans` gives each node's VLANs with their name, state and gateway. Both page by node: `limit` is a number of nodes (default 50, at most 200), and `next_cursor` is `null` on the last page. A token restricted to folders gets only the nodes in them. Live status and traffic are not included; `GET /api/v1/nodes/{node_id}/interfaces` still gives those, one node at a time. (#71)

### Improvements

- **Four more lists have a "Select all" box.** It ticks or clears every row at once: a site's IP ranges in Discovery, the organizations and the networks in the Cisco Meraki settings, and the components in the Upgrade dialog. Rows that cannot be chosen are left out, and say why in the row. On a touch screen, the rows of every such list are now tall enough to tap in the desktop layout too, not only in the phone layout.
- **The network map draws nodes with no discovered link.** They used to be only a count in the side panel, so an access point whose switch reports no neighbor was nowhere on the map. Now each one is drawn on its own below the linked part: boxes first, in role order, then access points as circles. They can be pressed, searched and placed by hand like any other. When a level's linked and unlinked nodes together pass 2,000, the unlinked ones are left out and the side panel says so; if none of them has a link, the map itself says that instead of drawing nothing. API clients: `GET /api/v1/topology/map` (and `get_topology kind=map` over MCP) now lists these nodes in `nodes`; `linked_node_count` and `isolated_count` mean what they did.
- **The network map's automatic layout stands on the snap grid.** Boxes nobody has moved used to sit a few pixels off the grid points, so a box placed with Snap on never lined up with them. Every box now has its top-left corner on a grid point. Boxes placed by hand stay where they were put; the others move by up to a few dozen pixels, more toward the bottom or right of a large map.
- **The maker behind a MAC address knows the newest registrations.** The IEEE registry compiled into Yagra was refreshed (10 more assignments).

## v0.3.102 — Yagra Census can supply the site folders and IP ranges, and a new account chooses its own password first

### Breaking changes

- **A new local account has to choose its own password at its first sign-in.** The sign-in page accepts the password the account was created with, then asks for a new one before letting anyone in. This covers accounts added in Settings ▸ Users and the first `admin` of a new installation, whether its password was generated or came from `YAGRA_ADMIN_PASSWORD`. Accounts that already exist are not asked, and neither are SSO, directory and service accounts. An administrator's reset does not excuse an account that has never signed in, and does not ask again on one already in use. **For scripts:** `POST /api/v1/auth/login` answers `403 password_change_required`, with no token, for such an account; the new `POST /api/v1/auth/initial-password` (`username`, `current_password`, `new_password`) sets the password and returns a token.
- **A ping-only profile now means ping only.** A node whose profile is in the "Ping only" category (the built-in Generic ping, or one of your own) is no longer polled over SNMP, even with a credential bound or `YAGRA_SNMP_COMMUNITY` set. Before, only removing the credential stopped it, and with `YAGRA_SNMP_COMMUNITY` set nothing did. The credential stays on the node, so choosing an SNMP profile again resumes polling; Edit node and Add node hide the credential field while a ping-only profile is chosen. `snmp_configured` on `GET /api/v1/nodes/{node_id}` and in the MCP tool `get_node_status` is `false` for such a node. **On upgrade, nodes that are being polled keep being polled:** a node on Generic ping with a credential moves to Generic SNMP, which collects the same items (and from there, as any node on Generic SNMP does, to its vendor's profile once Yagra recognises the device), and a ping-only profile of your own that has such a node changes its category to Generic SNMP. Three things to check afterwards: a node you had put on Generic ping to stop SNMP has to be put back on it once; a moved node no longer gets the thresholds or poll interval you attached to Generic ping; and a node on Generic ping, or on a ping-only profile of your own that did not change category, polled only through `YAGRA_SNMP_COMMUNITY` with no credential of its own, stops being polled over SNMP until you give it an SNMP profile.
- **An account restricted to folders can no longer change the NetBox integration.** Adding, editing, removing, testing or syncing a NetBox server answers `403 scope_unsupported` for such an account, as Meraki organizations already do: a NetBox server writes folders and IP ranges at every site, including ones the account cannot see. Unrestricted Operators and Admins are unaffected. Yagra Census, new in this version, has the same rule.

### New Features

- **Yagra can take its site folders and IP ranges from Yagra Census**, the Suite's CMDB, as it already can from NetBox (Settings ▸ Integrations ▸ Yagra Census). It reads Census's places — region, country and state as region folders, each active site as a site folder, and, if you choose, buildings and rooms below them — and each active site's IP ranges, which discovery and the move-by-IP-range suggestion then use as they use NetBox's. It is read-only toward Census, syncs every hour and on Sync now, and works with or without an API token. Choosing a shallower depth later removes the building or room folders it made, after a confirmation that says how many; their nodes move up to the folder above. A folder whose place leaves Census is marked, never deleted. **While any NetBox folder exists, Census does not sync**: taking NetBox's folders over is not in this version. Removing the last NetBox server ends that wait, and Census then makes its own folders beside the ones NetBox left; the dialog says so first. The API is under `/api/v1/census/` (`servers`, `servers/{id}`, `servers/{id}/sync`, `servers/{id}/depth-preview`, `test`); the MCP tool `get_config` reads the servers as `kind=census_servers`; a folder it made has `origin: "census"`, and its token is a credential of the new kind `census_token` (counted in `used_by_census_servers`).
- **A Meraki node now records the OS version its device runs.** The inventory sync takes it from the Dashboard's `firmware` field, spelled as Meraki spells it (`wireless-29-5-1`), and keeps it in the same OS Version field an SNMP device uses: the node detail's Overview now shows the row for Meraki nodes, and `GET /api/v1/nodes/inventory`, `GET /api/v1/nodes/{node_id}` and the MCP tool `get_node_status` carry it as `os_version`. It follows an upgrade within one sync (five minutes); a node imported by a sync gets its version on the next one. A value with no digit in it, such as `Not running configured version`, is not recorded, and a listing that names no version leaves the recorded one in place.

### Improvements

- **A poller pool is now picked from a list instead of typed** — when adding or editing a node or a folder, setting the pool of selected nodes, and setting up a forwarding destination. The list marks a pool that has no live poller. A mistyped name used to be saved as a new pool that nothing polls. To use a new pool, create it first on Settings ▸ Pollers; registering a poller there still takes a typed name. In the tree's right-click menu, **Custom…** under Poller pool is now **Other pools…**, shown when there are more pools than the menu lists. The API is unchanged.

### Bug Fixes

- **Emptying the CA certificate of a NetBox server now removes it.** Save answered success and kept the old certificate, so the only way to drop one was to delete the server. `PUT /api/v1/netbox/servers/{id}` now clears it on `"ca_cert_pem": null`, as its documentation said; leaving the field out still keeps it.

## v0.3.101 — A Flows tab lists every exporter's traffic, and the API says what kind of device each node is

### New Features

- **A Flows tab lists every exporter's traffic in one place**, between Events and Troubleshoot. It opens on the exporters, with how much each sent and when the last flow arrived — an exporter that stopped shows it in its Last received. The same traffic can be grouped by conversation (with the exporter that saw it), source, destination port or destination AS; a row opens the exporter's Flow tab, or the conversations narrowed to that value. The grouping and the filters are in the address, so a narrowed view is a link; the time window is the screen's own range buttons. Accounts limited to some folders are not shown the fleet-wide lists, as before.
- **Two new flow endpoints keep the exporter in each row**: `GET /api/v1/flow/exporters` and `GET /api/v1/flow/top-flows`. The MCP tool `top_flows` takes them as `kind=exporters` and `kind=top-flows`.
- **A revoked API token can now be deleted.** Settings ▸ API tokens offers Revoke on a live token and Delete on a revoked one; deleting removes the token from the list and frees its name. A token is never deleted while it still works — revoke it first. The API is `DELETE /api/v1/api-tokens/revoked/{id}`, which answers `409 token_not_revoked` for a live token; `DELETE /api/v1/api-tokens/{id}` still revokes, as before. Audit-log rows that name the token are kept.
- **The API now says what kind of device each node is.** `GET /api/v1/nodes/inventory`, `GET /api/v1/nodes/{node_id}` and the MCP tool `get_node_status` carry `device_class` — one of `switch`, `router`, `firewall`, `wireless_ap`, `wireless_controller`, `load_balancer`, `server`, `storage`, `power`, `printer`, `phone`, `camera`, `sensor` or `other` — and `device_class_source`, the signal that decided it. Both are `null` when nothing says, and always for a URL or DNS monitor. The class is taken, in this order, from a wireless controller listing the node as its access point, the node's Meraki product type, its profile's category, and what the device advertises about itself over LLDP/CDP to a neighbour Yagra monitors; no list of model names is kept. `kind` is unchanged and still says how the node is monitored. The node detail's Overview shows it as **Device class**, under Model, with where it came from beside it.

### Improvements

- **The dashboard's flow cards now open the Flows tab.** A card's title opens the grouping it summarizes (Top talkers → sources, Top ports → destination ports, Top AS → AS, Conversations → conversations, Protocol mix and the trend → the Flows tab); a row, or a protocol in the mix's legend, opens the conversations narrowed to that value. The Flows tab keeps its own time window, so the list may cover a longer span than the card's last hour.
- The top bar's tabs sit closer together in a window narrower than 1180px, and below about 1000px the tab row scrolls sideways on its own, so the search box and the user menu stay on the screen.

### Bug Fixes

- A node whose Flow tab has no flows now stays on "no flows". Every refresh used to swap the tab to the empty charts and tables for the length of the request and back, so the tab flickered every few seconds.

### Security

- **The bundled images moved.** VictoriaMetrics v1.156.0 → v1.158.0, VictoriaLogs v1.54.0 → v1.56.0, the updater's docker CLI 29.10.0 → 29.10.2, and alpine 3.24.4 → 3.25.0 (the IP→ASN updater). Yagra's own images take the fixes their bases have not caught up with: busybox 1.37.0-r35 in the web image (CVE-2026-38753, CVE-2026-38754, CVE-2026-38755, CVE-2026-124747) and shadow's login and passwd 1:4.13.1+dfsg1-0+deb12u1 in core and the poller (CVE-2026-150246). An upgrade pulls the new images. What the weekly image scan still finds in the other bundled images has no fixed upstream image yet and does not reach Yagra; each finding is listed with its reason in `.grype.yaml`.

## v0.3.100 — Folders that failed during an upgrade load again on their own, and a device-supplied name can no longer rewrite a webhook body

### Improvements

- **Change address no longer offers the addresses of a port that is down.** Nothing answers there, and the dialog read the first address offered as soon as it opened. A port whose state has not been read yet is still offered.

### Bug Fixes

- **Nodes: folders that failed to load during an upgrade now load again on their own.** While core restarts, the folders on screen could stay at "Could not load this folder's nodes." until the browser was reloaded. The tree now asks again after 5, 15, 45 and 90 seconds, and at once when the live connection comes back; a folder that keeps failing still shows Retry.

### Security

- **A webhook body template can no longer be rewritten by a device-supplied name.** In a channel that sends JSON, a value written inside quotes without `tojson` (`"{{ if_name }}"`) went in as it was, so a port or node name built to close the string could add keys of its own to the payload. Such a value is now escaped inside its string. `{{ x | tojson }}` sends exactly what it did before, and a name with a quote or a line break no longer makes the body fall back to the built-in one.

- **The email library is updated to lettre 0.11.26.** It fixes five advisories (RUSTSEC-2026-0665 to 0669), among them a line break in an SMTP command argument or a header name turning into an extra command or header, and a slow conversion of line endings in a long message body. Email notifications are sent exactly as before.

## v0.3.99 — See which folders NetBox no longer lists, and the port behind each address when changing a node's address

### New Features

- **See which folders NetBox no longer lists.** A folder NetBox made whose site was deleted in NetBox or is no longer Active now shows its NetBox letter struck through in the inventory tree, and says so at the top of its pane. The inventory filter gains **No longer synced from NetBox**, which keeps just those folders, and the count on Settings ▸ Integrations ▸ NetBox opens the tree with it set. The folders and their nodes are still never deleted for you. `GET /api/v1/node-groups` and MCP `list_node_groups` carry the mark as `netbox_missing`.

### Improvements

- **Change address names the ports.** The current address and every address offered show the port they are on and its description (`Fa0 · Uplink`), or the port alone when it has none.

### Security

- **glibc security fix in the core and poller images.** They now carry glibc 2.36-9+deb12u15, which fixes CVE-2026-136270, and their build fails if it does not get it. The bundled oxidized has no release with the fixed glibc yet; its two findings cannot be reached from outside the container and are listed as such in the weekly scan.

## v0.3.98 — Move a monitored node to another of its addresses without losing its history, and alert values in seconds read as lengths of time

### New Features

- **Move a monitored node to another of its addresses, without losing its history.** More ▸ Change address… on a device node lists every IP address the device reports on its ports; pick one (or type another) and Yagra reads the device there with the node's own credential and says whether it responded. Save waits for that answer, and an address where nothing answers SNMP cannot be chosen; a different device answering turns Save into "Change anyway". Metrics, alerts, thresholds and maintenance windows carry on, and the node stays in its folder. A switched-on config backup carries on at the new address when the change is made by a signed-in person who can switch the backup on; changed by an API token, it stops until switched on again. Loopback, link-local and multicast addresses are neither offered nor accepted. API: `PUT /api/v1/nodes/{node_id}/address` (new), and `POST /api/v1/nodes/{node_id}/rediscover` takes an optional `address`.

### Improvements

- **A clock offset or an unsaved-configuration time reads as a length of time.** An alert on a value counted in seconds said `was 1.3G` on the Alerts list and printed the raw number in its notification. It now reads `was 45y 152d 21h` (a minus sign when the clock is behind), `above 1m`, and under a minute `-0.4s`.
- **The MAC maker registry is refreshed** from the IEEE's published registries, so a recently assigned prefix names its maker.

### Bug Fixes

- **Two switches that share a fabric extender are no longer listed as duplicates.** A Nexus 5k lists the serial of every FEX it drives, so two 5ks with a dual-homed FEX shared a serial and Nodes ▸ Duplicates called them likely duplicates; Discovery marked the second one as "Same device" too. A shared serial no longer counts when each node also reports a serial the other does not.

### Security

- **serde_json 1.0.157 (RUSTSEC-2026-0649, RUSTSEC-2026-0650).** Parsing a JSON value from untrusted input could overflow the stack, and a `RawValue` deserialized from a map skipped validation. Core reads JSON from API clients and webhook senders.
- **The WebUI image takes OpenSSL 3.5.10 and BusyBox 1.37.0-r32** (three High CVEs in OpenSSL, which serves the HTTPS listener, and CVE-2026-140044 in BusyBox).
- **oxidized 0.38.1** (was 0.38.0) takes OpenSSL 3.5.10, which its SSH sessions to devices use (nine High CVEs), with Ruby 3.3.14 and net-ssh 8.2.0.

## v0.3.97 — The clock of a Cisco ACE 4710 and an NX-OS 5.2 Nexus reads correctly, and the MAC maker registry is refreshed

### Improvements

- **The maker behind a MAC address knows the newest registrations.** The IEEE registry compiled into Yagra was refreshed (14 more assignments).

### Bug Fixes

- **A Cisco ACE 4710 and NX-OS 5.2 on a Nexus 5000 no longer report their clock as decades out.** They send `cntpSysClock` with its bytes in the opposite order. The poller now reads such a clock the other way round when that puts it within an hour of the poller's own time; a device of this kind whose clock is more than an hour out is still reported as decades out. An ordinary clock that is years wrong, such as one never set since 1993, is always reported as it is.

## v0.3.96 — Scheduled reports reach Google Chat, Slack and email, daily schedules skip weekdays, and Yagra watches each device's clock

### New Features

- **Yagra now watches each device's clock.** Cisco IOS-XE and NX-OS (`cntpSysClock`, also read on a Cisco wireless controller such as the Catalyst 9800) and Huawei devices that answer their UTC time over SNMP (measured on YunShan; VRP, USG and AC are not confirmed yet) report a new metric, `device_clock_offset_seconds`: the device's clock minus the poller's, positive when the device is ahead. A built-in rule raises a **warning** when a device is a minute or more ahead or behind, after two polls in a row; there is no critical by default, and the rule can be retuned per folder or node like any other. A device that does not answer its clock (classic IOS 15.2 on a Catalyst 2960X, for one) gets no reading and no alert. The reference is the poller's own clock, so keep the poller host on NTP: if every device of one poller is off by the same amount, look at the poller.
- **A scheduled report can now be sent to Google Chat, Slack or email.** In **Dashboard ▸ Reports ▸ Schedules**, an administrator picks the webhook or email notification channels a schedule is sent to, and the language of the message. Each scheduled run posts one short message: the nodes that are down right now, each with how long it has been down and why (no ping reply, or behind another node that went down first), and a link to the full report when the WebUI address is set in Settings ▸ System settings. A webhook receives `{"text": "…"}` and nothing else, the form Google Chat and Slack incoming webhooks both take; a mail carries the same text. A run that could not be generated still sends a line saying so. PagerDuty and JSM channels cannot be chosen. **Send now** on a schedule row generates and sends at once, and Saved reports gains a **Sent** column saying whether each channel took it.
- **A daily schedule can skip weekdays.** Choosing Daily shows a box for each day of the week, all ticked; untick Saturday and Sunday and the report runs on weekdays only. The schedule list reads "Daily · Weekdays 09:00". Weekly still fires on the one day chosen from its list.
- **A new report section, Down nodes,** lists the nodes that are unreachable now, since when, and why.
- API: `ReportScheduleBody` and `ReportSchedule` gain `days_of_week` (the days a daily schedule runs on; absent or empty is every day), `channel_ids` and `message_language`; changing `channel_ids` needs the ManageSystem permission (403 otherwise). `ReportRun` gains `schedule_id`, `delivery_state` and `delivery_error`. New: `POST /api/v1/reports/schedules/{id}/send`.

### Bug Fixes

- **The weekday list in a Troubleshoot schedule now starts on Monday,** like the one in a report schedule.
- **On a narrow window, or in the All nodes split, a node's last tabs were hidden under the time range buttons, and pressing one of them pressed a time range instead.** The time range now moves to its own line under the tabs when the two do not fit side by side, and tabs that still do not fit scroll sideways: by Shift + wheel, by dragging the row with the mouse, or with ← / → (Home / End for the ends) on a focused tab. The Inventory heading on All nodes had the same fault with its buttons, which now wrap under the heading.

## v0.3.95 — NetFlow and sFlow reception become switches in Settings, sFlow closes by default, and an open outage's roll-ups survive a restart

### Breaking changes

- **The sFlow port (UDP 6343) is now closed until you turn sFlow on, and a deployment that receives sFlow today stops receiving it after this upgrade.** `docker-compose.deploy.yml` used to publish 6343 on every host address whether or not anything listened. It now publishes it on loopback only, and opens it to the network when **Settings ▸ Monitoring defaults ▸ sFlow reception** is turned on. If you set `YAGRA_SFLOW_BIND` in `.env` to receive sFlow, turn that switch on after upgrading; the poller restarts and sFlow arrives again. To do the same from a shell instead, add the line `YAGRA_SFLOW_PUBLISH=` (an empty value, which publishes on every host address) to `.env` and run `docker compose -p yagra -f docker-compose.deploy.yml up -d poller`. NetFlow and IPFIX on UDP 2055 keep arriving on an existing deployment, and a remote-site poller (`docker-compose.poller.yml`) is unchanged.
- **No rollback below this release.** Migrations 0197 to 0199 add the sFlow and NetFlow switches, and a core older than this one does not start against a database that has applied them.

### New Features

- **Flow reception is two switches in Settings ▸ Monitoring defaults: NetFlow / IPFIX (UDP 2055) and sFlow (UDP 6343).** Turning one on opens the poller's listener and publishes its port on every host address; turning it off closes the listener and publishes the port on loopback only. The updater recreates the poller, so polling pauses for a few seconds under a maintenance window, and each row shows how many pollers are listening once they report. If the updater cannot apply the change, the switch goes back to where the poller still is, `.env` is put back with it, and the row says the change did not apply. Reading a switch needs View; turning one needs ManageSystem. API: `GET` / `PUT /api/v1/settings/netflow` and `/api/v1/settings/sflow`. MCP: `get_config` with `kind=netflow` or `kind=sflow`.
- **NetFlow stays on where it is on today, and a new installation starts with it off.** Every existing deployment keeps receiving NetFlow and IPFIX after this upgrade, with the switch on. A deployment installed from this release on starts with the switch off: core asks the updater to close UDP 2055 once, as soon as the updater is running, and the poller restarts for a few seconds. If you had already turned NetFlow off by setting `YAGRA_FLOW_BIND` empty in `.env`, the switch reads on with 0 pollers listening; turn it off and on again, or just off, to line the two up.

### Improvements

- **The maker behind a MAC address knows the newest registrations.** The IEEE registry compiled into Yagra was refreshed (10 more assignments).

### Bug Fixes

- **A restart or an upgrade no longer sends "rolled up" notifications again for an outage that was already open.** Core used to bring every alert inside an outage back outside it, then roll each one up again about 30 seconds later. Every channel received a close for incidents it had already closed, and History gained one "rolled up" row per member. Core now restores each alert into the outage it was recorded in. A node whose outage ended while core was stopped now pages on its own. Before, it stayed silent until another node went down or came back.

## v0.3.94 — Unreachable becomes an alert severity above Critical, a routing rule takes its severity and above, and a down node is drawn as a pulled plug

### Breaking changes

- **A node that does not answer now raises an `unreachable` alert, not a `critical` one.** `unreachable` is a new alert severity, ranked above `critical`. Webhook bodies and notification templates now carry `"severity": "unreachable"` for node-down, and its PagerDuty dedup key / JSM alias ends in `:unreachable` — a receiver or a template that branches on `critical` no longer matches node-down. Alerts already open when you upgrade keep `critical` until they close.
- **A notification rule now takes its severity and every one above it.** A Warning rule also receives critical and unreachable alerts, and a Critical rule receives unreachable ones; an Unreachable rule receives node-down alone. Rules are still first-match, so a lower rule placed above a higher one that shares its nodes now takes the higher one's alerts first — the rule list marks that rule "Taken first", and pressing the mark names the rule above. The editor no longer offers Info, which takes every alert; a rule saved with `info` is stored as any severity. The list shows "Critical or above", "Warning or above".
- **PagerDuty and JSM see `critical` one step lower.** Node-down is PagerDuty's `critical` and JSM's P1; a critical alert (a threshold, SNMP not responding, a pool with no poller) is now PagerDuty's `error` and JSM's P2. Warning and info are unchanged (`warning`/P3, `info`/P5). Check any PagerDuty urgency rule or JSM policy that keys on severity or priority.
- **Alert history filtered by `severity=critical` no longer includes node-down recorded after the upgrade.** Add `unreachable` to the filter (in the UI, API and MCP) to keep both. Rows recorded before the upgrade keep `critical`.
- **No rollback below this release.** An older core reads `unreachable` as `info` in History, as "any severity" on a routing rule, and drops a held notification carrying it, so Settings ▸ Upgrade no longer offers versions before this one.

### New Features

- **Unreachable is an alert severity of its own, above Critical.** The order is Unreachable > Critical > Warning > Info. Only a node that stops answering raises it. A notification rule takes its severity and above, so an existing "critical to PagerDuty" rule keeps paging for node-down; to send node-down somewhere else, add an Unreachable rule above it. Alerts ▸ Active, History, a node's Alerts tab and the dashboard draw it with the pulled plug, and it sorts first. Event rules cannot use it — a log line or a trap means the node is answering.

### Improvements

- **A node that does not answer no longer looks like one with a critical reading.** Unreachable keeps its red, but its dot is now a pulled plug — in the inventory tree, a folder's node list and the map's side panel. A folder row in the tree also shows a red plug chip with how many nodes inside do not answer, so a closed folder says it too. A down node whose SNMP alert is also open now shows as Unreachable rather than Critical.
- **The maker behind a MAC address knows the newest registrations.** The IEEE registry compiled into Yagra was refreshed (38 more assignments).

### Security

- **The core and poller images take Debian's fixed libpam and zlib.** Their runtime stages now install the security updates Debian has published since its base image was last rebuilt, which clears libpam (CVE-2025-6020) and zlib (CVE-2026-85091) from the weekly image scan. The findings in the bundled nats, PostgreSQL and Redis images, whose upstream tags have no fixed build yet, were checked one by one and none is reachable from Yagra: it serves no QUIC, runs Redis and PostgreSQL without TLS and unpublished, and asks PostgreSQL for no XML.

## v0.3.93 — A node's alert history on its own page, network-map boxes moved only in edit mode, and stacked HP ProVision switches recognised

### New Features

- **A node's page has an Alerts tab with that node's alert history.** It sits left of Events, on every kind of node, and lists what Alerts ▸ History lists — each alert fired, cleared or grouped into an outage, newest first, a row opening to what it was grouped into and what it sent — for that node alone, without the Site and Node columns. Severity, What, State, Event and When narrow it as on History, and the filters stay in the page's address (`alerts.severity=…`). Nothing changes in the API: `GET /api/v1/alerts/history?node_id=` and the MCP `get_alert_history` already answer this. What is open now is still the state badge beside the node's name.

### Improvements

- **Network map boxes move only in edit mode.** A box dragged by mistake no longer moves: the map now opens for viewing, where dragging a box pans the map and clicking it opens it as before. **Edit layout** (top right of the map, for whoever may change the monitoring) turns on editing: the frame takes the accent colour, the grid dots stay on, Snap, Auto layout and Done appear, and a click picks a box instead of opening it. **Done** or Escape returns to viewing; a reload always starts there. Saving is unchanged — each drop is saved at once with Undo. The same button is on a folder's map in Nodes, where in edit mode a finger on a box now moves it (on the background it still scrolls the pane).
- **The maker behind a MAC address knows the newest registrations.** The IEEE registry compiled into Yagra was refreshed (7 more assignments).

### Bug Fixes

- **A stacked HP ProVision switch (such as two 2920s) is now recognised as one.** A stack answers with a different sysObjectID (`1.3.6.1.4.1.11.2.3.7.8.5.…`) and calls itself `HP 2920 Switch Stack` in its banner, so v0.3.92's rule missed it: it stayed on Generic ping, was not offered in Nodes ▸ Reclassify, and showed no OS version. It is now offered there for HPE ProVision switch, and its OS version (`WB.16.02.0012`) fills in within the hour. How a stack lays out its CPU, memory and sensor rows has not been measured yet.
- **A node set to try every CLI login now also tries one added later.** Ticking every login on a node's Config tab, or in the Switch on dialog, saved a copy of the logins that existed at that moment: a login added to Credentials & secrets afterwards appeared at the bottom of the node's list unticked and was never tried, and reordering Credentials ▸ CLI did not change the node's order. Every login ticked in the order Credentials ▸ CLI lists them is now saved as "every CLI login", which follows that list. A node limited to some logins, or with every login in an order of its own, keeps exactly what was picked. A node started before this keeps its copy until it is saved again — its Save button is lit for that.

## v0.3.92 — Boxes dragged into place on the network map, HP ProVision switches monitored, and one time range for a node's page

### New Features

- **HP ProVision switches (ProCurve / ArubaOS-Switch — the 2530, the 2920 and their kin) are recognised and monitored like Cisco and Huawei switches.** They used to match no classification rule and fell to Generic ping, with no vendor, no OS version and nothing beyond the interface counters. A new built-in profile, HPE ProVision switch, collects CPU usage, memory per slot (with its usage computed, `hp_mem_used_pct`) and the state of each power supply and fan (`hp_sensor_state`, 4 = good). Their vendor reads `HP` and their OS version is read from the banner (`YA.16.02.0012`). Port VLANs — access, trunk and its allowed list, the VLAN names — are read from Q-BRIDGE-MIB, and a configuration backup uses oxidized's `procurve` model. **A switch already being monitored keeps its profile until it is moved in Nodes ▸ Reclassify**; its vendor, OS version and VLANs fill in on their own within the hour. The 2530 answers no temperature, so none is shown, and transceiver light levels are not read on these switches.

- **Boxes on the network map can be dragged into place, and they snap to a grid.** Press a box and move it; press the background to pan as before. While a box is dragged the grid's dots show and a dashed outline marks where it will land (its top-left corner on a 24 px cell); hold Alt to place it freely, and the Snap button switches the grid off for this browser. A Wi-Fi access point, or a bundle of them, follows its switch and can also be moved on its own. Shift + click marks several boxes to move together, and a focused box moves one cell per arrow key. A drop is saved at once and the map's top-left corner says what moved, with Undo; Auto layout returns the level to the computed one. The placement is kept per folder level and is the same for everyone. Placing needs the permission to change the monitoring configuration (Operator and up); a folder-scoped account places only the folders it can see, not the whole network. Placing boxes does not trigger a reload of the monitoring configuration. New in the API: `PUT /api/v1/topology/map/placement?group=` replaces a level's placement, and `GET /api/v1/topology/map` (and MCP `get_topology` with `kind=map`) returns it as `placement`. The same works in a folder's own map on the Nodes page with a mouse or pen; there a finger still scrolls the pane, so on a touch screen boxes are moved on the full map.

### Improvements

- **A node's page has one time range, at the right end of its tab row, and everything on the tab follows it.** The availability graph used to carry 24h/7d/30d/90d of its own, which moved only the graph, while the charts below followed a separate set of buttons — and on a Wi-Fi AP or a Meraki switch there were no such buttons, so the charts could not be moved at all. Now one control (1h, 6h, 24h, 7d, 30d, 90d and a calendar) stays on screen however far the page scrolls, and the availability graph draws the same period (24h for 1h and 6h, the shortest it keeps; the graph then names the period it drew). The per-section buttons on Overview, DNS, Meraki, the Interfaces dock, Collection and Flow are gone. 3d moved from the buttons into the calendar's quick picks, and System health offers the same six windows.
- **A folder's page has a Maintenance… button, as a node's does.** It sits beside Edit group and opens the Add maintenance window dialog for that folder and everything under it — before, a folder could be put into maintenance only from the tree's right-click menu. It is shown to anyone who may open a maintenance window, whether or not they may edit the folder.

### Bug Fixes

- **An empty SFP slot is no longer shown as a transceiver called "No Card".** An HP ProVision switch describes each empty slot that way, and the text was stored as the port's transceiver model; the stored values are cleared on upgrade. A pluggable in a port whose medium MAU-MIB already reports now shows its part number (`J4858C`), from ENTITY-MIB's model column.
- **The maintenance window dialog no longer blanks the WebUI for a folder whose time zone the browser does not know.** The dialog offers the site's own clock, and a zone name the browser cannot compute made the whole page go dark when the dialog opened — from a folder, from a node in that folder, or from the tree. It now opens on your display time zone instead.

## v0.3.91 — Outage notifications that name every grouped node and update as more join, where and why each notification went, and what an SNMP request ran into

### Breaking changes

- **An outage that gains grouped nodes after it paged sends an update to the same incident.** The notification event `update` is new: JSM gets a note on the open alert, and a webhook a POST whose body says `"event": "update"`. Email and PagerDuty send nothing for it (PagerDuty can add to an alert only with another `trigger`, which would re-open and re-page an incident someone had resolved). Updates are gathered for a minute after the first new node, and go only to the channels that received the outage's fire. ⚠️ A webhook that treats every POST as a new alert will count these as alerts, and a channel template that branches on `event` with a final `{% else %}` sends its fire text for an update unless it adds an `update` branch (ADR-270).
- **The delivery log is no longer a page of its own.** Alerts ▸ Delivery log became the Notifications view of Alerts ▸ History (shown to Admins, as the log was); `/alerts/deliveries` redirects there, keeping its filters under `sent.`-prefixed keys. A channel's "Show delivery log" opens it (ADR-270).

### Improvements

- **The maker behind a MAC address knows the newest registrations.** The IEEE registry compiled into Yagra was refreshed (7 more assignments).
- **A long press on a phone opens the inventory tree's right-click menu.** On a device with no mouse (a phone, or a tablet without one), holding a finger for half a second on a folder, a node, the Ungrouped row or the empty tree opens the menu a right-click opens, just below the row; a tap still selects, and a finger that moves still scrolls. iPhone Safari sends no right-click for a long press, so the menu could not be opened there at all. On such a device the tree's rows no longer drag: move a node with the menu's **Move to group…** or the row's ↗. A mouse right-clicks and drags as before (ADR-271).
- **A maintenance window's end is always a date and a time, and every date and time box steps with ▲▼.** The Add/Edit maintenance window dialog no longer chooses between a length and a picked end: End is always shown, the length buttons became shortcuts under it (`+30 min` … `+8 h`) that fill it from the start, and the length the two make is shown under it (`Length 2h`). Moving the start moves the end with it, so the length stays. A new window opens filled in, from the next whole hour to an hour after it (**Now** still starts it at once), and the end never stays at or before the start: ▼ on the end stops short of the start, and an earlier time typed in the end (`02:00` for a `22:00` start) moves to the next day once the end is left. Start and End line up in the same columns. Every date and time box in the WebUI (the maintenance dialog, a node's custom range, a column filter's From/To, the config backup, delivery hours and the report and Troubleshoot schedules) now carries ▲▼ at its right edge, and the box's own ↑/↓ keys do the same: a date moves a day, an hour an hour, a minute to the next quarter (`22:10` ▲ is `22:15`); holding a button keeps stepping, and where a date and a time are a pair, a time stepped past midnight moves the date. A time is now two boxes, hours and minutes; `22:00` or `2200` pasted into the hour box still fills both. Full-width digits typed through a Japanese input method (`２２`, `２０２６－１１－２０`) now read as the same numbers in every date and time box; the hour and minute boxes had emptied themselves under the input method.
- **The notification of an outage's border names every node grouped into it.** With alert grouping on, the node whose notification goes out now carries the down nodes rolled up into it: the title ends "(+2 nodes grouped)", the text body (JSM, email) lists them under "Grouped:", JSM's details carry a `grouped` entry, and the JSON body (webhook, PagerDuty `custom_details`) carries `grouped` (their ids), `grouped_count` and `grouped_nodes`. Templates get the variables `grouped_count` and `grouped_nodes`, and the template editor a "When more nodes are grouped" tab. Nodes rolled up in the same moment as the border fell are included; at most 200 are named or listed by id, and `grouped_count` says how many there are (ADR-270).
- **History keeps where each alert was grouped, and the moment an alert that had paged was grouped.** Opening a History row shows the node it was grouped under, the nodes an outage held, and (for Admins) what that transition sent and whether it arrived. An alert that had paged on its own and was then grouped into another node's outage gets a row of its own, marked "grouped", and so does a grouped node that moves into a wider outage when the node it was grouped under is grouped in turn; fire counts, the latest state changes (`GET /api/v1/alerts/transitions`, MCP `alert_trends` `transitions`, the dashboard's Recent state changes) and the availability graph skip these rows. The Event filter offers Grouped beside Fired and Cleared, and Fired no longer lists them. Active alerts shows "N nodes grouped" beside an outage's border. `GET /api/v1/alerts/history` and MCP `get_alert_history` carry `root_cause`/`grouped_under` and `rolled_up`, and take `phase` (`fired`, `cleared`, `rolled_up`, comma-separated) and `outage_row` (the id of the row that opened an outage: the nodes it held; a row that opened none answers 404). `GET /api/v1/notification-deliveries` and MCP `get_notification_deliveries` carry `check_id` and take `subject` and `check_id`. Migration 0193 adds the columns; rows written before it have none (ADR-270).
- **An SNMP not responding alert says what the SNMP request ran into.** Alerts ▸ Active alerts shows it in the Notes column, and the node's page shows it beside the alert: SNMPv3 handshake timed out, SNMPv3 handshake refused, No answer to the request, Answered with an error, None of the assigned values exist, or Could not send the request. Before, every one of these read only as `snmp_up` 0. The REST alert and MCP `get_active_alerts` / `get_node_status` carry it as `snmp_failure` (`handshake_timeout`, `handshake_refused`, `no_answer`, `refused`, `no_values`, `send_failed`), and the poller counts each in `yagra_snmp_failures_total{kind}`. It is the reason of the poll that fired the alert; it is not kept in History, and an alert restored after a restart has none until it fires again. An SNMPv3 GET whose every reply was an error is now told apart from an agent that implements none of the objects asked for (ADR-268).
- **The delivery log says where each notification went and why it went there.** Opening a row shows the address it was sent to (a webhook's or vendor API's host, an email's recipients; never a key) and the reason the channel was chosen: the routing rule that decided, the catch-all, a hold that could not be stored, a close through the rules that match now or for the incident the channel still holds, the default route, or a test. A new Rule column names the rules, and a deleted channel keeps the name it had. `GET /api/v1/notification-deliveries` and MCP `get_notification_deliveries` carry `destination`, `route` and `route_rules`; rows written before this have none (ADR-269).

## v0.3.90 — Routing rules that hold their alerts outside their hours, the rule's week in its dialog, and narrowing by every chosen tag

### New Features

- **A routing rule with hours can hold its alerts outside them.** Until now, while a During or Outside rule was closed it was passed over, and the next rule below it (or the catch-all) sent the alert, so a weekday-hours rule did not stop an evening alert when an always-open rule below also reached the node. The rule dialog has a new **Other times** choice for a rule with hours that sends: **Next rule** (the default, the behaviour so far) or **Hold**, which keeps the alert at this rule while it is closed and sends it when a rule that sends opens, if it is still open then (an alert that recovers overnight is never sent). The rules table shows "· other times held" after such a rule's hours. The rule body takes `when_closed` (`next_rule` | `hold`); an edit that omits it keeps the rule's own. Migration 0190 adds `routing_rules.hold_when_closed`; a core older than 0.3.90 does not start against this database (ADR-266).
- **The rule dialog shows where the alerts of the nodes it reaches would go, across the week.** Under **Channels**, **Where their alerts go** draws a bar per weekday for the rule as it stands in the dialog, before it is saved: each stretch painted by the rule that decides it (this rule, each other rule, the catch-all, held, or reaches nobody), a legend naming each rule and its channels, a mark at the current time, and a line such as "Now (Wed 17:41, Asia/Tokyo): Critical → JSM Production". Edges fall on the minute. When the nodes split by rules or time zone, a list picks the group. New endpoint `GET /api/v1/routing-rules/preview` (Admin; the draft as query parameters, tags one per line) answers it; it has no MCP tool, since it describes an unsaved draft (ADR-266).
- **Narrowing by tags can ask for a node carrying every chosen tag.** Until now, two or more tags always meant a node carrying any one of them, and nothing on screen said so. Wherever tags narrow something — the All nodes tag filter, a routing rule's targets and an alert-grouping exception's — choosing two or more tags shows **Has any** (the default, the behaviour so far) or **Has all** under the tag list. Two tags are now always joined by "or" or "and" where they are shown: the filter chip ("Tag: core and 24x7"), the line under the targets ("Tokyo or (core and 24x7) · Reaches 8 nodes") and the targets column of the rules and exceptions tables. Saved rules, exceptions and links keep any. `GET /api/v1/nodes` and MCP `list_nodes` take `tag_match` (`any` | `all`); the rule and exception bodies and responses carry `tag_match`, and an edit that omits it keeps the setting's own; `GET /api/v1/node-tags` takes `reach_tag_match` and `GET /api/v1/routing-rules/preview` takes `tag_match`. Deleting a tag is refused when it is one of several tags a rule or an exception needs all of, since losing it would widen that setting. Migration 0191 adds `tags_all` to `routing_rules` and `alert_grouping_exceptions`; a core older than 0.3.90 does not start against this database (ADR-267).

### Improvements

- **Each stretch of the routing coverage week names the rule that decides it.** `GET /api/v1/routing-coverage` and MCP `get_config(kind=routing_coverage)` give every segment a `rule_id` (null for the catch-all, for held when no rule is open, and for reaches nobody), and a stretch now ends where the deciding rule changes, even when two rules send to the same channels (ADR-266).
- **The maker behind a MAC address knows the newest registrations.** The IEEE registry compiled into Yagra was refreshed (9 more assignments).

### Bug Fixes

- **Filtering All nodes by tag finds every node that carries the tag.** On a deployment with more than 5,000 nodes the tag filter examined only the first 5,000 by name, so tagged nodes whose names sorted later were missing from the tree, and only the "some matches are not shown" notice hinted at it. The tag now narrows the search in the database first, so the limit applies only when more than 5,000 nodes actually carry the tag. `GET /api/v1/nodes?tag=` and MCP `list_nodes` change the same way (ADR-265).

## v0.3.89 — Filter All nodes by tag, and tag fields that list the registered tags as soon as they are clicked

### New Features

- **All nodes can be filtered by tag.** The filter menu has a **Tag** section: with nothing typed it offers the tags carried by the most nodes, and typing finds any tag (names starting with the text first), each with how many of your nodes carry it. A node matches when its tags, including those its folders give it and minus the ones it excludes, hold any of the chosen tags. The choice is in the URL as `tag=`. `GET /api/v1/nodes` and MCP `list_nodes` take `tag` (comma-separated, case-sensitive); the new `GET /api/v1/nodes/tag-suggestions` (`q`, `limit`, `chosen`; View, limited to the caller's folders) answers the picker; when it cannot be read, the section shows **Retry** rather than an empty list (ADR-265).

### Bug Fixes

- **A tag field lists the registered tags as soon as it is clicked.** In 0.3.88 the node editor, the folder dialog and the bulk tag dialog offered registered tags only once a match was typed, and picking one still needed Enter, so a registered tag could look missing. The list now opens under the box, narrows as you type, and a click or Enter on a row adds the tag at once; Escape closes it. A tag typed in another case, such as `matsuyama` beside a registered `MATSUYAMA`, takes the registered spelling however it is added (Enter, leaving the box, or a paste), instead of becoming a second tag (ADR-263 Inc.3).

## v0.3.88 — Register a tag by name before anything carries it, Warning and Critical columns in the threshold dialog with a yes/no metric as a severity, and alerts found by the name they show

### New Features

- **Nodes ▸ Tags can add a tag by name before anything carries it.** **+ Add tag** registers the name; it is listed with every count at zero and a ✓ in the new **Registered** column, and the tag fields of the node editor, the folder dialog and the bulk tag dialog offer registered tags as you type. A notification routing rule's tag list offers them too. Registering is a suggestion, not a restriction: any other tag can still be typed. Renaming a registered tag renames its registration, merging drops the old one, and deleting removes it. New endpoints: `POST /api/v1/node-tags` (`tag`, Admin only, `204`, registering one twice is not an error) and `GET /api/v1/registered-tags` (the names, for anyone who may edit nodes; MCP `get_config(kind=registered_tags)`). `GET /api/v1/node-tags` gives each tag `registered`, and a rename or delete answers `registered` too. Migration 0189 adds the `registered_tags` table; a core older than 0.3.88 does not start against this database (ADR-263 Inc.2).

### Improvements

- **A threshold rule's dialog names its Warning and Critical columns, and a rule on a yes/no metric is a severity rather than a number.** The two bound columns now carry a Warning and a Critical heading that stays when the boxes are filled; before, only the grey placeholder said which was which, and it vanished as soon as a value was typed. A rule on a metric that only reads 1 or 0 (`snmp_up`, `http_up`, `dns_up`, `meraki_device_up`, `meraki_uplink_failed` and the like) shows the alert it raises ("SNMP not responding") and a Warning / Critical choice instead of four number boxes, and the rules list shows it as `C SNMP not responding` rather than `C ≤ 0.5`. Nothing stored changes: the choice is saved as the same single bound (0.5 on the side of the fault), and a rule written in any other shape keeps the four boxes (ADR-264).

- **The What filter on Alerts ▸ Active alerts and Alerts ▸ History finds an alert by the name it shows.** Typing `Node` now finds "Node not responding" and `SNMP` finds "SNMP not responding"; before, only the metric name underneath was searched (`liveness`, `snmp_up`). The English and the Japanese names both match whatever the screen's language, and the metric name still does. The `metric` parameter of `GET /api/v1/alerts/history` and of the MCP tool `get_alert_history` match the same way, so a term can now find more rows than before (`up` also finds "Startup config last written").

- **The maker behind a MAC address knows the newest registrations.** The IEEE registry compiled into Yagra was refreshed (31 more assignments).

## v0.3.87 — Rename, merge or delete a tag everywhere at once from Nodes ▸ Tags, an upgrade's maintenance window that covers the restart, and the pre-upgrade backup's progress on screen

### New Features

- **Nodes ▸ Tags lists every tag the deployment names and renames or deletes one everywhere at once.** Each row says how many nodes carry the tag (with what they inherit from their folders), how many carry it themselves, how many folders hand it down, and how many notification routing rules and alert-grouping exceptions name it. A rename reaches nodes, folders, the tags they refuse to inherit, routing rules and grouping exceptions in one transaction, so a rule never keeps waiting for the old spelling; renaming onto a tag that already exists merges the two. A delete is refused (`409 tag_still_targeted`) while a routing rule or a grouping exception would widen without the tag: one naming only that tag and no folder would reach every node, and one joining it to its folders with *and* would reach the whole folders. New endpoints: `POST /api/v1/node-tags/rename` (`from`, `to`) and `POST /api/v1/node-tags/delete` (`tag`), Admin only, each answering how many rows changed per place. `GET /api/v1/node-tags` (and MCP `get_config(kind=node_tags)`) now gives each tag `own`, `folders`, `refusals`, `rules` and `exceptions`, and also lists tags no node carries but something still names, with `nodes` 0 (ADR-263).

### Improvements

- **Settings ▸ Upgrade shows the pre-upgrade backup moving.** When an upgrade changes VictoriaMetrics, the backup copies the whole metrics store, which can take most of an hour on a large one. The page now shows how much has been copied every 15 seconds — for example `copying the metrics: 3,844 of about 7,700 MB` — instead of one unchanging line, so a slow copy can be told from a stuck one. The page also keeps reading the run for as long as it lasts; it used to stop after fifteen minutes. It takes effect for upgrades started from this release onward.

### Bug Fixes

- **An upgrade's maintenance window now covers the restart.** It used to open the moment the button was pressed and close fifteen minutes later, so on a deployment with a long backup (40 minutes in one case) it had expired before core and the pollers restarted — and while it was open it paused every judgement, during a backup in which core was running normally. It now opens just before the restart, once the backup is done, and lasts at most five minutes; the core that comes back still closes it as soon as the run reports. `maintenance_window_id` in the response to `POST /api/v1/system/upgrade` is now always `null`, because no window exists yet when the run is accepted. Switching remote pollers on or off still opens its window at the click, now also bounded at five minutes. It takes effect for upgrades started from this release onward.

## v0.3.86 — Move the bundled images past the weekly image scan: nginx 1.30.7 in the WebUI, oxidized 0.38.0, a Docker 29 upgrade helper, and newer VictoriaMetrics and VictoriaLogs

### Breaking changes

- **oxidized 0.38.0 refuses SSH Diffie-Hellman groups smaller than 2048 bits.** A device that offers only 1024-bit groups can no longer be backed up and shows a failed login on its Config tab.

### Improvements

- **Bundled images moved:** oxidized 0.37.0 → 0.38.0, VictoriaMetrics v1.155.0 → v1.156.0, VictoriaLogs v1.53.0 → v1.54.0, alpine 3.24.3 → 3.24.4, and the upgrade helper `docker:28-cli` → `docker:29.10.0-cli` (the 28 line is no longer rebuilt). The upgrade helper's Compose moves from v2 to v5. Docker Engine 24 or later is now stated as the minimum; the new helper was measured working against Engine 24 and 25.

### Bug Fixes

- **A backed-up configuration's versions keep their time under oxidized 0.38**, which renamed the field Yagra read it from.

### Security

- **The WebUI image installs nginx 1.30.7** (five Critical CVEs, two of them in HTTP/2, which the WebUI's TLS listener uses) and fixed libxslt (CVE-2026-125350, actively exploited), musl, OpenSSL, zlib and libxml2 from Alpine, ahead of a fixed nginx-unprivileged base image.
- **oxidized 0.38.0** carries Ruby 3.3.13 (CVE-2026-97229, actively exploited) and a fixed Brotli. **VictoriaLogs v1.54.0** is built with Go 1.27.4, and **VictoriaMetrics v1.156.0** with the fixed compression library.

## v0.3.85 — Put routing rules in order so the first open one decides, and let a rule hold an alert instead of sending it

### Breaking changes

- **Routing rules now have an order, and only the first open rule that matches an alert sends it.** Rules are read top to bottom; the first enabled rule whose severity and target match and whose hours are open decides alone, and rules below it no longer hear that alert. If you have rules that overlap (an "every node" rule and a narrower one, say), check their order after upgrading: until now both sent. The order starts as the order the rules were created in. Resolves are unchanged: they still go to every matching rule's channels and wherever the fire reached.
- **Migration 0188 raises the oldest core this deployment can go back to** (to 0.3.85): an older core would ignore the order and the holding rules and send to every matching rule.

### New Features

- **Drag routing rules into order** on Alerts ▸ Notification delivery, by the grip at the left of each row. The catch-all stays the last row. `PUT /api/v1/routing-rules/order` takes every rule's id once, first to last, and answers `409 rule_order_stale` when the list has changed since it was read. `GET /api/v1/routing-rules` and MCP `get_config(kind=routing_rules)` list the rules in that order.
- **A rule can hold instead of send.** Choose **Hold** in place of channels: while it is the first open rule that matches, the alert is kept back and goes out when another rule takes over, if it is still open; one that resolves first is never sent. Put a holding rule for one site's nights above the rule for everything to keep that site quiet at night. Rules carry `hold` in the API.

### Security

- **`url` 2.5.8 → 2.5.9** (RUSTSEC-2026-0592: a stack overflow in `Url::origin()` on a deeply nested `blob:` URL). Yagra does not call it on untrusted input; the bump clears the advisory.

## v0.3.84 — Give routing rules their own hours, a catch-all and a week of coverage, pick notification targets by folders and tags, and edit a maintenance window after it is made

### Breaking changes

- **Delivery hours are a routing rule's own now, and the schedules you made no longer hold anything.** After upgrading, notifications that a schedule kept back overnight go out at once. Each old schedule is listed above the routing rules so you can rebuild it as a rule's **When** and delete it. `POST /api/v1/delivery-hours` and `PUT /api/v1/delivery-hours/{id}` are gone; listing and deleting stay, and so does the default time zone.
- **The end of an incident goes out at once, at any hour.** An alert that resolves outside a rule's hours used to wait for the morning; it now goes straight away to the channels of every rule that matches the alert, whatever their hours, and to any other channel its fire reached (the catch-all, say). A channel whose rule was closed when the fire came may get a close for an incident it never opened; the other way round, a core restart would have left an incident open. A fire that was still held when it resolved is still dropped with its end.
- **Migration 0186 raises the oldest core this deployment can go back to** (to 0.3.84): an older core would ignore a rule's hours and send it at any time.
- **A deployment upgraded to this version cannot go back to an earlier core without restoring a backup.** Migration 0185 lets a routing rule name folders; an older core would ignore them and send such a rule's alerts for every node, so it is kept from starting.
- **Alert grouping's per-folder levels are now exceptions, and the weakest one reaching a node wins.** Each folder level became an exception naming that folder. A node inside nested folders used to take the nearest folder's level; it now takes the weakest of every exception that reaches it, so a weaker parent now wins over a stronger child and more notifications go out where that was set up. `PUT`/`DELETE /api/v1/alert-grouping/folders/{group_id}` are gone; use `POST /api/v1/alert-grouping/exceptions` and `PUT`/`DELETE /api/v1/alert-grouping/exceptions/{id}`, and read `exceptions` (each with `group_ids`, `tags`, `level`) instead of `folders` from `GET /api/v1/alert-grouping` and MCP `get_config(kind=alert_grouping)`.

### New Features

- **A routing rule's hours say which time zones they are read in.** Under the times of a rule set to **During** or **Outside**, the dialog lists the zones the rule's nodes keep time in and how many nodes each — "Asia/Tokyo · 7 nodes", with nodes that fall back to the deployment's default zone marked "default" (three zones at most, then "+N zones"). The two times sit on one line. `GET /api/v1/node-tags` answers `reach_zones` (`zone`, `nodes`, `default`, most nodes first) for a reach question, and an empty `reach` now asks about every node (ADR-262 decision 11).
- **A maintenance window can be edited after it is made.** **Edit** in a window's row opens the add dialog filled in from the window — its target, work, start, end and the zone it was asked in — and **Save** replaces them. Whether the window is switched on stays as it was, and the fleet-wide window an upgrade opens cannot be edited. REST: `PUT /api/v1/maintenance-windows/{id}/definition` takes the create body and answers 204 (409 `window_not_editable` for the upgrade's window); `PUT /api/v1/maintenance-windows/{id}` still only switches a window on or off.
- **Folders and tags can be joined by "and".** When a routing rule or an alert-grouping exception names both folders and tags, a switch between the two lists picks **or** (inside one of the folders, or carrying one of the tags — what every existing rule and exception keeps) or **and** (both). Under the lists the pick is written out with what it reaches — "Japan or WORLD · Reaches 8 nodes · 6 + 7, 5 in both". The API takes and returns `join` (`or` / `and`, default `or`) on `/api/v1/routing-rules` and `/api/v1/alert-grouping/exceptions`; `GET /api/v1/node-tags` takes `reach_join` and, when both lists are named, answers `reach_parts` (`by_folder`, `by_tag`, `both`). Migration 0187 adds the column; an older core cannot start against it (ADR-262 decision 10).
- **A routing rule says when it is open.** **When** is **Always**, **During** a weekly window (weekdays and two times) or **Outside** it, read in the local time of the node's site — so "weekdays 08:30–17:20 to NOC mail, outside that to On-call" is two rules. The rule list has a **When** column. REST: a rule takes `when` (`mode`, `days`, `start_minute`, `end_minute`); an edit that omits it keeps it.
- **A catch-all takes what no open rule does.** The line under the rule list sets the channels an alert goes to when no rule that matches it is open, or no rule matches it at all. With none set, an alert whose rules are all closed is held until one opens; one that reached somebody at night is not sent again in the morning. A rule or catch-all whose channels are all switched off counts as none, and deleting a channel takes it out of the catch-all. New: `GET`/`PUT /api/v1/routing-catch-all`, and over MCP `get_config(kind=routing_catch_all)`. The environment's default route keeps receiving every alert.
- **Coverage: where alerts go across the week.** Under the routing rules, every node is grouped by the rules that reach it (and the zone it keeps time in), and each group gets a week of seven day bars painted by where an alert goes: a rule's channels, the catch-all, held, or nobody. A line counts the nodes with a stretch that is held or reaches nobody, and a switch redraws it for warning or info. New: `GET /api/v1/routing-coverage?severity=`, and over MCP `get_config(kind=routing_coverage)` with the same `severity` (critical unless asked).
- **The line beside a site's or node's clock says where an alert goes now** — "Goes to NOC mail until 17:20", "Catch-all (Ops chat)", "Held until Mon 08:30". `delivery` in the folder list, the node detail and `get_node_status` gains `channels` and `catch_all`; the channel names are filled in only for a caller who may read the routing rules.
- **A routing rule and an alert-grouping exception pick their nodes the same way: by folders and tags, mixed.** The dialog's **Applies to** offers **All nodes** or **Only these**, and under the second a list of folders (each reaching every folder beneath it) and a list of tags; a node inside one of the folders or carrying one of the tags is reached. A line says how many nodes the choice reaches. The rule list and the exceptions list show one chip per folder and tag, and mark a folder that was deleted. REST: a rule takes `group_ids` beside `tags` (omitted on an edit, the rule keeps them); `GET /api/v1/node-tags` takes `reach_groups=` beside `reach=`.
- **An alert-grouping exception can name tags**, so a level can be set for, say, every device carrying `no-lldp`, wherever it is filed. The exceptions sit under the level they change, in the Alert grouping section.

### Improvements

- **Active alerts no longer counts nodes in maintenance as "not watched", and the chips above the list are only filters now.** A node inside a maintenance window that sends no data is not a blind spot — someone said it is being worked on — so it is left out of the count (it still counts when its poller pool has no live poller). The count is now a sentence above the list, "N nodes are sending no data. Show", because it counts nodes rather than the alerts below it. The "In maintenance" chip is gone (the Maintenance screen has those nodes), and "Silenced N" reads "N alerts grouped into outages". `no_recent_data` in `GET /api/v1/fleet/watch` and MCP `get_fleet_summary(kind=watch)` leaves out nodes in a maintenance window (ADR-227 Inc.2).
- **Notification delivery reads more plainly: the catch-all is the rule table's last row, and Coverage stands on its own.** The catch-all sits under the last rule in the same columns (All nodes, "No other rule sends it", its channels or "None: waits for a rule's hours") and is set from that row; it is not counted or filtered with the rules. The environment's route (`YAGRA_WEBHOOK_URL` / `YAGRA_SMTP_*`) is no longer drawn as an "Always also sends to" line: while one is set, one line under the table says every alert is also copied there (`.env`), and nothing is drawn when none is. Coverage has its own heading naming what it draws ("Who gets a Critical alert, by day"), says above the week how many of all the nodes reach nobody (or are held) at times with a button to set the catch-all's channels, and labels each row with its node count over its rules and zone (ADR-262 decision 12).
- **The delivery log is its own page, Alerts ▸ Delivery log** (under Monitor, beside History). It used to sit at the foot of Notification delivery. A channel's **Show delivery log** now opens that page narrowed to the channel (`/alerts/deliveries?channel=<id>`). The log's filters keep their names but lose the `log.` prefix in the address, so a link saved from the old place opens Notification delivery without the log.

### Bug Fixes

- **A failed read of the routing rules keeps the previous routing** instead of dropping every rule until the next refresh, which for up to 30 seconds sent no alert to a rule's channels.

## v0.3.83 — Send a routing rule's alerts only for nodes carrying its tags, link every notification to the node's page in Yagra, and save Cisco Nexus configs

### Breaking changes

- **A deployment upgraded to this version cannot go back to an earlier core without restoring a backup.** Migration 0182 adds tags to routing rules; an older core would ignore them and send a tagged rule's alerts for every node, so it is kept from starting.

### New Features

- **A routing rule can name tags.** Its channels then receive only the alerts of nodes carrying at least one of them — the node's own tags, or those of any folder above it, less the ones it removes. A rule with no tags still covers every node. Tags are compared exactly, case included. The rule dialog has a Tags field and the list a Tags column; the REST body takes `tags`, and an edit that omits it keeps the rule's tags. A Poller pool or Meraki organization alert never matches a tagged rule.
- **A routing rule's tags are picked from the tags nodes carry.** The field starts with a switch, **All nodes** or **Only these tags**; the second shows a list of checkboxes, one per tag in use with how many nodes carry it, under a Select all row, and a rule with nothing ticked there cannot be saved. Nothing is typed, so a typo cannot be saved from the screen. Below the list the dialog says how many nodes the chosen tags reach. A rule tag no node carries any more is listed first, marked "no node", in the dialog and on the rule list. New read: `GET /api/v1/node-tags` (Admin, `reach=` for the de-duplicated count), and over MCP `get_config(kind=node_tags)`. The rule API still accepts a tag no node carries yet.

- **Notifications can link to the node's page in Yagra.** Set the address you open Yagra at in Settings ▸ Monitoring defaults ▸ Notification links. Every notification about a node then carries a link to that node's page: a last `Yagra:` line in email and JSM text, a `node_url` entry in JSM's details, PagerDuty's "View in Yagra" link (`client_url`), and a `node_url` key at the top of the webhook's and PagerDuty's built-in alert JSON. Templates get two variables, `{{ node_url }}` and `{{ yagra_url }}`. Poller pool, Meraki organization and Git destination alerts carry no node link. With no address set — the default — every notification is exactly what it was. New endpoints: `GET`/`PUT /api/v1/settings/webui-url` (read: View, write: ManageConfig); over MCP, `get_config(kind=webui_url)`. ⚠️ A webhook receiver that rejects unknown keys will see `node_url` once an address is set.

- **Cisco Nexus (NX-OS) can now be saved.** A Nexus whose configuration is backed up gets the unsaved-configuration check, the Save button and the per-node Auto save switch. Yagra compares with `show running-config diff` after each fetch and saves with `copy running-config startup-config`. The built-in "Unsaved configuration" rule now covers the "Cisco Nexus switch (NX-OS)" profile; an existing deployment gets it through migration 0181 if the rule is still as shipped. The NX-OS commands have not yet been tried on a real Nexus.

### Improvements

- **A recovery now reaches every channel its alert was sent to**, even when the rule that sent it no longer matches — a rule switched off or edited, or a node that lost the tag a rule names. Before, that channel's incident in PagerDuty or JSM stayed open. This holds until core restarts; after a restart, only the channels the rules match now get the recovery.

- **The Add maintenance window dialog reads the same whatever your browser's language.** The first field is now "What's the work?" and starts empty; left empty, the window is saved under the default name, which the field shows. The start is a year-first date (`2026-11-20`, `2026/11/20` also accepted) with its weekday, and a 24-hour time (`2200` becomes `22:00`); the end is picked as a length (30 min to 8 h), or typed after "Set end". The zone name beside the time (`JST ▾`) changes the clock the times are typed in: your own, the target folder's site zone, recent ones, UTC, or a search such as `new york` or `utc+5`. When it is not your zone, the dialog shows the window on your own clock as well, and a time the clocks skip that day is refused. The zone is stored with the window (migration 0184), and the list shows it beside your own times, e.g. `(22:00–00:00 EST)`. `POST /api/v1/maintenance-windows` and `/bulk` take an optional `time_zone` (an IANA name; an unknown one is refused with `invalid_time_zone`), and the list and MCP `list_suppressions` return it.

- **Every other date and time box reads the same way too.** The node page's custom time range, a list's custom date range filter, and the times in the config backup schedule, delivery hours, report schedules and Troubleshoot schedules now take a year-first date and a 24-hour time instead of the browser's own boxes, which showed `mm/dd/yyyy` and AM/PM on an American setup. A time that cannot be read is marked and is not saved; a report schedule no longer reads an empty time as midnight.

- **The maintenance marker in the node tree comes and goes with its window.** It appears the moment a window starts and goes as soon as one is lifted. Opening one from the tree's right-click could leave the marker off for two to three minutes when the browser's clock ran a second ahead of the server's, and a window set to start later did not show its marker when it began; lifting one left it on for two to three minutes, until the alert engine caught up (it re-reads the windows every 30 seconds, then waits for three normal polls). The node's state elsewhere still reads maintenance for those minutes.

- **Taking a node out of maintenance is one press, whatever covers it.** The release panel in the node tree lists what covers the node and offers a single "Take this node out of maintenance": every window naming the node ends, and it is carved out of any folder, profile or fleet-wide window it inherits. Before, the panel had one button per window, so two windows naming one node drew two identical "End maintenance now" and ending one left the node in the other; and "Take this node out" was refused with a 400 on a node only its own windows covered. "Release maintenance" in the right-click menu does the same at once, for the row or for every selected node - before, it opened a panel for the right-clicked row only, even with several nodes selected. New endpoint: `POST /api/v1/maintenance/release` (`node_ids`, ManageMaintenance); a window due to begin within the minute is cancelled too, one planned later is kept.

- **A maintenance window opened over several nodes is named after each node.** Selecting seven nodes and choosing 1h opens one window per node, as before, but each is now named "Maintenance — <node name>" rather than "Maintenance — 7 nodes", which made no sense on any one window afterwards. A work description you type is still used as is. `POST /api/v1/maintenance-windows/bulk` replaces `{node}` in `name` with each node's name.

### Bug Fixes

- **A NetBox sync no longer deletes the IP ranges it has just written.** When the database server's clock stepped back during a sync, the sync's own clean-up could read a range it had just stored as one NetBox no longer lists and remove it, until the next sync put it back. A folder could likewise be shown as missing from NetBox right after a successful sync. Every row a sync refreshes is now stamped with the time the sync started, and a sync always starts after the previous one, whatever the clock reads. For the same reason, a Sync now pressed while a sync was running could be dropped instead of run next; it is now kept.

### Security

- **The stored running-vs-startup comparison now goes through Yagra's own secret pass as well as oxidized's**, for every model. oxidized's filters match a line's start, and a diff prefixes every changed line with `+ ` or `- `, so a changed SNMP community or TACACS key could reach the Config tab's Unsaved view. Lines naming a secret now show `<redacted>` after that word.

## v0.3.82 — Switch automatic save per node, and search the inventory by several words, any address or folder

### Breaking changes

- **Automatic save is switched per node, and `PUT /api/v1/config-save-settings` is gone.** The one deployment-wide switch under Config backups is replaced by an **Auto save** switch on each row of the list, beside **Backup**, and on the node's Config tab; select rows to switch many at once. A client that set the deployment-wide switch now calls `POST /api/v1/config-backups/auto-save` with `node_ids` and `enabled`; it needs the same Admin permission and answers which nodes it switched and which it could not. Only a node that is backed up, on a model Yagra can save, can be switched on, and switching its backup off switches automatic save off with it — switching the backup back on does not bring it back. A deployment that had automatic save on keeps it on for every node backed up at the upgrade whose model Yagra can save; within five minutes Yagra switches it off on any node whose model has no save command, then and whenever a node's model is changed to one. `GET /api/v1/config-backup-schedule`'s `auto_save.enabled` now means "at least one node is on" (ADR-222 Inc.11).

### New Features

- **Each node shows how its last automatic save went.** The Config tab's status card says `✓ Saved <time>` or `✕ Failed <time> · <reason>` beside the switch, and a failed one turns the card to needs-attention. In Nodes ▸ Config backups a node whose last automatic save failed reads **Needs attention**, with `Automatic save failed: <reason>` as its last attempt. The list's rows gain `auto_save`, `save_supported` and `last_auto_save`; the node's config backup and MCP's `get_node_status` gain `auto_save` (ADR-222 Inc.11).
- **Config backups now fetch A10 Thunder ADCs, Huawei wireless controllers and Cisco wireless controllers without a model picked by hand.** A10 is fetched as `acos`, a Huawei AC as `vrp`, and a Cisco controller by what it says it is: `aireos` for AireOS, `ios` for a Catalyst 9800. `acos` is also offered when a model is picked by hand. A Huawei AC and a Catalyst 9800 can also be saved, with the commands VRP and IOS already use; an A10 and an AireOS controller cannot (ADR-210 stage 11).

### Improvements

- **A failed automatic save no longer stops the next one.** Yagra used to stop saving a node on its own after one failed save until a person saved it; it now tries again right after the next fetch, in the login that fetch used. A failure that does not heal — a read-only login, say — therefore leaves one failed save and one audit row per fetch (ADR-222 Inc.11).
- **A device that landed on Generic SNMP when it was imported moves to the profile its classification rule chooses.** When an import caught a device before it had said what it is, it stayed on Generic SNMP for good, even after its hourly identity read filled in its maker and model. Now that read moves it, as long as nobody has locked its profile, and the audit log records `system.node.reclassify_from_generic`. A node on any other profile is still moved only from Nodes ▸ Reclassify (ADR-140 Inc.2).
- **The All nodes search box takes several words, and finds a node by any of its addresses or the folder it is in.** Words separated by spaces must all match, and each may match the node's name, its address, the address of any of its ports, or the name of a folder above it — `tokyo core` lists the nodes with `core` in their name under a Tokyo folder, and `10.20.` finds a router by a loopback. A folder is still shown whole when every word is on its path. The box's placeholder now says `Name, IP or folder`. `GET /api/v1/nodes?search=`, `GET /api/v1/nodes/search?q=` and MCP's `list_nodes` all read a term this way, refuse more than eight words with 400 `too_many_terms`, and match `%` and `_` as themselves rather than as wildcards (ADR-258).
- **Time zones are computed with `jiff` instead of `chrono-tz`, whose repository was archived on 2026-11-17 (RUSTSEC-2026-0555).** Two things a schedule can notice: a wall time inside a daylight-saving gap is now read with the offset in force before the gap, so a daily 02:30 in New York runs at 03:30 on 2027-03-14 rather than at 03:00 — the same rule as RFC 5545 calendars; an overlap still runs once, at its first occurrence, and no day is skipped or run twice. A zone name is no longer case-sensitive: `asia/tokyo` is accepted where it used to answer 400 `invalid_time_zone`, and is stored as `Asia/Tokyo`; aliases such as `Japan` keep their spelling. The list of zones offered is unchanged (ADR-221 Inc.3).

### Bug Fixes

- **A node's Config tab no longer offers Save now or the Auto save switch to an account restricted to folders.** Both are refused for such an account (`scope_unsupported`), so pressing either only ever showed an error; the Config backups list already left them out.
- **A node found by its address is no longer hidden in the All nodes tree.** The server matched a term against a node's address, but the tree then kept only the nodes whose name held it, so typing an IP address showed nothing (ADR-258).

## v0.3.81 — Read a node's backed-up configuration over MCP, and push config backups into a yagra/ folder that keeps the repository's own files

### Breaking changes

- **The config backup Git destination now receives every file under a `yagra/` folder, and keeps whatever else the repository holds.** Before each push Yagra fetches the destination's branch and builds its commit on top of it: `yagra/` is replaced whole, and anything beside it — the configurations of devices Yagra cannot reach, added by hand — stays. A repository that holds commits Yagra did not make is therefore no longer refused. At a destination Yagra already pushes to, the first push after the upgrade moves `<name>.txt` and `deleted/` into `yagra/` in one commit, `Move device configurations into yagra/`, and leaves a top-level file someone edited where it is. Nothing is ever force-pushed. A push is still refused when the branch moves between the fetch and the push (it is tried again ten minutes later) or when the top-level `yagra` is a file. Two deployments pointed at the same repository and branch now overwrite each other's `yagra/` instead of one being refused, so give each deployment its own branch or repository (ADR-210 stage 9).

### New Features

- **MCP clients can read a node's backed-up configuration, with its secrets blanked.** The new `get_node_config` tool answers four views: `text` (one stored version, the latest by default), `diff` (two versions compared, changed lines with three lines of context), `unsaved` (how the running configuration differs from startup) and `versions` (the stored versions and their times). Text comes back as numbered lines; `limit` (default 500, at most 2,000) and `offset` page it, `match` keeps only lines matching a regular expression, and `truncated` says when more follow. Before a line leaves, Yagra blanks secrets a second time after oxidized: a line naming a password, secret, community, key, cipher or similar loses everything after that word, and stored hashes (`$9$…`, `%^%#…`), FortiGate `ENC` values, the community string of a Cisco `snmp-server host` line, a FortiGate SNMP community's `set name`, a Huawei `securityname` and the user and password inside a URL are blanked wherever they sit. Neither filter is complete, so the text views are **off until an Admin switches them on**, signed in, under **Config backups ▸ Config text for AI clients**, where the dialog says what switching on hands over; the new `PUT /api/v1/config-mcp-settings` changes it, and `GET /api/v1/config-backup-schedule` gains `mcp_config_text`. The text views need manage-config, as on the Config tab, and every read — refused or answered — leaves an audit row `mcp.get_node_config node=… view=…`. `versions` needs only view. The tool is not offered to the LLM root-cause agent (ADR-210 stage 10).

### Improvements

- **The maker behind a MAC address knows the newest registrations.** The IEEE registry compiled into Yagra was refreshed (ADR-180).

### Bug Fixes

- **Port VLANs and VLAN names now reach a large, slow Huawei VRP stack.** The hourly VLAN walk had 16 seconds for all twelve of Huawei's columns; a two-member VRP 5.170 stack with 230 interfaces used them up halfway, every hour, and because the walk sends nothing unless every column answers, its ports never showed a VLAN and its VLANs tab stayed empty. The port walk now waits 5 seconds per request instead of 2, which gives it 40 seconds. The name walk that follows gets what is left of a minute, so the two together never hold the device long enough to make a one-minute check on it wait out and be dropped; when too little is left, the ports are sent without names. A walk that still runs out logs `VLAN walk incomplete` at info level with the time it took (ADR-201 Inc.2).
- **A10 Networks appliances now get their model and serial number.** ACOS answers no ENTITY-MIB, where Yagra reads both, so an A10 showed only its vendor and OS version. The model is now the word before `, ACOS` in its `sysDescr` (`TH3040S`, `vThunder`), the same place LibreNMS reads it, and the serial comes from A10-AX-MIB's `axSysSerialNumber.0`. Both appear after the node's next hourly identity read; a model an operator typed or a classification rule names still wins (ADR-147 Inc.12).
- **Config backups no longer offers its deployment-wide settings to a folder-scoped account.** The Change buttons for the fetch schedule, automatic save and config text for AI clients were drawn for any account holding the permission, and the server refused a folder-scoped one on save; they now appear only for an account that sees every folder.

### Security

- **The library Yagra sends e-mail notifications with is updated (lettre 0.11.22 → 0.11.24).** Six advisories were fixed in it, among them a man-in-the-middle forging the SMTP server's replies after STARTTLS (RUSTSEC-2026-0560), SMTP commands injected through a bare CR or LF in a message (RUSTSEC-2026-0561), and a message for a quoted local part sent to a different address (RUSTSEC-2026-0563). The rest let a malicious SMTP server crash or exhaust core (RUSTSEC-2026-0562, 0564, 0565).

## v0.3.80 — Name each node's VLANs in a tab beside Interfaces, and select every row of a table from one box in its header

### New Features

- **A node's VLANs by name, in a new VLANs tab right of Interfaces.** Each VLAN shows its name, how many access and trunk ports carry it, and its gateway: the VLAN interface that routes it (`Vlan30`, `Vlanif30`) with its addresses, or for a Meraki switch the network's MX. A count opens Interfaces filtered to exactly those ports. A VLAN a port uses but the device's own VLAN table does not list is marked **Not defined**, and the tab carries a warning dot. Cisco reads the names from CISCO-VTP-MIB (with the VLAN's active or suspended state), Huawei from Q-BRIDGE, in a second walk after the hourly port VLAN walk — a device without the table still sends its port VLANs. A Meraki switch or MX takes the names, subnets and MX addresses from its network's MX VLAN list, which the inventory sync already read and now keeps. The same rows are served by the new `GET /api/v1/nodes/{node_id}/vlans` and under `vlans` in the MCP `get_node_status` tool, and `GET /api/v1/nodes/{node_id}` gains `vlans_read`. Names appear after the next VLAN walk (up to an hour) and, for Meraki, after the next LAN read of the network (up to a day) (ADR-257, Issue #71).

### Improvements

- **Every table whose rows you tick has one "select all" box, in the header of the tick column.** It selects every row on screen that can be ticked (rows hidden by a column filter are left alone); when some are ticked it shows a dash, and when all are ticked a press clears the selection, hidden rows included. On a phone the box sits in a row above the cards with the count. This replaces the toolbar's **Select all** on Reclassify, **Select all shown** and **Unpick** on Config backups, and **Select all importable** and **Clear selection** on a Meraki organization's devices and on Duplicates; Discovery's results table, which had none, gains it. Duplicates keeps **Select all but the suggested keepers** (ADR-256).
- **The lists of boxes get the same "select all", in a row above the list.** Credentials to try (Discovery's scan and Detect, Neighbors' Detect), the CLI logins on a node's Config tab and in the **Turn on N** dialog, the folders a user or an API token can see, and the fields Rediscover applies. On the Config tab and in the **Turn on N** dialog the **Select all** button is gone: ticking every login with the new box tries them in the order shown, and a login added later is no longer included by itself. A node already saved with every CLI login keeps trying them all and shows them all ticked (ADR-256 Inc.2). In the credential lists the select-all row is the header of one frame around the list, so it reads as part of it (Inc.3).

### Security

- **The DNS library the DNS check resolves through is updated (hickory-resolver and hickory-net 0.26.1 → 0.26.2).** Anyone who could send UDP to the poller could abort a DNS check's lookup with a spoofed malformed datagram, so the check failed and could raise an alert for a healthy server (RUSTSEC-2026-0517), and a server answering with truncated responses was retried without a bound (RUSTSEC-2026-0513). The same release fixes DNSSEC validation and the recursive resolver, which Yagra does not build (RUSTSEC-2026-0506 to -0509, -0514 to -0516, -0518 to -0520, -0539 to -0541).

## v0.3.79 — Start config backup with the CLI logins you pick, and put lists in order by dragging the grip at their left

### Improvements

- **Config backup starts only with the CLI logins you pick.** In a node's Config tab the backup switch is gone. While the backup is off, the connection settings are open with no login ticked, and **Start backup** saves them and asks for the first fetch once at least one login is picked. **Select all** keeps the old behaviour of trying every CLI login. While it is on, **Stop backup** switches it off. Each picked login shows how its last try went (refused, trying, waiting, fetched), and the card says which login of how many it is on while it is still looking. The **Turn on N** dialog on Config backups asks for the logins too; nodes already set up keep their own. While the logins are being read, the list says so, and a read that fails says that instead of showing an empty list. `POST /api/v1/config-backups/switch` accepts an optional `login_order`, used for nodes with no settings yet; leaving it out tries every CLI login, as before. An empty list, a login that is not a CLI login, or one named twice answers 400 `invalid_config_backup` (ADR-240 Inc.2, Issue #70).
- **CLI logins can be put in their try order on Credentials & secrets, as SNMP credentials can.** The CLI tab now has the `#` column and its ⠿ grips. A config backup with no login order of its own (started with **Select all**, or switched on from the list without picking logins) tries the CLI logins in this order. Nothing changes on the server: the order was already stored and read, only the screen did not offer it for CLI logins (ADR-205 Inc.5).
- **Discovery's Scan button is under the scan settings, at the left.** The range, the site's ranges and the folded settings are read top to bottom and Scan is pressed at the end, the way the Config tab's **Start backup** is now placed (ADR-244 Inc.2).
- **The credential lists on Discovery, the Config tab and the switch-on dialog keep every row in its place.** Unticking a credential no longer sends it to the bottom, and ticking it no longer moves it to the end: what is tried is the ticked rows, top to bottom. Every row can now be moved, ticked or not, so the Config tab — which starts with nothing ticked — can be put in order before starting (ADR-205 Inc.7).
- **Lists are put in order by dragging the ⠿ at the left of each row.** The up and down arrows are gone from the credential lists (Discovery, Detect, the Config tab, the switch-on dialog), the `#` column of Credentials & secrets, the sections of the report builder and the world clock's cities. Grab the ⠿ and drag; on a touch screen, press for a moment first, so a swipe still scrolls the page. From the keyboard, press Space on the grip, move with the arrow keys and press Space again (Escape puts the row back); each step is read out. On My Dashboard the widget's ⠿ moves from the right of its heading to the left. The inventory tree keeps its whole-row drag (ADR-255).

### Bug Fixes

- **A Nexus switch with Fabric Extenders now lists every FEX by its part number, and no chassis is cut off below sixteen.** NX-OS answers a FEX chassis row's `entPhysicalModelName` with a description (`Fabric Extender Module: 48x1GE, 4x10GE`). On NX-OS the identity read now also walks `entPhysicalVendorType` and names each FEX by the part its vendor type stands for (`N2K-C2248TP-1GE` for `cevChassis 914`, measured on a Nexus 5010 with ten FEX). Twelve more Nexus 2000 parts are listed from Cisco's public vendor-type MIB and have not been seen on a device. A node now lists up to sixteen chassis instead of eight, and its serial list may be up to 384 characters instead of 128, so a Nexus 5010 with ten FEX shows all eleven serials and models in the same order. Existing nodes change on the next identity read after the upgrade (within an hour). The `serial_number` and `model` fields of `GET /api/v1/nodes/inventory` and `GET /api/v1/nodes/{id}` can now be longer; their shape does not change (ADR-147 Inc.11).
- **A switch whose ENTITY-MIB chassis row answers its serial but an empty model now shows its model.** Measured on a Catalyst 4948E (IOS 12.2(54)SG): the chassis row leaves `entPhysicalModelName` empty, while the supervisor module carrying the same serial number answers `WS-C4948E`. The model is now taken from that module. Only a module with the chassis's own serial is used, and two such modules that name different models give no model rather than a guess. A chassis that answers a model of its own keeps it. Existing nodes change on the next identity read after the upgrade (within an hour). The `model` field of `GET /api/v1/nodes/inventory` and `GET /api/v1/nodes/{id}` carries the new value; its shape does not change (ADR-147 Inc.10).
- **A credential's "Used by" counts the config backups that try it.** A CLI login that backed-up nodes try used to read "Unused" on Credentials & secrets, the word that means it is safe to delete. It now reads, for example, "4 config backups": the nodes switched on for config backup that name it in their own login order, plus those with no order of their own, which try every CLI login. A node switched off is not counted. Deleting such a login still works and takes it out of those backups, and the confirmation now says so. `GET /api/v1/credentials` returns the count as `used_by_config_backups` (ADR-205 Inc.6).

### Security

- **The DNS library the DNS check parses answers with is updated (hickory-proto 0.26.1 → 0.26.2).** A DNS server Yagra monitors could answer with a message whose record counts make the parser reserve far more memory than the message holds, or with a malformed TSIG record that underflows an integer while the error is reported (RUSTSEC-2026-0491, RUSTSEC-2026-0488). The same release fixes three panics in parsing DNS records from text, which Yagra does not do (RUSTSEC-2026-0487, -0489, -0490).

## v0.3.78 — Stop drawing switches heard through a hub as cabled to each other, and read each CloudEngine member's model from its board name

### Improvements

- **The maker behind a MAC address knows the newest registrations.** The IEEE registry compiled into Yagra was refreshed (19 more assignments).

### Bug Fixes

- **The inventory tree no longer shakes up and down after it scrolls by itself.** Clearing the search (or Pinned only, or Hide empty folders) with a node selected, opening a folder from the detail pane's breadcrumb, arriving from a node page, moving with the arrow keys, and pressing a folder in the pinned band at the top could leave the tree jumping between two positions for up to five seconds, near the end of a folder. The tree now decides where to stop once, below the pinned folders it will show there, and stays.
- **A CloudEngine S5735 stack on YunShan V600R022 shows each member's hardware model instead of the series name `S5735-L-V2`.** That release does not answer ENTITY-MIB's model column, so the model is now read from each member board's name (`S5735-L24T4XE-A-V2 1` is an `S5735-L24T4XE-A-V2`), in the same order as the serial numbers. A board that does answer a model keeps it. A model typed by hand is still left alone.
- **Switches heard through a hub, or through a switch that does not run CDP/LLDP, are no longer drawn as cabled to each other** ([#69](https://github.com/horryworks/Yagra/issues/69)). Such a device passes CDP frames (and a hub passes LLDP too) to every port, so three switches on it each reported the other two on one port, and the network map drew a full mesh between them. Outage grouping at "Certain only" trusted those links, so it could roll a node's notification up under a switch it is not cabled to. Now a port on which a node hears two or more switches or routers over one protocol draws no link, counts toward the map's unresolved number, and keeps the node out of "Certain only" grouping. The Neighbors tab marks such a port **Shared**. A phone behind a switch on the same port is not counted, so ordinary access ports are unchanged. Links that came only from such ports disappear from the map; pin one if it is real. `GET /api/v1/nodes/{node_id}/neighbors` (and the MCP tool `get_neighbors`) gains `shared_ports`, and the topology summary gains `shared_ports`.

## v0.3.77 — Show a site's local time and whether its notifications are going out, and name time zones the way NetBox does

### New Features

- **A site's local time, and whether its notifications are going out, on its header.** Selecting a site folder or a node in it adds the site's clock and time zone to the line under its name (`Local time 14:32 Asia/Tokyo (UTC +0900)`, as NetBox's Site page writes it), taken from the NetBox Site's time zone or the one set on the folder, inherited from the folder above when the site has none. Where a delivery-hours schedule reaches the site it adds `Delivering until 17:20` or `Held until Mon 08:30`, in the site's local time. A place no folder gives a zone shows no clock.
- **Time zone names are handled the way NetBox handles them.** Every time zone picker (a folder's zone, the default zone for delivery hours, the world clock) now offers the same names NetBox does, old aliases such as `Japan` and `US/Eastern` included, and a zone is stored and shown in the spelling it was given. The world clock no longer turns `Asia/Kolkata` into `Asia/Calcutta` in Chromium.
- **`GET /api/v1/node-groups` rows carry `delivery`, and `GET /api/v1/nodes/{node_id}` carries `time_zone` and `delivery`.** `delivery` is `{open, closes_at, opens_at}` under the delivery-hours schedules that reach the folder, or `null` when none does (notifications then always go out). It is `null` on an ancestor a folder-scoped caller sees by name only. The MCP tool `list_node_groups` now returns each folder's `time_zone`, `netbox_time_zone`, `effective_time_zone` and `delivery`, and `get_node_status` returns `time_zone` and `delivery`.

## v0.3.76 — Show the hardware model each device reports, a stack's members in its serials' order

### Improvements

- **A node's model is the hardware model the device reports, not the software family in its `sysDescr`.** The hourly identity read now also reads ENTITY-MIB's `entPhysicalModelName`: a Cisco IOS switch shows `WS-C2960X-24TS-LL` instead of `C2960X`, and a router `C891FJ-K9` instead of `C800`. A Huawei CloudEngine (YunShan) switch reads it from each member's main board; a USG firewall, whose board carries a card's part number, keeps the model its `sysDescr` names. A stack lists every member's model in the same order as `serial_number`, so the i-th model belongs to the i-th serial; two members of the same model are listed twice. Where the device reports no model (Huawei VRP switches, the AC6508, a C3550), the `sysDescr` model is used as before, and a Huawei AC or AirEngine controller now gets one from it instead of none. A stored model is replaced only when it is the `sysDescr` guess or what the device reported last time, so a model typed on the node and one a classification rule names stay. Existing nodes change on their next full identity read, within about an hour of upgrading. `model` in `GET /api/v1/nodes/inventory` and `GET /api/v1/nodes/{id}` carries the new value; the shape does not change (ADR-147 Inc.8, Issue #68).
- **The maker behind a MAC address knows the newest registrations.** The IEEE registry compiled into Yagra was refreshed (6 more assignments).

## v0.3.75 — Ask whether anything is running out on a node or a whole site, and open a narrowed screen from any dashboard widget

### New Features

- **Troubleshoot ▸ Investigate answers "is anything on this node running out?".** Pick a node, or choose Investigate from a node's More menu, and the page answers yes, no or can't tell for its memory, disk, CPU and its eight busiest links, with the series behind each answer. A series is judged against the warning bound in force for that node and metric, else the critical one, else 100%, and is a yes when it is already over that line, when its daily peaks reach it within 30 days, or when it climbs and resets at each restart, the shape of a leak. Too few samples, or under seven days of them, is "can't tell", never "no". A table metric such as `hr_storage_used_pct` is divided row by row, so a full small filesystem is not hidden by a large empty one. The Troubleshoot tab now opens on Investigate; the analysis tools moved under an Analyses heading with their addresses unchanged (ADR-251).
- **`GET /api/v1/nodes/{node_id}/investigate/running-out` and the MCP tool `investigate_node`.** The same answer over REST (View, `?days=` 7 to 90, default 30) and MCP. Each hypothesis carries `verdict`, and each series its `reason`, `current`, `target` and `days_to_target`; `monitoring_gaps` lists where collection itself stopped (ADR-251).
- **Investigate asks about a whole site or folder, and opens on a card per question.** Troubleshoot ▸ Investigate now shows its questions as cards; choosing Investigate from a node's More menu opens them about that node. A question page offers four ways to say what to ask about: a name or address, a node with an open alert, a node opened lately in this browser, or a site or folder with everything beneath it. A folder is answered in two passes: every node's memory, disk and CPU percentages are read now and a week ago, and its ports' current traffic; the nodes heading for 50% or more within 30 days are then judged exactly as a single node is, busiest first, at most 20. The answer lists the hits and counts the rest, including the candidates that were not judged in full, and says when ports could not be read. A folder of more than 2,000 nodes is refused. Over REST this is `GET /api/v1/node-groups/{id}/investigate/running-out` (View, `?days=` 7 to 90), and over MCP the tool `investigate_folder` (ADR-251).

### Improvements

- **Dashboard widgets open the screen for what you press.** A ranked row opens its node, or its port with the port's charts already open; a donut slice or its legend line opens the list narrowed to that state, severity, event kind or pipeline action; a site tile, region row or map pin opens that folder in All nodes; an hourly bar opens that hour of the event log or alert history; pressing the fleet health timeline opens the alerts that opened in that hour. A card's title opens the whole list the card summarizes, which replaces the View all buttons on Active alerts and Event feed. The public dashboard draws no links, because a visitor without a session cannot open them. The flow widgets and the alert calendar's cells stay as they were (ADR-250).
- **Alerts ▸ History takes a custom time range.** The range filter offers two instants as well as the presets, and sends them as `since` and `until` (ADR-250).
- **`GET /api/v1/metrics/interface-heatmap` names each row's interface.** The new `link_refs` array carries `node_id` and `ifindex` for each entry of `links`, in the same order (ADR-250).
- **A Meraki MX's WAN latency and loss are charted.** Below the WAN traffic chart on the node's Overview, two charts draw the selected range: WAN latency in milliseconds and WAN loss in percent, one line per uplink in the same colour as in the traffic chart. Both axes start at zero, so a 5 ms latency does not look like a swing and 1% loss is still visible. They read the values already stored; no extra Dashboard API call (ADR-164).
- **`GET /api/v1/nodes/inventory` gives a Meraki node's MAC address.** `mac` was set only on imported wireless access points. A Meraki node now carries the MAC the Dashboard lists for the device, lower-case and colon-separated like an access point's, so a script can match Meraki gear against switch MAC tables without calling the Meraki API itself. A device the Dashboard no longer lists keeps the MAC it last had. Other nodes still give `null` (ADR-249).

### Bug Fixes

- **`GET /api/v1/nodes/inventory` gives an imported wireless access point its software version.** `os_version` was `null` on every `kind: "wireless_ap"` row, while `GET /api/v1/nodes/{node_id}` showed the version under `wireless.ap.sw_version`. Those rows now carry that version, so the bulk read and the detail agree for every node. It is `null` only when the controller reported no version. Other kinds are unchanged (ADR-249).

## v0.3.74 — Filter alerts by site, read every node's serial number and OS version in pages, and see an MX's uplink loss and latency

### New Features

- **Alerts ▸ Active alerts and History show each alert's site.** A Site column between Severity and Node names the nearest folder of type *Site* above the node. It is blank when no folder above the node is a Site, and for a poller-pool alert. History shows the site the node is filed under now, not where it was when the alert fired. The Site column has a filter: tick one or more sites to list only their alerts. A site nested inside another counts as its own, and an alert with no site is left out. `GET /api/v1/alerts/history` and the MCP tool `get_alert_history` take the same filter as `site` (comma-separated Site folder ids); a folder that is not a Site is refused with 400. `POST /api/v1/node-names` now answers a `site_id` beside each node's `group_id` (`null` when there is none), and the MCP tools `get_active_alerts` and `get_alert_history` return a `site_name` (ADR-248).
- **`GET /api/v1/nodes/inventory` reads every node's serial number and OS version in pages.** Until now these were only on `GET /api/v1/nodes/{node_id}`, so a script reconciling the inventory against another system (a NetBox job, say) made one request per node. Each row carries id, name, address, kind, state, folder, vendor, model, `sys_name`, `os_version`, `serial_number` and `mac`. The serial is the one the node's detail gives — a stack lists every member, a Meraki node gives its Meraki serial — and an imported wireless access point gives the serial and MAC its controller reports. Pages work like `GET /api/v1/nodes`: `cursor`, `limit` (up to 500) and `next_cursor`, `null` on the last page. It needs View, honours a token's folder scope, and lists only nodes; access points not imported as nodes stay on `GET /api/v1/wireless/aps` (ADR-249).

### Improvements

- **A Meraki MX's card shows each WAN uplink's packet loss and latency.** The uplink table on the node's Overview gains Loss and Latency columns, beside the state and the traffic. They are the values Yagra has collected every five minutes all along (`meraki_uplink_loss_pct`, `meraki_uplink_latency_ms`, to the Dashboard's test address), which until now were visible only on the Collection tab. No extra Dashboard API call (ADR-164).

### Security

- **The WebUI image's libexpat is 2.10.0.** The nginx base image carried libexpat 2.9.0, with four High-severity fixes available. Only the font library links it, and nothing in the image hands it outside XML, so the advisories do not reach Yagra; the bump removes the WebUI image's findings from the weekly image scan.

## v0.3.73 — Use your own LLM server for AI analysis, match syslog and flows by any interface address, and one layout across every screen

### New Features

- **AI analysis can use your own LLM server.** Settings ▸ AI analysis offers a fourth provider, *Your own server (OpenAI-compatible)*, for Ollama, llama.cpp (and llama-swap), vLLM, LM Studio or anything else that answers `POST /v1/chat/completions`. Enter the server's URL (for example `http://llm.example.com:8080/v1`), the model name, and an API key if the server asks for one. Incident data then goes only to that address: Yagra follows no redirect, and a stored key is dropped when the URL changes, so it is never sent to a new address. Saving with sending switched on asks first when the address is not a private one (a host name always asks, since what it resolves to can change), naming the host. Each call may take up to 180 seconds, since a local server may have to load the model first. Tool calls, the cache and every limit work as for the other providers. A core one version older does not know this provider: if one runs beside it, its Explain and its AI analysis page show an error, and alerts are unaffected (ADR-247).

### Improvements

- **Syslog, traps and flow exports now match a node by any of its interface addresses, not only the address it is monitored at.** A router that sends from a loopback or from the interface facing the collector used to match no node: its events carried no node, and its flow exports were dropped. The monitored address still wins. An interface address counts when only one node carries it and the datagram was received by a poller of that node's pool; received by another pool's poller, it is not matched by an interface address at all (so a site that sends to a central poller of another pool matches by its monitored addresses only). When several nodes carry it (a VRRP/HSRP virtual address, or the same private address at several sites), the one polled from the pool of the poller that received the datagram is used, and if that does not leave exactly one, the event stays unmatched. Loopback, link-local and multicast addresses are never used. Interface addresses come from the hourly address walk, so a node added just now matches by them after its first walk; events already stored keep the node they were stored with. **Expect more events to match a node after the upgrade — and so, possibly, more event-rule alerts and notifications.** Two cases can still put an event on the wrong node: a private address reused at a site Yagra does not monitor whose datagrams arrive through a poller of the same pool as the monitored device (only that device carries it, so it matches), and a syslog relay or NAT device, which now matches on any of its interfaces. New metrics: `yagra_events_matched_node_total{via}` and `yagra_address_book_addresses{tier}`.
- **Spacing across the WebUI now comes from one scale (2, 4, 6, 8, 12, 16, 24 and 32px), so forms and dialogs shift by a few pixels.** Fields in a dialog are 12px apart (14px before), an input's text sits 8px from its edge (10px before), and a page header has 16px under it (18px before). On Settings ▸ Monitoring defaults the cards no longer touch each other, and each card's Save button moved under its settings, on the right, as in a dialog. The Credentials dialogs tie every label to its field, so clicking a label puts the cursor in the field and a screen reader names it. This is the first step of moving every screen onto the same layout parts (ADR-246); the bullets below cover the rest, and every screen has moved in this release.
- **Every Settings screen now has the same layout.** Cards are 16px apart, and each card's Save, Test or Apply button sits under its contents on the right, with "Saved" or the reason it failed beside it. "Name: value" lists line up in one column, notices are one kind of band, and parts that fold open with ▸. Card and section headings are no longer upper case on any screen, so a pool name or a mount path in a heading keeps its own case (`/var/lib/docker`, not `/VAR/LIB/DOCKER`). Settings ▸ Authentication lists its providers in one card, with Add in the card's header. Dialog fields on these screens name their field when the label is clicked, and the checkbox groups in the Meraki dialogs are announced as groups.
- **Every dialog now lays out its fields the same way.** Fields are 12px apart in every dialog, fields side by side (a node's maker and model, a schedule's start and end) share the row equally and stack on a phone, and a checkbox's text is the normal size and colour. Notes in a dialog are the same band as on the screens. Every label in a dialog is tied to its field, so clicking it puts the cursor in the field and a screen reader names the field by it, and a field's validation message is read out when it appears. In Edit node, the message for a refused tag sits right under the tag box. In Add node, a URL check's "Verify the TLS certificate" sits under Method, as in Edit node (ADR-246).
- **Every list screen now has the same frame, and Settings ▸ Users is a table.** On Active alerts, History, Alert rules, Maintenance windows, Events, Webhooks, Forwarding, API tokens, Audit log, Config backups, Duplicates, Credentials and Collection setup, the table fills the window and scrolls inside itself, and the header, tabs, toolbar and table are 16px apart. Users lists one account per row with columns for the account type, status, role, last login, creation date and what it can see, so it sorts, filters from its column headers and keeps its column widths like every other list. Screens that ask you to sign in say it in one shared sentence. On a phone, a list with nothing to filter no longer shows an empty Filter button (Alert grouping did) (ADR-246).
- **The node detail pane now uses the same parts as every other screen.** On a node (the right side of Nodes, and its own page) and on a folder, the tabs are the shared tab bar, every section heading has one look, in sentence case (column headers, chart titles and labels were all capitals), and the side margins are 16px (20px before). The Overview's facts lay out in as many columns as fit, and a stale-state notice is the shared notice band. On the Config tab the settings fold is the shared fold, and the "unsaved since" line is a warning band. On the Flow tab the top-N lists are cards. On a folder, the network map's heading keeps its search box and wraps when the pane is narrow (ADR-246).
- **The screens with their own visuals now sit in the same frame, and Troubleshoot ▸ Runs is a table.** Nodes, the network and geo maps, the dashboards, Troubleshoot, Reports, Discovery, Subnet overlaps, Missing prefixes and the notification template editor keep their maps, charts, trees and editors, but their headings, notices and spacing now come from the shared parts and the one spacing scale, and no heading or label is drawn in capitals any more. Runs lists one analysis per row with columns for its state, the analysis, the scope, the result and when, filters from its column headers and keeps its column widths; a running analysis shows its progress in the Result column. The network map now fills the window instead of stopping at two thirds of it. On Alert rules ▸ Thresholds the "No reachability rule" warning is a warning band (ADR-246).
- **The last of the WebUI now takes its spacing from the one scale, so every screen shifts by a few pixels.** The top bar, the sidebar, the search box, the sign-in page and the shared table styles moved onto it: the page body has 24px above and below it (20px before), table cells are 12px from their edges (14px before), and the sidebar's group labels are no longer in capitals. In a table whose rows grow with their content, a one-line cell now sits level with the row's button instead of a few pixels above it. Badges read "Built-in", "Enabled", "Paused", "Substring", "Regex" and "Clear" rather than in lower case. The editing notice on the shared dashboard and the banner on the public dashboard are the same warning band as the rest of the app (ADR-246).
- **NodeDetail ▸ Config offers SSH only before you switch the backup on.** The box sits beside the switch while the backup is off, so a device that must never be reached over telnet is protected from its first fetch. Before, the box appeared only after switching on, and SSH that did not connect on the first fetch was followed by telnet straight away.

## v0.3.72 — Config backup finds SSH or telnet by itself and warns after 2 days without a fetch, and Active alerts reads like History

### Breaking changes

- **Only an Admin can reveal a stored device credential now.** The Reveal credentials permission has moved from Operator to Admin, so an Operator no longer sees "Show secret" in Nodes ▸ Credentials & secrets, and `POST /api/v1/credentials/{id}/reveal` answers 403 for an Operator. An Operator can still create, edit and rotate credentials, and can still switch config backup on. For API clients: switching config backup on (`PUT /api/v1/nodes/{node_id}/config-backup` with `enabled: true`, `POST /api/v1/config-backups/switch`) and `POST /api/v1/nodes/{node_id}/config-backup/rescan` now take Manage credentials and a signed-in person instead of Reveal credentials. An API token is still refused, and the rescan now answers `login_not_permitted` for one instead of `token_not_permitted`.

### New Features

- **Config backup finds whether a device takes SSH or telnet by itself.** Yagra tries SSH first; when SSH does not connect, it tries the same login over telnet on the next attempt, and remembers the protocol that worked along with the login. A login SSH refused moves on to the next login over SSH, so a device no longer sees one refused login twice in a single fetch. The connection choice in NodeDetail ▸ Config is now one box, **SSH only**, for a device whose password must not travel over telnet in clear text; the switch-on dialog on Config backups has the same box. **Every node already configured with "SSH" or "Telnet" moves to the automatic search** — tick SSH only on any device that must never be reached over telnet. A node whose login already works keeps the protocol it works over. The card and each failed attempt in the history name the protocol. API: `input` keeps its three values, and a node with no settings now reads as `ssh_then_telnet`, which the WebUI sends; `GET /api/v1/nodes/{node_id}/config-backup` adds `protocol`, and each attempt adds `input`.
- **A node switched on for config backup and not fetched for 2 days now raises an alert.** "Config backup not fetched for 2 days" is a Warning on the node, delivered like any other alert. It closes once a fetch works, or when the backup is switched off. A node in a maintenance window gets no new one. A node that has never been fetched counts from when its backup settings were last saved. NodeDetail ▸ Config gives the same verdict at the same moment: its card says "Not fetched for over 2 days" — a node still looking for a login included, with Try again — and the tab wears the attention dot. API: `GET /api/v1/nodes/{node_id}/config-backup` adds `last_success_at` and `stale`.

### Improvements

- **Discovery ▸ Scan a range is now a range and a Scan button.** An IP range | Site toggle sits on top (IP range by default, so the site picker no longer shows "None — type a range instead"), and Scan is on the same row as the range. The credentials, the poller to sweep from and the two options fold into one Scan settings line that says what the sweep will use; it opens by itself when the chosen poller is not live. The toggle appears only when some folder carries an IP range.
- **Alerts ▸ Active is now laid out like Alerts ▸ History.** The list is a table with History's columns in History's order — Severity, Node, What, State — plus Notes, When and, where Explain is available, Actions. Severity reads as a dot and a word. Every column but Actions has a filter funnel beside its header — Notes by the kind of note, When by how long ago — and every column sorts (worst first stays the default), and a scope picker on the left narrows the list to a folder or a node. The notes on an alert (the upstream node, part of this node's outage, flapping, waiting for a neighbour, held) are stacked one per line, and the row grows to hold them. The filters use History's URL keys (`severity`, `node_q`, `metric`, `state`, `range`, `node_id`, `group_id`, plus `notes`); a link that used the old combined search `q` opens unfiltered. The dashboard's Active alerts widget keeps its compact rows.
- **The copy-id button beside a name in a table is gone.** Lists that show a node, folder or profile by name (Active alerts, History, Events, Maintenance, Thresholds, Discovery, node detail, Troubleshoot reports and others) no longer draw a copy button next to it. Hovering the name still shows the id. The Credential ID column in Credentials keeps its copy button.
- **NodeDetail ▸ Config is laid out around one status card.** The card says whether the backup works, with the last fetch, the next run and the number of versions. When something is wrong it names the problem and offers the one fix: pick the model, add a CLI login, try again, or fetch now. Backup is one switch. The connection, model, speed and login order are folded into one summary line that opens on a press. Stored versions, saves to startup and failed fetches are one history, newest first; "Changes" folds unchanged fetches into one row, "All" shows each one. A version opens, or is compared with the one before it, right under its row. "Save to startup" now sits on the line that says the device is unsaved. The Config tab shows the attention dot when the backup needs a fix or the device is unsaved.

### Bug Fixes

- **Alerts ▸ History's scope picker names the scope the list is showing.** A link that opened History on a folder left the picker on "All nodes", and pressing Back changed the list but not the picker.

## v0.3.71 — Back up and save the configuration of a Cisco device whose login lands in privileged mode

### Bug Fixes

- **Config backup and Save to startup now work on a Cisco device whose login lands straight in privileged mode (`#`).** When the CLI login carried an enable password, oxidized sent `enable` and waited 30 seconds for a password question such a device never asks, so every fetch failed as "no connection" and the save that follows a fetch never ran. Yagra now reads the prompt first and sends `enable` only to a device sitting at `>`. The bundled oxidized is recreated by this upgrade.

## v0.3.70 — Write notes in place and on folders, open a node's alerts from its state badge, and clear the unsaved-configuration warning right after a save

### New Features

- **Notes on folders, and notes written where they are shown.** A folder now carries a free-text note, like a node. On a node's Overview tab and on a folder's pane, press the note (or **+ Add note**) and type — Save, or Ctrl+Enter; Esc cancels. The note has left the Edit node dialog. Neither note is sent with alerts. API: `PUT /api/v1/nodes/{id}/notes` and `PUT /api/v1/node-groups/{id}/notes` (`{"notes": "…"}`, `""` clears); `GET /api/v1/node-groups`, the MCP `list_node_groups` tool and the configuration bundle carry a folder's `notes`.

### Improvements

- **A node's alerts open from its state badge, on any tab.** While a node has alerts, the Warning / Critical badge beside its name shows how many and opens them as a list. A port alert takes you to the Interfaces tab with that port selected; any other takes you to Overview.
- **The Unsaved configuration warning clears right after a save.** Once Save to startup (or an automatic save) succeeds, Yagra polls the device twice straight away, so the alert closes within seconds instead of waiting up to two poll intervals.

## v0.3.69 — Wait for a failing neighbour before paging, see what grouping would have done last week, and keep an upgrade from filling the disk

### New Features

- **Alert grouping can wait for a failing neighbour before it pages.** A node behind a switch often commits as down before the switch does, so for that moment it looks like the edge of the outage and pages — then closes when the switch goes down. Alerts ▸ Notification delivery now offers **Wait for the neighbour**: while a linked neighbour is failing but has not committed, the node's alert is shown (marked *waiting for a neighbour*) and nothing is sent or recorded. If the neighbour goes down the node is rolled up into it; if the neighbour recovers or the wait runs out (its remaining samples × its poll interval + 30 s, five minutes per sample when unknown) it pages as usual. A page can arrive up to about 10½ minutes late with the default dwell and a 5-minute interval. Switching it off, or setting the node's folder to Off, sends whatever is held at once; a wait that runs out during an upgrade's pause is held over until the pause ends, since no neighbour can commit inside it. Off by default; one setting for the whole deployment, `PUT /api/v1/alert-grouping/wait`.
- **The grouping section shows the last seven days.** Each node-down alert of the past week is replayed against today's links at the chosen level: how many would have paged, how many with waiting, and the longest wait, giving each neighbour the dwell its own liveness rule sets. `GET /api/v1/alert-grouping` carries `wait` and `last_7_days` (an approximation: the links are today's), and an alert's JSON carries `notify_held_until` while it waits.

### Bug Fixes

- **An upgrade no longer fills the disk copying the metrics.** When a release changes VictoriaMetrics, the pre-upgrade backup copies the whole metrics store, and the free-space check never counted it: on a 19 GB host with 4.7 GB of metrics the copy nearly filled the disk under the running stores. The upgrade now measures both first and, when the copy would not leave the 3 GiB floor, upgrades without it and says so. Takes effect on the upgrade after the one that installs it.

## v0.3.68 — See why a Huawei device reads as unsaved, and stop flagging Cisco devices that only rebooted

### Improvements

- **The Config tab names its three tables.** Stored versions, Saves to startup and Fetch log each carry their name and row count, in that order — what was kept first, the login attempts last.
- **A device Yagra compares over the command line (Huawei VRP) now shows why it reads as unsaved.** The node's Config tab says since when running and startup have differed, and **View differences** opens what `compare configuration` printed right under that line, running and the saved file side by side with the changed rows marked, through the same secret filter as a stored version. Reading that text takes ManageConfig, like a version's text; a new `GET /api/v1/nodes/{node_id}/config-backup/unsaved` serves it, and `GET …/config-backup` carries an `unsaved` field. A Cisco device read over SNMP has no comparison to show.

### Bug Fixes

- **A world clock tile no longer lets "Yesterday" or "Tomorrow" run out of it.** On a narrow tile the date line now puts the word under the date instead of past the tile's edge, and every tile keeps its time on the bottom line so the times stay level.
- **A Cisco device no longer reads as "Unsaved configuration" just because it rebooted.** After a reload IOS records loading its startup configuration as a running change, and on some models that happens nearly three minutes in, past the two minutes Yagra allowed for it. The allowance is now ten minutes, measured on 810 devices. A change made within ten minutes of boot is missed until the next one.


### Security

- **The bundled VictoriaMetrics moves to v1.155.0.** v1.154.0's image carried a zlib with a High-severity fix available (CVE-2026-85091). The upgrade keeps the stored metrics. ⚠️ Because VictoriaMetrics changes, Settings ▸ Upgrade copies the whole metrics store into its pre-upgrade backup, on the same disk: check that the host has at least that much free space beyond 3 GiB before pressing upgrade (`docker exec yagra-victoriametrics-1 du -sh /victoria-metrics-data` gives the size).
## v0.3.67 — Group an outage's alerts at its border, hold pages outside delivery hours, and drop acknowledgements and mutes

### Breaking changes

- **Nodes no longer have a parent, and outages are grouped at the moment they happen.** The Topology ▸ Dependencies screen is gone (its old addresses open Alerts ▸ Notification delivery), and with it a node's upstream (node detail's **Upstream node…**, the parent row on Overview, the parent field when adding a node, and `parent_id` on node, URL-monitor and DNS-monitor creation and in node detail), the manual / shadow / derived topology mode, a poller's anchor node (the Anchor column on Settings ▸ Pollers) and the per-node opt-out. Removed: `GET /api/v1/topology`, `GET /api/v1/topology/shadow`, `PUT /api/v1/settings/topology`, `PUT /api/v1/nodes/{node_id}/parent`, `PUT /api/v1/nodes/{node_id}/suppression-opt-out`, `PUT /api/v1/pollers/{id}/anchor`, `anchor_node_id` on the poller list, the MCP `get_topology` kinds `dependency` and `shadow` (its default is now `links`), and `parent` in `list_nodes`. A link override with action `direction` is refused (`400 direction_retired`); pin and hide stay. The My Dashboard **Dependency / root cause** widget is gone (a saved board drops it). A Troubleshoot incident correlation now lists a node's linked neighbours (`relation: linked`) rather than its upstream and downstream, and an LLM explanation no longer carries an upstream path. **Grouping starts off**: a deployment that relied on hand-set parents or on derived mode pages every node of an outage until a level is chosen. The stored parents, opt-outs, anchors and the mode stay in the database, unread, and go in a later release.
- **Mutes are gone; a maintenance window is the one way to silence alerts.** `GET/POST /api/v1/mutes`, `POST /api/v1/mutes/bulk`, `DELETE /api/v1/mutes/{id}` and `PUT /api/v1/nodes/{node_id}/mute-exemption` are removed, and the MCP tool `list_suppressions` no longer returns `mutes`. The Mutes screen (its old address opens Maintenance windows), the Mute button and "Muted until" mark on alert rows, and the Mute entries in the node tree, the selection bar and node detail are removed. The "Silenced" count on Active alerts now counts only alerts held under a root cause. The upgrade drops the stored mutes (migration `0168`; going back needs a restore from backup, the same floor as `0166`/`0167`). Open a maintenance window instead.
- **Yagra no longer keeps alert acknowledgements.** `POST /api/v1/alerts/ack` and the MCP tool `ack_alert` are removed; `acked` is gone from `GET /api/v1/alerts`, `GET /api/v1/alerts/history`, the live alert stream and the MCP alert tools, and History no longer takes `acked=`. The Active alerts and History screens no longer show an acked mark, column or filter. The upgrade drops the stored acknowledgements (migration `0167`; going back needs a restore from backup, the same floor as `0166`). A notification held outside delivery hours now goes out whenever its alert is still open in the morning. Acknowledge in your incident tool.
- **A label no longer decides any alert.** Threshold rules scoped to a node label (`scope_level: group`) and maintenance windows scoped to one are removed, and the upgrade deletes any that exist. A label stays on nodes and folders as a description that rides on notifications, for routing in PagerDuty and Jira Service Management. A rule now reaches a node through all nodes, its profile, a folder, the node itself or one of its ports. Creating either with `scope_level: group` is `400`. A configuration bundle exported from an older deployment still imports; its label-scoped rules are skipped and counted.
- **After this upgrade, going back to an earlier core needs a restore from backup.** An event rule can now target a folder (migration `0166`); a core older than 0.3.67 would read a folder rule as a rule on every node and fire it fleet-wide, so the upgrade page no longer offers to go back past it.

### New Features

- **Alerts of nodes that go down together can be rolled up into one, at a strength you choose.** Alerts ▸ Notification delivery has a new **Alert grouping** section. When nodes go down together, a down node none of whose linked neighbours is alive is rolled up into the node at the edge of the outage, and only that one pages; nothing has to be set up in advance, and a site with two ways out that loses one groups nothing. Four levels: **Off** (the default), **Certain only** (CDP/LLDP links, and never a node that reported a neighbour no node matched), **From links** (CDP/LLDP where a node has them, shared subnets and routing otherwise) and **Whole site** (as From links, and every node down in the same Site folder joins in). Each level shows how many of the nodes down now would page at it. A folder can set its own level; the nearest folder wins. A rolled-up alert stays open and on screen, and pages on its own if the edge recovers first. `GET /api/v1/alert-grouping`, `PUT /api/v1/alert-grouping/level`, `PUT/DELETE /api/v1/alert-grouping/folders/{group_id}`; the MCP tool `get_config(kind=alert_grouping)` reads it. A grouping change regroups the outage already open.
- **A world clock for My Dashboard.** Add **World clock** from the new **General** section of the widget catalogue: digital clocks for up to eight time zones, side by side, each with its date, its offset from UTC, a day or night mark, and **Yesterday** / **Tomorrow** when its date differs from yours. A new card shows **Local** (your display time zone, the one the top-bar clock uses) and UTC; its ⚙ adds, renames, reorders and removes zones and switches between 24- and 12-hour time and seconds. It reads no API, so on the public board it opens nothing to an anonymous visitor.
- **A screen you can read but not change now says so.** Add and edit controls you may not use are still not drawn; the title of the thirteen screens a Viewer can read — Nodes, Active alerts, Maintenance windows, Config backups, Reports, Pollers and others — now carries a **View only** chip, and pressing it names the privilege those controls need and the role you are signed in with.
- **Threshold rules are kept in one place, and it shows where each level's rules are.** Alerts ▸ Alert rules ▸ Thresholds has a tab per level — All, All nodes, Profile, Folder, Node, Port — and the three that name things add a picker for which one. The view is in the URL. **Check a node** shows the rules that reach one node: one row per metric, the bounds in force there and where they were decided; press a row to see the rules it overrides, and **Change for this node** starts a rule for that node alone. A node's **More** menu, a device profile and a folder link straight to their rules there, with the count.
- **A port's thresholds dialog lists what a port rule can watch, and nothing else.** On a node's Interfaces tab the button is now **Thresholds** (with the number of the port's own rules) rather than a bell. The dialog has one row per subject — inbound and outbound traffic, link state, and, on a port with a transceiver, the optical receive and transmit levels — each with the value in force, where it was decided, and one button: **Edit** and **Revert** for the port's own rule, **Override** for an inherited one (the form opens at the inherited bounds), **Set** where nothing watches it. CPU, reachability and other node-wide rules are no longer listed there; the footer links to them.
- `GET /api/v1/nodes/{node_id}/thresholds` (ManageConfig) answers the rules on the node's node-wide metrics, each with `in_force`. The MCP tool `get_interface_thresholds` answers the same with `ifindex` left out; with `ifindex` it now returns per-interface metrics only, as `GET /api/v1/nodes/{node_id}/interfaces/{ifindex}/thresholds` does (a node-wide rule is the node's). `GET /api/v1/thresholds` and `get_config(kind=thresholds)` take `scope_id`: only the rules naming that profile, folder or node.
- **Delivery hours: notifications reach people only inside the hours a site keeps.** Alerts ▸ Notification delivery has a new **Delivery hours** section. A schedule names weekdays and a span (08:30–17:20, say; a start later than the end spans midnight) and the folders it applies to, each with every folder beneath it. A label is never a target. Outside it, notifications about those nodes are held: the alert opens, shows and is recorded as usual, and the page waits. When the hours open, a held alert that is still open and not rolled up goes out once, as it is then. A problem that starts and ends outside the hours is not sent at all, and a recovery outside them waits for the morning too. The same hours apply to every channel. Holidays are not taken into account.
- **A folder has a time zone.** Each node keeps its schedule in the local time of the nearest folder above it that names a zone, else in the deployment's default (set beside the section; UTC until set). A NetBox Site's own time zone is taken by the sync and shown read-only on its folder.
- An active alert whose page is being held reads **held until …** on its row, and `list_suppressions` returns the held notifications.
- `GET/POST /api/v1/delivery-hours`, `PUT/DELETE /api/v1/delivery-hours/{id}`, `PUT /api/v1/delivery-hours/default-time-zone` (ManageSystem; an unknown zone is `400 invalid_time_zone`), `GET /api/v1/held-notifications` (View, narrowed to what the caller may see), `PUT /api/v1/node-groups/{id}/time-zone` (ManageConfig; `409 time_zone_from_netbox` while NetBox sets it). Folders now carry `time_zone`, `netbox_time_zone` and `effective_time_zone`. `get_config` takes `kind=delivery_hours`.
- **A quiet alert list says what it is not seeing.** Above Alerts ▸ Active alerts, numbers appear when they are above zero: **Silenced** (rows rolled up into the outage they sit behind — press it to see only those), **In maintenance** (nodes) and **Not watched** (nodes whose poller pool has no live poller, or that have reported nothing for 10 minutes). When no node you can see is being polled at all, every screen says so at the top, with a link to Settings ▸ Pollers — at once, while the pool's alert still waits its five minutes before it pages.
- `GET /api/v1/fleet/watch` (View, counted over the nodes the caller may see) returns `no_live_poller`, `no_recent_data`, `pool_polled` and `pollers_known` (`false` on an HA standby, where poller liveness is not known). `get_fleet_summary` takes `kind=watch` for the same counts.
- **An event rule can target a folder.** Its target is now All nodes, a Folder (every node in it and below it) or a Node; the source kind and the webhook source stay separate. `POST/PUT /api/v1/event-rules` take `group_id` (not together with `node_id`, which is `400 invalid_rule`), and `GET /api/v1/event-rules?node_id=` answers only the rules that reach that node. The MCP tool `get_config(kind=event_rules)` takes the same `node_id`. Configuration bundles carry the folder.

### Improvements

- **Lists filter from their column headers, and the filter row is gone.** Every filterable column has a small funnel beside its name; pressing it opens the same filter the row used to hold. What is set appears above the table as chips (*Oper: Up ✕*), so the table never grows a band of controls and the **Filter** button that opened it is gone. Lists drawn without a header (Alerts ▸ Active alerts, Settings ▸ Users, Troubleshoot ▸ Runs, a node's Flow tab) open all their filters from one funnel in the toolbar. On a phone the **Filter** button and its sheet are unchanged.
- **Every list held in the browser sorts by any of its columns.** Press a header on the configuration lists (Pollers, Notification delivery, Event rules, Maintenance, Forwarding, Reports, Scheduled analyses, Classification rules, Missing prefixes, Subnet overlaps, a node's Neighbors and APs, and the rest) to order the rows by it; press again to reverse, and a third time to go back to the list's own order. Only the column a list is sorted by shows an arrow. A list still opens in the order it always did, and the chosen order is kept in the URL. Lists the server pages through (Events, History, Audit) do not sort yet.
- **A node's Interfaces sort by any column.** Press a header to order the ports by it, again to reverse, a third time to go back to the device's own port numbering (the order the tab opens in); the order is kept in the URL beside the filters. The ⓘ on IP addresses, Neighbors and Duplex and the notes inside the IP addresses and Media filters are gone.
- **Topology opens on the Geo map.** It is now the first item in the Topology menu, and pressing the Topology tab lands there.
- **Nodes ▸ Collection setup gathers the five screens that shape what is collected.** Classification rules, Device profiles, Metric sets, MIB repository and Reclassify are now tabs of one page, in the order one uses the other, and the menu shows one item for them instead of a group of six; an ordinary device needs only a credential and the node itself. Credentials moved into the Inventory group. The old addresses (`/nodes/profiles`, `/nodes/classification-rules`, `/nodes/collection-templates`, `/nodes/mib`, `/nodes/reclassify`) redirect to the new tabs and keep their query. A folder's node list names each node's device profile and marks the generic one, and a node's Overview offers **Make a profile for this device** when it is on it. `GET /api/v1/nodes` (and the MCP `list_nodes` tool) carry `profile_id`; `GET /api/v1/profiles` carries `fallback`, true on the profile a device falls back to when no classification rule recognised it.
- **Alerts ▸ Alert rules holds both ways an alert is made.** Threshold rules and event rules are the two tabs of one menu item, and beside the tabs a chip says how that tab's rules combine: *Narrowest target wins* for thresholds, *Every match applies* for events. The event tab has the same target tabs as the threshold tab, and **Check a node** lists the event rules that reach the node under its threshold rules. `/alerts/event-rules` now opens `/alerts/rules/events`, keeping its query.

### Bug Fixes

- **A dashboard card's resize grip is no longer hidden under its scrollbar.** While customizing, a card whose content scrolled drew its scrollbar over the grip in the bottom-right corner, so the card looked impossible to resize. The scrolling area now ends above the grip.
- **Editing an event rule kept to one node no longer turns it into a rule on every node.** The dialog sent no node on save; it now keeps the rule's target.
- **An event rule that names a node, folder or source that does not exist is refused with `400 unknown_target`** instead of failing with `500`.
- **A held resolve no longer closes an alert that fired again.** When an alert resolved after hours and fired again as the hours opened, the old resolve could reach PagerDuty or JSM after the new fire and close the open incident. It is now dropped. Reading the held list also no longer deletes a row this core cannot read.
- **Active alerts: "Clear all filters" now also clears the silenced-only view**, and it appears when that view is the only thing narrowing the list.
- **The API document now says what three endpoints actually answer.** `GET /api/v1/nodes/{node_id}/thresholds` and its interface twin answer `404` (not `403`) for a node outside the caller's folders, and the two alert-grouping `PUT`s' `422` carries a plain-text body, not the JSON error envelope. Nothing about the responses changed.

## v0.3.66 — See each node's availability on its Overview, switch config backups on and off from the list, and stop re-paging a device that comes back

### New Features

- **A node's Overview opens with its availability.** One bar per half hour (24h), four hours (7d) or day (30d, the default, and 90d), each stacked by how much of it the node was up, down, in maintenance or not recorded, with the share of the period it was up and how many outages there were. Down means the node's liveness alert was open, so a blip shorter than the rule's dwell is not counted. Press a bar, or move along with the arrow keys, to see what it was. Days start at midnight in the time zone picked on the top-bar clock. Time before the node was added, older than the alert-history retention, or while a poller of its pool could not reach core reads as not recorded, never as up. So does all the time it was not down while nothing would notice it going down: no liveness rule reaches it, or its pool has no live poller.
- `GET /api/v1/nodes/{node_id}/availability?period=24h|7d|30d|90d` (default `30d`; an unknown value is `400 invalid_period`), and the MCP tool `get_node_availability`.
- **Switch config backups on and off from Nodes ▸ Config backups.** The list now shows **Backed up**, **Stopped** and **Not set up** nodes (with a count each), or all of them. Each row has a switch, and ticked rows can be turned on or off together. A stopped node comes back with its own settings; turning on a node that was never set up asks only how it is reached (SSH, telnet, or SSH then telnet). Only nodes whose profile names their model are listed as not set up. Turning nodes on from the list does not fetch at once: their logins are tried within the lockout limits, and the configuration is fetched in the next scheduled run.
- `GET /api/v1/config-backups` takes `state=on|off|never|all` (default `on`, the previous answer; an unknown value is `400`), and each row now carries `enabled`, `configured`, `model` and `input`. `POST /api/v1/config-backups/switch` with `{node_ids, enabled, input?}` (up to 5,000 nodes, one transaction) answers `200` with `switched`, `no_model` and `unchanged`; turning on a node with no settings without `input` is `400 input_required`. Permissions are those of `PUT /api/v1/nodes/{node_id}/config-backup`. Besides the request's own audit row, every node switched gets one (`config_backup.switch node=… enabled=…`), so who turned the backup on for a device can be found per device.

### Improvements

- **A node switched back on keeps the login that worked.** Switching config backup off and on again, from the list or from the node's Config tab, used to forget the working login and try the logins from the top of the order again, sending the ones ahead of it to the device and counting them against the lockout limits. The working login is now kept unless the try order changed; a node that had no working login starts its pass again, as before.
- **A device that comes back no longer re-fires its SNMP and ping-loss alerts.** While a node is down, its other alerts are part of that outage and page nobody. When it answered again they were re-fired as new standalone alerts at that moment, so every ordinary recovery sent one notification and wrote a "fired" row in History minutes before the alert closed by itself. They now stay part of the outage after the node is back and close quietly when the check answers. They fire on their own only after the check has stayed bad for its rule's dwell once the node is back, so an SNMP agent that stays dead on a device that pings still pages, a little later than before. An event-rule alert (syslog, trap) that was open when the node went down becomes its own alert again when the node is back, without a notification.

## v0.3.65 — Save a device's running configuration from Yagra, fetch config backups on a daily schedule, and pick the time zone from the clock in the top bar

### New Features

- **Pick the time zone every screen shows times in, from the clock in the top bar.** The clock shows the time now and the zone's short name; press it to choose a zone, or **Follow browser** to go back to your browser's (the default). The choice is saved to your account and applies to every time on screen, the charts' time axis, and the time and date pickers. A dot on the clock says a zone was chosen. PDF reports, e-mail and chat notifications, and notification templates stay in UTC.
- **The clock's zone picker has a world map.** Fifty cities are marked; press one, or near one, to choose its zone, and hover to see its country and the time there. The night side is shaded. The search also finds a zone by city or country (`india`, `delhi`), and India's point sits at New Delhi while saving `Asia/Kolkata`. On a phone the map is left out.
- **Schedules keep the zone they were set in.** A report, Troubleshoot or config backup schedule saved now is a wall time in the zone you were using — "the 1st at 07:00 JST" fires on the 1st in Tokyo — and stays at that wall time through daylight saving. On the day a wall time does not exist it fires at the end of the gap; on the day it happens twice it fires once, at the first. Schedules saved before this read as UTC, as they always did, and say so.
- `time_zone` (an IANA name, optional; absent or null = UTC) on the bodies and rows of `/api/v1/reports/schedules`, `/api/v1/analysis/schedules` and `/api/v1/config-backup-schedule`, and in the configuration bundle. An unknown name is refused with `400 invalid_time_zone`.
- **Config backups run on a schedule you set.** Nodes ▸ Config backups shows when they run — every day from one time, so many devices at a time (one by default, up to eight) — and how far tonight's run has got; **Change** sets both. Devices are fetched oldest backup first, and a run that is interrupted carries on where it was. The default is 02:00 UTC, one at a time.
- `GET`/`PUT /api/v1/config-backup-schedule`, and a `config_schedule` section in the MCP tool `get_system_health`.
- **A Cisco IOS or IOS-XE device whose running configuration has gone unsaved for four hours raises a warning.** Yagra reads when the running configuration last changed and when the startup configuration was last written (CISCO-CONFIG-MAN-MIB), and keeps the gap as the new metric `config_unsaved_seconds` — 0 while the change is saved. A built-in rule, **Unsaved configuration**, warns at 14,400 seconds after two polls in a row; change or override it like any other rule. A device that has just restarted is not counted as unsaved.
- **Save a device's running configuration from Yagra.** A node's Config tab has **Save to startup** for an Admin: Yagra fetches the device, keeps the startup configuration it is about to replace, sends the model's save command (`write memory` on Cisco IOS, `save` on Huawei VRP) and lists how the save ended. This is the only command Yagra ever sends a device besides reading its configuration, and an API token cannot use it. The new permission **Save device configuration** is Admin only.
- **Automatic save.** Switched on in Nodes ▸ Config backups, Yagra saves a backed-up device as soon as a fetch finds it unsaved, in the same login, so the backup and the configuration the device restarts with always agree. A Huawei VRP device is compared right there; a Cisco one is saved when Yagra reads it as unsaved over SNMP. A device already saved is never written to. It is off by default, does nothing in a maintenance window or during an upgrade, and stops for a device whose last save failed until a person looks. The startup configuration each save replaced is kept. Schedule the fetch for a quiet hour: a change half made at fetch time is saved as it stands.
- **Huawei VRP devices report unsaved configuration too.** After each fetch Yagra runs `compare configuration` and keeps the result as `config_unsaved_seconds`, which the built-in **Unsaved configuration** rule warns about after four hours, as on Cisco. A change is noticed at the next fetch, so on the daily schedule the warning comes after that.
- `POST /api/v1/nodes/{id}/config-backup/save`, `GET /api/v1/nodes/{id}/config-backup/saves/{save_id}/startup`, `PUT /api/v1/config-save-settings`; `saves` and `save_supported` on `GET /api/v1/nodes/{id}/config-backup`, `auto_save` on `GET /api/v1/config-backup-schedule`, and `last_save` in the MCP tool `get_node_status`.

### Improvements

- While an HA pair is being upgraded and the older core still leads, a schedule saved with a zone fires at its hour read as UTC; it is back on its own zone once the new core leads.
- **Restarting or upgrading no longer fetches every device's configuration again.** The bundled oxidized used to fetch each device a day after its last fetch and forgot those fetches on every restart, so each upgrade backed the whole fleet up at whatever time it happened. It now fetches only what Yagra asks for: the scheduled run, the search for a working login, and **Fetch now**. A device whose login works is next fetched in the next scheduled run.

### Security

- **`minimatch` in the WebUI's build tools has a moderate advisory (GHSA-g3hv-75wg-m249) that does not reach Yagra.** Only ESLint and the OpenAPI type generator use it, at build time, on patterns written in this repository; nothing of it is in the WebUI that ships. The fixed release (11.0.1) is younger than the seven days new dependency versions wait, so it is bumped in a later release.

## v0.3.64 — The Geo map can colour the land by elevation and the sea by depth, and a CLI login no longer needs a username

### New Features

- **The Geo map can colour the land by elevation and the sea by depth.** A **Relief** switch beside **Day/night** draws six land bands (200 m to 4,500 m) and four sea bands (−200 m to −5,000 m) from NOAA's ETOPO 2022 data, with the levels in the legend. The grey map stays the default; the bands (about 1 MB compressed) are fetched only once someone switches them on, and the choice is kept on the account like the day/night switch.

### Improvements

- **A CLI login no longer needs a username.** A device whose lines check a password alone (Cisco `login` + `password` on the vty) can now have its config backed up: the username field may be left empty, and the login is handed to the bundled oxidized with an empty username. The password is still required.

### Security

- **The bundled `alpine` image moves to 3.24.3.** The IP-to-ASN updater and the backup's HTTP helper now run `alpine:3.24.3`, which carries the fixed zlib. The advisory does not reach Yagra's use of either container; the bump removes one of the weekly image scan's findings.

## v0.3.63 — Discovery recognises a device you already monitor by its serial number, and the Geo map marks the pin you pressed

### New Features

- **Discovery reads each device's serial number and says when it is a device you already monitor.** A scan and a Detect now read the serial the way the hourly identity probe does. When it matches a node's serial (one member of a stack is enough, and a Meraki device's serial counts), the row is marked **Same device**, whatever else the two report. When both have a serial and they differ, the row is no longer marked on name and model alone. The marks are now filled — red for **Same device**, orange for **Likely the same device**, yellow for **Maybe the same device** — and **Monitor** on a marked row asks before adding another node. The API's `same_device` entries can carry a new `confidence`, `exact`, with the evidence `serial`, and each scan candidate carries `serial_number`. A poller on an older version sends no serial, so its candidates are judged as before.

### Improvements

- **Discovery ▸ Scan a range: the Discovered devices table can show only the devices SNMP answered.** The Credential column has a filter under its header — **SNMP answered** or **No SNMP**, with a count beside each — decided by what the scan read (a matched credential, or an identity only SNMP reports), not by the credential picked since. It is kept in the URL like the other filters.
- **The Geo map marks the pin you pressed.** The pin or cluster whose bubble is open carries a ring until the bubble closes, and a small ripple runs from it once when you press it. Both stay the same size at any zoom. With reduced motion turned on in the operating system, only the ring is drawn.

### Bug Fixes

- **Discovery ▸ Scan a range: the Discovered devices table keeps every column under its header.** A row whose folder picker listed a long folder path, or whose device reported a long identity, laid its own columns out wider than the header, so the cells of different rows sat at different positions.
- **Discovery ▸ Unregistered devices: every column sits under its header.** The last column took its width from what each row held — nothing in the header, the Monitored filter in the filter row, Detect in a data row — so the header, the filter row and the rows laid their columns out at different widths, and Seen via drifted away from its header.
- Holding the mouse button down on a Geo map pin no longer draws a white ring around a black disc that grew with the zoom until it covered the map. It was the browser's own focus ring, measured in the map's units.

## v0.3.62 — Discovery scans can be widened to a /16 from Settings, and the Geo map wraps around the world and opens where you left it

### Improvements

- **How many addresses one discovery scan may sweep is now a setting.** Settings ▸ Monitoring defaults ▸ Discovery walks ▸ Addresses per scan. It ships at 4096 (a /20, as before) and can be raised to 65,536 (a /16) or lowered. The Discovery page, the import of what a scan found and the API (`scan_max_targets` on `GET`/`PUT /api/v1/settings/neighbors`) all follow it. A scan still marked running is now given time in proportion to its size before it is dropped (four hours per 4096 addresses). The discovery endpoints accept a request body of up to 32 MiB, so the import of a full /16 fits.
- **The Geo map wraps around east-west, and opens where you left it.** Dragging past the date line now carries on into the next side of the world instead of stopping at the edge, so sites on both sides of the Pacific can be seen together. How far out you can zoom is unchanged. Where the map was looking is saved to your account (as a place and a zoom, not as pixels), so it opens on the same spot after a reload, on another machine or on a phone. Until you move the map it still opens fitted to the sites.
- **The maker behind a MAC address knows the newest registrations.** The IEEE registry compiled into Yagra was refreshed (21 more assignments).

### Bug Fixes

- The Discovery walks card no longer shows a raw key (`settings.neighbors.cadence.hours`) under each walk interval, and its divider lines now separate one walk from the next instead of a walk's switch from its own interval.
- Importing what a discovery scan found no longer slows down with the square of its size: each imported device used to re-read its whole destination folder to find its place in the order, which a /16-sized import would have repeated tens of thousands of times inside one transaction. The place is now read once per folder.

## v0.3.61 — The bundled oxidized's routes leave the LAN-facing port, lists keep their order after an edit, and the bundled stores move to newer versions

### Improvements

- **The maker behind a MAC address knows the newest registrations.** The IEEE registry compiled into Yagra was refreshed (16 more assignments).

### Bug Fixes

- **Acting on a row no longer moves it out of sight.** On Nodes ▸ Missing IP prefixes, marking a gap as intentional (or reopening one) re-read the list in the server's order — most open gaps first — so the site just worked on dropped down the table, often off screen, while it stayed expanded. Troubleshoot ▸ Scheduled and Reports ▸ Schedules did the same after a schedule was edited, because those lists are ordered by the next run and an edit moves it; on Reports the 30-second refresh also reshuffled the list after every run. A re-read now keeps the rows in the order on screen, with new rows at the end. The server's order comes back when the page is opened, when the view, tab, kind or search changes on Missing IP prefixes, and when the tab changes on Reports.

### Security

- **The bundled oxidized's routes are no longer reachable from the LAN.** `/internal/oxidized/*` return device logins and the config-backup destination's token or private key to the bundled oxidized, and they were served on core's port 8080 — which is published on the LAN — guarded by the source token alone. They now answer only on a second, unpublished port (8090, `YAGRA_INTERNAL_ADDR`) that serves nothing else, and port 8080 answers 404 for them. The bundled oxidized is pointed at the new port by the upgrade itself and restarts once. `/api/v1`, `/mcp` and `/metrics` on port 8080 are unchanged.
- **The bundled stores move to versions without the known vulnerabilities in their images:** VictoriaMetrics v1.148.0 → v1.154.0, VictoriaLogs v1.52.0 → v1.53.0, ClickHouse 24.8 → 26.8. None of the advisories reaches Yagra the way it uses these stores. All three were checked on a lab deployment's own data: the stored numbers read back the same after the upgrade, and the previous release still starts on the upgraded data. ClickHouse is told to keep writing the on-disk format 24.8 reads, without which a rollback would leave the flow store unable to start. Because the VictoriaMetrics image changes, this upgrade's backup includes a metrics snapshot, so it takes a few minutes longer than usual.

## v0.3.60 — Fewer third-party dependencies: SNMP, ICMP, Redis and /metrics are now Yagra's own code

### Breaking changes

- **Every histogram on `/metrics` is now a Prometheus histogram.** Core's `/metrics` and the poller's port 9100 used to render a histogram without configured buckets as a summary (`{quantile="0.5"}` and so on, over a rolling window). They now render `_bucket`, `_sum` and `_count` for all of them, which can be added up across pollers. A dashboard or alert built on the `quantile` series of `yagra_vm_import_seconds`, `yagra_vm_read_seconds`, `yagra_notification_delivery_seconds`, `yagra_topology_derive_seconds`, `yagra_endpoint_sweep_seconds`, `yagra_ldap_bind_duration_seconds` or `yagra_llm_latency_ms` should use `histogram_quantile()` instead. Nothing in Yagra itself read the summaries.

### Improvements

- **The Redis mirror gives up instead of waiting.** Connecting to Redis now times out after 5 seconds and each write after 10; after a failure, core waits 5 seconds before it tries again. Before, a Redis that accepted no connections could hold each poller heartbeat until the operating system gave up. Redis remains optional and its loss is still harmless.

### Security

- **Config-backup pushes to Git over HTTPS use HTTP/1.1.** The bundled oxidized image's libcurl has a use-after-free when an HTTP/2 server resets an upload (CVE-2026-92392), which a busy Git host can do with no attacker involved, and upstream has published no fixed image. SSH destinations are unchanged.
- **The WebUI image no longer carries curl, and its zlib is 1.3.2-r1.** Nothing in the image ran curl; removing it takes libcurl and six libraries with it.
- **Report PDFs are rendered with JavaScript switched off.** The renderer, `wkhtmltopdf`, is no longer maintained upstream; reports never contained script, and now one missed escape in a device-supplied string cannot run any in it either.
- **An SNMP trap carrying an empty INTEGER is refused instead of being read as 0.** A broken-input test run against the trap decoder found it; a test build panicked on the same datagram. Anyone who can send UDP to a poller could send one.
- **Five third-party dependencies are gone, and 26 crates leave the build with them.** The SNMP v2c client, the ICMP pinger and the Redis client are now Yagra's own code; credentials are sealed with the `ring` library Yagra already used, in exactly the format they were stored in (existing credentials open unchanged); and the Prometheus endpoint no longer builds the unused feature that brought in the C library `aws-lc-sys`. This removes the unmaintained `derivative` crate from the build. Three more followed: the support and site bundles write their tar archives themselves, the WebUI loads its Japanese text without `i18next-resources-to-backend`, and `/metrics` is rendered by Yagra's own code; another 13 crates leave the build, among them `rustix` and `raw-cpuid`. Polling behaves as before, with one difference: on a raw ICMP socket, an ICMP error sent by the target itself no longer counts as a reply (the default ping socket never delivered those).

## v0.3.59 — A device switched on for config backup no longer fails its first fetch

### Bug Fixes

- **A device switched on for config backup no longer fails its first fetch.** Switching the backup on, or pressing Fetch now soon after, used to end in "Device did not answer" for up to 30 seconds: oxidized fetched the device at once, before core had opened the device's relay port. Core now opens the port before it hands oxidized the device. A fetch in the first seconds after core restarts failed the same way, because core did not yet know which poller polls the device; it now waits up to 20 seconds for the poller to be known.

## v0.3.58 — Device configurations are backed up through each device's own poller, and pushed to Git

### New Features

- **Config backups can be pushed to a Git repository.** Settings ▸ Integrations ▸ Git sets one destination for the whole deployment — GitHub, Bitbucket, GitLab or any Git server — and every version oxidized stores is pushed there after each successful fetch. Each device is one file named after it, `<name>.txt`, whose history holds every change; a deleted device's file moves to `deleted/<name>.txt`, and two devices with the same name each get the start of their id appended. A renamed device's file is renamed with it. Reach it over HTTPS with a user name and an access token, or over SSH with a key Yagra makes: the page shows the public half to register as a deploy key with write access, and learns the destination's host key on the first push (shown as a fingerprint, with Forget to learn it again). The token and the private key are sealed as a new credential kind, `git_remote`, that Show secret never opens. Yagra never force-pushes: a repository holding versions it does not have is refused, so start from an empty, private one. A push that fails is retried after ten minutes; a refused login, a changed host key or a refused push opens a Warning alert at once, and a host that does not answer opens it on the second failure; it closes when a push goes through. Nodes ▸ Config backups says when the last push arrived. Test connection asks the destination from Yagra in a few seconds, touching no device: over HTTPS whether the token may push there, over SSH whether the host answers (the key itself is checked by the next push). Setting the destination needs the Manage system permission. For API clients: `GET`/`PUT`/`DELETE /api/v1/config-backup-remote`, `POST …/ssh-key`, `DELETE …/host-keys`, `POST …/test` and `GET …/status` are new; MCP's `get_system_health` has a `config_push` section (the host, the last push, the last failure); alerts gain the subject kind `config_remote`.

- **Device configurations are backed up.** Yagra now ships with oxidized and fetches the configuration of the devices you switch on, once a day, keeping every version. A node's new Config tab sets it up — a Backup On/Off switch (Off stops the backup and keeps every version), SSH or telnet, and the model when the device's profile does not imply one — and lists the stored versions, opens one, and compares a version with the one before it. Fetch now asks for a fetch straight away. Reading a configuration needs the Manage monitoring permission; Viewers see the versions and the last result only. Credentials & secrets has a new CLI tab for the SSH/telnet logins (username, password, and an optional enable password), which Show secret can display. For API clients: `GET`/`PUT /api/v1/nodes/{node_id}/config-backup`, `…/versions`, `…/versions/{oid}`, `…/diff` and `POST …/fetch` are new; MCP's `get_node_status` gains `config_backup` (whether the node is fetched and the last result) — the configuration text is not on MCP. Two new containers start with the stack (`oxidized` and the one-shot `oxidized-config`), and two volumes (`oxconf`, `oxdata`). Set `YAGRA_OXIDIZED_URL=` (empty) in `.env` to turn it off.

- **Config backup finds a device's login by itself, without locking it out.** There is no login to choose any more: Yagra tries the CLI logins in the order of Credentials & secrets, remembers the one that works, and tries again from the top when it stops working. A node's Config tab can reorder them or leave some out for that node. Failed logins are limited to three per device an hour, ten minutes apart, and to five per login across all devices an hour, so a device or a shared TACACS+/RADIUS account is not locked; a login held back by a limit is waited for, never skipped. Fetch now does not wait: it tries the node's next login at once, and that attempt counts against the limits. Each node has a Speed — Rapid (1 minute apart, 10 failures a device an hour, 30 a login), Normal (the numbers above) or Slow (an hour apart, 3 a device a day, 2 a login an hour) — and a login several nodes share is held to the most careful of their speeds. A device that does not answer is retried every 10 minutes, hour or 6 hours, and given up on after 6 hours, a day or 3 days. The tab says what is happening — which login is being tried, refused, "Device did not answer", "New version saved" or "No change since the last version" — and lists the latest attempts; the stored versions stay readable while a node looks for a login. Switching the backup on saves and fetches at once. The inventory tree marks the nodes that are backed up, and Nodes ▸ Config backups lists them with their last attempt. For API clients: `PUT …/config-backup` takes `login_order` (`credential_id` is still read, as a one-login order); the view gains `scan_mode` (also taken by the PUT, `normal` when omitted), `candidates`, `login_confirmed`, `pending`, `try_after`, `exhausted` and `attempts`; `POST …/fetch` tries at once whatever the limits say, and answers `409` when a fetch is already out (`config_backup_pending`) or, for a login not yet handed to oxidized, while another node's fetch is out (`config_backup_busy`); `GET /api/v1/config-backups` is new, and MCP's `get_system_health` has a `config_backups` section. oxidized tries each fetch once and reports how it ended to core.

- **Config backup reaches devices behind a remote site's poller.** oxidized no longer connects to a device itself: it logs in through core, and core carries the session over the bus to the poller that polls the device, which connects to it. A device behind a site's NAT is backed up like any other, and every device goes this way, the ones next to core included. The poller connects only to a node it polls, at the address it polls it at, on port 22 or 23, and never logs what it carries. A fetch the relay could not carry counts as "did not answer", not as a refused login. ⚠️ A poller must be on this version for its devices to be backed up: until then the node's Config tab says "Its poller is too old for config backup" (or "No poller polls this device" when its pool has no live poller), Nodes ▸ Config backups shows the same, and no login reaches the device. For API clients: the config-backup view's `readiness` gains `no_poller` and `poller_too_old`, and each row of `GET /api/v1/config-backups` gains `poller` (`ready`, `no_poller` or `poller_too_old`). Pollers advertise `config-relay`, and the bus has two new subjects, `yagra.poller.relay.<poller>` and `yagra.poller.relayreply`, granted in both allow-lists. The bus (`nats`) is recreated once on this upgrade: from now on an upgrade that changes the bus's allow-list restarts it, which pauses polling results for a few seconds (pollers hold them and send them after). Before this, a deployment that accepts remote pollers kept the old allow-list until the bus was restarted by hand, and its co-located poller was refused any subject added since. A poller whose bus still refuses it the relay now says so (it claims `config-relay-refused`), and the node reads "The bus refuses this poller the relay. Restart the bus (nats)." rather than claiming a poller is ready; `readiness` and the list's `poller` gain `relay_refused`. While a fetch is out, Cancel fetch takes Fetch now's place: core cuts the relay connection, refuses a new one until that fetch has reported (five minutes at most), and records the attempt as "Fetch cancelled" — not as a refused login nor as a device that did not answer; a node still looking for a login tries the same one again after the interval a silent device gets. API clients see the new attempt outcome `cancelled`. A node whose login works names it on one line — Login: ops — with Search logins again (forget it and try the order from the top, within the limits; nothing is sent by the press) and Change the try order, which opens the order; while a login is still looked for, the order stays open. Under the order, Add a CLI login opens Credentials & secrets on its CLI tab. For API clients: `POST /api/v1/nodes/{node_id}/config-backup/cancel` (ManageConfig; `409 config_backup_not_pending` when nothing is out) and `POST …/config-backup/rescan` (ManageConfig and RevealCredentials) are new.

- **A stored device credential can be shown and copied.** On Nodes ▸ Credentials & secrets, an SNMP, HTTP or CLI credential's row now offers Show secret: it opens the community, the SNMPv3 user and passphrases, the HTTP login, or the CLI login and its enable password, each with a Copy button, and closes by itself after a minute. It needs the new Reveal credentials permission, which Operators and Admins hold. Integration keys (Meraki, NetBox) are never shown. For API clients: `POST /api/v1/credentials/{id}/reveal` is new; it is refused to API tokens and to accounts restricted to folders, and has no MCP tool. `GET /api/v1/roles` lists a ninth permission, `reveal_credentials`.

### Improvements

- **The Nodes menu gives the inventory checks a group of their own.** Duplicates, Subnet overlaps and Subnets missing from IP ranges moved out of Inventory into a new Consistency checks group directly under it: they list what disagrees in the inventory rather than manage it. Their addresses are unchanged, so bookmarks and links keep working.

- **A device monitored by ping alone no longer shows an Uptime row.** Uptime is read over SNMP, so on a device with no SNMP credential the row could only ever show a dash, and the page asked for it every time it opened (a 404 in the browser console). The row and its request now appear only on a device with SNMP configured.

### Bug Fixes

- **A screen that cannot be loaded no longer blanks the whole WebUI.** The Topology, Troubleshoot, Settings and Events sections and Credentials are loaded on first use. When that load failed — most often in a browser still on the page from before an upgrade, asking for a file the new version no longer has — the whole page went blank, menus included. It now says "This screen could not be loaded." with a Reload page button, and the menus stay.

### Security

- **Brotli's decoder flaw (CVE-2026-111497) is fixed in the WebUI and core images.** Both now carry the fixed library (`brotli-libs` 1.2.1 and `libbrotli1` 1.0.9-2+deb12u1), and their builds fail rather than ship the old one. The Node.js that builds the WebUI is 22.23.4, which carries the fix; it is not in any image a deployment runs. ⚠️ The bundled `oxidized/oxidized:0.37.0` still contains the affected `libbrotli1`: upstream has not published a fixed release yet. Inside that container only its hook's `curl`, which talks to this deployment's own core, uses the library, so no outside party can feed it compressed data. A fixed oxidized follows in the next release.

- **A credential that is not an SNMP credential is never sent as an SNMP community.** A CLI login, a Git destination's token or key, a Meraki or NetBox key, or an HTTP login bound as a node's SNMP credential used to be read as a v2c community and sent in the clear in every poll. Such a node is now polled with the deployment's default community, as if no credential were bound, and a Discovery sweep that names one is refused with `400 invalid_credential`.

- **Every read of a stored secret is in the audit log.** Show secret is a POST, so Settings ▸ Audit log records who read which credential (`POST /api/v1/credentials/{id}/reveal`) and when. The answer is sent with `Cache-Control: no-store`.

- **The WebUI sends security headers, and no longer names its nginx version.** Every response — the page, the scripts, the API, and error answers — now carries `X-Content-Type-Options: nosniff`, `X-Frame-Options: DENY` (the WebUI can no longer be shown inside another site's frame) and `Referrer-Policy: same-origin`, and the `Server` header says `nginx` without a version. A Content Security Policy is enforced: the WebUI runs only its own scripts and connects only to its own server, so a script injected through device-supplied text (a port description, a syslog message) would be refused by the browser rather than run. Every screen was checked against it before it was switched on. HSTS is not sent, because the default certificate is self-signed and HSTS would stop a browser from continuing past its warning.

- **Dependencies with known vulnerabilities are updated.** The WebUI image moves from nginx 1.27, which no longer receives fixes, to 1.30.6. The IP-to-ASN updater moves from Alpine 3.20, past its support, to 3.24.2; the backup script's probes use the same image. In the Rust build, quinn-proto 0.11.19 (RUSTSEC-2026-0185, -0338, -0339, -0340, -0342; it was in the lock file but compiled into nothing) and event-listener 5.4.2 (RUSTSEC-2026-0221); in the WebUI's tooling, Vitest 4.1.12 (two advisories, development only). Each version had been out for at least a week. Then tokio 1.53.3 (RUSTSEC-2026-0386) and, in the WebUI's tooling, undici 7.30.1 and zod 4.6.7 (development only). RUSTSEC-2026-0387 in crypto-bigint 0.5 has no fix on that line; it is reached only through OIDC sign-in's ID-token signature check, which handles no secret value, and is accepted with that reason in `deny.toml`.

## v0.3.57 — The node tree stays where you left it, and a breadcrumb folder is shown in it

### Improvements

- **The node tree stays where you left it.** Reloading the page, or going to another screen and coming back, puts All nodes' tree back on the rows that were at the top of it — also while a search or filter is applied. Pressing a folder in a node's or folder's breadcrumb now also scrolls the tree to that folder.

## v0.3.56 — A node takes its device's name in one step, and alerts open the node they are about

### New Features

- **A node can be renamed to its device's own name in one step.** Edit node offers the device's name (sysName) beside the Name field, and the node tree's right-click menu — for one device or a whole selection — opens a confirmation that shows what would change. A node renamed this way follows its device's name again from then on. For API clients: `GET /api/v1/nodes/{node_id}` and the MCP `get_node_status` tool now return `sys_name`, and `POST /api/v1/nodes/name-from-device/preview` and `POST /api/v1/nodes/name-from-device` are new.

### Improvements

- **Alerts lead to the node, and a muted alert says so.** A node name on Alerts ▸ Active, Alerts ▸ History and the dashboard alert widgets now opens that node, and so does the upstream node named beside a suppressed alert. An active alert covered by a mute now carries a "muted until …" mark that opens Alerts ▸ Mutes — before, a mute stopped the notification and left the row looking exactly like one that pages. With no nodes in the inventory, Active alerts says nothing is being monitored and offers Add node, instead of reading "No active alerts".
- **Node detail puts its actions in one place, the same on the pane and the page.** The header shows Edit node, Maintenance, Mute and Poll now, and a More menu holds the rest: Show on map, Pin, Upstream node, Move to group, Move by IP range, Poller pool, Rediscover, Name from device and Delete. Maintenance, mute, pool, Rediscover and Name from device used to be only in the tree's right-click menu, Move only on the pane and Delete only on the page. A folder's detail adds Add subgroup, Run discovery here (for a folder with IP ranges) and Sort. The right-click menus are unchanged.
- **Two menu items are renamed.** Alerts ▸ Metric alert rules is now Threshold rules, and Nodes ▸ Missing IP prefixes is now Subnets missing from IP ranges. The Japanese screens also now use one word for each concept (group, IP range, upstream node, scan, node, ACK, finding) where several were in use.
- **A port rule can be created from Alerts ▸ Threshold rules.** Choosing the Interface level in Add rule now asks for a node and one of its ports, then opens the same port-rule dialog as Node detail ▸ Interfaces. When the list was leaving port rules out and a rule was made, it shows them after the dialog closes.
- **An empty list offers its first step, and row actions can be seen before hovering.** The node tree, Credentials, Classification rules, Maintenance, Mutes, Pollers, notification channels and routing rules, and Users show their add button inside the empty list. The routing-rule add button is no longer drawn disabled while there is no channel. The edit and delete icons on list rows are now faint at rest instead of invisible, and full on hover.

### Security

- **TLS certificate checks updated.** `rustls-webpki` 0.103.16 and `webpki-roots` 1.0.10 stop Yagra's outbound TLS connections (core and poller alike) from trusting certificate chains through intermediates that have since been distrusted (RUSTSEC-2026-0382, RUSTSEC-2026-0381).

## v0.3.55 — A node's name follows its device's sysName, and a replaced device waits for Rediscover

### New Features

- **A node's name now follows its device's hostname (sysName).** The hourly identity read also reads the device's sysName, and a node whose name is still the one the device gave it — or still the bare address Discovery fell back to — is renamed when the device's name changes, after two reads in a row agree. A name a person typed is never overwritten. Each rename is recorded in the audit log as `system`. A node behind an older poller does not follow until that poller is upgraded.
- **A different model at a node's address is now held for a person to confirm.** When the device answers with a different sysObjectID than the one stored, Yagra no longer updates the node's identity (sysObjectID, sysDescr, name, OS version, serial) and raises a warning alert, "Device possibly replaced". Nodes ▸ Rediscover shows it and its Apply accepts the new device — even with no row ticked — then polls the node at once, which closes the alert. Rediscover also gained a Name row (a name that differs from the device's only in letter case reads as the same). For API clients: the comparison carries `device_changed` and a `name` row, and the Apply body accepts `name`; before this change a different sysObjectID simply replaced the stored one.

### Improvements

- **The Geo map's coastline stays smooth when zoomed in.** Past a city-level zoom the map now draws a finer coastline — about 110 m instead of about 3 km — for just the part on screen, so bays, islands and peninsulas keep their shape at the maximum zoom instead of turning into long straight edges. It is still drawn from the WebUI's own files, with no map service and no internet access needed; the world view and the dashboard widget are unchanged.
- **Geo map sites that overlap on screen are now drawn as one marker with their count.** Sites close together — or at the same coordinates, which no zoom can separate — used to pile up into dots nobody could press apart. The marker takes the worst state among its sites; pressing it lists them worst first, a row opens that site's own bubble, and "Zoom in" is offered while zooming can still pull them apart.
- **A Geo map site with no nodes is now a hollow grey ring instead of a green dot.** Green means "checked, and fine", and nothing at such a site is checked. The ring is not the grey of Unknown either, which stays the colour of a node whose state could not be read. The legend names it ("No nodes") while one is on the map, the dashboard's Geo map widget draws it the same way, and its bubble no longer says "No active alerts" or offers the node list and the network map, which would both open empty.

## v0.3.54 — A Geo map pin opens a bubble listing the site's alerting nodes

### New Features

- **A Geo map pin now opens a bubble that lists the site's alerting nodes.** Pressing a pin on Topology ▸ Geo map shows the site's name, how many of its nodes are in each state, and up to five nodes under it with an active alert — worst first, each with what fired and how long ago — then "+N more". A row opens that node; "Open in the node list" and "Open in the network map" are still at the bottom. For API clients, `POST /api/v1/node-names` now also returns each node's `group_id` (`null` for an ungrouped node).

### Bug Fixes

- **Marking a site's last missing prefix as intentional no longer leaves a blank grey band.** On Nodes ▸ Missing IP prefixes, the site dropped off the Gaps tab and the site below it kept the open site's height, with nothing drawn in it. Every list that opens a row under itself had the same fault whenever a reload removed a row above or at the open one.

- **On a phone, Alerts ▸ Active no longer overlaps cards or leaves gaps between them after an alert closes.** A card took over the height of the alert that had been in its place, so a card that wraps to more or fewer lines was drawn over its neighbour or with empty space below it.

## v0.3.53 — Detect on several devices runs side by side, and the pre-upgrade backup takes seconds

### Improvements

- **The backup Settings ▸ Upgrade takes first is now seconds, not minutes.** It keeps the keys and the full PostgreSQL dump, and leaves the VictoriaMetrics snapshot out unless the release changes the VictoriaMetrics image. Yagra's migrations never touch the metrics, yet the snapshot was nearly all of the backup: measured on a lab deployment, 4 min 46 s of about 5 minutes and 1.6 GB beside a 16 MB dump, growing with retention. Such a backup's `manifest.json` says `"metrics_snapshot": null`, and the run's log says which case it took. The progress track now reads pull → backup, because the target release's composition has to be on the host before the choice can be made. Running `./scripts/yagra-backup.sh` by hand still takes the metrics. ⚠️ This takes effect from the upgrade *after* the one that installs it: an upgrade runs with the updater and backup script of the version it is leaving.
- **Detect on several unregistered devices runs them side by side.** On Discovery ▸ Unregistered devices (and a node's Neighbors tab), each Detect you press now starts at once instead of waiting for the one before it, and a Detect pressed during a range scan no longer waits for that scan to finish. The poller still probes at most 64 devices at a time, now counted across every running scan, and each scan still asks a device one credential at a time. Two range scans run together now share those 64, so each finishes later than it would alone.

## v0.3.52 — Choose the order Discovery tries stored credentials in, and sweeps finish sooner

### Improvements

- **You can choose the order stored credentials are tried in.** On Nodes ▸ Credentials & secrets, the SNMP tab now opens in that order, with a # column and ↑ / ↓ to move a credential; the order is saved for everyone and is the order Discovery starts from. On Discovery (and the Detect forms on Discovery ▸ Unregistered devices and a node's Neighbors tab), every stored SNMP credential is now listed with a checkbox instead of behind a dropdown: the ones in use come first, numbered in the order they will be tried, with ↑ / ↓; ticking one adds it to the end. A change of order there applies to that scan only: Discovery always opens in the order set on Credentials & secrets. Which credentials are ticked is remembered by this browser, and shared by the range scan and both Detect forms — starting a Detect now remembers its ticks too. A credential you add is placed last, including one created by a core from before this release during an upgrade. Existing credentials keep the order they were created in. The credential pickers elsewhere (adding a node, a URL monitor, a Meraki organization) list credentials in the same order. API: `PUT /api/v1/credentials/order` takes every credential's id in the new order and answers 409 if the list changed meanwhile; `GET /api/v1/credentials` now returns credentials in that order rather than by creation time.
- **Nodes ▸ Credentials & secrets is split into SNMP, HTTP and Integration keys tabs.** Each tab lists only its own kinds, with a count, and its "+ Add" offers only those kinds. The legacy API token kind is listed under HTTP, because it is the bearer token a URL monitor sends. Meraki and NetBox keys are under Integration keys, which has no "+ Add": they are created on Settings ▸ Integrations. A kind this WebUI does not recognise appears under an Other tab, shown only when there is one. The tab is kept in the URL. Column widths you set on the old list carry over to the SNMP tab only.
- **Discovery finishes sooner when you select several credentials.** Once one device on a sweep answers a credential, the devices after it try that credential first instead of starting from the top of the list, and a device already part way through its list switches to it. Stored credentials still come before typed-in communities, the SNMP version listed first (v3 or v2c) still comes before the other, and each device is still asked one credential at a time. One slow device no longer holds up the rest of the sweep, and 64 devices are probed at once instead of 16. ⚠️ On a device that answers two of the selected credentials, the one filled in for import is now the one of that version that has matched most often on that sweep, not necessarily the first in the list. A device that answers both v3 and v2c is imported on whichever version you listed first.

### Bug Fixes

- **A credential's type in the Credentials list is no longer cut off.** The column was too narrow for labels such as "SNMP v3 (user/password)", which were cut mid-word with no mark. The column is wider, and a label that still does not fit ends in "…" and shows in full on hover.

## v0.3.51 — Sorting, moving or saving no longer scrolls the node tree, the node detail pane, the Interfaces list or a port's rule dialog away from where you were

### Bug Fixes

- **Saving no longer scrolls what you were looking at.** On Nodes ▸ All nodes, Sort ascending / descending, a drag, a move, a pool chip or any other change to the inventory used to send the tree back to the top, and the selected folder's member list with it. Edit node, Rediscover, Set dependency and a bulk tag no longer put the node detail pane back to "Loading…" and its top, or close the Interfaces dock.
- **The Interfaces list stays where you scrolled it.** Once you scrolled away from the selected port, the next resize of the list — the charts below finishing, the window changing size — pulled it back to that port.
- **Opening a row in a table no longer moves the row under the pointer.** On a node's Neighbors tab, opening a row after scrolling past the one already open shifted everything on screen by that row's height.
- **A port's alert-rule dialog keeps its place.** Cancelling a delete or an edit used to bring the list back at the top. A failed re-read of the list no longer empties it either.
- **A failed re-read of a filtered inventory keeps the matches on screen** and says that it failed, instead of emptying the tree.

## v0.3.50 — Text cut off in a table ends in "…" and shows in full on hover, and the Interfaces table keeps its lines when scrolled sideways

### Bug Fixes

- **Text cut off in a table now ends in "…" and shows in full on hover.** On Nodes ▸ Missing IP prefixes an opened site's Reason stopped mid-word with no mark, and its "Open folder" link ran under the Mark as intentional button. The same silent cut is fixed on Settings ▸ Forwarding (Name), the collection editor (metric and OID), a node's Flow tab (source and destination) and Subnet overlaps (sites), and the names, reasons and targets on a dozen other lists now carry their full text on hover.
- **A node's Interfaces table keeps its header background and row lines when scrolled sideways.** They used to stop where the pane ended.

### Security

- **rustls is updated to 0.23.46 (RUSTSEC-2026-0346, -0347, -0348, -0349).** Of the four, one applies to Yagra: a TLS client recorded which key exchange a server chose before the server was authenticated, so an attacker on the network could make later connections to that server name use classical key exchange instead of the post-quantum hybrid. Nothing was decrypted and no authentication was bypassed. The other three need a custom session store, Encrypted Client Hello or the `brotli` feature, none of which Yagra uses.

## v0.3.49 — Media fills on Huawei fibre and Cisco copper ports, and a down port no longer shows a guessed duplex or medium

### Improvements

- **The Interfaces tab fills Media on more ports.** Huawei fibre ports now show their standard (`1000BASE-LX`, `1000BASE-SX`, `10GBASE-SR`, `10GBASE-LR`, `10GBASE-ER`), read from the optic's own description. Cisco Catalyst copper ports whose media columns are absent (the 3650, for one) now show `1000BASE-T` and the like, from the port's ENTITY-MIB vendor type. Direct-attach cables, BiDi optics and Cisco ISR / ASAv ports still show nothing: the device does not state a medium. Filled within an hour, by the media walk.
- **Troubleshoot ▸ Scheduled says which permission it needs when it is refused**, rather than an error line above an empty table. The LDAP card in Settings ▸ Authentication, the AI settings and the collection editor read through the same loader as the other screens; a failed re-read after a save keeps the values on screen instead of flashing.

### Bug Fixes

- **A port whose link is down no longer shows a duplex or a speed-derived medium.** A down Cisco port reported `10BASE-T` (the port's 10 Mbit/s fallback) and a down Huawei port `full` duplex. Both are now blank while the link is down; a port with a detected transceiver still shows the module's medium. The same applies to `GET /api/v1/nodes/{node_id}/interfaces` (`if_duplex`, `if_media`) and to the MCP `get_node_status` tool (`duplex`, `media`).
- **The LDAP card in Settings ▸ Authentication says when it could not read the stored directory settings.** It used to show an empty form, as if no directory were configured.

## v0.3.48 — The Interfaces tab shows each switch port's mode and VLANs, and YunShan switches show their real model

### New Features

- **The Interfaces tab shows each switch port's mode and VLANs.** Two columns follow Duplex: **Mode** (access, trunk, hybrid, or member of an Eth-Trunk / Port-channel) and **VLAN** — the access VLAN and voice VLAN, or a trunk's native VLAN and allowed VLANs exactly as configured (`all` when every VLAN is allowed). A member port links to its aggregate, and the aggregate's dock lists its members. Mode is filterable, and typing a VLAN ID shows only the ports that carry it. Read about once an hour from Cisco Catalyst and Huawei switches over SNMP, and from Meraki MS switches out of the Dashboard response Yagra already reads for port names; other makes show `not reported`. The Oper column moved next to the port name.
- **API: `GET /api/v1/nodes/{node_id}/interfaces` and the MCP `get_node_status` tool return `vlan` on each interface** — `mode`, `native`, `access_vlan`, `voice_vlan`, `allowed` / `untagged` / `tagged` as `{first, last}` spans, and the aggregate (`lag`) or its `members`. `null` means not reported.

### Improvements

- **The dashboard's Geo map widget draws the world coastline behind its pins.** Each site sits at its real position, framed around the sites that have one. The coastline is fetched only when a dashboard holds the widget.
- **On a phone, Discovery's unregistered-devices list puts Detect next to the address.** It used to sit at the far right of a wide table, out of view.

### Bug Fixes

- **The notification delivery log no longer records a resolve that was never sent.** Webhook and email channels send nothing when an alert resolves, but each recovery was logged as "Delivered · 0 ms". Those rows are no longer written; PagerDuty and JSM closes are logged as before. The `yagra_notification_dispatch_total` metric counts these as `outcome="skipped"` instead of `delivered`.
- **Chart legends name and format the time row in the interface language.** The row read "Time:" with a US-style clock on a Japanese screen.
- **Huawei switches on YunShan OS show their real model.** A CloudEngine S5735-L-V2 was stored as `S5700` (or `S5750`) — the software family its system description names first. The model now comes from the line that names the device. Models already stored that way are cleared on upgrade and read again within the hour; a model typed by hand is kept.

## v0.3.47 — A missing subnet can be marked as intentional, and alerts no longer stall behind a slow notification channel

### New Features

- **Nodes ▸ Missing IP prefixes can mark a missing subnet as intentional.** Press **Mark as intentional** at the end of its row (in the subnet list, or inside an opened site) and add a note if you like. The gap moves to a new **Intentional** tab and stops counting towards the kind tiles; **Move back to To check** undoes it. A site whose every gap is marked is listed under Intentional, not Complete. If the subnet's reason changes — say it becomes partly registered — the mark no longer applies and the gap is back to check. The CSV gains `status` and `note` columns.
  - API: `PUT` / `DELETE /api/v1/prefix-gaps/acks` (ManageConfig; refused to a folder-scoped token, as for Subnet overlaps). In `GET /api/v1/prefix-gaps`, each gap carries `intentional` (with its note, or `null`), a site gains `intentional_count` and the status `intentional`, and **`gap_count` now counts only the unmarked gaps**. The MCP tool `get_site_prefix_gaps` returns the same. The folder pane's `GET /api/v1/node-groups/{id}/prefix-gaps` does not read marks; its gaps always have `intentional: null`.

### Improvements

- **Nodes ▸ Subnet overlaps: Mark as intentional and Move back to To check are pressed from the row's last column**, without opening the row. The opened row keeps only the suggested exclusion rule.

### Bug Fixes

- **A slow notification channel no longer holds port and derived-metric alerts open.** The loops that judge port traffic, derived metrics, deleted nodes, stale checks, pool coverage and Meraki collection used to wait for each notification to be delivered before moving on, so a webhook that timed out made them stop judging until every pending page had been tried. Port alerts whose rule had been deleted stayed open for as long as that took — measured at over an hour and a half for 135 alerts. Delivery now goes through the same ordered queue poll results use, so evaluation carries on while a channel is slow.
- **Nodes ▸ Subnet overlaps no longer draws a row low when its sites spill onto a second line.** The site names stay on one line, a long one is cut short (hover it for the whole name), and the `+N` count says how many more there are.
- **An Interface traffic card with several links is readable at the size it is placed.** Up to six links put twelve entries in the legend, which took the whole one-row card and left the plot a few pixels tall with the time ticks drawn over the lines. A new card is now two rows tall, and on any chart that fills its card the legend stops at about a third of the height and scrolls inside that.
- **`PUT /api/v1/public-dashboard` refuses a board carrying a widget that cannot be shown to anonymous visitors** (`400 widget_not_public`, naming the widgets). The widget catalog never offered the audit widget for the public board, but a layout written through the API stored it, and every visitor then saw an authentication error in that card. A board stored before this change still loads; the refused widget opens no route.
- **An open threshold alert follows its value to the other side of a two-sided rule.** When a value crossing the lower bound moved past the upper one instead (for example after editing an optical Rx-power band), the alert kept its old "below …" text and History got no row, because both sides are the same severity and nothing counted as a change. The alert now re-fires naming the side it is crossing, with a History row and a notification, under the same check — so an external tool's dedup key does not change. Moving a bound without changing the side does not re-fire, and the new side has to hold for the rule's consecutive-breach count first, so one noisy reading across the band does not page.
- **A port's alert on a node's Overview, and a port rule's target in Metric alert rules, name the port by its interface name** (`Gi1/0/6`) like Alerts ▸ Active and History do, instead of `port 10106` / `#10106`. The ifIndex is shown only when no name is known. `GET /api/v1/nodes/{id}/status` gains an optional `if_name` on each alert, and `GET /api/v1/thresholds` gains `port_names`; both are additive.
- **A node rule on per-port traffic that a port rule overrides is marked as overridden.** Metric alert rules counted port rules only on collected metrics, so a port rule on `if_in_bps`, `if_out_bps`, `if_in_util_pct` or `if_out_util_pct` never produced "Overridden on N nodes". The port's alert-rule dialog now marks the losing rule "Overridden" in text instead of with a hover-only dot.
- **Node ▸ Neighbors names the local port of a CDP neighbour by its interface name** (`Gi1/0/3`) on a device that does not report CDP's interface names (e.g. Catalyst 2960), instead of `ifindex 10103`. `get_neighbors` answers the same. Stored neighbour sets and their history are unchanged.
- **The network map fits a large folder.** A level with many switches put them all in one row and its islands side by side, so even "Fit" stopped at 25% with both edges off screen. Wide rows now wrap, islands stack into bands, and "Fit" zooms out as far as the level needs. On a folder's pane, pressing a bundle of access points lists them under the map, as the full-screen map does, instead of opening the switch above it.
- **Clearing the inventory search lands the tree on the selected node.** When folders above it were still loading, their rows arrived after the tree had scrolled and pushed the node hundreds of rows down off screen. The tree now follows the row until the folders above it have loaded, and lets go as soon as you scroll or click, or after ten seconds.
- **Events: a Message term that matches nothing even inside words says so** — "Nothing contains “…”, even inside a word." — instead of the generic "Nothing matches these filters", on Events ▸ Events and the node Events tab.
- **Editing the NetBox deployment no longer moves the cursor into the API token box while you type a new Base URL.** As soon as the address pointed at another host, the token box took the focus, so the rest of the address went into it — and Save became pressable with that text as the token. The address now types through; Save stays disabled until the new token is entered.

## v0.3.46 — Every site's subnets missing from its IP prefixes on one screen, and screens that explain themselves through their controls instead of paragraphs

### New Features

- **Nodes ▸ Missing IP prefixes lists, for every site at once, the subnets its devices carry that none of the site's IP prefixes covers.** It is the folder pane's "Subnets missing from the IP prefixes" for the whole fleet, so you no longer open sites one by one, and a region or the root is no longer refused for holding too many devices. It opens by site: each row shows how many gaps of each kind the site has, how many of its devices reported their addresses, and how many IP prefixes it holds, and opening a row lists the subnets with the devices, ports and addresses they were seen on. Tabs separate sites with gaps, complete sites, and sites not compared yet (none of their devices has reported an address). **Subnets** lists every gap as one line instead, and **Export CSV** saves that list. A site is the nearest folder of type Site above a device, the same rule as Subnet overlaps. `GET /api/v1/prefix-gaps` and the MCP tool `get_site_prefix_gaps` return the same answer; at most 2,000 gaps are listed, with the total beside them, and the 2,000 are shared between sites so one site with thousands of subnets cannot leave the others with nothing to open. (ADR-170)

### Improvements

- **Settings ▸ Audit log says how long the log is kept, once you reach its end.** When the whole log has loaded, one line under the table reads "Kept indefinitely" — the audit log is not pruned on a schedule. It is read from the retention table (`GET /api/v1/settings/retention`); if that cannot be read, the line is simply not shown. (ADR-200)
- **Settings ▸ API tokens names the number of days an SSO owner may stay away.** Pressing an SSO owner's name now says the token stops once its owner has not signed in for N days, where N is this deployment's `YAGRA_PAT_OIDC_IDLE_DAYS` (30 by default) rather than "too long". `GET /api/v1/api-tokens` gains `owner_idle_days`, set only for an owner who signs in through an identity provider (SSO or LDAP). The note now also appears for such an owner who has never signed in. (ADR-200)
- **Nodes ▸ Metric sets shows how many profiles use each set.** A new Profiles column counts the device profiles that attach the set; the opened set says "Used by N profiles" above its metrics, and deleting asks with that number. The line under the title that warned an edit reaches every profile is gone. `GET /api/v1/collection-templates`, `GET /api/v1/profiles/{id}/collection-templates` and MCP `get_config(kind=collection_templates)` gain `profile_count`. (ADR-200)
- **Alerts ▸ Notification delivery shows the default route set by the core's environment.** One line above the routing rules names it, "Default route (environment)", says it takes all alerts, and names the kinds of channel it sends to (Webhook, Email) — or "Not set". It is sent every alert whatever the rules say, and the line has no edit or delete, because the route lives in `YAGRA_WEBHOOK_URL` and `YAGRA_SMTP_*`. The new `GET /api/v1/notification-default-route` (ManageSystem) and MCP `get_config(kind=notification_default_route)` return `{ configured, kinds }` — never the URL, the mail server or an address. With two cores, the answer is the environment of the core that answers. (ADR-200)
- **Alerts ▸ Metric alert rules counts overrides on the server, so the badge covers profiles, folders and ports too.** "Overridden on N nodes" now appears on any rule a narrower rule on the same metric takes over from on some node — a profile rule beaten by a node rule, a parent folder's rule beaten by a child folder's, a rule in force on a node where a port rule takes some ports. The count is fleet-wide, whatever the filter shows, and counts a node once even when only some of its ports or table rows are taken. The "Overridden by N rules" badge is gone. `GET /api/v1/thresholds?overridden=true` and MCP `get_config(kind=thresholds)` fill `overridden`, a map from rule id to node count for the rules on the page; without `overridden=true` the map is empty, because counting walks every node. (ADR-200)
- **The last grey sentences under form fields are gone; a field now says what it needs in its label, its box, or a line that reacts to what you enter.** Ranges sit inside the box (the Meraki cadence intervals and the organization's device limit), and an empty box that means "any" or "the default" says so in its placeholder (a subnet-overlap rule's range, the address a poller site dials). Labels carry the rest: "Certificate chain, leaf first", "CA file path (private CA only)", "Remove (direct tags only)", and "folder group (incl. subgroups)" in the maintenance and mute scope lists. The TLS page's certificate source badge opens its explanation when pressed, an event rule's pattern has an ⓘ for case sensitivity, and the credential lists in Discovery and on a neighbor say in an ⓘ that Detect tries them in order, with a Manage credentials link. Field errors keep their red line; the costs said before a click (restarting the bus, re-issuing a poller token, forwarding outside Yagra, publishing an empty board) are marked as warnings. The delete-node confirmation is shorter and still says that nodes depending on it stop being suppressed by it. (ADR-200)
- **Topology ▸ Dependencies asks before suppression moves onto the derived graph, and its comparison explains itself when pressed.** The pills that change something on switching (Only set by hand, Only derived) open what they change; the Never suppress header does the same, and the long hover sentences are gone. Pressing Use the derived graph now asks first and says that an upstream only discovery found can hide a real outage, with the number of alerts that would newly be suppressed. The Network map's line under the title is one line, its row order is a numbered list beside the map, and an empty Geo map links to Nodes. (ADR-200)
- **A folder's "Subnets missing from the IP prefixes" counts devices only.** The "read N of M" line used to count URL, DNS, Meraki and wireless-AP nodes in M, which report no interface addresses, so it could never reach M of M. `nodes_total`, `nodes_with_addresses`, `nodes_truncated` and `subnets_checked` on `GET /api/v1/node-groups/{id}/prefix-gaps` and MCP `get_prefix_gaps` leave such nodes out — including one that reported addresses as a device before it became, say, an access point. (ADR-170)
- **The line under each screen's title is now the menu's own one-line description.** Twenty-seven screens dropped a longer sentence of their own, so the line you see on hover in the sidebar and the line under the title always match, and every menu description fits on one line. A screen that cannot load in skeleton mode now says "Unavailable in skeleton mode.", and a panel you must sign in for says "Sign in to continue.", instead of a sentence per screen. A placeholder screen says "<name> is not available yet." (ADR-200)
- **Settings ▸ API tokens explains itself by pressing, not by reading.** The paragraphs under the create dialog's fields are gone. Owner has an ⓘ: press it to read that a token acts as its owner and is capped at the owner's role. MCP and REST API carry a few words beside the checkbox instead of a sentence under it, and Can see shows what the ticks add up to ("All groups", "2 groups") — or "Same as owner" when the owner is limited to node groups. In the list, the "No owner" and "Owner disabled" badges and an SSO owner's name open their explanation when pressed, so it can be read on touch; the "Expired" badge no longer has a tooltip that only repeated it. An empty list says "No API tokens yet." with a New token button. In any dialog, Tab now stays inside it while an ⓘ is open. (ADR-200)
- **Settings ▸ Pollers shows a pool's problem on the pool, not in a paragraph.** A pool with nodes and no live poller carries a "No live poller" badge; press it for what that means and what to do. Each pool card has a funnel button that narrows the table to its pollers, with a chip above the table to clear it — the card itself no longer filters when clicked. The pool-name field says its rule only when what you typed breaks it. The anchor-node and site-updater choices each have an ⓘ, "Passive data lost" opens its explanation when pressed, the delete refusal links to Nodes ▸ All nodes, and a reissued bus certificate shows "Pending bus restart" on the panel. The setup steps in Register poller and on the Remote pollers panel are behind a closed "steps" frame, and the paragraphs at the head of the page, its sections and its dialogs are gone. (ADR-200)
- **Shortening a retention window in Settings ▸ Monitoring defaults now asks first, and the other Settings pages lost their paragraphs.** Saving a shorter window opens a confirmation saying the older data is deleted on the next sweep and cannot be brought back; a longer window saves without a question. The five discovery walks open their explanation when you press their name, and the ARP walk's load warning appears only while it is switched on, with a link to Nodes ▸ Discovery. The polling interval shows its range and has an ⓘ for "a device profile's own interval wins". TLS certificate shows "Live" or "Not live yet" beside the expiry, and the hostname list has an ⓘ saying what an empty list covers. Yagra health's network note moved behind an ⓘ on the Network card, Configuration bundle says it is not a backup in one sentence that links to Move to another server, and Support bundle keeps one ⓘ about MANIFEST.json. (ADR-200)
- **Settings ▸ Integrations shows a stored secret as stored, and refuses a bad address on the field.** NetBox's API token is now "Stored" with a Replace button; Replace opens an empty box with Keep stored to go back, and an address that now names another host opens the box with no way back. The Meraki key box is the same field. A NetBox base URL on a loopback, link-local or multicast address, and a private key pasted where the CA certificate goes, are refused as you type, with Save off. The site-code example is now "SITE-A Example", what a sync may overwrite moved behind an ⓘ on NetBox deployments, and the Meraki kill switch has an ⓘ. On a Meraki organization's page the two import switches say what they do in their own labels (the folder that takes the rest is named there), the network-scope dialog heads its list "Collect from these networks", and the cadence dialog shows Availability as always on instead of a sentence. Empty lists say one sentence with an Add button. (ADR-200)
- **Settings ▸ Authentication puts the identity-provider setup in steps, and Test waits for a save.** Under the provider picker, a closed "Setup steps at the provider" frame lists what to do in Entra ID, Okta, Google or another provider, one step per line, including where to register the redirect URI; the paragraphs under the fields are gone. An Okta domain or tenant ID typed with `https://` or a path now says so on the field. For Google the default role says it is required because Google sends no groups, and the group mapping is not shown at all. The client secret and the directory's bind password show "Stored" with a Replace button instead of a replace checkbox. The directory's Test button is off while the form holds unsaved changes, and switching a live directory off says, before you save, that it signs every directory account out. The redirect-URI warning is one sentence with a "How to fix it" frame naming the URI to use, the public-dashboard card links to Dashboard ▸ Public dashboard, and with no identity provider the page says local accounts keep signing in, with an Add provider button. (ADR-200)
- **Settings ▸ AI analysis asks before incident data leaves your boundary, and Users explains account kinds by pressing.** Switching analysis on for a vendor outside your cloud (Gemini API, Claude API) now opens a confirmation naming what is sent — node names, addresses, topology and syslog lines — in place of a paragraph that was always on screen. The API key or service-account JSON shows "Stored" with a Replace button, and moving Vertex onto Workload Identity is its own checkbox. The output limit carries its unit and range, with an ⓘ for why it should not be trimmed, and Test is off while the form holds unsaved changes. With no provider configured the page says nothing is sent anywhere. In Users, the SSO, Directory and Service account badges open their explanation when pressed, and the add-user dialog names what each account type and role is for beside it. The paragraphs at the head of the scope dialog, under the role matrix and in Preferences are gone, and the Audit log no longer claims a 365-day retention it does not have (entries are kept indefinitely). (ADR-200)
- **Settings ▸ Move to another server keeps its two warnings and turns the rest into controls.** The warnings about the archive (it holds the encryption key and every secret) and about SSH (Yagra signs in to the server you name and uses sudo to install Docker) are one sentence each. Each option says its cost in a few words beside the checkbox — "Install Docker if it is missing" now says it runs get.docker.com as root — and the sudo password field appears only while that option is ticked. The estimate's limits are behind an ⓘ. When the upgrade mechanism is off or too old, the message links to Settings ▸ Upgrade. After a move, the stop command can be copied with one press, and the Settings ▸ Pollers and Settings ▸ Authentication links open those screens on the new server. The manual route's commands are numbered steps behind a closed frame, each with a copy button. (ADR-200)
- **Settings ▸ Upgrade hands you each command whole, built for the release you are installing.** Every shell command on the page now has a copy button: checking the updater, reading its logs, and repairing a site. The "Install from a file" command is built from the release you type, instead of always naming v0.2.2. A site that has not confirmed an upgrade is safe still gets its warning in the upgrade dialog, now in one sentence, with the repair behind a closed "How to clear this" frame that links to Settings ▸ Pollers. The "Allow upgrading from the WebUI" switch has an ⓘ about the container that holds the Docker socket, and shows "Applying…" until the updater has seen a change in either direction. Paragraphs that repeated a row or explained the mechanism are gone. (ADR-200)
- **Nodes ▸ Subnet overlaps shows which ports an exclusion rule takes before you save it.** In Add an exclusion rule, the port-words field now says how many ports on the list its words match, and names the first few, as you type. Duplicates' "Likely duplicate" and "To check" badges open what put a group there when pressed, including "two routers sharing a VRRP or HSRP address: keep both"; the paragraph under the table is gone. Subnet overlaps and Missing IP prefixes have a filter on the Site column, and its explanation is where "a site is the nearest Site folder above a device" now lives. The kind tiles no longer repeat each kind's explanation, which stays in the expanded row on Subnet overlaps. (ADR-200)
- **Nodes ▸ Credentials, Device profiles, Classification rules and Reclassify say less and show more.** A stored secret is a masked value with **Replace**; Replace opens the type and the new value, and **Keep stored** goes back without sending a secret. A header name the request cannot set is refused as you type it instead of being described under the box. Deleting a credential a Meraki organization or NetBox server still uses links to Settings ▸ Integrations. A device profile's poll interval shows its unit and, as a placeholder, the actual system default it falls back to. A sysObjectID prefix is warned about only when it lacks the trailing dot that keeps it from matching longer numbers, and Priority has an ⓘ: a rule with a prefix is always tried before one with only a sysDescr regex. On Reclassify, the locked and not-yet-identified counts open why those nodes are not listed when pressed, replacing the paragraph under the table. An empty Metric sets or Device profiles list has an Add button. (ADR-200)
- **Alerts ▸ Metric alert rules marks the rule that is overridden, instead of explaining overrides above the table.** The 734-character card and the page note are gone. A fleet-wide rule that a narrower rule on the same metric takes over from now carries an "Overridden on N nodes" badge; press it for one sentence. In the rule dialog, "Breaches" is "Consecutive breaches" with the unit beside the box, and the row-name explanation is behind an ⓘ. Event alert rules offers "Info (record only)" as a severity, Webhook sources says "shown once" only where the token is shown, and the maintenance and mute dialogs put the time zone beside each date. (ADR-200)
- **Alerts ▸ Notification delivery says what a notification will do, not how the editor works.** The template editor opens with one line instead of a paragraph, and the notes on the built-in text, the JSON skeleton and free layout are one sentence each. The small hints beside the subject and body fields are gone — the "Sends:" line above already names each part and its limit. The test-notification dialog drops its introduction and keeps only what the test will do that you cannot see from there: it pages someone, the payload is not marked as a test, or the channel is off. The delivery log loses the paragraph above its table, and the add-channel dialog no longer explains that secrets are never returned; the PagerDuty key's label now says it is an Events API v2 key. (ADR-200)
- **Events, Forwarding and the alert lists say what a state means where it is, and an empty list offers its next step.** Events with nothing in the last 24 hours says so with a Show the last 7 days button, on the Events page and on a node's Events tab. A source term that matches no word start names the term, and a filtered list that finds nothing says so instead of "No events received yet". The note that unmatched events are kept for a shorter time appears only while the range reaches past 24 hours, with a link to Settings ▸ Monitoring defaults. Forwarding's Fidelity choices carry what each does beside its name, and a choice the pairing cannot carry stays in the list, disabled, saying why. The collector or table field says what shape it expects only when the value is wrong, the rate limit carries msg/s, and the service-account key and SNMP community show "Stored" with a Replace button. What a flow filter does to whole datagrams is behind an ⓘ. In Active alerts and History, a poller-pool subject opens its explanation when pressed and a Meraki organization subject has an ⓘ; an explanation's "Cached" mark opens its reason when pressed, and "No AI provider is configured" links to Settings ▸ AI analysis. (ADR-200)
- **Nodes ▸ All nodes shows what a blank pool field falls back to, and an emptied tree offers its way back.** The pool field in Add node, Edit node, the folder dialog and Set pool now shows the inherited value as its grey placeholder ("Inherited: default", or the folder's pool) instead of a sentence under it; for a selection whose folders disagree it says "Inherited from the folder". With Hide empty folders on and every folder empty, the tree says so with a Show empty folders button. The folder dialog's tag inheritance and IP-range use moved behind an ⓘ each, Tag selected says in one line that it adds rather than replaces, the delete confirmation is shorter, and Rediscover's waiting and no-poller messages link to Settings ▸ Pollers. (ADR-200)
- **A node's Overview opens a metric's meaning from its name, and Edit node says where tags and notes go instead of explaining them.** On the Overview, the line under each generic metric card is gone; press the metric's name to read what it measures. In the alert-rule metric picker each choice's meaning is one line, with the whole sentence on hover and under the picker once chosen. The notes under the SNMP and Other sections are gone. In Edit node, Tags and Notes carry "Sent with alerts" beside their labels and Tags shows how many it holds out of 32; the line under them appears only for an error. The profile lock links to Nodes ▸ Reclassify. In a URL or DNS monitor, the sentences under the fields became a label ("plain text, case-sensitive" beside Keyword), a unit (bytes on Read budget) and a placeholder (a blank resolver says it uses the system resolver, not 1.1.1.1). (ADR-200)
- **A node's Interfaces tab says why a cell is empty in the cell, and its headers explain themselves when pressed.** An empty Duplex or Media cell now reads "not reported" (the device did not answer) or "n/a" (not an Ethernet port) instead of a dash with the reason in a tooltip. The IP addresses, Neighbors and Duplex headers open a two-sentence explanation when pressed, the In / Out shading has a small legend above the table, and the long header tooltips are gone. In the chart dock, bps / pps and Bandwidth / Auto are two-way choices with both sides visible, so the chart title no longer repeats the unit. A port's alert-rule dialog keeps the "port does not report a speed" line only when that is true, puts the link-state explanation behind an ⓘ, and links to Alerts ▸ Metric alert rules. On the APs tab the checkbox says "once they associate" and the folder field "Folder for new nodes", in place of the note under them; the Collection tab's two notes are gone, and the Flow tab's off state is one sentence. (ADR-200)
- **A node's Neighbors tab says what a neighbor was matched on in the opened row, instead of a hover sentence on its badge.** The Monitored / Not monitored / Several nodes badges no longer carry a tooltip that mostly repeated them; open the row for a "Matched on" line — the management address, the MAC its Meraki organization lists, or the name the neighbor sent when several nodes share the address. The paragraph under the opened row's details is gone, "switched off" links to the System settings screen, and the empty, history and setup messages are one sentence each. (ADR-200)
- **A dashboard card that needs a choice offers it as a button while you customize.** Interface traffic, VPN sessions, Metric chart and Top nodes by metric used to say "press Customize, then the ⚙ on this card"; in Customize the card now says what is missing and carries a Choose button that opens its ⚙ panel, and outside Customize it says "Set it up in Customize." The Public dashboard shows its warning banner only while the board is published (with how many API routes that opens) or while previewing as an anonymous visitor; unpublished, one line links to Settings ▸ Authentication. The two widgets called "Top talkers" are now "Top talkers (interfaces)" and "Top talkers (hosts)", the Poller & collection health numbers carry headings that say what they count instead of hover sentences, and an empty Reports ▸ Templates list has a New report button. (ADR-200)
- **Nodes ▸ Discovery checks the addresses you type as you type them.** The Addresses field shows its formats as a grey example and, under it, how many addresses the text comes to — or, the moment it stops parsing, the format error, so pressing Scan is no longer the first time you find out. "Also try SNMP where ping is blocked" now says "(slower on large ranges)" in the label instead of a paragraph under it. The explanations under "File each device by its IP range" are gone, because every row already says which folder it goes to and why. On Seen on the network, the paragraph above the list is gone and an empty list says so in one sentence; the note that the ARP walk is off links to Monitoring defaults. (ADR-200)
- **Discovery ▸ Unregistered devices and Node ▸ Neighbors now warn before you add a device that is already monitored at another address.** Once Detect gets an SNMP answer, the setup cell says "Maybe the same device", names the node it looks like (with its address and why: same name and model), and Monitor stops being the highlighted button. You can still add it, because sites that reuse one address plan can produce a false match. This is the same check the Scan tab has had since v0.3.36. Nothing is shown before Detect, or when SNMP does not answer.
- **Troubleshoot describes each analysis once, in one line.** A tool's card and the line under its report's title now say the same short sentence, instead of a card blurb plus a longer paragraph on the report about how it scores. How to read a report is in the report itself: Capacity Forecast has a legend for the runway (trend, the 100% line, the next 30 days), and Event Flap's fired/cleared bar says which side is which when hovered. The catalog's "Pick a tool…" subtitle and the two hints in the run drawer are gone; the "When done" choice now reads "Notify in this browser". While another analysis is running, the idle report links to Analysis runs. (ADR-200)

### Bug Fixes

- **Deleting a routing rule no longer claims its alerts fall back to the default route.** The confirmation said matching alerts would go to the environment's default route instead; that route already receives every alert, so nothing falls back. It now says the rule's channels stop receiving matching alerts. (ADR-200)
- **Issuing a poller's bus token now warns, before the download, when the address is not on the bus certificate.** Settings ▸ Pollers ▸ Remote pollers was meant to name addresses the certificate does not cover, but it compared against a list that was always empty, so the warning never appeared. The check now runs where the address is typed: the token dialog marks an uncovered address and holds the download button until the certificate is reissued or the address corrected, instead of failing with an error after the click. (ADR-200)
- **The forwarding form and the subnet-overlap rule preview now agree with the server on unusual input.** A destination target with a `+` before its port (`host:+514`) was marked wrong although the server accepts it, and a host of more than 255 bytes in non-ASCII letters was not marked although the server refuses it. Both screens also trimmed spaces differently from the server for two invisible characters (U+0085 and U+FEFF). The two screens and the server are now checked against one shared table of examples. (ADR-200)
- **Links to another screen look like links.** The "Settings ▸ Pollers"-style links that replaced the sentences pointing elsewhere were drawn in the surrounding text's colour with no underline, so they read as plain text; they are now underlined in the accent colour. (ADR-200)
- **Four labels no longer show their internal key name.** The loading line in the interface-rules dialog, the "all statuses" choice on the Audit log's Status filter, the "Never suppress" column on Dependencies and the match-mode label on a URL check's body match showed text like `dependency.optOut` instead of words. (ADR-200)

## v0.3.45 — Alerts have names a person can read, a per-port alert names its port, and the template editor shows the built-in text

### Breaking changes

- **A notification's title names the alert instead of the metric, and PagerDuty's summary now names it too.** A JSM or email title that read `core-sw-01 (192.0.2.11) is critical: snmp_up` now reads `core-sw-01 (192.0.2.11) is critical: SNMP not responding`; an up/down alert gains `: Node not responding`; and a per-port alert names the port when its name is known (`… : Inbound utilization on GigabitEthernet0/7`, otherwise `on ifIndex 7` as before). Webhook and PagerDuty with no template used to send the summary `node <uuid> is critical`; they now send the same title — the node's name when a PagerDuty, JSM or email channel or a template makes Yagra look it up, its id otherwise (`<uuid> is critical: Ping response time`). The webhook and PagerDuty payload — the alert as JSON — is unchanged, and so are PagerDuty's `dedup_key` and JSM's alias, so open incidents still close. A JSM rule or mail filter that matched the metric name in the title, or `node ` at the start of a summary, has to change; the raw metric is still on the body's `Metric:` line and in JSM's `metric` property. (ADR-196)

### Improvements

- **Eight dialogs that hold code, a certificate, JSON or a preview can be resized.** Drag the right edge for the width, the bottom edge for the height, or the corner for both; arrow keys work on a focused edge, and a double-click goes back to the default size. The size is remembered per dialog in this browser. They are the notification template, the report viewer, adding or editing a forwarding destination, adding or editing a NetBox integration, registering a poller, the bus hand-off, root-cause analysis and a new API token. The notification-template dialog also gains **Wrap long lines**: turned off, the code field, the built-in text and the preview draw each line whole and scroll sideways, so the line breaks on screen are the template's own. That dialog now puts the preview under the editor when the dialog, rather than the window, is narrow. (ADR-198)
- **Every alert has a name a person can read.** Active alerts, Alerts ▸ History, the dashboard alert widgets, a node's Overview and the RCA evidence show `SNMP not responding` rather than `snmp_up`, and `CPU usage (5 min) above 80 (was 92)` rather than `cisco_cpu_5min above 80 (was 92)`; the raw metric stays at the end of the line so it can be matched to its rule. All 154 metrics Yagra knows have a name, in English and Japanese. A 0/1 check (SNMP, a URL, a DNS name, a Meraki device or uplink, an AP) is named by its fault and no longer shows `below 0.5 (was 0)`. An up/down alert reads `Node not responding` instead of `Reachability`. (ADR-196)
- **A per-port alert names its port.** The alert lists, `GET /api/v1/alerts`, `GET /api/v1/alerts/history` and the MCP alert tools carry the port's `if_name` beside its `ifindex`, read from the interface inventory when the alert is read — so a history row shows the port's current name. (ADR-196)
- **Alert responses carry a `title`, and the template editor offers `{{ title }}` and `{{ if_name }}`.** `title` is the alert's English name on `GET /api/v1/alerts`, `GET /api/v1/alerts/history`, and MCP's `get_active_alerts`, `get_alert_history` and `get_node_status`; `GET /api/v1/metric-meanings` gains `alert_name` and `alert_name_is_flag`. JSM's extra properties gain `alert` and `port`, and each property is now cut at 450 characters rather than 500 to keep the sixteen within JSM's limit. The email and JSM body gains an `Alert:` line. (ADR-196)
- **`snmp_up`'s description says what 0 also covers**: an agent that answers but implements none of the scalar OIDs assigned to the node. A node whose interface walk still returns rows has a live agent. (ADR-196)
- **The notification-template editor shows the built-in text it replaces, and can go back to it.** A channel with no template now opens on Yagra's built-in title and body, read-only: variables as tags, and each part sent only under a condition in a dashed box that says when ("when Address differs from Node name"). **Edit a copy of this text** puts it in the code editor as one template, and **Start from empty fields** opens the editor as before. A channel with its own template says so at the top and offers **Go back to built-in text…**, which after a confirmation saves both fields empty. Each field has **Use built-in for this field**, and the old "Restore built-in text" button is now the **Built-in** starting point. `GET /api/v1/notification-channels/builtin-template` returns a `body` beside each `subject`: the built-in text body for JSM and email, `null` for webhook and PagerDuty. Templates gain one filter, `number`, which prints `90` rather than `90.0`; a template using it does not render on an older core and falls back to the built-in text. (ADR-197)
- **The template editor's fields follow what each kind of channel sends.** A line at the top says what goes out. JSM has a title and a body, email a subject and a body, PagerDuty a `summary` and `custom_details`, and a webhook one JSON body and no subject — a webhook never sent its subject anywhere, so the field reached no one; one saved before is shown as "Saved but not sent" with a way to remove it. A webhook's or PagerDuty's built-in body is shown as the JSON the sample alert produces, laid out one value per line, with what each key means; **Start from a JSON skeleton** replaces the copy there, since the built-in JSON is not a template. The preview lays JSON out the same way. On PagerDuty's recovery and roll-up tabs the editor says that only a close signal is sent. In the built-in text, a part sent only under a condition is underlined and numbered, with its condition listed below, and a line kept only under a condition says so at its end. (ADR-197)
- **The built-in title is now short enough to edit as tags, and a template can be laid out over several lines.** Templates gain two variables Yagra computes: `{{ node_label }}` (the node's name, with its address in brackets when the two differ) and `{{ alert_label }}` (the alert's name, then the port or table row it is about). The built-in title is written with them, so it opens in the Visual editor — **Edit the Title as tags** on a channel with no template — and sends exactly what it sent before. A tag can now carry text sent just before its value and only with it, such as the `: ` in `is critical: Inbound utilization`. In the code editor, **Free layout** makes line breaks and indentation for reading only: the spaces at the start of a line are not sent, a line holding only `{% … %}` tags or `{# … #}` comments is not sent, and the subject sends no line break. Turning it on lays the built-in copy out one condition per line. `PUT …/template` and `POST /api/v1/notification-channels/preview` take `free_layout`, and the channel list returns `template_free_layout`; it is off for every saved template, which keeps sending what it did. An older core ignores the setting and sends a laid-out template's line breaks and indentation as written, and it has no `node_label` or `alert_label`: there, a template written with them, a saved copy of the built-in text included, sends those parts empty rather than falling back to the built-in. This matters only while an older core runs beside a newer one, such as part-way through a high-availability upgrade. **Start from empty fields** now really starts empty. (ADR-199)

### Bug Fixes

- **A per-port alert keeps its port when it changes on an open page.** The live alert stream (`GET /api/v1/stream/alerts`) sent each alert without its `ifindex`, `row` and `row_name`, so an acknowledgement or update arriving on an open page replaced the row and dropped the port or table row it named until the next reload. Each frame now carries the alert as `GET /api/v1/alerts` does, with its `title` and, for a port whose name is known, its `if_name`. Only fields were added. (ADR-196)
- **The template editor no longer says the built-in text could not be read.** It said so on every JSM and email channel, and on webhook and PagerDuty channels too since the alert names above, and opened with empty fields. It also told JSM and email channels that an empty body sends the alert as JSON; they send the text body. (ADR-197)

## v0.3.44 — A notification delivery log says whether each delivery arrived, and JSM and email notifications read as text

### Breaking changes

- **A JSM or email channel with no template now sends text a person can read, not the alert as JSON.** The title names the device instead of its id — `core-sw-01 (192.0.2.11) is critical: cpu_util_pct` where it used to be `node 6f1c… is critical` — and the body (JSM's description, the email body) is the title followed by one fact per line: node, folder, profile, metric with its value and threshold, port or row, severity, state, since when, tags, what it was rolled up under, the alert key and the node id. A JSM rule or a mail filter that matched the old title, or anything that parsed the JSON out of an email, has to change. Webhook and PagerDuty are unchanged, byte for byte, and so is the environment default route (`YAGRA_WEBHOOK_URL` / `YAGRA_SMTP_*`), whose webhook and email share one message. A template that cannot be used now falls back to this text on JSM and email. (ADR-194)
- **JSM receives at most 20 of a node's tags, each at most 50 characters — JSM's own limits.** A longer tag is left out rather than shortened, since a shortened tag could match a different JSM rule, and of the rest the first 20 are sent; the node's own tags come before the ones its folders give it. Each tag left out is logged as a warning and counted in `yagra_notification_jsm_tags_dropped_total`. Keep the tags your JSM rules route on short and few. (ADR-194)

### New Features

- **Notification delivery has a delivery log.** Alerts ▸ Notification delivery gains a third table: one row per notification sent to a channel — fire, resolve, roll-up, and test sends — saying whether it arrived and, when it did not, where it failed: **Yagra** (stopped before sending — the target address was refused), **Network** (no answer — a timeout, a refused connection, DNS, TLS) or **Receiving service** (it answered and refused). A failed row carries the status the service answered with and the first 512 characters of its answer, with the channel's URL, host and key replaced by `<redacted>`; open a row to see every retry. Filter by channel (including the environment default route), kind, result, where it failed and time; a channel's row menu has **Show delivery log**. Read it over REST at `GET /api/v1/notification-deliveries` and over MCP with `get_notification_deliveries` — both need ManageSystem. Rows are kept for the alert-history retention window (Settings ▸ Monitoring defaults ▸ Data retention, “Notification delivery log”). Recording never makes a notification wait: if PostgreSQL falls behind, rows are dropped and counted in `yagra_notification_delivery_log_dropped_total`. A duplicate the dispatcher suppressed is not recorded, since nothing was sent. (ADR-195)

### Improvements

- **JSM alerts carry the alert's facts as extra properties.** `details` holds `node`, `address`, `folder`, `profile`, `metric`, `value`, `threshold`, `direction`, `ifindex`, `row`, `severity`, `state`, `node_id` and `subject_kind` (whichever the alert has), so JSM shows them as a table and its rules can match on them. They are sent whether or not the channel has a template. A description longer than JSM's 15,000 characters is cut to fit. (ADR-194)
- **The template editor opens a JSM or email channel on its new built-in title, and its test notification is marked on the first line.** `GET /api/v1/notification-channels/builtin-template` takes `?kind=`; without it the answer is the webhook one, as before. A test sent to a JSM or email channel starts its body with `This is a test notification from Yagra.` (ADR-194)
- **A failed delivery is logged as a warning with where it failed.** The `alert notification dispatched` line for a delivery whose every retry failed is now `warn` and carries `side`, `status` and the error (never the channel's URL). A webhook that answers 4xx/5xx is reported with its status and the start of its answer like the vendor channels; it still does not wait out a `Retry-After`. (ADR-195)

### Security

- **An email delivery error no longer carries the SMTP host or login.** It was the one delivery error not cleaned the way an HTTP one is. (ADR-195)

## v0.3.43 — Notification templates are edited in the shape they arrive, a channel can send a test notification, and a routing rule can be edited

### New Features

- **Send a test notification from Alerts ▸ Notification delivery.** Each channel's actions include *Send test notification*: Yagra sends the template preview's sample alert through that channel once, rendered with its template, with `[TEST] ` at the start of the subject and `"test": true` in the built-in JSON body, and shows whether it was delivered and why not. A PagerDuty or JSM test opens a real incident, so the on-call is notified once, and Yagra closes it again a few seconds later. It works on a disabled channel. API: `POST /api/v1/notification-channels/{id}/test` (Admin), which answers 200 with `{ delivered, closed, error }`; the error never contains the channel's URL or its host. If the page is closed while Yagra waits to close the incident, it is still closed. (ADR-192)
- **The notification template editor now edits in the shape the notification arrives.** Open it from a channel's *Edit notification template* on Alerts ▸ Notification delivery. Variables are grey tags placed in the text: press **+ Insert** or type `{` to pick one from a list grouped by what it answers (which device, what happened, measured values, when…), with a name and an explanation in your language. A channel with no template opens on Yagra's built-in subject as tags, so you start from what is sent today; saving it unchanged keeps the built-in text. *When it fires*, *When it recovers* and *When rolled up under upstream* each have a tab, and a tab you leave alone sends the fire text. A tag whose value some alerts lack is dashed; click it to choose what to show instead, or to leave the whole line out. The preview beside the editor re-renders as you type, against four sample alerts (node down, port over threshold, node recovered, rolled up), and for JSM it marks where the 130-character title is cut. What is saved is the same template text as before; the old text editor is still there as **Code**, and a template the tags cannot show opens there with the reason. Channels whose body must be JSON (webhook, PagerDuty) keep the code editor. In the code editor, a variable button inserts at the caret in whichever field you were last in (the subject too, not only the end of the body), and resting the pointer on one, or tabbing to it, explains what it holds. *Detailed* and *Short* starting points are offered. (ADR-039 Inc.2)
- **A routing rule can be edited after it is made.** On Alerts ▸ Notification delivery, a rule's actions now include *Edit rule*, which opens the add dialog filled with the rule's name, severity and channels. Saving replaces those three and leaves the rule enabled or disabled as it was. API: `PUT /api/v1/routing-rules/{id}/definition` (Admin) takes the same body as creating a rule and answers 204; `PUT /api/v1/routing-rules/{id}` still only switches a rule on or off. (ADR-193)

### Improvements

- **API: the template preview takes a `sample`, and the built-in subject is served as a template.** `POST /api/v1/notification-channels/preview` accepts `sample`: `threshold` (the default, as before) or `liveness`, a node that stopped answering with no metric, value, threshold, direction or port. `GET /api/v1/notification-channels/builtin-template` (ManageSystem) returns Yagra's built-in subject for a node alert as a template, once each for `fire`, `resolve` and `suppress`; rendering it gives exactly the built-in subject. Both are additions; existing callers are unaffected. (ADR-039 Inc.2)
- **A notification template that renders to nothing now sends the built-in text.** Before, a subject or body template whose output was empty or only spaces sent an empty subject or body (a webhook or PagerDuty body failed as not-JSON and fell back). Now that field keeps Yagra's built-in text, and no template failure is recorded. This is what lets the visual editor leave one point in the alert's life on the built-in text while another has its own. (ADR-039 Inc.2)
- **A failed webhook, PagerDuty or JSM delivery no longer writes the channel's URL into the core log.** A webhook URL often carries its own secret. The log line now gives the cause (DNS, connect, TLS, status) without the address.

### Bug Fixes

- **The Disable and Delete buttons on a notification channel could not be clicked.** The actions column was narrower than its four buttons, so the last two sat outside the cell where no click reached them; a channel, once created, could not be deleted from the WebUI. The same happened to *Delete* on a routing rule and to the last buttons on Events ▸ Webhook sources. Action columns are now as wide as their buttons. (ADR-193)

## v0.3.42 — The map in a folder's pane can be searched too, Discovery takes one address per line, and a Cisco wireless controller seen over CDP can be added

### Improvements

- **The network map in a folder's pane on the Nodes page can now be searched too.** The same box as on the full map sits in the map's heading row: it matches host names, takes a regular expression and NOT, outlines the matches and fades the rest, and Enter brings the next match to the middle. The search is kept in the address as `mq=`, so it stays while you move between folders, and **Open full map** takes it there. While the box is not shown (the map folded, the folder too large to draw, or its map failed to load), the search still in force is shown in its place with a ✕ to clear it.
- **Discovery's Addresses field now takes several lines.** Write one address, range or CIDR per line — or paste a list straight from a spreadsheet — and commas still work as before. The address count under the field adds them all up.

### Bug Fixes

- **A Cisco wireless controller seen over CDP can now be added from the Neighbors tab.** AireOS controllers (`AIR-CT…`) announce themselves only as a host, so Yagra treated them like an IP phone: they were left off the Unregistered devices list, and the Neighbors tab said "It announces itself as an end station (a phone, for example), so it is not listed." instead of offering **Set up monitoring**. A CDP neighbour whose platform starts with `AIR-CT` is now treated as network equipment whatever it announces; it reaches the list on the next sweep (within five minutes).

## v0.3.41 — The network map puts a site's way out on top by its default route, bundles the Wi-Fi access points under each device, and can be searched by host name

### New Features

- **The network map can be searched by host name.** A search box above the map picks out the devices on the current level whose names contain what you type, outlines them and fades everything else; the layout does not move. It is the same box the list filters use, so a regular expression and NOT work the same way. A bundle of access points is picked out when any of its access points matches, and its count reads, for example, "3/21"; select it to see the matching ones listed first and marked. The number of matches is shown under the box, with how many of them have no line and so are not drawn. Press Enter to bring the next match to the middle of the map (Shift+Enter for the previous one). The search is kept in the address (`?q=`) and carried along as you move between levels.

### Improvements

- **A site's way out now sits in the top row of the network map even when nothing names it a router.** A site router under a generic device profile (a Cisco C800, for example) has two subnets and so was drawn as a routing switch, below the core switch it hangs off. The hourly routing walk now also reads where each device's IPv4 default route points — from the RFC 4292 route table, or the older RFC 2096 one when the first has no IPv4 route (some IOS releases answer only that one). A device that routes, and whose default route points outside its own site — at an address no device of the site holds and that is not on a subnet another device of the site uses (so a core pointing at its routers' HSRP or VRRP address stays where it is), or out of an interface with no gateway at all — is placed in the top row with the reason "its default route leaves the site". Device models are never named in the rule. It costs about 2 KB per device per hour. A device behind a firewall Yagra does not monitor will be taken as the way out, being the outermost one Yagra can see. API: `role_reason` in `GET /api/v1/topology/map` and MCP `get_topology kind=map` gains the value `default_route`.
- **The network map draws the Wi-Fi access points under one device as a single bundle.** A switch with 21 access points used to carry 21 circles and 21 lines. Now two or more access points under the same device are one circle with the count on it; its rim is split by state in proportion (one stopped access point shows as a red arc), and the line under it reads, for example, "21 APs" and "Unreachable 1". Select the bundle to list its access points in the side panel, grouped by the port they reach the device through; several access points on one port is called out, because it usually means a switch Yagra does not monitor sits between them. A lone access point is still drawn on its own with its name. When the device also has switches cabled below it, its access points are drawn beside it instead of under it, off the lines going down. Nothing changes in the API.
- **The network map in a folder's pane on the Nodes page can be made taller or shorter.** It was fixed at 300 px. Drag the bar under it (or focus it and use the up and down arrow keys); double-click the bar to go back to 300 px. The height is remembered in this browser, one height for every folder.


## v0.3.40 — The network map stacks each site by device role, draws Wi-Fi access points as AP symbols under their switch, and gives a Meraki MX its lines

### Improvements

- **The network map now stacks each site the way it is built: routers and firewalls on top, then switches that route, switches that do not, and access points and everything else below.** The rows used to follow whichever device had the most links, so a core switch could sit above its router. A device's role is judged from what Yagra already collects: a Meraki product type, a router or firewall device profile, an OSPF/BGP/routing adjacency, or addresses in two or more subnets (a switch whose profile category is L2 is never promoted). Selecting a node now shows its role and why. A level with no router or switch is laid out as before. API: each node in `GET /api/v1/topology/map` (and `get_topology kind=map`) gains `role` (`edge`, `l3_switch`, `l2_switch`, `access_point`, `other`), `role_reason` and `subnet_count`; `access_point` is now `true` exactly when `role` is `access_point`.
- **The network map draws Wi-Fi access points as round AP symbols under the switch they hang off.** An access point used to be the same box as a switch, and could land in any row — or at the top, if it had the most links. Now it is a small disc with the Wi-Fi mark, its rim in its state colour and its name underneath, lined up under the non-AP device it is linked to in the highest row (8 to a line, then the next line). A device whose only links go to access points is drawn too, and an access point linked only to other access points hangs beside the one it repeats. Access points with no link are still counted rather than drawn. Access points imported from a controller, Meraki MRs and devices whose profile is classified Wireless AP all count. API clients: `GET /api/v1/topology/map` and MCP `get_topology kind=map` add `access_point` to each node.
- **A Meraki MX now gets its lines on the network map.** An MX does not advertise a management address over LLDP, so the switch it is cabled to reported it with only a MAC and the map drew no line to it, while the Neighbors tab already named it. A neighbour row with no usable address and a MAC chassis id is now matched to the device a Meraki organization lists under that MAC, when that device is a node here; a MAC bound to two nodes, or listed twice with only one listing imported, is left unmatched. The map is redrawn within one derivation cycle when only the Meraki device list changes, rather than waiting for the next neighbour or address observation. A management address of `0.0.0.0` now counts as no address on the map as it already did on the Neighbors tab, so such rows move in the derivation summary from `ambiguous_mgmt_addrs` to `unmatched_lldp_rows` / `unmatched_cdp_rows`, or become links.

### Bug Fixes

- **A Meraki access point or switch added later is no longer filed under its network's folder just because its address had not arrived yet.** Automatic import took a device the moment Meraki first listed it online. A newly added access point can be listed online a sync before its LAN address arrives; imported in that window it went under its network's folder by no address and stayed there, because an imported node's folder is never moved — only its address followed a sync later. With filing by IP range on, an access point or switch with no address now waits, keeping its place under the device cap, and is imported into the folder whose range holds its address once Meraki reports one. ⚠️ There is no time limit, so a **mesh repeater** (which never reports an address) is no longer imported automatically — import it from the organization's page, which still puts it under its network's folder. Cameras, sensors and MX are unchanged. API clients: `GET /api/v1/meraki/orgs/{id}/devices` reports such a device with the new filing reason `address_pending`.


## v0.3.39 — The network map draws one folder at a time, and a site's devices flat with their subfolders

### New Features

- **The network map draws one folder at a time, so it works at any fleet size.** It used to draw every node on one canvas and gave up above 2,000 nodes or 4,000 links. Now each folder is one level: the folder's own nodes are drawn one by one, each subfolder is a single box showing how many nodes it holds and how many are down, and links between the same two things are bundled into one line with a count. Links that leave the folder end in a dashed box that opens the level where both ends are shown. Select a box to go into it; the breadcrumb takes you back up. Select a line to list the ports on both ends. Open it from a folder's or a node's right-click menu in the Nodes tree ("Show on network map"; on the Ungrouped header it opens the whole network), from the new "Show on map" button on a node's page, or from a Geo map pin, which now asks whether to open the node list or the network map. A level with more than 2,000 linked nodes still shows its subfolders and says so. The side panel still says how many observations could not be resolved to links, so an incomplete map does not read as a complete one. API clients: new `GET /api/v1/topology/map?group=<folder id>` and MCP `get_topology` with `kind=map` and `group`; each level carries the last derivation run's `summary`, the same counts as `GET /api/v1/topology/links`.

### Improvements

- **Network map is no longer in the Topology menu.** It is reached from the places above; Topology now opens on Dependencies. Links between sites (MPLS, internet VPN) are not drawn — that is unchanged.
- **Selecting a folder on the Nodes page shows its network map under Health.** Hold Ctrl (⌘ on a Mac) and scroll to zoom; the plain wheel still scrolls the page. Selecting a device or a folder on the map selects it in the tree, and "Open full map" opens the full network map on that folder. The section folds away from its heading, the browser remembers that, and a folded map is not loaded.
- **Inside a site, the network map draws every device of the site, its subfolders included.** A Site folder split into floors or buildings used to show each subfolder as a box; the site's level, and every level beneath it, now draws each device with the folders down to the one it is filed in under its name (`floor-1 › room-1`), and the side panel's location and subfolder count include them. A line to another floor of the same site ends in a dashed box for the device at the far end, which opens the site with that device selected. Folders above a site (a Region, say) still show their sites as boxes, and a site too large to draw device by device falls back to boxes. API clients: `GET /api/v1/topology/map` and MCP `get_topology kind=map` add `flattened` and `subfolder_count` to the level and `folder_path` to each node.

### Bug Fixes

- **Neighbors tab: a Meraki switch that advertises no address is no longer shown as shared by dozens of nodes.** Over CDP it sends `0.0.0.0`, which matched every node recorded without an address, so the row read "Several nodes" and, since v0.3.38, listed them all as "N nodes with this address". Such a row is now treated as advertising no address and matched on its chassis MAC to the device the Meraki organization lists. Loopback and link-local addresses still say why they cannot be set up. The same applies to the `peers` of `GET /api/v1/nodes/{node_id}/neighbors` and MCP `get_neighbors`.

## v0.3.38 — Geo map shades the night side of the world, the Neighbors tab picks a shared address's node by name

### New Features

- **Geo map shades the night side of the world, as it is now.** Four stacked shades run from sunset to the end of astronomical twilight, so a site near the line shows which side it is on. The shading is drawn from your browser's clock and redrawn every minute; the legend says which UTC time it shows, and a pin's tooltip adds whether it is day, twilight or night there. It is on by default, and the new Day/night button beside Fit turns it off — the choice is saved on your account, so it follows you to another machine. Pins keep their state colours at night. The dashboard Geo map widget is unchanged.

### Improvements

- **Geo map: zooming out stops at the whole world, and zooming in goes ten times further.** Zooming out used to shrink the world into the middle of an empty pane; it now stops where the whole world just fits, and the map can no longer be dragged off the pane. The zoom ceiling is 240× (was 24×), close enough to tell apart the sites in one city — the coastline looks angular at that zoom, the pins stay exact. The + and − buttons now zoom around the centre of the map, and the map pane is no wider than the world at its height, so a wide monitor no longer shows grey bands either side.
- **Neighbors tab: an address several nodes have is matched by name, and the duplicate stays visible.** When a neighbor's management address is on more than one node, the node whose name matches the name the neighbor sent is now linked, if exactly one does. A node in a folder you cannot see is never picked this way — such an address still reads "Several nodes", so the row does not reveal which hidden node carries the name. Either way the duplicate stays marked beside the name ("+N with this address", or "N nodes with this address" when none was picked), and opening the row lists the other nodes with whether their port carrying the address has link. If the metrics store is slow, the tab answers within two seconds with the link state shown as unknown. Before, such a row said only "Several nodes". The network map is unchanged. API clients: `peers` entries of `GET /api/v1/nodes/{node_id}/neighbors` and MCP `get_neighbors` gain `matched_by_name`, `also_claimed_by` and `also_claimed_total`; a visible node on an ambiguous address is now named there.
- **NetBox sync imports only sites whose Status is Active.** Planned, staging, decommissioning and retired sites no longer become folders, and their prefixes are no longer offered as Discovery targets. A folder already created for a site that is no longer Active is kept, together with the nodes in it, and counted under "folders no longer synced from NetBox". A site whose response carries no status is still imported.

## v0.3.37 — Rediscover a monitored node from its right-click menu, Subnet overlaps lists address ranges used at more than one site

### New Features

- **Rediscover a monitored node from its right-click menu.** After changing a node's SNMP community (or its SNMPv3 settings), *Rediscover…* on a device node reads the device again with that credential, from the node's own poller pool, and shows its device profile, maker and model beside what the device now says. Nothing is written until you tick the rows you want and press Apply, and a profile you locked is left alone. While no poller has picked the re-read up, or the device answers ping but not SNMP, the dialog says so rather than showing "no change". The REST API has three new routes: `POST /api/v1/nodes/{node_id}/rediscover`, `GET /api/v1/nodes/{node_id}/rediscover/{scan_id}` and `POST /api/v1/nodes/{node_id}/rediscover/apply`. They need the manage-config permission and are not on MCP. The start is refused with `409` when no poller of the node's pool is alive, rather than being sent from another network.
- **Nodes ▸ Subnet overlaps lists address ranges used at more than one site.** It compares the interface addresses devices already report, site by site (a site is the nearest folder of type Site above a device, or the device's own folder when there is none), and shows three kinds: the same address at two sites, one site's range inside another's, and the same range with every address different. A link between two sites — a /30 or /31 carried by two devices — is never listed as open. Ranges that repeat on purpose are taken out by exclusion rules (a range, whole words in the port's name or description, or both — `ha` matches *HA sync* but not *Port-channel1*; the carrier CGNAT range 100.64.0.0/10 is built in and can be switched off) or by marking one overlap as intentional, which holds until another site starts using it. A hint such as *Looks like WAN* only suggests a rule and never applies one. The REST API has `GET /api/v1/subnet-overlaps` (view permission; a folder-scoped token is told how many other sites an overlap reaches, never which; when the wider range of a nested overlap is only at sites it cannot see, that range is withheld too and `outer_withheld` is true) and five writes under `/api/v1/subnet-overlaps/rules` and `/api/v1/subnet-overlaps/acks` that need manage-config and refuse a folder-scoped token. MCP has the read as `get_subnet_overlaps`.

## v0.3.36 — Discovery marks a device already monitored at another address, a Meraki device's header names its organization and network, the node tree's badges are quieter

### New Features

- **Discovery marks a device that is already monitored at another address.** A router registered by its loopback and swept again on a LAN address used to be offered as a new device. When a registered device node's interface list carries the scanned address, or its name and model (`sysObjectID`) match the scanned device's, the row is now muted and badged *Likely the same device* or *Maybe the same device*, with a link to that node, its address, the evidence, and a line saying the row can still be ticked for import. Two devices that report different models are never marked. The row stays importable — where sites reuse one private address plan the evidence can be wrong — and nodes in folders you cannot see are not named. `GET /api/v1/discovery/scan/{id}` and the MCP `get_config(kind="discovery_scan")` return the same answer as `same_device`.

### Improvements

- **A Meraki device's header says which organization and network it belongs to.** The line under its name now reads `address · model · Organization / Network`, with the organization's name as it was when the organization was added to Yagra and the network's name from the last inventory sync (the organization alone until a sync has named the network). The node detail API and the MCP `get_node_status` tool return the same thing as `meraki_site`: the organization's id and name, and the network's id and name.
- **The node tree's badges are quieter.** A Meraki device, and a folder Meraki or NetBox keeps, used to wear a filled pill with the brand's name on every row, and Meraki's filled green sat right beside the green of an up node. In the tree they are now one letter — **M** or **N** — on a faint tint of the brand's colour, lined up at the right edge; hover it, or read it aloud with a screen reader, for the full name. An access point's Wi-Fi mark is a plain grey glyph, and the URL, DNS and Repeater badges are low grey chips. The node's own header keeps the full pill, and a folder's header now shows "NetBox" or "Meraki" beside its name too, so the name stays readable on a touch screen.

## v0.3.35 — A device whose maker Yagra does not know yet is read in full once an hour and asked only for sysDescr and sysObjectID in between, every list toolbar and every dialog work the same way, a metrics query VictoriaMetrics refuses is logged instead of read as no data, dashboards and lists stop refreshing in a background tab, MCP list_analyses narrows by tool, state and since

### New Features

- **MCP `list_analyses` can narrow the runs list by `tool`, `state` and `since`, as the WebUI's runs list can.** The tool used to take none of them and always listed every recent run. An unknown value is refused, as it is on the REST edge, rather than ignored.

### Improvements

- **The maker and model a node gets from polling now follow your classification rules, as Discovery already did.** A rule under Settings ▸ Classification that names a vendor or a model was used when a device was found by a scan, but the hourly identity read of a monitored node ignored it and used only the guess from `sysDescr`. Both now ask the rules first and fall back to the guess. As before, polling fills the maker and model only on a node that has none, so a value already stored or typed by an operator does not change.
- **A support bundle now records every setting core reads, except the secrets.** Twenty-five more environment variables are carried (the analysis and RCA caps, the SMTP host and addresses, the bus and TLS directories, the MCP host allow-list, the upgrade directory and others). Passwords, the SNMP community, the SMTP login and the webhook URL are deliberately left out, and a test now fails when core starts reading a variable that is in neither list. Settings that take a number or a path also ignore surrounding spaces in every binary now, where some readers used to treat `" 4"` as unset.
- **An API error that lists the allowed values now lists them the same way everywhere** — `a, b or c`. Eleven 400 messages (alert history and node states, node kinds, audit actions and statuses, event kinds and actions, event-rule severities and source kinds, finding severities, user roles) joined them as `a, b, c`; the error codes are unchanged.
- **Dates and durations follow the interface language on three more screens, and Troubleshoot says "Yesterday".** Settings ▸ TLS showed the certificate's validity and import time in the browser's language rather than the one chosen in Yagra. Settings ▸ Upgrade showed core's uptime in English units whatever the language. Troubleshoot's run list and reports said "1d ago" for something from yesterday, where every other screen says "Yesterday". The poller monitoring-gap column now shows a gap as `1m 30s` rather than rounding it to `2m`.
- **Time windows are labelled the same on every list, and the dashboard stops refreshing in a background tab.** Events and Alert history said "Last 24h" where other lists said "Last 24 hours"; in Japanese the same windows read 「24 時間」, 「過去 24 時間」 or 「過去 7 日」 depending on the screen. All lists now say "Last 24 hours / Last 7 days / Last 30 days / Last 90 days / All time". No dashboard widget polls while the browser tab is hidden any more — the fleet and per-folder status first, then every other widget that refreshes on a timer (maintenance, recent changes, discovery, alert history, the Top-N rankings) — and each refreshes at once when the tab is shown again.
- **Every list's toolbar works the same way, and the count says what it means.** Thirty-five list toolbars were each written by hand; they are now one component. What you can see: "12 of 12 users" no longer appears when nothing is filtered — a list shows "N of M" only while a filter narrows it (Users, Metric sets, Device profiles and the three Troubleshoot report tables used to show it always); the word after the number agrees with it in English ("1 of 5 windows", not "1 of 5 window"); and on a phone the filter sheet names every column the way the table's header does. The Discovery endpoints table keeps "N of M" at all times, because its default view already leaves rows out.
- **Lists keep what they show while they re-read, and an answer to an older request can no longer replace a newer one.** Twenty list screens now read through one loader. A re-read that fails keeps the rows on screen; a side list that fails to refresh (folder or profile names beside mutes, maintenance windows and rules) keeps its names instead of turning them into raw ids; Settings ▸ Pollers (the fleet, its monitoring gaps and an open poller's nodes) and Events ▸ Forwarding's live counters stop polling in a background tab and refresh when it is shown again; and Alerts ▸ Notification delivery keeps its explanatory note when you may not read it.
- **Every dialog saves the same way.** Forty-seven dialogs each wrote their own save; they now share one. What you can see: after a successful save the button stays disabled until the dialog has closed, where some re-enabled it for a moment; a double click sends once; when a batch (poller pool, tags, move, maintenance, mute) is applied to only some of the nodes, the dialog stays open, names both numbers and offers "Close" rather than "Cancel", because part of it has already happened (issuing a poller token now also ends on "Close", where it said "Done"); and a failed save is announced to screen readers. The report builder, the two schedule dialogs and the NetBox server dialog show a failed save on the dialog's error line like every other dialog. Where a dialog has a second action — Revoke on a poller token, Test connection on a NetBox server, Preview on a notification template — that button now comes first in the row. Cancel in the public-board confirmation (Settings ▸ Authentication) can no longer be pressed while the change is being applied, and a dialog that fails to load what it edits (Edit node, a port's rules) announces that to screen readers too.

### Bug Fixes

- **A metrics query that VictoriaMetrics refuses is no longer read as "no data", and is logged.** Yagra used to look at the HTTP status on only two of its reads; on the others a refused query (for example one longer than the server accepts) came back as an empty chart, an empty ranking or a missing value, with no log line. Every read now checks the status and the reply, and core logs a warning that names the read and the server's reason. What each screen shows when a read fails is unchanged: it shows nothing rather than a wrong value.
- **Writing events to VictoriaLogs now gives up after 10 seconds instead of waiting for ever.** The event log's client had no timeout, so a VictoriaLogs that accepted a connection and never answered held every later event behind it. A write, a health check and the retention read now stop after 10 seconds and are logged; a search may still run up to VictoriaLogs' own 30-second limit. Core's own HTTP requests (to VictoriaMetrics, VictoriaLogs, ClickHouse, NetBox, BigQuery, the LLM providers, OIDC and the notification channels) now all send the `User-Agent: Yagra-core` header.
- **Events VictoriaLogs refused are counted as dropped, not as stored.** `yagra_events_persisted_total{store="victorialogs"}` went up by every batch sent, whether or not VictoriaLogs accepted it, so a store that was refusing writes or timing out looked healthy on that counter. A batch that fails now goes to `yagra_events_persist_dropped_total{reason="log_store_write"}` instead.
- **Re-running an old Troubleshoot analysis now uses the same default time window as a new run.** A run saved without a time window used to re-run over the last 24 hours, while a new run defaults to 7 days. It now re-runs over 7 days too.
- **Traps are the same colour on My Dashboard as in Troubleshoot.** The "Event kinds" donut and the "Top trap types" bars used to draw traps in a different colour from Troubleshoot reports. Traps now use one colour everywhere, and the syslog and webhook colours are unchanged.
- **A forwarding destination's pool is checked like every other pool name, and names in Japanese are no longer cut short.** Settings ▸ Forwarding accepted any pool name up to 64 characters; one with a dot or a space matched no event, so the destination forwarded nothing. It is now refused with 400 `invalid_pool` unless it uses only letters, digits, `_` and `-`, up to 63 characters, as a node's pool already is. A destination saved earlier with such a pool still lists and must be corrected when it is next edited. The name of an event source and of an event rule is now counted in characters: a 41-character Japanese name used to be refused as over the 120 limit.
- **Alerts ▸ History says when you may not read it, instead of showing an empty log.** The screen swallowed every failed read, so a refused request and a server error both looked like a history with no transitions in it. A refusal now shows the same notice as every other list.
- **Closing a dialog gives the keyboard back to the button that opened it.** A dialog whose first field takes the cursor when it opens — most of them, from Add user to Add mute — left the focus on the page itself when it closed, so a keyboard or screen-reader user started again from the top of the screen. It now returns to the button you pressed, as the few dialogs without such a field already did.
- **Alerts ▸ Notification routing says why a channel, a rule or a template could not be saved inside the dialog.** The message was written on the page behind the dialog's overlay, so the dialog appeared to do nothing when Add or Save was refused. A failed template preview is shown in the dialog too.
- **A device whose maker Yagra has not recognised is no longer asked for its whole identity on every poll.** While a node's maker was unknown, each SNMP poll also read its OS version, walked the patch table on a Huawei and walked ENTITY-MIB for its serial number. Such a node is now read in full on its first poll and then once an hour, and asked only for `sysDescr` and `sysObjectID` — what Yagra recognises a maker from — on each poll between, once a full read has answered. (A node whose maker is known is not read on its first poll; it waits for its place in the hour, as before.) The version, model and serial still appear after the first poll, and a node whose maker is cleared or reclassified is read in full on its next poll. `yagra_poll_identity_probes_total` now counts only the full reads; the new `yagra_poll_identity_classify_total{result="answered"|"silent"}` counts the others. The light read fills in a device's maker but never its model, which comes from a full read only — so a model guessed from `sysDescr` can no longer take the place of the one the device reports (an AireOS controller's `Cisco Controller`). If core is too busy to store a full read, the model stays blank until the next one, up to an hour later. `PollResult` gains `identity_partial`, sent only when true; an older poller or core is unaffected.

## v0.3.34 — Meraki MX and MR get the Neighbors tab, a device added from Discovery ▸ Unregistered or from Neighbors goes into a folder by IP range as a range scan does, a Meraki device's neighbors read like any other device's and say whether a peer with no address is monitored, a "Not monitored" neighbor says why it cannot be added, an upgrade that only changes how neighbors are written is marked as such in the history

### New Features

- **Node ▸ Neighbors on a Meraki MR.** An access point now has the Neighbors tab too, listing what its wired port (`wired0`) hears over LLDP and CDP — usually the switch it is plugged into. As on an MX, a switch from another vendor above an MR now shows up, and one that is not monitored can be added from the tab or from Discovery ▸ Unregistered devices. The MR are read one at a time in the same queue as the MX, at half the organization's API rate, and one sync spends at most 90 seconds on the MX and MR together. A small organization has each read about once per neighbor interval, so the Dashboard API is asked about one more request per MR per hour by default; in a large one the round takes longer — at the default rate a sync reads about 90 devices, and about 690 MX and 1,710 MR take about 2 hours 10 minutes a round. The local port has no link, because an MR's Interfaces tab lists its radios only. The self-monitoring counter `yagra_meraki_mx_neighbor_reads_total` is now `yagra_meraki_device_neighbor_reads_total`, with a `product` label (`appliance` / `wireless`).
- **Node ▸ Neighbors on a Meraki MX.** An MX now has the Neighbors tab, listing what its LAN ports hear over LLDP and CDP — so a switch from another vendor behind an MX, which no Meraki switch sees, now shows up, and one that is not monitored can be added from there or from Discovery ▸ Unregistered devices. The inventory sync reads each MX one at a time, aiming at once per neighbor interval (Settings ▸ Neighbors, hourly by default); how long a round takes in a large organization is in the MR entry above. The internet (WAN) ports' peers are not listed. An MX has no Interfaces tab, so its local port (`Port 3`) is shown without a link.
- **Discovery ▸ Unregistered devices and Node ▸ Neighbors: "Monitor" now asks where the device goes, as a range scan does.** Both screens have a folder picker and "File by IP range" (on by default): a device goes into the folder whose IP range holds its address, else into the folder picked — no folder, at the top of the tree, unless you pick one. Before, a device added from either screen always landed at the top of the tree. A line over "Monitor" says where it will go, with a warning mark when no folder's range holds the address. While no folder has an IP range at all, "File by IP range" is not shown, as in a range scan. A user limited to some folders can now add a device from either screen, into a folder they can see; one that would land at the top of the tree is still refused. API: `POST /api/v1/discovered-endpoints/{id}/import` takes the optional `group_id` and `file_by_prefix` of `POST /api/v1/discovery/import`, and answers `filed` when `file_by_prefix` was set; a request with neither behaves as before.

### Improvements

- **Node ▸ Neighbors: a change in how Yagra writes neighbors no longer reads as a cabling change.** When an upgrade changes how a port name or an id is written, the first read after it still adds one entry to the device's neighbor history — so a real change read at the same moment is not lost — but the entry says "Recorded differently after an upgrade — not a cabling change", its rows are folded away, and how long the neighbors have been stable is not reset. A remote-site poller upgraded later marks the entry at its own first read after its upgrade. The API's neighbor history and the MCP `get_neighbors` tool carry this as `format_changed` on each change, and each neighbor set carries the collector's `format`.
- **Node ▸ Neighbors and Interfaces on a Meraki device now read like any other device's.** A local port reads `Port 5`, as the Dashboard shows it, instead of `5` on a switch or `port5` on an MX; the Interfaces tab of a Meraki switch names its ports the same way. A Meraki peer's CDP row shows the peer's name (from its LLDP row on the same port) instead of its MAC, and its LLDP row shows the capabilities its CDP row gives. An LLDP row with neither falls back to what the organization lists the device as — switch, access point or router — marked as such when you hover it. The first read after the upgrade adds one entry to each Meraki device's neighbor history, marked as recorded differently after an upgrade rather than as a cabling change; nothing alerts.
- **Node ▸ Neighbors: a "Not monitored" neighbor with no "Set up monitoring" button now says why, where the button would be.** One of: it is not on the unregistered-device list yet (the list is refreshed every 5 minutes); it announces itself as an end station, such as a phone; its address, such as a loopback, does not identify a device; it was found by a node outside your folders; or it is an access point managed by a controller outside your folders. Shown only to users who could set up monitoring. The API's neighbor peers carry the reason as the new `setup_blocked`.
- **Node ▸ Neighbors on a Meraki switch: a Meraki peer's CDP row no longer shows a lone "1" under the model, and gets a maker name.** The Dashboard reports a Meraki peer's CDP version as `1`, which is now left out; a real version (an IOS banner, a phone's firmware) is still shown. It names a Meraki peer by its MAC as twelve bare hex digits, which is now read as a MAC, written `aa:bb:cc:dd:ee:ff` like the peer's LLDP row, and looked up for its maker. This is part of the same one-time, marked entry.
- **Node ▸ Neighbors: a Meraki access point or appliance heard with no management address now says whether it is monitored.** The Dashboard sends no management address for an MR or an MX, so those rows had no badge. They are now matched on the MAC the Meraki organization's device list gives each device: the badge says Monitored and links to the node, or Not monitored with the button that goes to the organization. Only MACs from a Meraki device list are matched this way; every other row is still matched on its management address alone. The API's neighbors response carries this as the new `chassis_peers` list, and the inventory sync fills in the MACs on its first run after the upgrade.

### Bug Fixes

- **Discovery ▸ Unregistered devices: a row seen by many devices could be hidden from a folder-scoped user who should see it.** The row is shown to whoever can see its lowest-id observer, and that observer was picked after the evidence list was cut to eight lines. With eight ARP sightings from other nodes, the observer that saw it over BGP or LLDP was cut first. The observer is now picked from all the evidence, and it keeps its own line in the list. Existing rows correct themselves at the next sweep (within five minutes). The same rule can also take a row away: a folder-scoped user whose folder held only one of the higher-id observers stops seeing it.
- **Discovery ▸ Unregistered devices: a future source of evidence can no longer make a core relabel rows as ARP.** A core that met one source it did not know threw away all of the row's evidence and showed "ARP" instead. From this version on, a core drops only the entry it cannot read. This protects later upgrades that add a source. It cannot protect an upgrade from an earlier version, whose core still reads the list whole, but this version adds no source.
- **Node ▸ Neighbors on a phone: "Set up monitoring" opened with no profiles and no credentials to try.** The card opened its panel, from that button or from "Show details", without loading either list, so Detect had nothing to try. Drawing the panel now loads them, whichever way it was opened, as opening a table row already did.
- **Syslog and trap senders no node claims no longer cost a database write per batch.** A known sender's last-heard time is now updated at most once a minute, or at once when it names a different host.

## v0.3.33 — Discovery lists the unregistered devices your network already sees (LLDP/CDP neighbors, OSPF/BGP peers, syslog/trap senders) and detects their profile and credential, the Neighbors tab shows each neighbor's address, model / OS and maker and adds an unmonitored one in place, Meraki switches get the Neighbors tab, open screens follow other people's changes

### New Features

- **Discovery finds devices without a range to scan.** Nodes ▸ Discovery now has two tabs. **Scan a range** is the sweep form as before. **Unregistered devices (N)** lists what the devices you already monitor have seen but Yagra does not monitor: hosts in a router's ARP / IPv6 neighbor cache (as before, when that walk is on), LLDP and CDP neighbors that advertise a management address, OSPF neighbors and BGP peers, and senders of syslog or SNMP traps that no node claimed. The LLDP / CDP, routing and syslog sources need nothing switched on. Each row says where it was seen (one chip per source, then the observer and its port) and carries the name a neighbor or a syslog header gave it, which **Monitor** uses as the node name. The list is read 100 rows at a time: **Load 100 more** reads the next page, and while pages remain the screen says how many are loaded and that the filters search only those. Neighbors whose capabilities are only "phone" or "station" are left out, so the phones behind an access switch do not fill the list. `GET /api/v1/discovered-endpoints` gains `name` and `evidence` (`[{source, via_node, via_ifindex, port, detail}]`) on each row and `summary.unmonitored_total`. A row only a syslog or trap sender vouches for has no observing node, so it is listed only to an account whose scope is unrestricted. Behind NAT a sender's address is the translator's — it is shown as evidence, never imported on its own. A row that only a syslog or trap sender vouches for has no **Detect** or **Monitor**: a sender's address can be forged, and detecting it would send your credentials to whoever forged it, so both endpoints answer `409 sender_only` for it — add such a device with **Add node**. When the list is full, rows a monitored device saw are kept ahead of sender-only ones, so a flood of forged senders cannot push a real device off it. A folder-scoped account sees a row only when its first observer is in one of its folders, and then only the evidence that nodes in its folders reported.
- **Unregistered devices can detect their own profile and credential.** Each row on Nodes ▸ Discovery ▸ Unregistered devices has a **Detect** button. It tries your SNMP credentials on that one device, in the order chosen in a **Credentials to try** field above the table — the same list **Scan a range** uses, so a change on either tab is a change on both, picks a profile from what the device answers. The profile and credential dropdowns appear only once it has answered: filled in and marked when something answered, empty to pick by hand (with **Try again**) when nothing did, with a line saying which credential answered and what the device is. Nothing is imported until you press **Monitor**, which now also records the maker and model the device reported. New endpoint `POST /api/v1/discovered-endpoints/{id}/probe` (`ManageConfig`, HA leader) returns a scan id to read with `GET /api/v1/discovery/scan/{id}`; the import endpoint accepts optional `vendor` and `model`. Both endpoints now answer 404 for a row outside a group-scoped caller's scope, as the list already hid it. The import files into no folder, so it answers `403 out_of_scope` to an account limited to certain folders, which cannot see the root.
- **Open screens follow other people's changes.** When anyone moves a node, edits or reorders a folder, opens a maintenance window, adds a mute, or an integration sync changes the inventory, every open Nodes tree updates within a couple of seconds, with no reload and no "Loading…" flash. The Maintenance and Mutes screens, the two maps and the node detail's settings re-read the same way. A new stream, `GET /api/v1/stream/config`, sends `{"revision": N}` on connect and whenever the configuration changes (at most once a second); a client re-reads when the number differs from the last one it saw. An account restricted to certain folders is refused it with `403 scope_unsupported`, because it would learn that something changed outside its folders; its screens behave as before. Changes made through `/mcp` (such as `open_maintenance`) are not announced yet.
- **The node detail's Neighbors tab shows each neighbor's address, model / OS and maker.** Two new columns. **Address** is the neighbor's management address, and a badge beside the neighbor's name says what that address is to this deployment: Monitored, Monitored (hidden) for a node in a folder you cannot see, Several nodes, or Not monitored; a **Monitoring** column filters by it. **Model / OS** is the CDP platform with the OS version under it, or the LLDP system description. The neighbor's name links to its node when exactly one node you can see owns that address. When an LLDP chassis ID is a MAC address, the maker the IEEE registered it to appears under it — the maker of the network interface, which may not be who made the device. Click a row to see everything the neighbor sent, unabridged. Addresses are matched the way the network map matches them — a node's own address or any address on its interfaces — never by name or chassis ID. `GET /api/v1/nodes/{id}/neighbors` gains `peers` and `mac_vendors`, and the MCP `get_neighbors` tool returns them too; a node in a folder the caller cannot see is never named or identified.
- **CDP neighbors now report their OS version too.** Pollers walk `cdpCacheVersion` and store it in `remote_sys_desc`, the field LLDP's system description already uses. ⚠️ So the first collection after upgrading adds one entry to the Neighbors change history of every node that has CDP neighbors — the record gained a field; nothing was recabled. It happens once, and not at all for LLDP-only nodes.
- **Meraki switches get the Neighbors tab.** The node detail of a Meraki switch (MS) now lists what each port hears over LLDP and CDP, read from the Meraki Dashboard (`switch/ports/topology/discovery/byDevice`) with the switch ports — as often as Settings ▸ System settings says neighbors are collected (hourly by default), and never while neighbor discovery is off. The rows feed the change history, the network map, Discovery ▸ Unregistered devices and the MCP `get_neighbors` tool the way a walked device's do. The Dashboard keeps a neighbor listed for up to a day after it is unplugged, so a removed cable can take that long to go. LLDP capabilities are left blank: the Dashboard reports roles (S-VLAN component, two-port MAC relay) that do not match what the peers advertise. Access points and MX appliances do not get the tab yet.
- **Add an unmonitored neighbor from the Neighbors tab.** On the node detail's Neighbors tab, a neighbor that is not monitored has a **Set up monitoring** button in the Monitoring column at the end of its row. It opens the row with the same **Detect** → **Monitor** steps as Discovery ▸ Unregistered devices, with its own **Credentials to try** field (it starts from what Scan a range last used; a change there lasts while the page is open). A device something else already manages is sent there instead: an access point a wireless controller you can see reports gets **Add as <controller>'s AP**, which imports it the way the controller's AP list does, and a device a Meraki organization lists links to that organization's page. A neighbor that says it is an access point but that nothing manages can be detected, and **Monitor** appears only once it answers SNMP — an access point a controller manages usually does not, and adding it by hand would leave a second node for it once the controller is added. `GET /api/v1/nodes/{id}/neighbors` gains `discovery_id` and `managed_by` on each peer, and the MCP `get_neighbors` tool returns them too.

### Improvements

- **Clearing a filter no longer loses the node you picked from it.** Narrow the inventory tree, pick a node, then clear the filter: the tree now opens the folders above that node, loads its folder, and scrolls it into the middle of the pane, still selected. Before, the right pane kept showing the node while the tree had no row for it — its folder was closed or not yet loaded, and nothing scrolled — which looked like the selection had been dropped. This happens once, when the last filter goes (search term, state / kind / pool, Pinned only, Folders with nodes only); clearing one of two filters moves nothing. The folders it opens stay open.

### Bug Fixes

- **The alert bell is live on every screen, and a resolved alert no longer stays on screen until a reload.** The WebUI subscribed to the alert stream only on Active alerts and the three dashboards, so elsewhere the bell read zero or kept the count from the last dashboard visited. The subscription now lives in the app shell. The active-alert list is also re-read whenever the stream reconnects or the server says frames were dropped, and that read replaces the list rather than adding to it — an alert resolved while the connection was down used to stay listed. The Troubleshoot runs list and Saved reports re-read on reconnect the same way.
- **A live stream that answers `403` is no longer asked again every three seconds.** A folder-scoped account on Saved reports kept retrying the report-run stream for as long as the page was open.

### Security

- **A folder-scoped account can no longer create a node where it cannot see it.** `POST /api/v1/discovery/import` put a row with no folder — none chosen, and no folder's IP range claiming it — at the root of the inventory tree, which an account limited to certain folders cannot see. Such an import is now refused whole with `403 out_of_scope` before anything is written; choose a folder.

## v0.3.32 — Deleting a folder deletes everything beneath it, the whole inventory or one folder can be sorted by IP range, the inventory tree's filters sit behind one button, Discovery sweeps a /20 in one scan, NetBox Sync now and AI root-cause explanations finish after the tab closes, 22 Meraki integration fixes

### Breaking changes

- **Deleting a folder now deletes everything beneath it.** `DELETE /api/v1/node-groups/{id}` removes the folder, every folder under it at any depth, and every node filed in any of them, in one transaction. It used to move the folder's direct sub-folders and nodes up to its parent and delete no node. There is no undo: the nodes' settings, thresholds and bindings go with them (their metric history and alert history stay). A node elsewhere that named one of the deleted nodes as its dependency parent keeps its row and loses that parent. Integration folders are no exception — the devices under a Meraki organization's folder stay deleted until imported again by hand, and a NetBox folder comes back empty on the next sync. The route now also honours a group-scoped token: a folder outside the caller's folders answers `404` and nothing is deleted (it used to be reachable by any role holding Manage monitoring). In the WebUI the confirmation counts the folders and nodes that will go and, when there is anything beneath the folder, keeps **Delete** disabled until the folder's name is typed. Removing a Meraki organization now also removes any folder an operator made inside its network folders, and anything filed there — such a folder used to fall to the top of the tree.
- **`POST /api/v1/netbox/servers/{id}/sync` ("Sync now") now answers `202` and runs in the background.** It used to run the sync inside the request and answer `200` with what it mirrored, so a tab closed or reloaded mid-sync stopped it half done — some folders written, removed prefixes never swept, and neither success nor failure recorded. It now records the request and answers at once with `{ requested_at, started_at }`; the leader runs it, usually within five seconds, and records how it ended on the server as before (`last_sync_at` / `last_sync_ok` / `last_sync_error`). A second press while one is waiting or running is the same request. A paused server is refused with `409 netbox_server_paused` — nothing would run the request — and the `502 netbox_upstream` answer is gone. The server listing gains `sync` (the request and the run in flight), `last_sync_sites` and `last_sync_sites_without_site_id`; the per-run prefix counts the old answer carried are no longer returned.
- **`POST /api/v1/meraki/import` reads only each device's `serial`.** Its name, model, network and address now come from what the organization's last sync recorded, never from the request — a page opened before Meraki renamed a device used to create the node under the old name, and that node never followed a rename again. The other fields are still accepted and ignored. A serial the organization's inventory does not hold is refused with `400 unknown_serial`. An MX whose network's LAN side has not been read yet is no longer imported by hand either (automatic import already waited): it is counted in the answer's new `waiting_lan`, and the device list says `lan_pending` for it. The answer also gains `bound_elsewhere`, the devices skipped because another organization already monitors them. The networks to watch are now stored after the import succeeds, not before.
- **Adding a Meraki organization the API key cannot see is refused** with `400 unknown_org`. It used to be stored under its own id as a name, and every sync of it then failed.
- **`GET` and `PUT /api/v1/meraki/orgs/{id}/networks` answer `404` for an unknown organization**, like every other route under it (they answered `200 []` and `204`), and `PUT` refuses an empty `network_ids` with `400 invalid_request`.
- **A configuration bundle no longer carries the nodes a Meraki organization or a wireless controller owns.** Their binding does not travel, so on the target they became ordinary devices and were pinged and SNMP-polled at their LAN address (`0.0.0.0` for a mesh repeater). Add the same organization on the target and its sync recreates them under the same ids; anything that pointed at them is dropped by the import with its usual note.

### New Features

- **`POST /api/v1/nodes/move-by-prefix` applies an IP-range move in one request.** It takes every destination the preview proposed, `{ moves: [{ group_id, node_ids }] }`, and writes them in one transaction: either every folder is filled or nothing moves. At most 1,000 nodes in total; a node named for two folders is refused with `400 duplicate_node`.
- **A Meraki access point that is a mesh repeater is badged "Repeater".** An MR with no wired uplink reaches the network over Wi-Fi through another AP, and the Dashboard reports no LAN IP for it — which is why it has no address and no IP range files it. It now wears `Repeater` after its Meraki and Wi-Fi badges in the inventory tree, the folder view, the node header and the move dialog, with the reason on hover. It is read from the device listing the sync already makes, so an AP later cabled in loses the badge at the next sync. The node list and detail (`GET /api/v1/nodes`, `GET /api/v1/nodes/{id}`) and the MCP `list_nodes` / `get_node_status` tools carry `meraki_repeater: true` on such a node.
- **Sort the whole inventory, or one folder, by IP range.** The inventory header has a new ⋯ menu with "Sort every node by IP range…", and a folder's right-click menu has "Sort this folder by IP range…". Both open the same preview as "Move by IP range…", but the server collects the nodes, so folders that were never opened count too. One press moves at most 1,000 nodes; when more match, the dialog offers "Continue" for the rest. Behind it is `POST /api/v1/nodes/move-preview/subtree` (`{ group_id }`, or `null` for everything), which returns the first 1,000 proposals, the true totals, and each named node's name and address.

### Improvements

- **The inventory tree's filters are behind one button.** The row of Filter, Pinned only, With nodes and Needs attention under the inventory header is gone, and so is the State / Kind / Pool row Filter opened. A funnel beside the search box opens all of them in one panel: Pinned only, Needs attention and Hide empty folders (the switch formerly called "With nodes") at the top, then State, Kind and Pool as check boxes. The funnel shows how many are in force, and each one is listed as a chip under the header with a ✕ to remove it, beside "Clear all filters". Nothing about how they are kept changed — Pinned only and Hide empty folders still follow the account, the rest is still in the URL, and the header's "N need attention" still presses Needs attention in one click.
- **Discovery sweeps up to a /20 (4,096 addresses) in one go**, where the limit was 1,024 (a /22). A site folder's /20 can now be ticked and swept as one scan, and the address field accepts one too. Behind the screen core sends a sweep that wide to the poller as up to four jobs of at most 1,024 addresses each and shows them as one scan — progress, found devices and "Stop" all cover the whole range — so a busy /20 cannot outgrow a single bus message and leave the scan stuck at "running". The import and its preview accept up to 4,096 devices to match. A sweep still found running after four hours (was two) is dropped from the list.
- **NetBox "Sync now" survives leaving the page.** The row says "Sync requested" and then "Syncing…", refreshes itself every five seconds while it does, and keeps the Site ID outcome of the last successful sync on the row, where it used to vanish with the page. The button is not shown for a paused server.
- **Moving nodes by IP range is all or nothing.** "Move by IP range…" used to send one request per destination folder, so closing the tab mid-way left some folders moved and the rest not, with no summary. It is one request now.
- **An IP-range move no longer pulls a node out of the folder it was filed in.** A node already in the folder its range names, or in any folder beneath it, is now left where it is and counted as "already in the right folder" — it used to be proposed for a move back up into the folder carrying the range, undoing a hand-made placement in a subfolder. `POST /api/v1/nodes/move-preview` returns those ids in a new `in_place` list and no longer lists them under `matched`, `ambiguous` or `unmatched`.
- **An AI root-cause explanation finishes even if its dialog is closed.** The explanation used to run inside the request, so closing the dialog's tab mid-way paid for the model's answer and stored nothing. It now runs on its own and is stored either way; reopening the dialog for the same alert within fifteen minutes shows it at no cost, or waits for it if it is still being written, instead of starting another. "Regenerate" still always makes a new one. A request refused because two explanations are already running no longer uses up one of the ten allowed per minute.
- **Turning "Accept remote pollers" on or off, and starting an upgrade, can no longer leave the fleet paused by accident.** Both open a fleet-wide maintenance window and then hand the change to the updater. A tab closed at the wrong moment could leave the window with no change behind it, pausing every alert for fifteen minutes; and if the hand-off failed, the window stayed open behind the error. The hand-off now finishes whoever is waiting, and a failed one closes its window at once.
- **A sidebar item returns to where you left it on that screen.** Search All nodes, open Discovery, click All nodes again: the search term, the filters and the selected row are back. The sidebar used to link every item to its bare address, and the per-section memory the top-bar tabs read could not help — All nodes and Discovery share a section, so visiting Discovery overwrote it. Each menu item now keeps its own last address for the browser session (the mobile menu too); **Clear all filters** is how you start over.
- **A node with no address says "No IP" instead of showing `0.0.0.0`.** A Meraki device the Dashboard reports no LAN IP for, and a DNS monitor using the system resolver, are stored at `0.0.0.0` because the address cannot be empty; every screen that printed it — the tree, the node header and overview, the folder view, the pickers, global search, duplicate nodes, the move dialog — now says "No IP" ("No IP (mesh repeater)" for a repeater). The MCP tools return `address: null` for such a node, and the AI root-cause prompt describes it as having no address. The REST API still returns `"0.0.0.0"`; its field description now says what that means.

### Bug Fixes

- **A NetBox sync no longer takes over an IP range typed by hand.** When NetBox listed the same range on a site as one an operator had entered on that site's folder, the sync made the row its own: the description was replaced, and when NetBox later stopped listing the range the operator's entry was deleted with it. A hand-typed range now stays exactly as typed. Ranges already taken over before this release cannot be told apart and stay NetBox's.
- **A NetBox server whose sync fails is retried after a growing wait, not every 30 seconds.** A failed sync used to be retried on every 30-second check whatever the sync interval — a revoked token meant 2,880 refused logins a day against NetBox, and every other server waited behind each timeout. It now waits 1 minute, then 2, 4 and so on, never longer than the server's interval. "Sync now" still runs at once.
- **A NetBox served under a path (`BASE_PATH`, e.g. `https://example.com/netbox`) now works.** The path of the base URL used to be dropped, so every request went to `/api/…` at the host's root and failed. The path is now kept; a pasted page address such as `…/netbox/dcim/sites/` is still cut back to `…/netbox`.
- **Pausing a NetBox server drops a waiting "Sync now".** The request was never run and never cleared, so the row said "Sync requested" and the page kept refreshing itself for as long as it was open.
- **A NetBox token is always sent without surrounding whitespace.** A token rotated through `/api/v1/credentials` with a trailing newline was sent as typed, and every sync failed with "NetBox refused the API token".
- **A folder a NetBox sync creates or moves is visible to a folder-scoped account at once.** The sync wrote folders without telling the rest of core that the tree had changed, so a site NetBox added stayed out of a scoped account's view — and out of the alert configuration — until some unrelated change was saved. A sync of an unchanged NetBox now writes no folder at all.
- **Resuming a paused Meraki organization no longer raises its "API not answering" alert at once.** The failures counted before the pause were kept, and the first check after the resume raised the alert again before a single collect had been sent. A pause, or switching Meraki polling off, now forgets them.
- **A Meraki organization's "API not answering" alert closes when nothing is asked of it any more.** An organization whose networks were all un-watched, or whose devices were all deleted, kept the alert open for good, and its row went on showing a failing collect for a tier that was switched off or had no device left.
- **A Meraki collect that keeps failing in part is counted as such.** When one read of a tier failed every time while the others answered — the Auto VPN read of the uplink tier, say — the organization's page showed "failing once, since the latest collect" for as long as it went on. The poller now sends its report first, so each failure adds to the count.
- **A Meraki collect that cannot be sent is counted as failing.** A collect larger than the message bus accepts (an organization of roughly 13,000 imported devices) failed to publish on every tick with nothing but a log line, and every node kept its last state. It now counts towards the organization's alert.
- **A Meraki sync now uses the organization's settings as they are when it imports**, not as they were when it started. A whole-organization read runs for minutes; switching automatic import off, lowering the cap or turning off filing by range while it ran was ignored.
- **Pausing a Meraki organization, deleting it, or switching Meraki polling off stops a sync already running for it**, within fifteen seconds. A whole-organization read used to go on asking the Dashboard for up to half an hour. A "Sync now" waiting when an organization is paused still runs on resume.
- **"Reading…" no longer stays on a Meraki organization after a sync that failed to clear it**, which also hid "Sync now" until core restarted. Every sync now clears it.
- **One MX network whose LAN read always fails no longer turns every Meraki sync into a whole-organization read.** It is still asked again on each sync.
- **The Meraki topology map is re-derived after a sync moves a node's address** even when a later step of that sync fails.
- **A Meraki collect no longer waits out a rate limit past its time budget.** Availability, uplink and traffic had no budget at all, and a long `Retry-After` could hold any collect past core's five-minute lease, which then sent a second collect beside it. Every collect now stops at four minutes, and a wait that would pass that is not waited.
- **An MX uplink measured against two destinations reports one loss and one latency** — the worst of the two — instead of two conflicting samples of the same series.
- **A Meraki availability row with no status no longer marks the device down.** It gives no reading.
- **An MX network whose single-LAN answer carries no `applianceIp` is read again** rather than remembered for a day as having no LAN side.
- **Emptying a Meraki interval or rate box no longer sends 0.** The dialog shows the accepted range under the box and holds **Save** until every box is in range.
- **The `invalid_subject` error names the `meraki_org:<uuid>` form** the alert subject parser has accepted since the organization alert shipped.

### Security

- **Changing a NetBox server's address to another host requires its API token again.** An edit that changed only the base URL kept the stored token and sent it to the new host on the next sync, so anyone able to edit the server could collect a token they cannot read. `PUT /api/v1/netbox/servers/{id}` now refuses such an edit with `400 token_required_for_new_address` unless `token` is sent; a new path on the same host needs no token. The edit form asks for the token as soon as the host changes.


## v0.3.31 — A folder lists the subnets its devices carry that its IP prefixes do not cover, the inventory tree draws its branches, a new Meraki organization is read whole before anything is imported, Sync now re-reads an organization in the background, a page of the node list no longer reads unknown for nodes that are up

### Breaking changes

- **`POST /api/v1/meraki/orgs/{id}/sync` ("Sync now") now answers `202` and runs in the background.** It used to run the sync inside the request and answer `200` with a report of what it found. It now re-reads the whole organization, which takes minutes, so it records the request and answers at once with the organization's `full_sync` (when it was asked for, and — once it has begun — how many networks it reads and how many it has read). How it ended is the organization's `last_sync_at`, `last_sync_ok` and `last_sync_error`, as for any sync. It no longer answers `409 meraki_sync_busy` (a request waits for the organization's collect lane instead), nor `meraki_sync_failed` with 409, 500 or 502 (the reason is on the organization). `409 meraki_polling_paused` and `409 meraki_org_paused` are unchanged. Pressing it again while the requested read is waiting or running is the same request; pressed while a read nobody asked for is running (an organization's first), it runs once that read has ended. A standby core now accepts it too.

### New Features

- **A folder now lists the subnets its devices carry that its IP prefixes do not cover.** Open a folder in Nodes: below its IP prefixes, "Subnets missing from the IP prefixes" compares every address the devices in that folder and its subfolders report with those folders' IP prefixes, and says for each subnet why it is listed: in no prefix at all, only partly covered, in another folder's prefix (a prefix attached to the wrong folder, or one private range reused at two sites), or only in a parent folder's prefix. It also says how many of the folder's devices it could read addresses from, since a device without an SNMP address walk contributes nothing. A folder holding more than 2,000 devices is not compared; open a folder further down. The same answer is `GET /api/v1/node-groups/{id}/prefix-gaps` and the MCP tool `get_prefix_gaps`; a group-scoped caller is told that another folder holds a subnet, but not which folder or prefix.

### Improvements

- **The inventory tree draws its branches.** Every row now has lines back to its parent folder: a `├` while more rows follow in the same folder and a `└` on the last one, so where a folder ends shows without lining up indentation. The row open in the detail pane lights its branch up to the top folder. Nodes picked with Ctrl or Shift light theirs more faintly, and branches from different folders join where they share a parent. Each folder with picked nodes inside says how many ("3 selected"), including when it is closed. Scrolling into a long folder keeps up to three of its parent folders pinned at the top of the tree; click one to go back to it. The pinned folders hide while you drag.
- **A newly added Meraki organization is read whole before anything is imported.** Its first sync reads the VLANs of every MX network in one go — about three minutes for 350 networks at the default rate, instead of about thirty spread over six syncs — and then files and imports every device at once. While the organization has no nodes yet, the read uses the organization's whole request budget, since nothing else is being collected for it.
- **"Sync now" re-reads the whole organization**: the inventory, every MX network's VLANs (not only the ones due), and the warm-spare roles, then imports what the organization imports. It runs in the organization's slow collect lane only, so availability keeps being collected; the switch-port and SSID reads wait until it ends (about six minutes for 350 networks at the default rate — raise the organization's request rate to shorten it). A Meraki page now says "Waiting for the first read", "Read requested" or "Reading the organization: 120 / 350 networks", and refreshes itself every five seconds while it does.
- **Meraki organizations sync side by side.** They used to sync one after another, so one organization's long read would have held every other organization's sync.
- **A newly added Meraki organization may import up to 10,000 devices by default, instead of 1,000.** An organization of a few thousand devices used to stop at 1,000 on its first sync until someone raised the cap. Organizations already added keep the cap they have. The cap only limits which devices become nodes: every device is still read, and each one's address and folder are decided with the whole organization in view, so devices the cap holds back are filed the same way when they go in later.
- **A newly added Meraki organization collects its MX uplinks' traffic every five minutes by default, instead of every thirty.** The WAN traffic chart used to move in half-hour steps until someone shortened the organization's traffic interval. The read is one request for the whole organization, so the shorter interval costs the Dashboard almost nothing. Organizations already added keep the interval they have — set it to 300 seconds on the organization's page to get the same.

### Bug Fixes

- **A page of the node list no longer reads `unknown` for nodes that are up.** Until the alert engine has observed a node — after every core restart, and for as long as a Meraki organization is paused — its state comes from whether a liveness reading arrived recently, and a page asked about all such nodes in one VictoriaMetrics query. A page of 500 holding more than about 430 of them made that query longer than VictoriaMetrics accepts; the refusal was read as "nothing is fresh", so the whole page read `unknown` while each node's own page said `ok`. The question is now split into queries VictoriaMetrics accepts (at most three for a page of 500), and a refused query is logged as a warning instead of passing silently. The topology graph, which asks the same question, is fixed too.

- **A Meraki MX is no longer filed into another site's folder by a VLAN address two sites share.** An MX takes its address from its own VLANs, skipping any address another network of the organization also holds. That was decided over the networks read so far, and the VLANs used to be read about sixty networks per sync, so an MX whose network was read before the other site sharing its address could take the shared address — and, when a folder's IP range held it, be filed into that folder for good. Every network never read is now read in one sync, and a sync whose reads were cut short (by its time limit, by rate limiting or by a refused key) imports no MX at all; switches and access points are unaffected. A network whose own read fails holds back only its own MX. MX already filed are not moved: use **Move by IP range…** on the Nodes page.

## v0.3.30 — Meraki MS switch ports and MR access points are monitored like SNMP switch ports and a controller's access points, Meraki MX WAN uplinks, Auto VPN and warm-spare pairs are watched, an MX is filed by its LAN address rather than its WAN, a Meraki organization's slow reads no longer hold up its availability collects, a port alert no longer closes because its readings stopped

### Breaking changes

- **`meraki_uplink_status` stores a failed uplink as −1 (it was 0).** 0 now means not connected or connecting — on a real organization almost always a port with no line behind it — and a failed uplink was indistinguishable from one. Active is still 2 and ready 1. A rule an operator wrote as `below 0.5` still fires on both, exactly as before; history recorded before this change holds 0 for both.

### New Features

- **Meraki MR access points: clients, SSIDs broadcast and radio readings, under the names a controller's access points use** (ADR-168). A new collect tier, `wireless`, reads every access point of an organization from the Dashboard — its clients online (`wireless/clients/overview/byDevice`) and each radio's channel utilization over the last five minutes (`wireless/devices/channelUtilization/byDevice`) — and, every twenty minutes, the SSIDs it broadcasts and each radio's channel and transmit power (`wireless/ssids/statuses/byDevice`). They are published as `wlan_ap_client_count`, `wlan_radio_channel_util_pct`, `wlan_radio_channel` and `wlan_radio_tx_power_dbm` — the names a Cisco or Huawei controller's access points use, so the three vendors compare side by side — plus two new ones, `wlan_ap_ssid_count` and `wlan_radio_non_wifi_util_pct` (the part of the utilization that is not Wi-Fi). An MR stays a Meraki node — its liveness is still `meraki_device_up` and it is not in the wireless AP list — and now wears the access point's badge — a Wi-Fi mark, black on white — beside **Meraki** in the inventory tree, a folder's member list, the node header and the move dialog; `NodeSummary` (`GET /api/v1/nodes`, the folder lists) and MCP `list_nodes` carry a new optional `meraki_product_type` for it. Its radios are rows on an Interfaces tab (2.4 GHz, 5 GHz), and the Overview's Meraki card shows connected clients, SSIDs broadcast and each band's utilization with its non-Wi-Fi share. The tier starts on for **every organization, existing ones included** (migration 0131 adds `wireless_secs`, 300–600 s, default 300, and appends `wireless` to each organization's `enabled_tiers`); `PUT /api/v1/meraki/orgs/{id}/cadence` takes an optional `wireless_secs` and leaves the stored interval alone when it is left out, and `MerakiOrgView` carries it. It is sent only to a poller pool whose every live poller advertises `meraki-wireless` — **upgrade the Meraki pool's pollers** to start collecting. ⚠️ Nothing the Dashboard answers says whether a radio is on, so an MR's radios have no up/down state; and because the Dashboard keeps answering a stopped access point's last SSID configuration as broadcasting, an access point whose radios are not being measured gets no SSID count, channel or power at all rather than stale ones. The SSID read is slow (78 s for 1,710 access points on a real organization) and is made once every twenty minutes in the organization's slow collect lane, so its availability collect does not wait for it (see below); the other reads take a few seconds. ⚠️ Rolling core back a version leaves `wireless` in each organization's tiers, and that core's cadence dialog then fails to save with `400 invalid_tier`; nothing stops collecting. Confirmed against a recorded Dashboard in the lab; not yet against a live organization.
- **Meraki MS switch ports: status, speed and traffic, on the same screens as an SNMP switch's** (ADR-167). A new collect tier, `switch_ports`, reads every switch port of an organization from the Dashboard (`switch/ports/statuses/bySwitch` and one five-minute bucket of `switch/ports/usage/history/byDevice/byInterval`) and publishes it under the names an SNMP switch uses — `if_oper_status`, `if_admin_status`, `if_high_speed` — plus two new per-port gauges, `meraki_port_in_bps` and `meraki_port_out_bps`. A Meraki switch now has an Interfaces tab with each port's state, speed, duplex and traffic and the port charts; its ports rank beside SNMP ports in the busiest-interfaces widget, the interface top-N and deltas, the fleet throughput chart and utilization alerts; and MCP `get_interface_series` / `top_interfaces` read them too. The ports' names in the Dashboard become their aliases, read once an hour. The tier starts on for **every organization, existing ones included** (migration 0130 adds `switch_ports_secs`, 300–600 s, default 300, and appends `switch_ports` to each organization's `enabled_tiers`); `PUT /api/v1/meraki/orgs/{id}/cadence` takes an optional `switch_ports_secs` and leaves the stored interval alone when it is left out, and `MerakiOrgView` carries it. ⚠️ Traffic is a five-minute average read once the Dashboard has filled the bucket, so it is drawn **12–17 minutes behind** the port; a switch that is down or dormant reports no port state at all (every port reads Disconnected there), so it raises its own node-down alert and no port-down per port; error and discard counts are not collected, and the dock hides their chart for a Meraki port. The tier is sent only to a poller pool whose every live poller advertises `meraki-switch-ports`, so an organization is not held up by an older poller — **upgrade the Meraki pool's pollers** to start collecting. It adds two organization-wide reads every five minutes and a third once an hour; measured on a real organization of 854 switches, about 100 s of requests (190 s in the hour the names are read), made in the organization's slow collect lane so that its availability collect does not wait for it (see below). ⚠️ Rolling core back a version leaves `switch_ports` in each organization's tiers, and that core's cadence dialog then fails to save with `400 invalid_tier` until it is upgraded again; nothing stops collecting. Confirmed against a recorded Dashboard in the lab; not yet against a live organization.
- **Meraki MX warm-spare pairs: which MX is primary, and whether a site is running on its spare.** The five-minute inventory sync now also reads each MX's warm-spare role (`appliance/uplink/statuses`) and keeps it with the device (migration 0129 adds one column). An MX's node card shows its pair — its own role, the other MX (linked to its node), and what the pair is doing: normal, running on spare, spare down, both down, or unknown. That state is worked out from the two devices' own availability, because the role the Dashboard reports is the configured one and does not change when the spare takes over. The organization's device list shows the role under the model; the API carries it as `ha_role` on `GET /api/v1/meraki/orgs/{id}/devices` and as `meraki_pair` on `GET /api/v1/nodes/{node_id}`, and MCP's `get_node_status` includes it. A partner in a folder the caller cannot see is not named, and the state then reads unknown. No new alert: a primary that stops raises its own availability alert, as before. A failed role read never fails the sync.
- **Meraki MX Auto VPN reachability, with one alert that escalates.** The uplink collect now also reads `appliance/vpn/statuses`, and each MX gets `meraki_vpn_hubs_reachable`, `meraki_vpn_hubs_unreachable` and `meraki_vpn_hubs_unreachable_pct` (a hub also gets `meraki_vpn_spokes_unreachable`). A default rule on the built-in "Cisco Meraki MX (API)" profile raises a warning when a site loses one of its hubs and escalates the same alert to critical when it reaches none. A hub that is itself down is not counted against its spokes — it raises its own alert — and an MX that is down reports nothing, so its stale row cannot page. The node's card shows "1 of 2 hubs reachable". ⚠️ A site running on its warm spare has no VPN reading: the Dashboard always reports the VPN under the pair's primary.
- **A failed Meraki MX WAN uplink raises a warning, named after the uplink.** The new `meraki_uplink_failed` (1 per uplink the Dashboard reports failed, 0 otherwise) carries a default rule on the built-in "Cisco Meraki MX (API)" profile — warning after two uplink collects in a row. A port with no line (not connected) does not trip it. Per-uplink readings and alerts now carry the uplink's name (WAN1, WAN2, cellular), so a rule can be narrowed to one uplink with a row pattern, and a Meraki MX node's card shows each uplink's state beside its rates. ⚠️ What an in-use uplink whose cable is pulled reports has not been observed; if the Dashboard calls it not connected, this rule stays quiet for it.
- **Cisco wireless controllers show clients per band and how many access points the platform supports** (ADR-064 increment H). A Cisco controller now publishes `wlan_controller_clients_2g4`, `wlan_controller_clients_5g` and `wlan_controller_clients_6g` — the clients on every radio in each band, added up — beside the totals it already had, and `wlan_controller_ap_capacity`, the most access points the model supports (150 on an AIR-CT3504). The capacity is the platform's ceiling, not the licence count, and has its own name for that reason; AireOS and the Catalyst 9800 keep it in different objects and Yagra reads whichever answers. A radio whose band cannot be told is left out, so the three bands need not add up to the overall client count. Other Huawei controller readings — configured APs, the share of APs working normally, per-SSID AP counts and traffic — have no Cisco equivalent and are not shown.
- **`GET /api/v1/nodes/{node_id}/metrics` and MCP `list_node_metrics` name the metric set each metric comes from** in a new optional `template` field. It is absent for a node's own collection items and for metrics no collection item produces.

### Improvements

- **A Meraki MX's LAN side is re-read a few networks at a time, and never while availability waits** (ADR-164 increment 16). Each network's VLANs are re-read once a day. The first round reads about sixty networks per sync, so a day later those sixty all went stale together, and for about half an hour every day each sync spent its whole minute re-reading them — holding the lane the switch-port collects run in, whose charts can dot when one runs late. A sync now re-reads at most its share of the day's work (the MX networks × the sync interval ÷ 24 hours, rounded up, plus one — 3 per sync for 350 networks every five minutes), so the clump spreads out over the first day and stays spread. Networks never read are still read as fast as before, since their MX waits for that read to be imported. And "Sync now", when it has to take the fast lane because the slow one is busy, reads no LAN side at all: the fast lane is where availability is collected, and a minute of LAN reads there held availability back a minute. Such a sync chooses from the addresses already known; the next periodic sync reads the rest.
- **The fleet throughput chart asks VictoriaMetrics for its total in a form it can add up as it reads** (ADR-167). The total is now `(sum(counters) + sum(Meraki ports)) or sum(counters) or sum(Meraki ports)` instead of `sum(counters or Meraki ports)`. The numbers are the same, and a stretch with no data is still a gap rather than a 0. Summing each half straight over its series is the form VictoriaMetrics aggregates incrementally; the old form built every interface's series first. How much this saves on a large fleet has not been measured.
- **The NetBox folder badge is NetBox blue on white.** A folder the NetBox integration keeps is marked **NetBox** in the inventory tree; that badge now wears NetBox's own blue on white, as the Meraki one wears Meraki's green, instead of Yagra's accent.
- **An access point's badge is a Wi-Fi mark.** The badge that said **AP** after an access point's name — a node imported from its wireless controller, and a Meraki MR beside its **Meraki** badge — is now a black Wi-Fi mark on white, in the inventory tree, a folder's member list, the node header and the move dialog. Hovering it still says "Access point" (or the kind's name), and a screen reader reads the same.
- **A Meraki organization's slow reads no longer hold up its availability collects.** An organization's collects used to run one at a time, so a switch-port collect (about 140 s, 220 s when it also reads the ports' names) or the access points' SSID read (about 80 s) kept availability, uplink and wireless waiting behind it. Measured on a lab deployment with availability every 60 s: 185 collects in six hours instead of 360, gaps of up to 330 s — a device that went down was noticed that much later — and an access point's client count arriving 390 s apart instead of 300, which its chart drew as a dotted line. The collects now run in two lanes per organization: a fast one for availability, uplink, traffic and the wireless clients and utilization, and a slow one for the switch ports, the SSID read and the periodic inventory sync. The SSID read is now a collect of its own that reports no client count or utilization, so it never adds a sample between two wireless collects; it starts only where the next switch-port collect is at least 120 s away, so the port traffic charts are not interrupted either. Measured on the same lab deployment for an hour afterwards: every availability and uplink interval 60 s, every access point client-count and utilization interval 300 s. An organization is still asked by at most two sessions at once, and **its request rate setting stays the organization's total** — each lane paces at half of it (below 0.2 req/s each lane stops at 0.1, so the two together send up to 0.2 req/s whatever the setting). The hourly request count rises to what the intervals always implied, since collects that used to be skipped for lack of a turn now run (1,145 → 1,349 an hour on the lab organization). "Sync now" takes whichever lane is free and is refused (409) only while both are busy. ⚠️ The collect job gained one field (`ssid_only`); a poller from before it runs the SSID read as a whole wireless collect — correct values, plus one extra client-count and utilization sample every twenty minutes, which at a 600 s wireless interval can dot those charts until the poller is upgraded. No migration or screen changes.
- **A Meraki access point's card charts its history.** Under the tiles, two charts over the selected range (the same 1h–7d control an MX card has): connected clients and SSIDs broadcast on one, and each radio's channel utilization with its non-Wi-Fi share on the other — counts and percentages never share an axis. The charts read back what each collect already stored; they ask Meraki nothing. They keep drawing while the access point is offline, because every point carries its own time — unlike the tiles above, which hide a stopped access point's last SSID count and utilization.
- **The Meraki badges are Meraki green.** The badge beside a Meraki node's name (in its header, in a folder's member list and in the inventory tree) and the badge on a folder a Meraki organization keeps are now drawn in Meraki's green with white text, like its logo. Other badges keep Yagra's accent colour.
- **A Meraki node's card no longer draws its values over each other, and charts its WAN traffic.** On a node pane of ordinary width, an uplink's line ("Standby · sent 14.1 kbps / received …") ran over the next tile and the labels broke in two. The card now puts each label above its value and lets the value wrap, lists the WAN uplinks as a table (uplink, state, sent, received — the numbers never wrap, a long name is shortened with its full text on hover), and charts each uplink's traffic over the selected range, sending above zero and receiving below, one colour per uplink. The chart reads back the values each collect already stored; it sends Meraki nothing new.
- **A Meraki collect that fails on one of its reads says which one.** The uplink collect reads three listings; one that failed used to be hidden whenever another answered, and a refused read after the first used to throw away the others' readings too. It now keeps what arrived and names the failed read on the organization's row — for example "Uplink (Auto VPN statuses) collection failing" — and in the API (`collect_failures[].listing`). As before, only the availability tier raises an alert.

### Bug Fixes

- **A port's utilisation or traffic alert is no longer closed because its readings stopped** (ADR-076 increment 8). When a tracked port dropped out of the ports above the rules' floor, the evaluator observed it at 0 bits/s — true of a port that went quiet, and false of one whose readings stopped: an SNMP agent that died while the device still answers ping, a walk cut short, a Meraki switch window the Dashboard did not fill. Those alerts closed as recoveries and sent a recovery notification. The evaluator now reads such a port again and observes the value it actually has, so a quiet port recovers through the rule's dwell as before, with its real value in the history; a port with no value at all is held — nothing observed, its alert left open, because an open alert is the only thing on screen saying the data stopped. This applies to SNMP ports as well as Meraki switch ports. An alert on an interface that was removed now stays open until its rule or its node is deleted. The new gauge `yagra_interface_util_held{metric}` counts the port checks held open for want of a value. A port check whose recovery has committed is no longer tracked, so the extra read covers only ports that are still recovering.
- **The API documentation says what it does.** The `target_rps` field (`GET`/`PUT` of a Meraki organization) said the inventory sync runs in the fast lane — the periodic sync runs in the slow one, and "Sync now" takes whichever is free — and that a setting below 0.2 could be exceeded by up to 0.1, where the two lanes then send up to 0.2 req/s in total. `POST /api/v1/meraki/orgs/{id}/sync` named three reads; it also reads the MX uplink statuses and, in the slow lane, the VLANs of the MX networks due to be read, and answers 409 only while both collect lanes are held. `GET /api/v1/nodes/{node_id}/interfaces/{ifindex}/series` and MCP `get_interface_series` now say that a Meraki switch port's `in_bps`/`out_bps` are the Dashboard's stored five-minute averages, 12–17 minutes behind, that its packet, error and discard arrays are always empty (not collected, not "no errors"), and that its `ifindex` is the number Yagra gives the port. `lan_ip` and `ha_role` on a Meraki device now say when each is empty or absent.
- **A Meraki MX is addressed by its LAN, not its WAN, so it is filed into the folder whose IP range holds its site** (ADR-164 increment 15). An MX reports no LAN address to the Dashboard — none of 686 did on a real organization — so it took its WAN1 address: in nobody's IP ranges, often dynamic, and behind an ISP router the same common `192.168.x` as other sites, which filed some MX into another site's folder. An MX's address is now one of its own VLAN IPs: an IP another network of the organization also uses is skipped, and of the rest it takes the lowest-numbered VLAN that lies inside a folder's IP range, else the lowest-numbered VLAN; in a network with VLANs turned off, its single LAN's address. Its WAN address is never used. (Why not simply the lowest VLAN: in 29 networks of 342 on that organization it was a default or guest subnet shared by up to eight sites, and the site's own VLAN came next. Why skip the reused IPs first: on a lab deployment a reused guest subnet happened to lie in a home folder's range, and 196 MX in about a hundred networks all took that one address; skipping them gives 339 networks of 350 a corporate address on the recorded organization, and no two networks the same one.) The inventory sync reads each MX network's VLANs one network at a time — the organization-wide listing is a beta endpoint and answered 404 — for up to 60 s per sync, never-read networks first and then each once a day, so an organization of 350 MX networks is read in about six syncs (half an hour) after the upgrade; migration 0132 adds two columns to `meraki_org_networks` to keep what was read. Until its network has been read an MX has no address in the organization's device list (`lan_ip` is `null` in `GET /api/v1/meraki/orgs/{id}/devices`) and is not imported automatically — it keeps its place under the organization's import cap meanwhile, so the switches and access points behind it cannot take its slot — so it is never filed by an address it does not have yet. **Existing MX nodes take the new address but stay in their folder** — select them in Nodes and use Move by IP range. A failed read keeps what was read before. A warm-spare pair shares its network's VLANs, so both MX now stand at one address, and Nodes ▸ Duplicates no longer lists two nodes bound to different Meraki devices as duplicates for sharing an address. ⚠️ Syslog, traps and flows sent from that shared address are attributed to whichever of the pair's nodes is found first. The VLAN answers were measured on a real organization, and the sync has run against a recording of them in the lab; not yet against a live organization.
- **A port-scoped threshold rule can name a Meraki port or radio metric.** Editing such a rule offers only the metrics that publish one series per port, and that list read a flag from the generated catalogue which marked every Yagra-own check metric node-level. So `meraki_port_in_bps`, `meraki_port_out_bps` and `wlan_radio_non_wifi_util_pct` — the three a Meraki collect stores per port or per radio — were missing from it, although the alert engine was judging them per interface all along. ⚠️ Creating a port rule from a port’s own dialog still offers its fixed list of subjects (traffic, link state, optical power); these three are reachable when a port-scoped rule is edited, or through the API.
- **An interface with no traffic reading says "down" only when it is down.** The two throughput cells printed "down" whenever there was no rate to draw — true of a port the device reports down, and false of one whose state nobody has an answer for. A Meraki access point's radio never reports an operational status (nothing the Dashboard answers says whether a radio is on), so every radio read "down" beside its channel and utilization; a port whose walk has not answered yet was in the same position. Such a row now shows "—".
- **Meraki MX traffic is collected again — per WAN uplink.** The Traffic tier asked the Dashboard's `summary/top/devices/byUsage` for the last hour, which a real Dashboard refuses below eight hours (400), so every organization showed Traffic failing and no device ever had a traffic reading; even at eight hours it answered only the organization's top ten devices, with a total and no sent/received split. It now asks `appliance/uplinks/usage/byNetwork` over the tier's own interval and records each MX WAN uplink's average rate as `meraki_uplink_sent_bps` / `meraki_uplink_recv_bps` (WAN1, WAN2 and cellular, every MX of the watched networks). A Meraki MX node's card shows one line per uplink. `meraki_usage_sent_kb`, `meraki_usage_recv_kb` and `meraki_client_count` are no longer produced — none of them had ever been stored. A switch's traffic is its ports' (see the switch-port feature above); an access point has no traffic reading.
- **A folder with more members than the screen is tall now scrolls down to its last member.** Selecting a folder under All nodes cut its Members list off at the bottom of the pane with no scrollbar, so a large folder — an imported Meraki organization with over a hundred networks, for one — could not be read to the end. The folder's body now scrolls under its header, as a node's tabs do.
- **A Cisco wireless controller's Overview no longer files its readings under Huawei headings** (ADR-046 increment 9). Headings came from a catalogue that names a metric by the first built-in set declaring it, and the Huawei sets come first, so a Cisco controller showed "Huawei WLAN SSIDs (AC)" and similar. Each heading is now the set the node actually collects the metric through, and a metric from a set an operator made appears under that set's name rather than under Other. When two sets on one profile declare the same metric, the one whose name sorts first is now always the one collected — it used to depend on row order.
- **A Catalyst 9800 shows its SSIDs and its client count** (ADR-064 increment H). The 9800 does not answer the SSID table's name column, so it had no SSIDs, an SSID count of 0 and no controller client count. The name is now read from the WLAN table (CISCO-LWAPP-WLAN-MIB) when the SSID table has none, and the controller's client count includes a WLAN whose name could not be read. While such a WLAN exists, the SSID count is not published rather than published short.
- **A Meraki organization with more than about two hundred networks is collected again** (ADR-164 increment 12). A collect put every watched network into one URL as `networkIds[]`, and the Dashboard refuses a request line past about 8 KB with `414 Request-URI Too Large` — measured against a real organization. So every availability, uplink and traffic collect of such an organization failed: its devices stayed `unknown` and the organization's collect alert opened. The poller now asks for the whole organization and keeps the watched networks' rows itself, so the request no longer grows with the number of networks. Two of the four listings ignored `networkIds[]` anyway. Watching a small part of a large organization now reads the whole organization's rows (still paged at 1,000). **Upgrade the pollers** — the fix is in the poller; core and the bus are unchanged, and an older poller keeps failing the same way.

## v0.3.29 — Cisco wireless controllers (AireOS and the 9800) list and import their access points, an access point a Cisco controller stops listing is down and the controller counts the missing ones, AireOS controllers show their model and serial number, an access point its controller stops reporting reads unknown rather than its last OK

### Breaking changes

- **`collection_fault` on a node's status has a second cause, and `meraki_org` is no longer always there** (`GET /api/v1/nodes/{node_id}/status`, MCP `get_node_status`). The new cause is `wireless_controller`: an access point no controller has reported lately (see Bug Fixes). It carries only `cause` and `since_unix_ms` — `meraki_org`, `meraki_org_name` and `reason` are present only when `cause` is `meraki_api`. A client that read `meraki_org` without looking at `cause` must check it now.

### New Features

- **Cisco wireless LAN controllers list and import their access points, as Huawei ACs already do** (ADR-064 increment F). AireOS controllers and the Catalyst 9800 answer the same AIRESPACE-WIRELESS-MIB tables, so one dialect reads both: each AP's name, model, serial, software version, address, state, AP group, CPU and memory, its radios (clients, channel, channel utilization, on slots 2.4 GHz = 1 / 5 GHz = 2 / 6 GHz = 3) and the controller's SSIDs with their clients. APs that have ever been joined are imported as nodes automatically. The built-in "Cisco wireless controller" profile carries the three new templates, so an existing controller node starts on its next poll after the upgrade — no Reclassify needed. The controller also gains `wlan_controller_aps_joined` and `wlan_controller_clients`, counted from its own tables. ⚠️ API clients: `wireless.controller.flavor` (and the `WlanFlavor` schema) gains the value `cisco_airespace`. ⚠️ The 9800 has been checked against a recording only, not against a real controller.
- **An access point a Cisco controller stops listing is recorded as down, and the controller says how many it is missing** (ADR-064 increment F). A Cisco controller has no "down" state for an AP — it removes an AP it has lost from its table — so an imported AP that controller last served, missing from a complete, uncut read of the table, gets `wlan_ap_up = 0` and raises its liveness alert; it recovers when the controller lists it as joined again. Absence does not count in the first 15 minutes after the controller starts, while its APs rejoin. The new `wlan_controller_aps_missing` counts the APs it serves that are not joined, with a new default rule (warning at 1 or more, three polls in a row) on the Cisco profile only. Huawei controllers are unchanged. ⚠️ An AP that moves to a controller Yagra does not monitor reads as down.
- **A Cisco AireOS controller shows its model and serial number.** Its ENTITY-MIB has no class column and lists its access points beside itself, so the chassis rule found no serial; the model was never read at all. Both now come from ENTITY-MIB row 1, as LibreNMS reads them (`AIR-CT3504-K9` on the controller this was built against). The model fills a node whose model is still empty and never replaces one an operator set; the serial is used only when the chassis rule finds none.

### Improvements

- **The "AP table was not read to its end" default rule also watches Cisco wireless controllers.** Migration 0128 adds the Cisco profile to the rule a deployment already has, unless that rule was edited.

### Bug Fixes

- **An access point no longer stays `ok` when its wireless controller stops reporting it** (ADR-064 increment G). Before, an AP kept the last state it was given for as long as its controller was silent — five hours of green on a real site — and then read `unknown`, with no reason given, as soon as core restarted. Now an AP that no controller has reported for ten minutes (or three of the controller's poll intervals, if that is longer) reads `unknown` in the tree, the lists, the dashboards, the reports and over MCP, the same before and after a restart, and its overview says since when. An AP that was down when last reported stays down, and an open alert still shows. Nothing new is raised: the controller's own alert is the one alert, as before.

## v0.3.28 — Cisco Meraki organizations are monitored end to end (devices import themselves, are filed by IP range, and follow what the Dashboard reports), one alert says when the Meraki API stops answering an organization, a device the Dashboard reports offline is down rather than OK, access points behind a wireless controller are imported without switching it on, folder-restricted accounts can no longer change credentials or Meraki organizations

### Breaking changes

- **An account restricted to folders can no longer create, change or delete a monitoring credential.** `POST /api/v1/credentials`, `PUT /api/v1/credentials/{id}` and `DELETE /api/v1/credentials/{id}` answer `403 scope_unsupported` to it. Reading stays as it was: `GET /api/v1/credentials` still answers, because the add-node and edit-node dialogs, the collection tab and Discovery fill their credential picker from it — a restricted Operator can still bind an existing credential to their own nodes, and asks an unrestricted account for a new one. Accounts with no folder restriction are unaffected. See Security below. (ADR-158)

- **An account restricted to folders can no longer change a Cisco Meraki organization.** Every Meraki write — `POST /api/v1/meraki/orgs`, `POST …/orgs/discover`, `DELETE …/orgs/{id}`, `PUT …/orgs/{id}/enabled`, `…/cadence`, `…/networks` and `…/import-settings`, `POST …/orgs/{id}/sync`, `POST /api/v1/meraki/import` and `PUT /api/v1/meraki/polling` — now answers `403 scope_unsupported` to a caller whose account is limited to folders. The reads are unchanged. An unrestricted Operator or Admin is unaffected. See **Security** below for why.

- **`POST /api/v1/meraki/orgs/{id}/enumerate` is removed, and so is the "Import devices" dialog that called it.** It asked the Dashboard API for an organization's networks and devices on every press, and accepted a partial answer when a page failed. The inventory sync reads the same listing every five minutes and refuses a partial one, so there were two readers of one list and they could disagree. Read `GET /api/v1/meraki/orgs/{id}/devices` instead — it answers from what the last successful sync recorded — and use `POST /api/v1/meraki/orgs/{id}/sync` to refresh it on demand. `POST /api/v1/meraki/import` is unchanged except that an absent `file_by_prefix` now means the organization's own setting rather than `true`. (ADR-164)

- **A Meraki organization that watches no network is no longer collected.** Collection narrows its Dashboard API calls to the watched networks, but an organization with *none* watched was sent an unnarrowed request and collected whole — while Settings ▸ Integrations has always said "Only monitored networks are collected". It now gets no collect at all, and neither does a round in which the watched networks could not be read (that used to widen the collect to every network as well). An organization imported through the old "Import devices" dialog is not affected: that dialog watched the network of every device it imported. One whose networks were all un-checked by hand stops being collected after the upgrade; its row says **N not collected**, and its page offers **Watch these networks**. (ADR-164)

- **`PUT /api/v1/meraki/orgs/{id}/cadence` refuses `enabled_tiers` without `availability`** (`400 availability_required`). Availability is the only tier that says whether a Meraki device is up — uplink and traffic record readings and decide nothing — so an organization saved without it could never report a device down: its nodes sat in `unknown`. The cadence dialog no longer offers that checkbox and says why. On upgrade, an organization stored without the tier gets it back, which adds one paged Dashboard API request per availability interval. (ADR-164)

### New Features

- **When the Cisco Meraki API stops answering an organization, Yagra now says so — with one alert, not one per device.** A Meraki device is never pinged: what the Dashboard API reports is all Yagra knows about it. When a collect failed — a revoked key, a Dashboard outage, rate limiting, a poller that could not get out — nothing was published at all, so every device of the organization kept its last state (usually `ok`) and nothing alerted. Now, after **three availability collects in a row** go unanswered, one **critical** alert is raised about the organization (`Meraki organization “<name>”`), and it resolves when a collect is answered again — never merely because reports stopped arriving. The devices keep their last state, because they did not fail; each affected node's Overview says so: *“The Meraki API is not answering for <organization> (<reason>). The state shown here is the last one collected.”* The organization's row and page say which collect is failing and why. An uplink or traffic collect that fails while availability still answers raises nothing — readings are missing, not liveness — and is shown on the organization's page only. A folder-restricted account sees the alert when one of the organization's nodes is in a folder it can see.
  - A failed collect also no longer blocks **Sync now** for five minutes: the poller reports how every collect ended, which releases the organization's turn at once.
  - Older pollers send no such report. For them Yagra falls back to noticing that a collect it sent was never answered (`no_answer`), which takes the collect's five-minute lease per failure to notice, and cannot tell a failed collect from one that legitimately found no imported device.
  - Three things stop a collect before it is even sent, and no poller can report any of them: the organization's stored key cannot be opened, its imported devices cannot be read, or the networks it watches cannot be read. Its devices then go unasked-about exactly as they do when the Dashboard refuses, so Yagra counts these itself — at the collect's own interval, not at the scheduler's fifteen-second tick. An organization that deliberately watches no network is not one of them and raises nothing.
  - API: alerts gain the subject kind `meraki_org` (`node` is then `meraki_org:<organization id>`, `subject_name` the organization's name) on `GET /api/v1/alerts`, the alert stream and `GET /api/v1/alerts/history`. `GET /api/v1/nodes/{node_id}/status` gains `collection_fault` (`cause`, `meraki_org`, `meraki_org_name`, `reason`, `since_unix_ms`), present only while the node's state is not a current reading. `GET /api/v1/meraki/orgs` gains `collect_failures` (`tier`, `reason`, `since`, `failures`). The failure vocabulary gains `no_answer`. Over MCP: `get_active_alerts` and `get_alert_history` name the organization, `get_node_status` carries `collection_fault`, and `get_config kind=meraki_orgs` carries `collect_failures`. A client that switches on `subject_kind` should expect the third value.
- **A Meraki organization now imports its devices by itself.** Each sync (five minutes by default) turns a device into a node when it is in a watched network, Meraki has reported it online at least once, and it has never been a node here. A spare that is registered in the Dashboard but still in its box is left alone until it first comes online, so it does not arrive as a node-down alert; a device you delete stays deleted — put it back by hand from the organization's page. New devices are filed exactly as a manual import files them: into the folder whose IP range holds the address, otherwise under `Organization ▸ Network`. With automatic import on, a network the sync finds for the first time is watched from then on; a network you took out of scope stays out. **Organizations that already exist start with automatic import off** — every one of them was imported by hand, and switching it on would add each device somebody chose to leave out. **Organizations added from now on start with it on.** A device first becomes a node up to one sync interval after Meraki first reports it online, and gets its first readings at the following collection. (ADR-164)
  - Settings ▸ Integrations ▸ Cisco Meraki ▸ *organization* is a new page: the sync status, a **Device import** card (import automatically / file by IP range / the most devices to import), and every device Meraki lists with its state — Monitored, New, Never online, Deleted here, Not found in Meraki — and where it is filed or would be filed, with the reason (`Matches IP range 10.1.0.0/24`, `No matching IP range`, `2 folders match equally`, `No address`). Tick devices and press **Import** to bring them in by hand; that is how a deleted device, or one that has never been online, becomes a node. If automatic import is on while some networks are not watched, the card says how many and offers **Watch all**. The cap is never silent: when it leaves devices out, the card says how many. Importing devices by hand from the list also starts watching the networks they are in, as the old dialog did — except while automatic import is on, where watching a network would import everything else in it; there the page's notice offers that choice instead.
  - API: `PUT /api/v1/meraki/orgs/{id}/import-settings` (`import_devices`, `file_by_prefix`, optional `max_devices` 1–50000; ManageConfig, refused to an account restricted to folders). `GET /api/v1/meraki/orgs` gains `import_devices`, `file_by_prefix`, `max_devices` and `devices_over_cap`. `GET …/orgs/{id}/devices` gains `folder_id` and `filing { reason, prefix, folders }` — for a device that is not a node, where an import would put it right now. `POST …/orgs/{id}/sync` answers `imported` and `over_cap` as well. Automatic imports write no audit row; switching the setting does.
- **A Meraki organization's row now says what Meraki holds and whether the last sync worked.** Every five minutes Yagra reads each enabled organization's networks and devices from the Dashboard API and keeps the answer. Settings ▸ Integrations ▸ Cisco Meraki shows, per organization, when it last synced, `N of M devices monitored`, how many devices are **new** (Meraki has seen them online and they are not nodes here) and how many monitored devices Meraki **no longer lists**, with a **Sync now** button. A failed sync names its reason — the key was refused, Meraki kept rate-limiting, the API could not be reached, the device list did not arrive complete, and so on — and changes nothing else: a device is only ever marked as missing from a listing that was read to its end. A monitored device that disappears from Meraki keeps its node and its alerts. (ADR-164)
  - API: `POST /api/v1/meraki/orgs/{id}/sync` (ManageConfig; 409 while the organization or Meraki polling is paused or a collect is running, `meraki_sync_failed` when the sync ran and failed — 502 when the Dashboard API did not give a complete answer, 409 when the organization's stored key or base URL cannot be used, 500 when Yagra could not read or write its own database) and `GET /api/v1/meraki/orgs/{id}/devices` (View) — every device the last successful sync found, monitored or not, with its `state` (`monitored` / `new` / `never_online` / `deleted` / `missing`). Both refuse an account restricted to folders. `GET /api/v1/meraki/orgs` gains `last_sync_at`, `last_sync_ok`, `last_sync_error` and `devices { seen, monitored, new, missing }`. Over MCP: `get_config kind=meraki_devices org_id=…`, and the new fields on `kind=meraki_orgs`.
- **Imported Meraki devices are filed into the folder whose IP range holds their address.** "Import devices" used to put every device under `Organization ▸ Network`, so a deployment whose folders mirror its sites — made by hand, or by the NetBox sync — grew a second, parallel tree. A device whose address falls inside exactly one folder's IP range now goes into that folder, and the longest range wins. A device with no address, with an address no range covers, or with an address two folders claim equally goes under the organization's folder as before, and a network's folder is only created when a device actually lands in it. **File by IP range** is a setting of the organization, on by default — turn it off for one whose sites reuse one private range. After a manual import the page says how many devices went where, and says separately when overlapping ranges kept a device from being filed. (ADR-164)
  - API: `POST /api/v1/meraki/import` accepts `file_by_prefix` (absent means the organization's setting), and its 201 now also carries `filed { matched, ambiguous, unmatched, no_address }` and `ranges_configured`. `imported` is unchanged.
- **Add a Meraki organization under a key that is already stored.** "Add organization" now offers **Use a saved key** beside **Enter a new key**: pick a stored Meraki API key, find the organizations it can see, and add more of them without pasting the key again. The new organizations share that credential — nothing new is stored. Organizations already monitored here are listed as **Already added** and cannot be ticked, and each organization's row names the key it uses (for an account that can read credentials). (ADR-164)
  - API: `POST /api/v1/meraki/orgs/discover` and `POST /api/v1/meraki/orgs` accept `credential_id` in place of `api_key` — exactly one of the two. Both is `400 invalid_request`, neither is `400 invalid_api_key`, and a `credential_id` that is not a stored Meraki API key is `400 invalid_credential`, refused before anything is sent to Meraki. `discover`'s entries gain `already_added`. `POST /api/v1/meraki/orgs` skips organizations that are already here and answers `already_added` beside `created`. `GET /api/v1/meraki/orgs` gains `credential_id` — the credential's id, never the key. Over MCP: the same field on `get_config kind=meraki_orgs`.
- **Folders made by an integration are marked in the tree.** A Meraki organization's folder and its network folders carry a `Meraki` badge, and a Region or Site folder the NetBox sync created carries `NetBox`. They do not behave like a folder somebody made: a Meraki organization's folders are deleted with the organization, and a NetBox folder is renamed back by the next sync. A folder you create inside an organization's folder is yours and is not marked, and forgetting a NetBox server leaves its folders behind, unmarked. (ADR-164)
  - API: `GET /api/v1/node-groups` gains `origin` (`meraki`, `netbox` or `null`). Over MCP: `list_node_groups` carries it when it is set.

### Improvements

- **Meraki's "Inventory interval" is now the device sync interval, and it is much shorter.** It was a setting for a tier that never ran (default six hours, minimum 15 minutes). It now decides how often an organization's device list is read, so the default is **five minutes** and the minimum **one**. An organization still holding the old default of 21,600 seconds is moved to 300; any other value was typed by someone and is kept. ⚠️ **Dashboard API usage goes up slightly, and for some organizations from zero:** each enabled organization now makes three more paged requests per sync — 36 an hour at the default, against Meraki's limit of 10 a *second* per organization — and this includes organizations with no imported devices, which until now were never called at all. A sync and a metric collect of the same organization never run at the same time, and the Meraki polling kill switch stops both.
- **Access points behind a wireless controller now become nodes without anyone switching it on.** "Monitor access points automatically" on a controller's **APs** tab is now on by default, for every controller: one Yagra starts reading gets it from its first AP inventory, and every controller already registered is switched on by the upgrade — including one someone switched off, because nothing recorded which were chosen and which were merely the old default. ⚠️ **Within a minute of upgrading, every access point that has ever been in service becomes a node**, up to each controller's `max_aps` (1024 unless set otherwise), filed in the controller's own folder unless the tab names another; an AP that has never been in service stays in the list only. To keep a controller's APs out, switch it off on the tab after the upgrade — AP nodes already created stay, and can be deleted; a deleted AP node is not re-created automatically. `GET /api/v1/wireless/aps` and the node detail now report `import_aps: true` for such controllers. Only the core needs upgrading.
- **A Meraki device that is deleted and imported again comes back as the same node.** A newly imported device's node id is derived from its serial, so its charts and alert history are its own again instead of starting empty. Devices imported before this keep the id they have. (ADR-164)
- **An imported Meraki device's node now follows the Dashboard.** Every sync compares each imported device's node with what Meraki reports. **The address** is corrected whenever Meraki reports a usable one that differs — until now a node kept the address it was imported with forever, and no screen could change it, so a device on DHCP stopped matching its own syslog, traps and flows, and a device imported before it had an address stayed at `0.0.0.0`. **The name** follows a rename made in the Dashboard, but only while the node still carries the name Meraki gave it: a node an operator renamed keeps that name. The node is never moved to another folder, whatever network the device moves to. ⚠️ **The first sync after upgrading re-addresses every imported Meraki node whose address had drifted**, all at once; polling, charts and alert history are unaffected, because they are keyed by the node, not by its address. A name that drifted before this release is *not* corrected — it cannot be told apart from a name someone chose. Only the core needs upgrading. (ADR-164)
  - API: the report of `POST /api/v1/meraki/orgs/{id}/sync` gains `followed`, the number of nodes that took something from the Dashboard in that sync.
- **A monitored Meraki device that nothing is being collected for is now pointed out.** Collection asks the Dashboard about watched networks only, so a device that is moved into an unwatched network — or whose network someone stops watching — silently keeps the last state it was seen in and raises nothing. The organization's row now says how many such devices there are, and its page says why and offers **Watch these networks**, which watches only the networks those devices are in. No alert is raised for it. (ADR-164)
  - API: `devices` in `GET /api/v1/meraki/orgs` gains `monitored_unwatched`.

### Bug Fixes

- **A Meraki organization whose collect could never start raised nothing, if its tiers happened to be stored with `availability` second.** The scheduler picks the most overdue tier, and until one has been dispatched they are all equally overdue — so it kept the first tier in the order the organization's `enabled_tiers` were stored in. While something stopped every collect before a job was sent (a key that cannot be opened, a database this core cannot read), the failure was therefore counted against that first tier and no other, and availability is the only tier whose failures raise the alert that says the organization is not being collected. The scheduler now takes the tiers in a fixed order — availability, uplink, traffic — whatever order they were saved in. The WebUI has always saved `availability` first, so only a client calling `PUT /api/v1/meraki/orgs/{id}/cadence` directly could reach this. (ADR-164)
- **One failed database read could send ICMP and SNMP polls to every Meraki node for a round.** The scheduler reads which nodes the Meraki collector owns once per round and skips them. When that read failed it fell back to an empty set, on the strength of a comment saying a later stage would turn Meraki nodes away anyway — the scheduler's path deliberately has no such stage. A Meraki node's address is `0.0.0.0` whenever the Dashboard reports none, so for that round each one was probed at an address nothing answers on, and the failures counted toward its node-down alert. A failed read now keeps the last set, and the set is read after the node list rather than before it, so a device imported between the two reads is never polled as an ordinary node. (ADR-164)
- **Adding a Meraki organization in the Canada region always failed.** The "Add organization" dialog offered `Canada (api.meraki.ca)` while the backend's allow-list of Meraki API hosts did not contain it, so choosing that region answered `400 invalid_base_url` before the key was ever tried. The host is now allow-listed, and a test reads the dialog's region list and runs each entry through the same check the endpoint runs, so the two cannot drift apart again. ⚠️ No live Canadian organization was available to point at it.
- **Settings ▸ Integrations ▸ Cisco Meraki no longer hides a failed action.** Pausing or resuming an organization, flipping the polling kill switch and deleting an organization each dropped the server's refusal: a pause that was rejected looked exactly like one that worked, and the delete dialog closed itself before the request was sent. Each now shows the error, and deleting uses the same confirmation dialog as the rest of the product, which stays open on a failure.
- **Importing Meraki devices now says how many became nodes.** The endpoint has always answered with a count and the import dialog discarded it. Devices that were already monitored are skipped, so the count can be lower than the number ticked — that is now visible instead of silent.
- **Two Meraki API keys no longer show up as two credentials with the same name.** A key stored by "Add organization" was named `Meraki API (N org)`, so two batches of the same size were indistinguishable on the Credentials page. New ones are named after their organizations (`Meraki API — Acme`, or `Meraki API — Acme +2`). Existing credentials keep their names; rename them on the Credentials page if needed.
- **Two imports of the same Meraki device at once no longer fail.** Which serials were already monitored was read before the import began, so the slower of two imports hit the serial's uniqueness constraint and answered 500 with nothing imported. The check now happens inside the import, under a lock, and the device is skipped. A serial already monitored under another organization is skipped the same way. (ADR-164)
- **Deleting a Meraki organization's folder no longer leaves later imports unfiled.** Once that folder was gone, every newly imported device landed at the top of the tree in no folder at all, with nothing saying why. The next import now puts the organization's folder back and files under it. (ADR-164)
- **A Meraki device the Dashboard reports offline is now shown as down, and alerts.** Every Meraki result used to be reported as reachable, whatever the Dashboard said, so an offline or dormant device stayed `ok` on every screen and raised nothing. Its state now follows the availability check — the same reading as `meraki_device_up` — and the uplink and traffic collections no longer speak for whether the device is up, so a healthy uplink reading cannot cancel an outage. Thresholds on uplink and traffic metrics are judged as before. **After this upgrade, imported Meraki devices that are offline right now will start alerting**, after three consecutive availability checks (about 15 minutes at the default 5-minute interval). The change is in the poller: a remote poller still on an older version keeps the old behaviour until it is upgraded. (ADR-164)
- **Deleting a credential that a Meraki organization or a NetBox server uses answered 500.** Those two references cannot be cleared the way a node's binding is — an integration with no key is not something its row can express — so the database refused the delete, and the refusal reached the client as an internal error that named nothing. It is now `409 credential_in_use`, and the Credentials page no longer offers a delete that will be refused: it says what still uses the credential and where to remove it. The **Used by** column counts Meraki organizations and NetBox servers as well as nodes, so a Meraki key that three organizations are polled with no longer reads `Unused`.
  - API: `GET /api/v1/credentials` gains `used_by_meraki_orgs` and `used_by_netbox_servers`. `used_by` still counts nodes only.
- **Replacing a Meraki API key from Settings ▸ Credentials broke the organization it belonged to.** The edit dialog drew its four-type select over a key it had no option for, so it showed *SNMP v2c* while holding `meraki_api`. Left alone, the key was stored as typed where a JSON document belongs; touched, the key became an SNMP community. Either way every collect and sync of the organization failed with `credential` from then on, and the dialog is the only place a rotated key can be entered. A key an integration owns now keeps its type — the dialog says which it is instead of offering others — and is sent in the shape the server stores. A NetBox token is handled the same way.
  - API: `POST /api/v1/credentials` and `PUT /api/v1/credentials/{id}` now answer `400 invalid_credential` for a `meraki_api` secret that is not `{"api_key": "…"}` and a `netbox_token` secret that is not `{"token": "…"}`, as they already did for a malformed SNMPv3 or HTTP-auth document. Before, such a secret was stored and failed later where only a log said why.
- **A Dashboard API answer that is not a list is no longer read as an empty organization.** Every listing Yagra reads from Meraki is a JSON array. A `200` carrying anything else was taken as one unreadable item, so the listing read as complete and empty: the inventory sync marked every device of the organization as no longer listed until the next good sync, and a collect counted as answered — which is what closes an organization's collection alert. It is now a failed read (`malformed`), for the sync and for every collect.
- **Saving a Meraki organization's import settings no longer flicks the form back to the old values.** The form went back to following the server at the moment of the save, while the page still held the previous settings, so what had just been saved was replaced by what it replaced until the reload finished. It now waits for the reload, and stays locked while it runs.
- **Ticking a device on a Meraki organization's page no longer re-filters the whole list.** Each tick rebuilt the table's columns, and the filter row recomputed every device and every filter count from them — three passes over an organization of thousands per click.
- **The Meraki and NetBox sync times follow the interface language.** They were formatted in the browser's locale, so a Japanese interface on an English browser read `9/20/2026, 12:00:00 AM` in the middle of a Japanese sentence.
- **An enabled Meraki organization is no longer drawn in the "OK" green.** The status colours belong to node and alert states; a green *enabled* on the organization's row read as a device that is up, and the organization's own page already said the same thing in plain text.
- **The cadence dialog's ranges can no longer drift from what the server accepts.** The four ranges were typed into the page by hand; they now come from one list that a test holds to the server's bounds, and each interval's input carries them as its minimum and maximum.
- Three published descriptions were untrue and are corrected: `filed` in the answer of `POST /api/v1/meraki/import` is all zeros whenever filing by IP range was off for that import, including when the request left it to the organization's setting; the MCP `get_config` tool's `meraki_devices` names the `missing` state it returns; and the device states no longer cite the wrong design decision.
- **Adding a Meraki organization that was already there stored another copy of the key.** The key was sealed as a new credential before the organizations were created, so a batch in which every organization already existed left a credential on the Credentials page that nothing used. Organizations that are already here are now taken out first, and a key that ends up backing nothing is not kept.

### Security

- **A folder-restricted Operator could re-seal or delete credentials that other folders' devices are polled with.** Credentials are not filed in any folder — one community string or one API key is what every site is polled with — and the credential endpoints required `ManageCredentials`, which Operators hold, without ever looking at the account's folder restriction. An Operator limited to one site could therefore replace or delete the credential another site runs on, and every device using it would stop answering; for a Meraki API key the organization's nodes go quiet rather than alert. No secret could be read this way — the API never returns one — and every such write was audited. The three writes now refuse a restricted account. Found by reading the code, not by a report of misuse. (ADR-158)

- **A folder-restricted Operator could create and delete nodes outside their folders through the Meraki integration.** The Meraki endpoints required `ManageConfig`, which Operators hold, but never looked at the caller's folder scope — they were recorded as admin-only while an Operator could pass their guard. Importing devices filed nodes wherever the organization's folders were, and deleting an organization purged every node in it, whether or not the caller could see them. All Meraki writes now refuse a folder-restricted account (`403 scope_unsupported`). Refused rather than narrowed because an organization is monitored as a whole: its key sees every device in it, and a device that has not been imported yet belongs to no folder. Deployments with no folder-restricted accounts, or no Meraki organizations, were not exposed.

## v0.3.27 — Access points behind a Huawei wireless controller become monitored nodes (radios as ports, SSIDs as the controller's own rows), the inventory tree narrows to what needs attention and lets a folder sit between nodes, an upgrade no longer re-fires the alerts of devices that are still down, discovery tries every selected credential

### New Features

- **The inventory tree can show just the nodes that need attention.** "Needs attention", beside "With nodes" on All nodes, narrows the tree to the nodes that are warning, critical or unreachable — the same three the "N need attention" count under the page title has always named, and that count is now a second way to press it. It is a shortcut over the State filter rather than a filter of its own, which is what makes it explainable: pressing it ticks those three states in the State control, so you can see what it did and take one back out by hand; "Clear all filters" undoes it; and it travels in the URL, so a narrowed tree can be shared or bookmarked. Pressing it again clears the state filter rather than restoring whatever was selected before. A node down at the moment counts as "unreachable", not "critical" — all three states are included for exactly that reason. A node whose maintenance window is open is **not** included: while the window lasts its state is "maintenance", which is what the window is for. Pressing the header count while the inventory pane is collapsed to a rail opens the pane, so the narrowed tree is on screen.
- **An access point’s radios now appear as ports on its node.** A node on the built-in "Huawei wireless controller" profile picks up a third built-in template, "Huawei WLAN radios (AC)", on the next core start. Every access point it has imported gains one **Interfaces** row per radio — slot 1 is 2.4 GHz, 2 is 5 GHz, 3 is 6 GHz, and a second radio in a band is 11, 12, 13 — carrying `wlan_radio_client_count`, `wlan_radio_channel`, `wlan_radio_channel_util_pct`, `wlan_radio_interference_pct`, `wlan_radio_noise_dbm`, `wlan_radio_client_signal_dbm` and `wlan_radio_tx_power_dbm`. Air traffic and the up/down state are published under the ordinary interface names (`if_hc_in_octets`, `if_hc_out_octets`, `if_oper_status`), so a radio draws on every screen that already draws a port — and **a threshold rule can name one radio of one access point**, at the interface tier, exactly as it can name a switch port. The Interfaces tab now appears on access-point nodes, which have no SNMP credential of their own; Neighbors and Flow stay hidden, because a controller has no equivalent to fill them. Readings the controller marks invalid are absent rather than zero: a noise floor of 0 dBm would read as a radio being drowned, and a 0 dBm client signal as the strongest possible. The reported channel width is deliberately **not** stored as a port speed — 20 MHz is not a line rate — so a radio shows throughput without a utilization percentage. ⚠️ **Radios roughly double the size of a controller’s report.** Measured: 1,024 access points with two radios each is 797 KB, which fits; 2,048 is about 1.4 MB, which exceeds what one message may carry at any setting. A controller's report is therefore cut at 1,024 access points, and its `aps_truncated_at` then says how many it reported. Upgrade the poller as well as the core; an older poller does not walk the radio table.
- **Access points report their CPU temperature and how they are being powered.** `wlan_ap_temp_c` reads the controller’s operating-temperature column, which the great majority of access points do not implement — measured on a Huawei AC6508, 36 of its 38 APs answered the vendor’s "no sensor" placeholder and only 2 a reading. Two readings are added beside it, taken from a **second** walk of the AP table: `wlan_ap_cpu_temp_c`, the CPU die temperature, which 30 of those same 38 answered (55–69 °C); and `wlan_ap_power_state`, how the access point is being powered (1 normal, 2 insufficient, 3 limited), recorded only while its controller is serving it, so a down access point has no value there. `wlan_ap_temp_c` keeps its meaning exactly — they are different sensors and one is never substituted for the other. The second walk is what makes this safe to ship: a column a controller does not implement now costs that reading alone, where adding it to the existing walk would have emptied the whole AP list on any model that skips it. Upgrade the poller as well as the core; an older poller sends neither reading and both read no data.
- **A wireless controller now reports its SSIDs, and how many clients are on each one.** A node on the built-in "Huawei wireless controller" profile picks up a second built-in template, "Huawei WLAN SSIDs (AC)", on the next core start. It walks the controller’s SSID statistics table and records one row per SSID, named by the SSID itself: `wlan_ssid_clients` and its per-band parts `…_2g4`, `…_5g`, `…_6g`, `wlan_ssid_ap_count` (how many access points broadcast it), and the raw byte counters `wlan_ssid_in_octets` / `wlan_ssid_out_octets`. The controller also gains `wlan_controller_ssid_count` and `wlan_ssid_walk_complete`. Because the rows are ordinary metrics, each SSID has a history you can chart and a row you can write a threshold rule against — `wlan_ssid_clients` with a row pattern naming one SSID. The SSID name is **not** a series label: it is stored beside the row key and joined when the value is read, so a fleet of controllers costs one series per SSID rather than one per name ever seen. An SSID nobody is connected to still appears, with zero. Detaching the template stops the walk. ⚠️ **An HA standby reports the active controller’s client counts**, exactly as it does for the AP and client totals, so the two members of a pair show the same figures — do not add them together. ⚠️ The send and receive **rates** the controller also offers are not collected: the MIB gives them no unit, and the byte counters answer the same question through `rate()`. Upgrade the poller as well as the core; an older poller does not walk the table and the SSID metrics read no data.
- **The inventory tree can hide folders with nothing in them.** "With nodes", beside "Pinned only" on All nodes, drops every folder that has no node in it or in any folder below it; the folders above a node stay, so nothing loses its place. It judges by the whole fleet's membership rather than by the folders you have opened, combines with the search box and the state / kind / pool filters, and — like "Pinned only" — is remembered on your account. A folder you create on that screen stays visible until you reload, even though it is empty.
- **Access points behind a wireless controller can become nodes of their own, from the controller's own page.** A controller that has reported an AP inventory gains an **APs** tab: every access point it reports, with its state, address, model, clients, which controllers see it and whether it is monitored — searchable and filterable — plus a **Monitor** button on each one that is not yet a node, and a panel that turns automatic monitoring on, sets the limit and picks the folder. Both need the Manage configuration privilege and are not drawn without it; the tab appears only once the controller's first AP inventory has arrived. The same two writes are available directly: `PUT /api/v1/nodes/{node_id}/wireless-controller` with `{"import_aps": true}` switches it on for one controller (off by default; `max_aps`, 1–2048, default 1024, caps how many; `ap_group_id` picks the folder, otherwise they are filed in the controller's own folder — no folder is created for them, and an AP node already imported is never re-filed). Within a minute every AP that controller reports and that has ever been in service becomes a node of the new kind `wireless_ap` (badge "AP"), with the AP's name, address, maker and model; an AP that has never been in service stays in the AP list and can be imported one at a time — the tab's **Monitor** button, or `POST /api/v1/wireless/aps/{ap_id}/import`. APs the cap leaves out are counted in the controller's `aps_over_cap`. An AP node is never polled itself: when the controller serving it reports it in service it records `wlan_ap_up` = 1 with `wlan_ap_client_count`, `wlan_ap_cpu_pct`, `wlan_ap_mem_pct` and `wlan_ap_temp_c`, and when that controller reports it down the node goes unreachable and raises the usual node-down alert — one alert per AP. Behind an HA pair the standby's view (its zeros included) is never recorded and cannot take an AP down, and an AP keeps its node, id and history when the pair switches over. An AP that no controller reports any more is not marked down; its values simply stop arriving. The node's name follows the controller's until someone renames the node, and its address follows the one the serving controller reports. A deleted AP node is not imported again automatically. `GET /api/v1/nodes/{node_id}` and the MCP tool `get_node_status` gain `wireless` (the controller's inventory and import settings, or the AP's entry), `kind` gains `wireless_ap`, and an AP's Overview replaces "Polled by" with "Wireless controller", naming the controller serving it and linking to it (elsewhere an AP's "Polled by" reads "Its wireless controller"). ⚠️ A configuration bundle exported from a deployment with AP nodes carries them as ordinary nodes, which the importing deployment would ping. A folder-scoped account imports an AP only through a controller in its folders and only into a folder it can see; otherwise the request is refused with 409 `ap_destination_out_of_scope`. ⚠️ **Known gaps in this release:** a `max_aps` above 1024 has no effect yet — a controller's inventory is still cut at 1024; when a controller stops answering, its APs' nodes keep the last state they had (usually `ok`) instead of turning `unknown`; and while an AP is down, a threshold alert on one of its readings (CPU, memory, temperature) is closed after about six hours as though its data had merely stopped.
- **Wireless controllers list the access points they manage.** A node on the "Huawei wireless controller" profile now walks the controller's AP table (HUAWEI-WLAN-AP-MIB) on every poll, and `GET /api/v1/wireless/aps` returns each AP's name, MAC address, model, software version, serial, IP address, state (`associated`, `backup` or `not_associated`) and online clients — across every controller, or for one with `controller_node_id`. The MCP tool `list_wireless_aps` answers the same question. An AP behind an HA controller pair is listed once, with the state the controller serving it reports and every controller's view in `reported_by`; the standby's view never replaces the active's. An AP that stops being reported is not removed — its `last_seen` stops advancing. The controller gains one metric, `wlan_ap_walk_complete` (1 when the AP table was read to its end), and one default rule on the profile: a warning when it stays below 0.5 for three polls, which means the AP list has stopped refreshing. Upgrade the core and the poller; an older poller skips the AP walk and `wlan_ap_walk_complete` reads no data. A folder-scoped account sees an AP when a controller in its folders reports it, and sees only those controllers: `controller_node_id` and `reported_by` name no controller outside its folders, `node_id` is `null` for an AP node filed outside them, and `controller_node_id=` naming a controller outside them matches nothing. ⚠️ **Measured on controllers with up to 38 APs.** The AP table is read column by column within 16 seconds (eight SNMP timeouts); by calculation, a controller with more than roughly 800–1,200 APs — 300–500 over a slow link to a remote site — may not finish in time, and its AP list then never refreshes. `wlan_ap_walk_complete` stays below 0.5 and its default rule warns.
- **Huawei wireless controllers report their access points and clients.** A node on the built-in "Huawei wireless controller" profile now also collects, from HUAWEI-WLAN-GLOBAL-MIB: access points configured, joined and licensed (`wlan_controller_aps_configured`, `wlan_controller_aps_joined`, `wlan_controller_ap_license`), the share of APs working normally (`wlan_controller_ap_normal_pct`), clients online overall and on 2.4, 5 and 6 GHz (`wlan_controller_clients`, `…_2g4`, `…_5g`, `…_6g`), and successful roams as a counter (`huawei_wlan_reassoc_success`). Joined APs and online clients get their own cards under Device health; the rest appear as cards below it. The profile picks the new set up on the next core start, with no action needed. ⚠️ **An HA standby controller reports the active controller's AP and client counts**, so the two members of a pair show the same numbers — do not add them together. No default alert rule is added: "normal share below 100" would fire on both members of a pair for one condition.

### Improvements

- **Dragging in the inventory tree now shows you what will land, and where, as a row of its own.** The 2px insertion line has been replaced: while you drag, a dashed row carrying the name of what you are holding appears at the exact position — and, crucially, at the exact indentation — the drop will write to. The line could not say which folder it meant. A line under a folder's last device and a line over the next folder's row are one pixel row apart and land in different parents; now the first is drawn indented among that folder's devices and the second is drawn beside the folder, and the destination folder's own row is outlined dashed as well. Dropping *into* a folder (the middle of its row) is unchanged: the row is outlined, because that placement appends to the end of the folder's contents, which is often off screen — a marker there would appear somewhere you are not looking. The rows you are dragging stay where they are, dimmed, until you let go, and the slot is itself a drop target, so releasing on the marker does what the marker says. A batch of nodes shows the row you grabbed and a count of the others travelling with it. Nothing about where a drop actually lands has changed, and neither has the API.
- **Folders and nodes in the inventory tree are now one ordered list, so a folder can be dragged anywhere among a folder's contents — including between two nodes.** Dropping a folder onto the rows a folder's nodes occupy used to be refused outright, which left only the thin band on a folder's own row as a target; the more devices a folder held, the less of it you could aim at. A folder now lands where it is dropped. Three consequences worth knowing. **The right-click Sort ascending / descending now orders a folder's subfolders and its nodes as a single A→Z list**, so a subfolder named `m` falls between the nodes `k` and `p` — it used to renumber the two separately, which left every folder above every node; as before, it replaces an order arranged by hand and there is no undo. **A folder synced from NetBox now keeps the position you give it**, because a sync sets a folder's position only when it first creates the folder; re-ordering sites in NetBox no longer reaches Yagra. **Dropping a folder among the Ungrouped nodes at the top level is still refused** (they are drawn apart from the top-level folders, so the folder would appear somewhere other than where it was dropped). The upgrade renumbers each folder's contents once and preserves exactly the order on screen today, so nothing moves when you upgrade. `PUT /api/v1/node-groups/{id}/placement`'s `before`/`after` may now name a node as well as a folder; an id that names neither still appends.

### Bug Fixes

- **Discovery tries every credential you select, not just the first three.** A sweep probed each target with at most three candidate credentials: after three that did not answer, the per-device limiter put the target into a 15-minute cooldown and the rest were dropped without a packet being sent or a line being logged. Because the Discovery screen ticks every stored SNMP credential by default, a deployment with four or more credentials could fail to find a device whose community it holds. All selected credentials are now tried in order. The order is the one the chips are shown in — it used to be the order they were clicked, so the second credential on screen was not necessarily the second one attempted. ⚠️ A sweep now costs one attempt per selected credential on each target that reaches the SNMP stage, so selecting many credentials makes a sweep slower; with "Also try SNMP on addresses that do not answer ping" ticked, expect roughly 1.6× the previous time for a /24 with five credentials. The number chosen is logged when the sweep starts. The removed limit protected nothing: SNMP has no account to lock out, and the limiter was rebuilt for each target, so its cooldown never outlived one target's attempts.
- **A slow SNMPv3 device is no longer mistaken for a wrong credential.** When the first identity read timed out, the session kept reading: the late reply arrived as the answer to the *next* request, failed its request-id check, and was recorded as "the device answered". Every remaining value came back empty, so a correct v3 credential scored as a failure — during discovery that also consumed one of the attempts above. A read now stops at the first timeout.
- **An upgrade no longer closes and re-opens the incident of every device that is still down.** Settings ▸ Upgrade opens a fleet-wide maintenance window while it restarts, and every check inside a window used to be observed as `maintenance` — which, for a device that was already down, resolved its node-down alert and then raised it again about five minutes later, with its `snmp_up` and ICMP-loss alerts paging in between. With PagerDuty or Jira Service Management connected that was one close and one re-open per down device per upgrade. The window now **pauses** judgement instead: nothing is judged while it is open, so open alerts stay open, no new alert fires, and when it ends each check carries on from the state it had. A device that recovered during the upgrade still resolves afterwards, and one that failed during it still fires, each after the usual dwell. Nodes read their last known state during the window rather than `maintenance`, and stop reading `maintenance` for several minutes after it. ⚠️ **Upgrading *to* this version can still show the old behaviour once**, because the version that opens the window is the one being replaced. The same applies to the window opened by Settings ▸ Pollers ▸ "Accept remote pollers".
- **Opening a maintenance window on a device that is down no longer notifies about the alerts that window is meant to silence.** Its `snmp_up` and ICMP-loss alerts had been rolled into the node's own outage; when the window took the node out of the down set, they were un-rolled and delivered as fresh notifications, then resolved a poll or two later. A window on an upstream device did the same for everything depending on it. Leaving a window still re-evaluates the roll-up, so a device that answers ICMP again while its SNMP agent stays dead pages for `snmp_up` as it should.
- **A database read that fails while core is starting no longer closes the alerts of devices that are down.** If the first load of the alert configuration failed, the engine held no rules, which reads the same as "the node-down rule was deleted" — so every alert restored from history was closed on the first poll, and the device stayed down with nothing left to re-open it. An engine that has never loaded a configuration now closes nothing; deleting a rule still closes what it stranded.
- **All nodes no longer re-fetches its maintenance and mute lists in a loop when the nearest expiry is more than 24 days away.** The page waits for the next maintenance window, mute or exemption to run out and then reads the three lists again. A browser timer cannot hold a delay above 2^31−1 ms (24.8 days): it fires at once instead. With one quarter-long mute and nothing expiring sooner, the timer fired, the lists were read, the fresh answer re-armed the same timer, and the page issued three requests per round trip for as long as it stayed open — from every open tab. The delay is now capped, so the page re-reads once every 24.8 days at most and then waits again.
- **A dashboard that fails to load can no longer be overwritten with the default board.** When the read of My Dashboard or the Shared dashboard failed once — a timeout, a 5xx, a restart in progress — the page showed the five-widget default as if it were your own board, with Customize live beside it. The first edit then saved that default over every board you had built. A failed load now shows "could not be loaded" with a Retry button and no Customize, and nothing is written until a load has succeeded. Separately, leaving the dashboard and returning within a second of an edit no longer loses it: the pending save is sent before the board is read again, and an edit made while a read is in flight is not replaced by that read's answer.
- **The public dashboard's alert widgets show the alerts that are already open, not only the ones that fire while you watch.** Active alerts, Severity mix and Flapping watchlist are fed by a live stream, and the stream carries only what changes after it connects. The alerts open at that moment come from a separate read — and the widgets declared only the stream, so on a public board that read was refused for an anonymous visitor and the refusal was discarded. A visitor arriving in the middle of an outage saw "No active alerts". The three widgets now declare both routes, so placing one on the public board opens `GET /api/v1/alerts` to anonymous visitors as well (the same alert records the stream already carried; nothing new is disclosed). A public board with no alert widget no longer opens the stream at all — it was being refused and retried every three seconds by every visitor.
- **A read that fails is no longer shown as a healthy answer in five places.** The dashboard's *Nodes down*, *Health ring* and *Status summary* tiles drew `0`, "No nodes yet" and an empty tally when `/fleet/summary` failed; they now say the summary could not be loaded. A finished Troubleshoot analysis whose findings could not be fetched drew a complete report reading "0 critical · 0 warning" with nothing found, and never asked again; it now shows the error with a Retry button, and switching from one run to another no longer shows the first run's findings under the second until they arrive. A node's Collection tab painted a healthy SNMP device red with "Collection failing" whenever the node's metric list could not be read, and the Overview dropped its whole Device health section without a word; the tab now says the status is unavailable, the Overview says why the cards are missing, and the card no longer flashes "Collection failing" for a moment while it is still loading.
- **A node's page no longer shows the previous node's ports, and Poll now no longer blanks the pane.** On the full-page node view (`/nodes/<id>`), jumping to another node from the search box or with Back/Forward kept the first node's interface list on screen under the second node's name until the new list arrived — and indefinitely if that read failed. The page now starts each node from an empty pane, as the All nodes split view always did. Separately, pressing **Poll now** re-read the node 4 and 30 seconds later by rebuilding the whole pane: it fell back to "Loading…" twice, an open interface dock closed twice, and the wireless controller's AP tab lost its "imported" confirmation before it could be read. Those re-reads now happen in place, and they are cancelled when you leave the node instead of firing into the next one.
- **A slow event search can no longer replace the results of the search that came after it.** Clearing a message filter that was still running — a regular expression over the log store can take tens of seconds — showed the full list at once, and then the abandoned search finished and overwrote it: a filter row showing no filter, over a list that was still filtered, with nothing left to refresh it. The same applied to a *Load more* page asked for under a filter that had since changed. Both are now discarded when they arrive. Two smaller cases of the same kind: Settings ▸ Pollers no longer shows one poller's node list under its own name while you wait for the poller you just clicked, and signing out while your layout preferences are still loading no longer applies them to the next account that signs in on that browser.
- **Eight places where a failure was silent, or said the wrong thing.** After a core restart drops its sessions, a download — a poller's token kit, the support bundle, a report export, the relocation archive — answered 401 into its dialog, left the dead session in place and failed identically on every retry; it now returns you to sign-in like every other request. Dashboard ▸ Reports ▸ Saved reports and Troubleshoot ▸ Runs stayed on "Loading…" for good if their first read failed; both now show the error with a Retry button. The Reports templates and schedules tabs answered a failed first read with "No report templates yet" and a disabled *New schedule* telling you to create a template you already had; they now show the error. A report that was still generating stopped updating for good after one failed poll; it keeps polling. **Run now** on a report template failed without a word; it now says why. The NetBox enable switch snapped back without a word when its write was refused; the row now shows the reason. The dashboard's Audit widget told every failed read — including an admin's — "you are not permitted"; it says that only for a 403. And the URL monitor's Availability tile, the DNS monitor's Resolution tile and the Meraki device's Availability tile drew the `—` of "no reading yet" in the failure colour; it is now the unknown colour.
- **A dialog no longer closes when a text selection ends outside it.** Dragging to select text in a dialog's field and releasing the button a few pixels past the dialog's edge closed the dialog and discarded everything typed into it — most painfully a pasted CA certificate or an API token in the NetBox and Forwarding dialogs. A browser reports that gesture as a click on the backdrop. A dialog now closes on the backdrop only when the press both starts and ends there.
- **Confirming a Japanese conversion with Enter no longer commits the field.** Text is typed in Japanese through an input method, and Enter confirms the conversion it offers — but the page received that key as well. The node, folder, scope and metric pickers selected whatever row was highlighted for the half-typed text and closed; the label field stored the unconverted text as a label; the top-bar search opened the first result; a board or widget name was committed mid-word. Ten fields now ignore Enter and the arrow keys while the input method is composing. This affects macOS (Chrome and Safari) most; Chrome on Windows reports that key differently and was largely unaffected.
- **Four forms that lost or rewrote what you gave them.** Signing in no longer throws away the address you were sent to: a deep link opened without a session showed the sign-in form and then always landed on the shared dashboard, so a link pasted into chat during an incident was lost by everyone who had to sign in first. Settings ▸ Pollers ▸ *Issue token* now updates itself after issuing: the dialog stays open by design, but it went on describing the poller as it was before — still "uses the shared secret", still no **Revoke**, and pressing the button again re-issued without the warning, invalidating the token you had just handed to the site. The event-alert-rule dialog checks *Clears after*, *Fire after* and *within* before saving and says which box is out of range and what it may hold; a cleared box used to be sent as `0`, and the server's refusal arrived as a raw English sentence. And opening a report schedule whose frequency this version does not know no longer rewrites it to daily on Save — the frequency stays unset until you choose one.
- **Troubleshoot no longer offers "Run" to an account that cannot run an analysis.** Starting or cancelling an analysis needs the *Acknowledge alerts* privilege; reading past runs needs only *View*. A Viewer nevertheless saw a Run button on all fifteen tools, *Run analysis* and *Re-run* on every report, *Cancel* and *Retry* on every run, and *Edit* / *Delete* on every scheduled analysis — and each of them failed with "could not start" or a refused save, with no reason given. Those controls are now drawn only for an account that may use them, and the catalogue and the report page say which privilege is missing instead.
- **Two display slips.** A rate or size just under a unit boundary printed as 1000 (or 1024) of the smaller unit — `1000 Mbps` for a gigabit link running at line rate, `1000k` on a chart's axis, `1024 MB` for a memory total one byte short of a gibibyte. The formatters picked the unit first and rounded second; they now round first, so those read `1.0 Gbps`, `1.0M` and `1.0 GB`. And the port-rule dialog's "Stored as …" line, which exists to show what the rules screen will list, always read `—`: it looked the number up under the old field names, which this dialog stopped writing when two-sided rules arrived. The rule itself was always saved correctly.
- **All nodes left open no longer goes stale.** The folder health bars, the node total in the header and the "N need attention" count were read when the page opened and after a change you made, and never again — while the live stream went on recolouring the dots beneath them, so a wall display showed red dots under a green bar. They are now re-read every minute. When the live stream reports that it fell behind — or drops and reconnects, which misses whatever happened in between — the page now re-reads the states it shows instead of ignoring the notice, and keeps the tree on screen while it does; until now a node whose recovery was in the missed part stayed red for as long as the tab was open, because the live state overrules every later read. Also on this screen: a search that fails now says so with a Retry button instead of drawing an empty tree, which under **Needs attention** read as "nothing needs attention"; the header no longer shows the handful of nodes it happened to have loaded as the fleet total when the summary cannot be read; and deleting a folder before its node count has arrived says its member nodes are still being counted instead of "0 member nodes".
- **A node moved, deleted or re-pooled while its folder was still loading no longer reappears in its old folder.** All nodes loads each folder's members as the folder scrolls into view. If you changed something while one of those reads was still on its way, its answer — describing the inventory as it was before your change — arrived afterwards and was kept, and that folder was never asked again: the moved node was drawn under both folders until the page was reloaded. An answer asked for before a change is now discarded, and the folder is read again.
- **Three dialogs on All nodes.** The node pane's **Move…** button did nothing when the selected node was not among the rows the tree had loaded — which is the case for a link that opens a node directly, and for a selection the active filter no longer matches. It now moves the node the pane is showing. **Set dependency** no longer clears an upstream it could not show you: when the dependency map failed to load, the dialog displayed "No upstream" for a node that had one, and pressing Save removed it. The current upstream now stays selected, and the dialog says the map could not be loaded. And **Add node** no longer lets you submit a pool name it has already marked invalid.
- **Three smaller fixes in the inventory tree.** A node released on a folder's "Loading nodes…" or "could not load" row now goes into that folder; those rows are drawn inside the folder and read as part of it, but refused the drop, so the node went nowhere while the folder above stayed outlined. Opening a row's menu from the keyboard (the Menu key or Shift+F10) when that row is scrolled out of view now opens it beside the row; it used to open at the corner of the tree pane. The row buttons (add, edit, delete, open) are now always visible on a touch screen, where there is no hover to reveal them and, on an iPhone or iPad, no long-press menu to fall back on.
- **Five screens drawn with values that did not exist.** The NetBox integration screen used spacing and text sizes defined nowhere, so its gaps and padding collapsed to nothing; the small print on the authentication settings, TLS settings and shared dashboard screens took the size of the text around it; and panes on a node's Flow tab and on the Geo map lost their rounded corners the same way. They now use the spacing, sizes and radius every other screen uses. And the table on a node's **Neighbors** tab stays inside its box and scrolls there, instead of growing to the height of every row and making the whole tab scroll.

## v0.3.26 — Threshold rules on optical light levels fire, a crafted SNMP inform no longer stops trap reception, folder-scoped accounts can no longer change nodes outside their folders, IPFIX records with variable-length fields are recorded, an alert open longer than the history retention survives a restart, a crashed listener comes back

### Improvements

- **A listener that crashes comes back, and every panic is logged and counted.** The poller's syslog, trap, NetFlow/IPFIX and sFlow readers and its flow flusher are started again after a panic, on the same socket, waiting 100 ms and doubling up to 5 s between attempts (`yagra_task_restarts_total{task}`). A single datagram that makes a parser panic is dropped and counted (`yagra_edge_datagram_panics_total{listener}`) instead of taking its reader down. Before, a reader that panicked stayed stopped until the poller restarted, while the heartbeat went on listing the listener as enabled. Both binaries now also write a panic's message through their log — so it reaches the on-disk log and the support bundle, not only the container's stderr — and count it as `yagra_panics_total`. Core does not restart its own tasks, but results dropped because a storage writer has stopped are now counted as `reason="writer_gone"` on `yagra_result_metrics_persist_dropped_total` and `yagra_result_meta_persist_dropped_total` and logged once, where they used to vanish without a trace. Every one of these counters is published at 0 from startup (and `yagra_flow_templates_dropped_total` from the moment the NetFlow/IPFIX listener binds), so an alert on its increase also sees the first one.

### Bug Fixes

- **IPFIX records with variable-length fields are recorded.** An IPFIX template can leave a field's length to each record (it declares 65535), which exporters use for text such as application or interface names. Yagra added 65535 to the record length, so no record from such a template ever fit and every flow from it was silently dropped. Each record's own length is now read. NetFlow v9, which has no variable-length encoding, is unchanged.
- **A flow template with more than 128 fields is ignored instead of being cut short.** The shortened template decoded later records with the wrong layout — wrong addresses and byte counts — and made the rest of the datagram be read from the wrong position. Such a template is now read past and not used; the flows it describes are not recorded, and it is counted as `yagra_flow_templates_dropped_total{reason="oversized"}`. A template record with no fields (an IPFIX withdrawal) no longer stops the templates after it in the same set from being learned. It is counted as `reason="withdrawal"` and removes nothing, because flow export arrives over UDP and a forged datagram must not be able to delete another exporter's template.
- **A device that does not answer the row-name walk is asked again within minutes.** The walk that names memory pools, CPUs and sensors (hourly per node) counted a device that stayed silent as having answered, so the next attempt waited an hour and rules filtered by row name stayed unmatched for that hour. A walk that did not reach every row it wanted, or whose device did not answer, is now retried on the short retry, and whatever names it did get are still used.
- **Threshold rules on an optical light level, and on the chassis temperature the optical probe reads, now raise alerts.** The optical probe's result is marked as saying nothing about whether a device is up, and core skipped the alert engine entirely for such a result — so a rule on `if_rx_power_dbm`, `if_tx_power_dbm` or a Cisco chassis temperature was stored, listed and never checked, and never fired. Its readings are now checked like any other sample; its outcome still never affects a node's up/down state. ⚠️ **Existing rules on these metrics will start firing** for readings already outside their bounds. The neighbour, address, ARP and routing walks run far less often than a node's poll and are still not checked. Upgrade the poller and the core; either one alone changes nothing.
- **A Cisco-style chassis temperature is no longer reported from a transceiver's own sensor.** The optical probe tells a chassis sensor from an SFP's by whether ENTITY-MIB attaches the sensor to a port. When that table could not be read in full — a timeout, a missing column, or a table cut at its row limit — every sensor looked unattached, and each module's own temperature was published as a chassis temperature beside the real one. A poll whose ENTITY-MIB read is incomplete now publishes no chassis temperature at all (a gap in the chart); light levels still map through whatever part of the table was read. Series already stored remain until they age out. The poller counts the reads as `yagra_optical_entity_index_walks_total{result="complete"|"incomplete"}`.
- **An alert open for longer than the alert-history retention period is still restored after a restart.** Pruning deleted every history record older than the retention setting, including the record of an alert that was still open. The next core restart then did not know that alert was open: it fired again as a new alert, and if the problem had cleared while core was down, the incident it had opened in PagerDuty or Jira Service Management was never resolved. Pruning now keeps each check's most recent record while that record is an open alert; everything else is pruned as before. A record already deleted cannot be recovered, so an alert that has been open longer than the setting will fire once more at the next restart. A new index on `alert_history (check_id, at_unix_ms)` is created on upgrade.
- **Renaming a pool no longer leaves it briefly unpolled.** The rename moved every stored reference to the new name, but core's in-memory record of which poller serves which pool kept the old one until each poller's next heartbeat. An assignment pass in that window found no poller for the renamed pool, sent its poller an empty work list and routed its nodes to a subject nothing listens on. Core now updates its record in the same request, as it already did when a single poller is moved to another pool.
- **A trap whose OID is longer than an OID may be is refused rather than stored.** SNMP allows at most 128 sub-identifiers, each at most 32 bits. A trap identity (`snmpTrapOID.0`, or a v1 trap's enterprise) beyond that is now dropped and counted as `yagra_events_dropped_total{reason="parse_error"}`, and a varbind whose name is beyond it is left out while the rest of the trap is kept. Nothing is shortened, because a shortened OID names a different object. A v2c trap that carries no `snmpTrapOID.0` at all now has no trap OID (`null`) instead of an empty string. Upgrade the poller.
- **A database error during network-map derivation no longer empties the map.** If the node list could not be read, the derivation treated the fleet as empty, derived no links, and then deleted every stored link older than fifteen minutes — which, with inputs that change hourly, was all of them, until the next observation changed. If the link overrides could not be read, it ran without them, so a pinned link was deleted and a hidden one was put back on the map. A derivation that cannot read every input now changes nothing and tries again five minutes later.
- **A database error no longer clears a poller-pool coverage alert, or makes a pool action guess.** The coverage check counted nodes per pool while reading the folder tree and the node list, and treated a read error as "no inheritance" or "no nodes": a pool whose nodes all inherit it looked empty and its open "no live poller" alert was resolved, and after a restart one failed read resolved every restored coverage alert. A failed read now changes nothing until a read succeeds. For the same reason, **Poll now** (single and bulk), **covering a pool from another** and **moving a poller to another pool** now answer `500` when the folder tree or node list cannot be read, instead of sending a folder-inheriting node's jobs to the default pool, pinning nodes from other pools, or letting a pool's last poller leave while its nodes still depend on it.
- **A Meraki response whose next-page link repeats a page no longer makes the same devices count many times.** Paging followed a `Link: rel=next` back to a page it had already fetched, up to the 50-page cap, adding the same items each time. It now stops at the first repeated page.
- **The hourly row-name walk no longer makes the next check on the same device get skipped.** The walk ran for up to 20 seconds after a table poll, on top of that poll's time budget, and a check waiting for the device only waits for the budget. The walk now ends within the table poll's budget; a device whose table poll uses all of it gets its row names on a later attempt.
- **`POST /api/v1/discovery/import` refuses more than 1,024 nodes in one request** (`400 too_many_nodes`), the most one sweep can target. It was the one bulk node write with no limit, and a large body held a database connection and a transaction open while it inserted row by row. The WebUI never sends more than one sweep's results.
- **A stored credential damaged in the database is reported as unreadable instead of crashing the check that reads it.** A sealed secret whose stored nonce had the wrong length made decryption panic rather than fail, so the credential health check and `yagra-core verify-secrets` — which exist to name such a row after a restore — stopped on it, and so did building poll jobs for a node bound to it. It now counts as a credential that cannot be opened.
- **`snmp_walk_complete` now reads 0 when an interface poll's name walk is cut short.** An interface poll walks the numbers first and then the interface names and descriptions with what is left of its time budget; only a cut in the first walk used to count. On a large, slow device the second is the one that runs out, leaving new ports unnamed and changed descriptions unrecorded while the gauge read 1. ⚠️ Devices whose name walk runs out on every poll will start raising the walk-incomplete warning.
- **Charting `ifSpeed`, `ifType` or a duplex column as a metric no longer empties that interface column.** When a collection item declared one of those columns as a metric, the poller published the metric and skipped reading it for the interface list, so new ports got no speed, type, duplex or medium. No built-in item does this; an item added in the collection editor could. Both now happen, as they already did for `ifHighSpeed`.

### Security

- **A crafted SNMP inform can no longer stop trap reception.** Acknowledging an inform rebuilt the message, and a message can be built to grow when rebuilt; one such datagram made the reader that received it panic and stop for good — four datagrams stopped all of a poller's trap readers, with no community required unless `YAGRA_TRAP_COMMUNITY` is set. The acknowledgement is now the received message itself with its type changed to Response and error-status and error-index set to 0, the same length as what arrived. The SNMP encoder also returns an error instead of panicking when a message does not fit, which covers core's trap forwarding. Upgrade the poller for reception; core for forwarding.
- **One flow exporter can no longer push every other exporter's templates out of the cache.** Templates were kept in one arrival order for all exporters, 8,192 in total, and one NetFlow v9 datagram could define more than 8,000 of them — so two large datagrams from one source stopped flow decoding for every other device until each re-sent its templates, which exporters do every 1 to 30 minutes. One datagram may now add at most 128 new templates, one exporter address holds at most 512 and makes room from its own oldest, and when the cache is full the exporter holding the most gives up its oldest. Re-sending a template already held costs nothing. Counted as `yagra_flow_templates_dropped_total{reason="datagram_cap"|"exporter_quota"|"global_cap"}`. A flood with forged source addresses can still fill the cache; restrict who can reach the collector port. Upgrade the poller.
- **A folder-scoped account can no longer change or delete nodes outside its folders by id.** Eleven per-node writes checked the permission and not the scope, so an account limited to some folders could — through the API, not the WebUI — delete any node; change its name, profile, credential, labels or pool; move it; set its dependency parent; add a collection item; or add, change or remove its URL or DNS check, and learn from the status code whether an id existed. They now answer `404 node_not_found` for a node outside the caller's folders, exactly as the reads do. Moving a node also refuses a destination folder the caller cannot see (`404 group_not_found`, or `403 out_of_scope` for "no folder"), and a dependency parent outside the caller's folders is refused as `400 parent_not_found`. The routes: `DELETE /api/v1/nodes/{node_id}`, `PUT …/bindings`, `…/group`, `…/parent`, `…/placement`, `…/pool`, `POST …/collection`, and `PUT`/`DELETE …/url-check` and `…/dns-check`. Accounts with no folder restriction are unaffected. Only the core needs upgrading.

## v0.3.25 — Each port's IP addresses in the node Interfaces list, the inventory tree driven from the keyboard, a Huawei part with no temperature sensor no longer reads 2147483647 °C

### New Features

- **The Interfaces list shows each port's IP addresses.** Node detail ▸ Interfaces has a new **IP addresses** column, right of Description, written `192.168.0.1/24`. Every address the device lists on the port is there — secondaries included: the first is shown, **+N** opens the rest in a popover, hovering the cell shows them all, and the dock under the list repeats them — kept to one line on a desktop, with the whole list on hover, and written out in full on a phone, where the column is dropped and the dock is where they are. The column has a filter of its own that searches every address of the port, so `10.221.` finds the SVI carrying that range even when it is a secondary, and `/30` finds the point-to-point links. The addresses come from the hourly IP address walk Yagra already ran for the network map, so nothing new is polled and a change shows within the hour; an address whose mask the device did not report readably is shown without a prefix. `GET /api/v1/nodes/{node_id}/interfaces` gains an `addresses` list on every row (`ip`, `prefix_len` — `null` when unknown), and the MCP `get_node_status` tool returns the same list per interface.

### Improvements

- **The inventory tree can be driven from the keyboard.** In All nodes, select a node or folder and press **↑ / ↓** to move the selection; the detail pane follows once the key comes to rest, so holding a key down scrolls through the tree without reloading the pane at every row. **→** opens a closed folder or steps into an open one, **←** closes an open folder or steps out to its parent, **Enter** opens or closes a folder and opens a node's own page, and **Home / End / Page Up / Page Down** jump through long trees. **Space** adds the current node to the selection bar below the tree or takes it out, **Shift+↑ / ↓** extends that selection the way a Shift click does, and **Ctrl+↑ / ↓** moves without changing it. The **context-menu key** or **Shift+F10** opens the row's right-click menu, which can now be walked with the arrow keys. The whole tree is a single Tab stop — Tab moves past it in one press instead of stopping on every row — and it is announced to screen readers as a tree. Escape clears the selection as before.

### Bug Fixes

- **A Huawei chassis part with no temperature sensor no longer reads 2147483647 °C.** Some Huawei devices — measured on an AC6508 wireless controller — answer the entity temperature column with 2147483647 for every chassis part that has no sensor, and Yagra stored it as a temperature: the node's temperature card read 2147483647 °C and the built-in rule opened a critical alert for each such part. That value is now recognised as "no reading" for this column. It is not stored, charted or checked against any rule, and a per-part alert it raised closes as an ordinary recovery once the device has answered it for the rule's dwell (two polls for the built-in rule), so expect one recovery notification per affected part after the upgrade. A part that merely stops being reported keeps its alert open, so a collection fault stays visible. A reading of 0 °C is still a reading, and points already stored remain in chart history. Only the core needs upgrading.

## v0.3.24 — Filters, sort orders and the inventory search survive a reload, folders closed in the inventory tree stay closed and follow your account, CloudEngine S5735-L stacks show every member's serial, closing a popover with Escape keeps the selected node

### Improvements

- **The folders you close in the inventory tree follow your account.** Which folders are closed in All nodes is now saved with your other account preferences (column widths, the Interfaces chart height, Pinned only), so another browser or machine opens the tree the same way once you sign in. Up to 300 closed folders are remembered; past that, the one closed longest ago opens again. With **Pinned only** on and nothing typed in the search box, the tree now keeps the folders you closed as well — it used to reopen every folder on every visit. A closed folder above a pin still counts that pin in its bar.
- **Saving your own WebUI preferences no longer writes an audit row.** `PUT /api/v1/preferences` changes nothing but your own screen, and it is now sent each time you open or close a folder, so those rows would have filled an audit log that is kept forever. Sign-in and every change to monitoring or to what other people see are audited as before. The preferences document may now be up to 32 KiB (was 16 KiB).

### Bug Fixes

- **The inventory tree's search term survives a reload.** Typing in the search box at the top of All nodes' left pane narrowed the tree, but a browser reload emptied the box and showed the whole fleet again — while the state, kind and pool filters beside it survived. The term is now written to the URL as `?q=` once you stop typing, so a reload, a bookmark or a shared link opens the tree narrowed the same way. **Clear all filters** removes it together with the other filters; the box's own ✕ removes only the term.
- **Filters on Reports, Notification delivery and a node's Neighbors tab survive a reload.** These screens kept their filters out of the URL because two or three tables share each of them and their column names overlap, so a reload threw every filter away — and Reports reopened on Saved reports whichever tab you were on. Each table now writes its filters under its own name (`?schedules.name=`, `?channels.status=`, `?neighbors.proto=`), and Reports writes its tab as `?tab=`. Filters that were already in the URL keep their existing names, so saved links still work.
- **A node's Interfaces, Collection, Events and Flow filters survive a reload, and stay on as you move between nodes.** They were held by the tab alone, so a reload cleared them, and so did selecting another node in All nodes. They are now in the URL under the tab's name (`?interfaces.oper=`, `?events.message=`, `?flow.port=`), which also keeps them apart from the inventory tree's own filters on the same page — the tree's `kind` and the Events tab's `kind` no longer share a name. Picking another node in the tree keeps the tab's filter in force, and the tab's **Clear all filters** removes it. The interface whose charts are open is still not remembered: an interface index names a different port on the next device.
- **Closing a popover, a dialog or the interface chart dock with Escape no longer also clears the node selected in All nodes.** The page and the surface above it both listen for Escape, and which heard it first depended on which had registered last. Once a filter had been changed, the page could hear the press after the popover had already closed, find nothing open, and clear the selection as well. A surface that closes on Escape now marks the key press as handled, and the page leaves a handled press alone.
- **Filters on Users, Audit, Saved findings, Device profiles, Metric sets, Troubleshoot ▸ Runs, the MIB repository and Discovery survive a reload.** Each of these screens kept its filters out of the URL, so a reload showed the unfiltered list again — and for Audit and Saved findings, which filter on the server, re-issued the unfiltered query. They are now in the URL like every other list's. Saved findings also writes its node or folder scope as `?node_id=` / `?group_id=`, as Alert history already did, and opens with the picker showing that scope. The MIB repository's search is `?q=`. Discovery's two tables are `?candidates.…` and `?endpoints.…`; the seen-endpoints table still opens on unmonitored endpoints, and choosing all of them is kept too.
- **A Troubleshoot report's chips and sort, and the sort order on API tokens and Credentials, survive a reload.** Choosing "Level shift" or sorting a report by node, or sorting a table by a column, lasted until the next reload. They are now in the URL (`?filter=`, `?sort=`, `?dir=`, and `?group_by=` / `?show=` on the two reports that have those), and running a report again keeps the chips as they were instead of resetting them.
- **A Huawei CloudEngine S5735-L stack shows every member's serial number.** On these switches (YunShan OS / V600) each member's main board is named after its model and member number, such as `S5735-L8P2T4X-A-V2 1`, rather than `MPU Board N`, so the Overview kept showing only the first member's serial. A main board is now also recognised by where it sits: a board directly in the stack chassis's `MPU slot N`, named with the same number, is member N's. A two-member S5735-L stack shows both serials. The new value appears at the next hourly identity read, or at once with Poll now. On Huawei devices, the poller now also reads the ENTITY-MIB column that says which component each row sits in.
- **A folder closed while the inventory tree is filtered stays closed after the filter is cleared.** Closing a folder with a search term, or a state, kind or pool filter, on worked on screen, but clearing the filter opened it again. The press is now saved like any other. While a filter is on the tree still starts with every folder open, so a folder closed earlier cannot hide a match; pressing it there closes it, and it stays closed after the filter is cleared. Reloading the page with the same search keeps it closed as well, in the same browser tab; opening the same link in a new tab or another browser starts with every folder open, as any new search does.

## v0.3.23 — Set the poller pool, open maintenance and poll every selected node at once, drag several nodes between two rows and have them land there, the node Overview files its metrics by source, Huawei stacks show every member's serial

### Improvements

- **A node’s Overview files its remaining metrics by where they come from.** The single “System (SNMP)” section is now one section per source: **SNMP** (did the agent answer, how far the walk got, what it found, and sysUpTime), one per built-in metric set under that set’s own name (for example “Huawei VRP health” or “Host resources”), and **Other metrics** for collection items with no built-in definition. The **ICMP** section now also charts packet loss beside the round-trip time. A metric already drawn by the URL, DNS or Meraki card, or by Device health, is no longer charted a second time below it — a URL monitor used to show its five card metrics twice, under an “SNMP” heading. The built-in catalog the WebUI ships (`metricCatalog.json`) now carries each metric’s source and metric set, and `GET /api/v1/metric-meanings` (and `get_config(kind=metric_meanings)` over MCP) gains a nullable `family` field naming the probe a check metric comes from.
- **A Huawei stack shows every member’s serial number.** In ENTITY-MIB a Huawei stack keeps one chassis row for the whole stack, holding the first member’s serial or nothing, so a node’s Overview showed one serial or “—”. The serial is now read from each member’s main board (`MPU Board N`, or `SRU Board N` on a wireless controller or small router) and the members are listed in order, so a two-member S6730-H stack shows both. A Huawei device whose chassis row carries a serial no board carries keeps showing that serial. The new value appears at the next hourly identity read, or at once with Poll now. On Huawei devices only, the poller reads one more ENTITY-MIB column.
- **Poll now works on a selection, and is reachable from the inventory tree.** It lived only on a node's detail header, which is the wrong place for it: it is what an operator presses right after editing something in the tree, and after a bulk edit it was the only way to check the change took — one node at a time. The tree's right-click menu now carries it, acting on the whole selection when the clicked row is part of it, and the selection bar's **More…** menu offers it too. What was dispatched is reported below the tree; a shortfall stays on screen. New endpoint `POST /api/v1/nodes/poll` (`{node_ids}` → `202 {requested, dispatched, jobs}`), scoped to the caller's folders and capped at 1000 nodes.
- **Polling a node no longer makes the whole fleet re-resolve its poll configuration.** `POST /api/v1/nodes/{node_id}/poll` counted as a configuration change, so every press of Poll now invalidated the cached monitoring configuration and rebuilt it for every node. A manual poll dispatches a node's existing checks and changes no configuration, so it no longer bumps that signal. Behaviour of the poll itself is unchanged.
- **Maintenance windows and mutes can be opened over every selected node at once.** "This dozen, tonight" rarely follows a folder boundary, so the folder-scoped window could not express it and the per-node one meant a right-click each — and the presets in the tree's context menu silenced only the clicked node even while the same menu offered "Move 20 selected…", so an operator silencing a dozen devices covered one and found out by being paged during the work. The presets now act on the whole selection when the clicked row is part of it and say so in their heading, and the selection bar's **More…** menu carries both. One window (or mute) is created per node. New endpoints `POST /api/v1/maintenance-windows/bulk` and `POST /api/v1/mutes/bulk`, each scoped to the caller's folders, capped at 1000 nodes and answering `{requested, created}`. The release panel still acts on the row it was opened from. The selection bar now appears for an operator who holds only the suppression permissions.
- **The poller pool can be set on every selected node at once.** Re-homing a site onto different pollers rarely follows folder boundaries, so neither the folder-wide pool nor the per-node one served it — and the pool chips in the tree's context menu wrote only the right-clicked node even while the same menu offered "Move 20 selected…". The chips now act on the whole selection when the clicked row is part of it, and say so in their heading; the selection bar gains a **More…** menu carrying the same action. A chip is shown as already-selected only when every node in the selection agrees. New endpoint `POST /api/v1/nodes/pool` (`{node_ids, pool}` → `{requested, applied}`), scoped to the caller's folders and capped at 1000 nodes per request; an omitted or empty `pool` clears the nodes back to inherited.
- **A context-menu item that acts on one node now says which one, while several are selected.** Right-clicking a selected row opens a menu offering "Move 20 selected…" alongside "Edit node…" and "Pin", and those two act on the clicked row only — they have no bulk form, because the edit dialog shows one node's whole binding and a pin is the account's own navigation. They now read `Edit "name"…` and `Pin "name"` whenever a selection is in play, matching what the move items have always done. With nothing else selected the labels are unchanged.
- **Tagging several nodes at once is offered on the selection bar.** It was reachable only by right-clicking a selected row, so an operator working from the bar had no way to discover it.
- **Dragging several selected nodes between two rows now puts them there.** Selecting nodes with Ctrl/Shift and dropping them between two rows appended them to the end of the destination folder instead, so the same gesture answered differently at one node and at several — reordering a group of nodes within one folder was not possible at all. `POST /api/v1/nodes/move` takes optional `before`/`after` fields naming the sibling node to land next to, and writes the whole batch in one statement, keeping the order the nodes were selected in. Omitting both appends as before, so an older WebUI is unaffected. The WebUI no longer calls `PUT /api/v1/nodes/{node_id}/placement`; that endpoint is unchanged and still served for API clients.

## v0.3.22 — Find and delete nodes registered more than once, pin nodes and folders, serial numbers on a node's Overview, Poll now reads identity and row names at once, a core upgrade no longer leaves a chosen remote poller behind

### New Features

- **Find nodes that are one device added more than once, and delete the copies.** A new Nodes ▸ Duplicates screen lists device nodes that look like the same device registered twice or more — at the same address, or at two different ones, such as a router added once by its loopback and again by a LAN address. Nodes that share an address, a serial number, a MAC address in a router's ARP cache or an LLDP chassis ID, or that each list the other's address among their own, are grouped as a likely duplicate. Nodes that share only two weaker signs — the same name, the same CDP device ID, or one listing the other's address — are grouped as to check, and so is any group whose serial numbers or models disagree. A value that more than 8 nodes share is not used, and the screen lists those values. One node per group is marked as the suggested keep (the most depended-on, then the oldest), but nothing is selected for you, and a delete that would remove every node of a group is refused. Deleting uses the same bulk delete as All nodes. The screen needs the manage-configuration permission and shows only the nodes in your folders. The API is `GET /api/v1/nodes/duplicates`, and the MCP `get_config` tool answers the same with `kind=duplicate_nodes`.
- **Pin nodes and folders, and show only what you pinned.** Right-click a node or folder in All nodes and choose Pin, or press Pin in its detail pane. A new "Pinned only" button right of Filter narrows the tree to the pinned nodes, the pinned folders with everything inside them, and the folders above both. Pins belong to your account, so they follow you to another machine, and so does the button's state; deleting a node or folder removes its pins. Any signed-in account can pin, up to 500 pins. The API is `GET /api/v1/pins` plus `PUT` / `DELETE` on `/api/v1/pins/nodes/{node_id}` and `/api/v1/pins/groups/{group_id}` — each pin change is written to the audit log, and a pin on a node or folder outside your scope answers 404.
- **A node's Overview shows its serial number.** A new Serial number row under Model shows the serial the device reports for its chassis in ENTITY-MIB, which the poller reads once an hour together with the OS version. A stack or an SVL pair lists every member, in order, separated by commas. A Meraki device shows the serial it was imported with. A Juniper device is read from Juniper's own MIB first: a Virtual Chassis lists every member by member ID, and any other Junos box shows its box serial (`jnxBoxSerialNo`). A device that keeps a serial in neither place shows "—". A device whose ENTITY-MIB has no class column at all and reports exactly one serial shows that one. The value appears within an hour of the poller being upgraded. `GET /api/v1/nodes/{node_id}` and the MCP `get_node_status` tool return it as `serial_number`.

### Improvements

- **Poll now also reads what is otherwise read only once an hour.** Pressing Poll now on a node — or calling the MCP `poll_now` tool — polled everything except two things the poller reads on its own hourly schedule: the device's identity (its OS version and serial number) and the names of its memory-pool, CPU and sensor rows. A node showing "—" for its OS version stayed that way for up to an hour. Both are now read on the same poll, and the node page reads again 30 seconds after the press, so they appear without reopening it. The next hourly read is counted from that poll. A poller older than core ignores the request and keeps its hourly schedule.
- **A device that answers none of the scalar values in its profile still gets its identity read.** A device whose SNMP agent answers but implements none of the profile's scalar OIDs (sysUpTime and the like) used to be treated like one that did not answer at all, so its vendor, model, OS version and serial number were never read. They are now read on the hourly identity probe. `snmp_up` still reads 0 for such a device, and the SNMP-down rule still fires on it.
- **Device health cards list at most five rows.** A card for a CPU, a sensor or a memory pool used to list every row the device reports — 64 lines for a 64-core host. It now lists the five highest and ends with "and N more".
- **New self-metrics for the fleet-wide traffic reads.** `yagra_vm_read_seconds{read="interface_top"|"interface_delta"|"fleet_throughput"}` records how long the interface Top-N, the interface spikes and drops, and the fleet throughput chart take to read from VictoriaMetrics, and `yagra_vm_fleet_window_secs` the `rate()` window they read with. That window widens to twice the slowest poll interval in the fleet; these say whether that costs anything before it is changed.

### Bug Fixes

- **Upgrading core no longer leaves a chosen remote-site poller behind without saying so.** Core decided which pollers to upgrade a few seconds after it restarted, and a poller that had not sent its first heartbeat yet was not counted: it stayed on its old build while Settings ▸ Upgrade reported the pollers aligned. Core now waits up to 60 seconds for every poller that was ticked. One that has not reconnected by then is sent nothing, is listed as "not connected — nothing sent", and gets an audit log entry; bring it across with the align button once it is back.

### Security

- **Row names are cleaned and capped where core receives them.** A vendor-table row name (a memory pool, a CPU) is device text, and it reaches notifications and alert history. The poller already removed control characters, cut names at 128 characters and sent at most 512; core now does all three itself, for the alert engine as well as for the database, instead of relying on the poller having done it.

## v0.3.21 — Memory, CPU and temperature judged per row with row-name threshold rules, a Neighbors column on Interfaces, new installations poll every 5 minutes, traffic charts no longer go blank on slowly polled nodes

### New Features

- **Memory, CPU and temperature are judged and shown per row — per memory pool, per CPU, per sensor.** A switch reports memory separately for each pool (`Processor`, `I/O`, …) and a chassis a CPU and a temperature per board. Until now an alert fired on the worst of them without saying which, and Device health showed a number that could come from a different one: on a Catalyst 2960S an alert said memory was above 80% (83.9) while the card said 56%, because the alert was about the I/O pool and the card showed the Processor pool. Now each row is its own check with its own alert, named after the row — `cisco_mem_used_pct on I/O above 80 (was 83.9)` — and Device health lists every row by name under its card. The memory card's headline and chart follow the fullest pool. The poller reads the row names from the device once an hour: a Cisco memory pool's own name, a Huawei board's ENTITY-MIB name, and so on. A row whose value is zero (a port on a Huawei stack has no memory of its own) is not listed.
  - **Threshold rules can name the rows they apply to.** Alerts ▸ Metric alert rules has a **Row name** field (`I/O`, `MPU Board *`; `*` matches anything, case is ignored). At the same scope, a rule with a row name wins over the rule for every row for the rows it names, so one pool can be loosened or tightened beside the rule for all of them. A new default rule sets Cisco IOS's `I/O` pool to warn at 90% and go critical at 95%: that pool holds packet buffers the switch pre-allocates, and on a healthy switch it sat at 84% for a week.
  - **API:** `GET /api/v1/nodes/{node_id}/metrics/{metric}?rows=true` returns `rows` (each row's key, name and latest value), and the range read takes `row` to chart one row. Alerts, alert history and the MCP alert tools carry `row` and `row_name`; threshold rules and the configuration bundle carry `row_match`. MCP `query_metrics` returns `rows` and takes `row`. Notification templates can use `{{ row_name }}`.
  - ⚠️ An alert that was open on one of these metrics before the upgrade is resolved on the first poll after it and, if a row is still over its bound, opens again on that row — an external tool (PagerDuty, JSM) sees one incident close and a new one open under a different dedup key. Row names appear within an hour of the poller being upgraded; until then a rule with a row name matches nothing and the rule for every row applies.
- **The Interfaces tab shows what each port is connected to.** A new Neighbors column, between Description and Oper, names the device the port sees over CDP or LLDP, with `+1` when there are more. Click the name to see every neighbor on that port — its port, capabilities and management address — without leaving the list or opening the port's charts.
  - A CDP neighbor is placed by the port's index. An LLDP neighbor is placed only when the device names the port the same way as the interface list does, so a device that reports the port differently (a Junos switch reporting it by number, for example) shows its neighbors in the Neighbors tab only.
  - The list is 120px wider, so it scrolls sideways in browser windows narrower than about 1,260px. The column is not shown on a phone.

### Improvements

- **A new installation polls every 5 minutes instead of every 30 seconds.** Thirty seconds is more than most networks need, and every poll is work for the device and for Yagra. An existing deployment keeps the interval it has stored: the default is written once, when a deployment is installed, and an upgrade does not change it.
  - ⚠️ At five minutes, a node that stops answering is reported down after about 15 minutes (the default rule waits for three missed polls). Where that is too slow, lower the interval in Settings ▸ Monitoring defaults, or on a device profile.
- **Adding a node, or changing a poll interval, takes effect straight away.** The scheduler used to pick either up on its next round, which is one poll interval — up to five minutes at the new default.

### Bug Fixes

- **Traffic charts, IN/OUT and traffic rankings no longer go blank on nodes polled every 5 minutes or less often.** A rate was always worked out over the last 5 minutes, and a window that holds fewer than two polls has no rate: on a node polled every 10 minutes the Interfaces tab drew five minutes of traffic and five minutes of nothing, and IN/OUT read "—". The window now holds at least two of the node's polls — on the Interfaces tab, a node's rate charts, the utilization heatmap, Top interfaces, fleet throughput, traffic spikes and drops, and interface utilization alerts. A deployment polling every 150 seconds or faster sees no change.
  - **API:** the `window` of `GET /api/v1/metrics/interface-delta` (and `window_secs` of MCP `top_interfaces`) is widened to at least twice the slowest poll interval in the fleet, because a shorter window has nothing to compare.
- **Interface utilization alerts and alerts on computed metrics (memory and disk used %) wait for as many polls as their rule says.** They are evaluated once a minute, and their breach count counted minutes, so on a node polled every 5 minutes "3 breaches" was met by one poll read three times. On a node polled less often than once a minute the count now covers that many polls; faster nodes keep counting minutes, as before.
- **Flapping is detected on slowly polled nodes.** A check counted as flapping after 5 state changes within 10 minutes, which cannot happen when polls are 5 minutes apart. The window is now 20 polls long, and never shorter than 10 minutes.
- **A folder's ▼ in Nodes ▸ All nodes now works while the tree is filtered.** With a search term, or a state, kind or pool filter, pressing ▼ beside a folder changed nothing on screen. It also quietly collapsed or expanded that folder in the unfiltered tree, which showed once the filter was cleared. Now the arrow opens and closes the folder while the filter is on. Each new filter starts with every folder open, and clearing the filter brings back the tree as you had it.

### Security

- **rustls is updated to 0.23.45 (RUSTSEC-2026-0285).** Version 0.23.40 accepted a TLS 1.3 handshake message sent at the wrong encryption level — a message that should have been encrypted, sent in plaintext in the same record as the one before it. The handshake itself stays authenticated, so this could not be used to alter or complete one. It applies to the TLS connections core and the pollers make through rustls.

## v0.3.20 — Folder paths and Members open what they name, pings no longer wait behind SNMP, slow SNMP devices keep their interface data, Huawei OS version despite a slow patch table

### Improvements

- **The folder path over a node's name now opens those folders.** In Nodes ▸ All nodes, each folder in the path above a node's name (`Japan / Ehime / …`) opens that folder in the right-hand pane, and each row under a folder's **Members** opens what it names. **Members** now lists the folder's subfolders above its nodes, each with how many nodes it holds. A folder's own title opens its parent folders the same way. On the standalone node page, a folder takes you to All nodes with that folder open.

### Bug Fixes

- **A slow SNMP device now gets up to half its poll interval to read its interface table.** An interface poll is two reads — one for traffic counters, port status and the like, one for port names — and each used to get 16 seconds whatever the poll interval, checked only between columns. A switch polled every minute that needed 20 seconds therefore lost several columns on half its polls. Now one time budget covers the whole interface poll: half the poll interval, at least 16 and at most 150 seconds (30 seconds at a one-minute interval). The counters read gets the first three quarters of it and the names read the rest, and a read that reaches its deadline stops before its next request even part-way through a column, keeping the rows it already has. ⚠️ At an interval of 32 seconds or less, and for **Poll now**, the counters read now gets 12 seconds instead of 16. A poll waiting for an earlier poll of the same device now waits up to that device's budget plus 15 seconds when the interval is over 90 seconds (it was capped at 60). A poll that read every column is no longer reported as incomplete (`snmp_walk_complete` = 0) just because its last page arrived after the deadline. For a device too slow for any budget, a longer poll interval is still the direct fix — at 300 seconds it gets 150.
- **A slow SNMP device no longer loses a whole column of data to one late reply.** The poller reads each column of an SNMP table (traffic counters, port status, CPU and so on) a page at a time. One page answered later than the two-second timeout used to throw away the whole column — including the pages already read — and two such columns in a row made the poller treat a device that was answering as silent and stop reading it for that poll. Now a page that goes unanswered, on a device that has already replied during that poll, is asked once more, and rows already read are kept even if the column then fails. A device that does not answer at all is still given up on as quickly as before. For operators reading the poller's own metrics: `yagra_snmp_page_retries_total{result="recovered"|"failed"}` counts the re-sent pages. SNMPv3 devices do not retry yet.
- **A device whose SNMP polls run long no longer loses its ping checks.** The poller talks SNMP to one device one request at a time, and the ping check used to wait in that same queue. On a device whose SNMP polls took longer than the poll interval, pings that waited too long were thrown away — about a third of them on one 229-port switch — so the node's reachability and round-trip-time charts had gaps. Pings no longer wait for SNMP on the same device. For operators reading the poller's own metrics: `yagra_poll_phase_seconds` now records an ICMP poll's wait under `phase="wait_permit"` instead of `phase="wait_device"`, and each poll's log context carries a `kind` field naming the check.
- **Huawei switches whose patch table answers slowly now show an OS version.** On a Huawei VRP 5.170 switch (S5731, S6730), the table of running patches can take more than two seconds to answer. The hourly read gave up after two seconds, so the node's **OS version** row stayed empty for good. The poller now waits up to five seconds for that table. When the table still does not answer, the node shows its version without the patch part — for example `5.170 (V200R021C00SPC100)` — instead of nothing. A version already shown with its patch is not replaced by the same version without it; a different version (after an upgrade) does replace it.

## v0.3.19 — OS version on the node Overview, Nodes ▸ Reclassify, bulk node delete, Discovery skips devices already in the tree, fast IP-range filing

### New Features

- **A device's OS version on its node Overview.** Nodes ▸ a device ▸ Overview has a new
  **OS version** row under Model — `15.0(2a)EX5` on a Catalyst, `v7.2.6,build1575,230926 (GA.F)` on
  a FortiGate, `V600R024C00SPC100 [V600R024SPH120]` on a Huawei firewall running YunShan OS, where
  the bracketed part is the patch that is running. The poller reads it over SNMP from wherever that vendor keeps it — a vendor MIB,
  ENTITY-MIB, or the `sysDescr` string — using a table copied from LibreNMS's OS definitions, and
  re-reads it once an hour, so an upgrade shows up within the hour. A device the table does not
  cover, or one that reports no version, shows `—`; a version that has been read stays in place if
  a later read fails. The same value is `os_version` on `GET /api/v1/nodes/{node_id}` and on the
  MCP `get_node_status` tool.
  ⚠️ Nodes polled by a poller older than this release show `—` until that poller is upgraded.
- **Nodes ▸ Reclassify: run the classification rules again on nodes already in the tree.** Until now
  the rules only chose the profile Discovery suggests on import, and nothing could apply a corrected
  rule to a node that already existed. The new screen lists every device node whose profile differs
  from the one the rules now choose, with the rule that chose it and the sysObjectID and sysDescr it
  ran on. Tick nodes and **Apply to selected** moves them — a confirmation says what changes with a
  profile — or **Keep current profile** locks them so they are not listed again. Picking a different
  profile in a node's Edit dialog ticks the new **Keep this profile when classification rules
  change** box for you. Nothing is applied automatically, and no existing node starts locked.
  Devices are identified by the poller's hourly SNMP probe, so the list fills in within an hour of
  upgrading; nodes polled by an older poller stay "not identified yet".
  API: `GET /api/v1/reclassify`, `POST /api/v1/reclassify/apply` and `POST /api/v1/reclassify/lock`
  (ManageConfig, limited to the caller's folders); `profile_locked` on `GET /api/v1/nodes/{node_id}`,
  on `PUT /api/v1/nodes/{node_id}/bindings` (absent leaves it unchanged) and on the configuration
  bundle's nodes. MCP: `get_config(kind="reclassify")`, and `profile_locked` on `get_node_status`.
- **Delete every selected node at once.** In Nodes ▸ All nodes, with several nodes selected
  (Ctrl / Shift click), right-clicking one of them now offers **Delete N selected…**, and the
  selection bar has **Delete…**. Until now Delete removed only the row that was right-clicked,
  whatever else was selected. The confirmation names the nodes, and if some could not be deleted —
  already gone, or in a folder you cannot see — it says how many of how many went. Right-clicking a
  row outside the selection offers **Delete "name"…** for that row alone.
  API: `POST /api/v1/nodes/delete` (`{ node_ids }` → `{ requested, deleted }`, at most 1000 ids,
  ManageConfig, limited to the caller's folders).

### Improvements

- **Discovery greys out devices that are already in the node tree.** In Nodes ▸ Discovery, a
  candidate whose address is already a device node is shown muted with an **In tree** badge. It
  cannot be ticked, and its Folder column names the node it already is, linked to that node. A node
  in a folder you cannot see is shown as "Monitored in a folder you can't see", without its name.
  URL and DNS monitors at the same address do not count — they store a resolved address, and the
  device itself can still be imported. The *Seen on the network* card no longer offers **Monitor**
  on an endpoint that is already monitored.
  API: `GET /api/v1/discovery/scan/{id}` gains `existing`, one entry per candidate already in the
  inventory, with `nodes` (the id and name of each one you can see) and `outside_scope`. The MCP
  `get_config(kind="discovery_scan")` tool returns the same list. The import responses gain
  `skipped_existing`.
- **Filing imported devices by IP range is fast with many ranges.** Finding the folder whose range
  holds an address compared every range with every other one, so a deployment with thousands of
  NetBox ranges spent seconds on each address — importing 64 devices against 2,618 ranges took about
  fifteen minutes, with nothing on screen meanwhile. The whole batch now takes tens of
  milliseconds. The answers are unchanged, including an address two folders claim equally. Move by IP
  range gets the same fix.
- **Discovery previews folders one request at a time, and Import says it is importing.** While a
  sweep ran, every newly found candidate re-sent the folder preview for every address still waiting
  on an answer, so the requests piled up. Now one runs at a time, and the next one carries whatever
  arrived meanwhile. The import button reads **Importing…** until the server answers.
- **Nodes that share a name in one folder show their address.** When a folder holds two or more
  nodes with the same name, the tree shows each one's address after its name. Hovering any node's
  name shows its name and address.
- **Adding a device at an address that is already monitored warns first.** Nodes ▸ Add node looks
  the address up before creating a device node. If a device or Meraki node is already there, the
  dialog names it, with a link, and offers **Add anyway**. URL and DNS monitors at that address do
  not count. The API does not refuse duplicates: `POST /api/v1/nodes` is unchanged.
  API: `GET /api/v1/nodes` accepts `address` — one exact IP address, compared as an address, so
  `2001:DB8::1` finds `2001:db8::1`; a value that is not an IP address is `400 invalid_address`. The
  MCP `list_nodes` tool accepts the same `address`.
- **Deleting nodes no longer slows down as the network map grows.** Each deleted node made the
  database read the whole network-map link table, and the table of endpoints seen on the network,
  once. On a test database with 50,000 nodes and 100,000 links, deleting 1,000 nodes at once went
  from about six seconds to about a quarter of a second. Migration `0115` adds the two indexes on
  upgrade.
- **The *Seen on the network* card shows Monitor only to someone who can use it.** Without the
  permission to change the monitoring configuration, the button is no longer drawn greyed out; the
  card already says which permission is needed.

### Bug Fixes

- **Importing the same sweep twice no longer creates duplicate nodes.** `POST /api/v1/discovery/import`
  used to insert a second node at an address already in the inventory, and one of the two never
  received syslog or flow attribution. It now skips those rows, still answers `201`, and reports how
  many in `skipped_existing`; `created` counts only what was added, and `filed` counts only rows that
  were created. A request whose every row is already in the tree is `201` with `created: 0`.
  Adding a node by hand (`POST /api/v1/nodes`) is unchanged, and duplicates created earlier are left
  as they are.
- **Built-in classification rules no longer file devices under the wrong profile.** Replaying
  LibreNMS's 182 recorded devices through the rules found Cisco FTD filed as an ASA, AireOS and
  Catalyst 9800 controllers and ASR, ISR and Catalyst 8000 routers filed as Catalyst switches,
  Juniper SRX and vMX as EX, an NE8000 as a CloudEngine switch, Aruba and Ruckus wireless controllers
  as switches, Alcatel-Lucent OmniSwitches as Nokia SR routers, and ArubaOS-CX, Dell Networking OS
  and Eaton UPSes as Generic SNMP. Nine rules are corrected and seven added, with two new profiles:
  **Alcatel-Lucent OmniSwitch** and **Ruckus wireless controller** (Standard SNMP only). A PAN-OS
  device answering exactly `1.3.6.1.4.1.25461` now matches its rule. This changes what Discovery
  suggests; nodes already in the tree are not moved — see Nodes ▸ Reclassify.
  ⚠️ A built-in rule you edited or disabled is left as you left it, and is not corrected. Rolling back
  to an older release restores the old rules, and upgrading again does not correct them a second time.
- **Deleting a node while its poll results or events are still arriving no longer loses other
  nodes' data.** Interface details from polls and passive events (syslog, traps, webhooks) are
  written many nodes at a time. A row still naming a node deleted a moment earlier failed the whole
  write, so every other node's interface updates or events in it were lost, with one warning in the
  log. Now only the deleted node's interface rows are dropped and the rest are written; an event is
  still stored, with the node, rule or source it named cleared. Dropped interface rows are counted in
  `yagra_interface_upsert_rows_total{outcome="node_gone"}`.

## v0.3.18 — MCP is served by default, a VPN sessions widget, network traffic on Yagra health, a truncated SNMP walk raises a Warning, and metrics carry their units

### Breaking changes

- **The MCP tool surface at `/mcp` is now served by default** (ADR-028 Inc.3). `YAGRA_ENABLE_MCP`
  became an opt-**out**: a fresh install serves `/mcp` from its first boot, and a deployment that
  never set the variable starts serving it after this upgrade — where it previously returned 404.
  To keep it off, set `YAGRA_ENABLE_MCP=false` for core (in `~/yagra-deploy/.env` for the deploy
  composition) and restart. Core now logs which of the two it did on every start, so you can read
  the answer out of `docker compose logs core` rather than probing the port.
  ⚠️ **What this does and does not open.** `/mcp` shares the API port and the same bearer gate the
  REST API on it already has; it is authenticated unconditionally, including when the public
  dashboard is on, and every tool applies the same permission and group scope as the REST route it
  mirrors. No tool returns a credential and none configures a network device. A deployment that has
  minted no API token therefore exposes nothing new — the change is that an AI client can be pointed
  at Yagra without an operator first finding an environment variable in a file that in-place
  upgrades replace.
  The `Host`-header allowlist is unchanged and still empty by default (`YAGRA_MCP_ALLOWED_HOSTS`).

### New Features

- **A dashboard widget for VPN sessions.** Dashboard ▸ Customize ▸ Add widget ▸ Performance ▸
  **VPN sessions** plots up to six VPN concentrators side by side: the connections on each right
  now, and the last hour (or 6h / 24h / 7d) under them.
  You do not pick a metric — the widget reads whichever one each device reports, trying
  `cisco_ra_sessions` (Cisco ASA and Firepower), then `fortinet_sslvpn_users` (FortiGate), then
  `panos_gp_active_tunnels` (Palo Alto).
  ⚠️ **Those three do not measure quite the same thing**, so each number carries its own unit —
  `148 sessions` beside `74 users` — rather than being presented as one measurement taken twice.
  A selected device that reports none of them is named under the chart instead of being dropped from
  it, and so is one whose metric list could not be read: "reports no VPN session count" and "could
  not be read" are different sentences, because they are different facts.
  **No new collection is involved.** These metrics have shipped in the built-in
  `Cisco remote-access VPN`, `Fortinet VPN` and `Palo Alto sessions/VPN` templates for some time,
  and an ASA is bound to the first of those automatically from its sysDescr — so on an existing
  deployment the numbers are already there and this is the screen that shows them.
- **Yagra health now draws network traffic, and separates what core and the pollers send each
  other from everything else.** Every host section on Settings ▸ Yagra health gains two cards:
  **Network**, the traffic in bits per second, and **Cumulative traffic**, the bytes moved since the
  start of the chosen window. Both draw sent above the line and received below it — the same way up
  as the Interface traffic widget — and both split it in two — **Core ⇄ poller**, the bus traffic between Yagra's own components, and **Other**,
  everything else that crossed the interface.
  ⚠️ **What is counted.** The interface side counts the host's physical network interfaces when it
  has any, otherwise every interface except loopback — so for a component running in a container,
  which core always does, the figure is that container's own traffic, not the whole server's. The
  Core ⇄ poller side counts message contents only; protocol and TLS overhead are not in it, so they
  land in Other.
  The charts fill in from the upgrade onward. A poller still running an older release shows empty
  network cards until it is upgraded too. `GET /api/v1/system/hosts/{instance}/metrics/range` gains
  a `network` object, in which each point is the bytes moved during one step of `step_secs` seconds
  — not a per-second rate and not a running total. The series behind it are four new counters,
  `yagra_host_{net,bus}_{rx,tx}_bytes_total`.
  ⚠️ **Known issue on an active/passive pair** (`docker-compose.ha.yml`): both cores write their
  samples to the same `core` series, so the core section's two network cards overstate traffic.
  A single-core deployment — the default — is unaffected. A later release separates the two.
- **A node whose SNMP walk is being cut short now says so, instead of reading green.** A device with
  many ports can be slow enough that the interface walk spends its whole budget before it asks for
  the metric columns at all — the oper status, the traffic counters, the error counters. Nothing
  reported that: the poll returned successfully, the node stayed `Ok`, and the missing metrics were
  indistinguishable from metrics the agent does not implement. Measured on a 229-port switch, 17 of
  its 18 configured columns went unasked for 14 days while its Interfaces tab read **"0 / 229 up"**.
  Pollers now emit **`snmp_walk_complete`** (1 = every column was asked for, 0 = the walk ran out of
  time first), and a new built-in rule raises a **Warning** after three consecutive incomplete polls.
  ⚠️ **On upgrade, any deployment that already has such a device will see this Warning appear.**
  That is the point — it was always true, just invisible. `0` does not mean the device is down;
  it usually means the device answers SNMP too slowly for the number of ports it has, and the fix
  is on the device. The rule is a normal threshold rule and can be retuned or deleted like any
  other (Settings ▸ Alert rules).
  A node whose SNMP agent does not answer at all reports no value here, so it raises only the
  existing SNMP-down alert — not this Warning beside it as a second incident for the same fault.

### Improvements

- **Metrics now carry their units on screen.** A node's Overview showed `icmp_loss_pct` as `0`,
  `icmp_rtt_ms` as `2` and `huawei_mem_usage` as `14` — a percentage, a millisecond reading and
  another percentage, all rendered exactly like a count of things. They now read `0%`, `2 ms` and
  `14%`, and the counts say what they are counting (`28 users`, `2,342 sessions`, `0 tunnels`).
  The same units appear on the Collection tab and in the chart hover readout, and a metric known to
  be a percentage is now drawn against a 0–100 axis wherever it appears, not only when it happened
  to land on a Device health card.
  Units are a hand-written table of all 108 metrics, never guessed from the metric name — a rule on
  `_pct` / `_ms` would miss `huawei_cpu_usage` and `huawei_mem_usage`, which are percentages with no
  suffix at all. A metric whose unit genuinely varies per row or per model keeps no unit and says
  why in its description (`ent_sensor_value` carries temperature, voltage, current, RPM and optical
  power on one name; MikroTik reports °C on some models and tenths of a degree on others).
- **Sixteen metrics whose stored number is not the number to read are now converted.** Memory and
  swap totals reported in kilobytes or raw bytes showed as `16,331,908`; they now show as `15.6 GB`.
  Load averages, which SNMP reports multiplied by 100, showed as `100`; they now show as `1.00`.
  ⚠️ **A threshold rule is still written in the metric's stored unit.** The card reads `15.6 GB`
  while the rule for it takes `16000000`, and `1.00` while the rule takes `100`. This was already
  true of device uptime; it is now true of these as well. Existing rules are unaffected — nothing
  about how a bound is evaluated changed, only how the current value is printed.
- **The `/api/v1/metric-meanings` response (and the `get_config(kind=metric_meanings)` MCP tool)
  now carries `unit` and `unit_kind`**, so an AI client reading a bare metric name gets the same
  fact the screen shows. `unit` is always the unit the value is **stored** in — the one a threshold
  bound and a `query_metrics` result are in — which for the sixteen metrics above is not what the
  WebUI displays; `unit_kind` says which of `symbol`, `counted` and `scaled` it is.
- **A node's Overview now says why it is in Warning.** The Active alerts list on node detail
  rendered the severity word and a timestamp and nothing else, so a node sitting in Warning gave
  no way to learn what was wrong without leaving its page for Alerts ▸ Active. It now carries the
  same "what fired" text those screens do — the metric, the bound it crossed and the sample that
  crossed it (`cisco_mem_used_pct above 80 (was 83.9)`), plus the port for a per-interface alert.
  Nothing new is fetched: the node-status response already carried all of it.
- **A breach reads as a number a person can read, in both languages.** The observed sample and the
  bound were interpolated raw, so a memory percentage printed as `83.86047908238002`; both are now
  rounded, with an SI suffix for large values. The direction was printed as the wire token, so a
  Japanese screen read `above 80`; it is now localized and follows Japanese word order
  (`80 を上回る`). This applies everywhere the text appears — node detail, Alerts ▸ Active and
  Alerts ▸ History.

### Bug Fixes

- **The Interfaces tab no longer reports "unknown" as "down".** The header counted ports whose
  `ifOperStatus` is 1 and printed everything else as the denominator, so a node with no oper-status
  data read "0 / 229 up" — identical to a switch with every port dead. Ports with no answer are now
  counted separately and shown as "· N unknown". A node where every port has a known state looks
  exactly as it did.

## v0.3.17 — A node can be renamed and carry Notes, nodes and folders carry tags that are inherited down the tree and reach PagerDuty and JSM, every section and node tab returns to where you left it, and the inventory tree paints without waiting

### New Features

- **A node can be renamed.** Until now `Edit node` could change everything about a node except what
  it is called — there was no API for it either — so fixing a typo or following a renamed device
  meant deleting the node and creating it again, which changes its id and therefore leaves its
  metric history and its alert history behind. The name is now a field in that dialog, and nothing
  in the product overwrites it: no poll, no discovery sweep, no classifier.
- **A node can carry Notes.** Free text an operator writes for whoever touches the device next —
  "in the ceiling void above the east corridor, needs a ladder", "replacement scheduled". Shown at
  the top of the node's Overview tab, and readable over `/mcp` through `get_node_status`, so an AI
  assistant diagnosing an incident reads the standing context before calling anything a fault.
- **Nodes and folders can carry tags, and they reach PagerDuty and Jira Service Management.** A tag
  is a single label — `JAPAN`, `core`, `松山本社` — not a `key=value` pair, and a node can carry as
  many as it needs, unlike an inventory folder of which it has exactly one. They are edited per node
  in `Edit node`, and applied to many at once from the inventory tree's right-click menu
  (`Tag N selected…`), which **adds to** what each node already carries rather than replacing it.
  On the way out they ride in PagerDuty's `payload.custom_details.yagra_tags` (a list) and in JSM's
  own `tags` field, so "page the Japan rota for anything tagged `JAPAN`" is written once in those
  tools' own routing rules. A `{{ tags }}` variable is available in notification templates —
  `{{ tags | join(', ') }}` to print them, `{% if 'JAPAN' in tags %}` to branch on one.
- **A tag on a folder reaches every folder and node inside it.** Put `JAPAN` on the Japan site and
  every device under it carries it — including ones discovered next month, which is what a one-time
  bulk edit cannot do. It is resolved on every read rather than copied onto each node, so moving a
  folder or editing a parent takes effect immediately instead of leaving stale copies behind. A
  device that should be the exception can refuse an inherited tag from its own `Edit node` dialog,
  and refusing one on a folder takes it away from that folder's whole subtree. The node's Overview
  tab and the folder's detail pane both show which tags are the thing's own and which came from
  above.

### Improvements

- **`nodes.tags` finally has a way to be filled in.** The column and three readers have existed
  since the first migration, but nothing except a config-bundle import could write to it — so the
  threshold and maintenance-window scopes that match on a tag could never match anything on a
  deployment that had not imported one. Those two scopes are still not offered for *new* rules
  (a folder group supersedes them there), but existing tag-scoped rules now have tags to find, and
  they match what a node **effectively** carries — its own plus everything its folder chain
  supplies.
- **Editing a node from the split view updates the row beside it.** On `Nodes ▸ All nodes`, saving
  the edit dialog from the right-hand pane refreshed the pane and left the tree on the left showing
  the previous values. Already true for the poll pool; it would have been far more visible for a
  name.
- **A section tab returns to the screen you left, not to its first page.** Pressing **Dashboard**
  always opened Shared dashboard even if you had spent the morning on your own board, and
  **Settings** always opened Yagra health out of sixteen screens. Each tab now goes back to the
  last screen you visited in that section, filters included — and a narrowed list still shows
  **Clear all filters**, so it says why rows are missing. Remembered for the browser session only.
  A node's detail page is deliberately not remembered: **Nodes** returns to the menu item you
  chose, not to one device. The logo stays a fixed way home.
- **Moving from one node to another keeps the tab you were on.** Opening **Interfaces** on a switch
  and then picking the next switch put you back on Overview every time, so comparing one tab across
  a rack meant re-clicking it on every device. The tab you last selected is now what a node opens
  on, for the rest of the browser session. A `?tab=` link still wins, so shared links and reloads
  are unchanged — and a node that does not have that tab (a URL monitor has no Interfaces) still
  falls back to Overview without forgetting your choice.
- **The dashboard opens on the board you were last looking at.** With more than one board, returning
  to a dashboard always reset you to the first one. Remembered per dashboard and per browser
  session; nothing about the saved board layout changes.
- **Discovery starts from your last sweep.** The target range, the credentials to try, the poll pool
  and the "try SNMP when ping fails" switch are pre-filled from the last scan you started, instead
  of a hardcoded `192.168.1.0/24` and an empty pool. A credential or pool that has since been
  deleted is dropped rather than carried; if none of the remembered credentials still exist, every
  SNMP credential is selected as before.
- **Both maps keep where you panned and zoomed to.** Stepping from the network or geographic map to
  a node and back re-fitted the whole diagram. The position is kept for the browser session;
  **Fit to view** still resets it, which is also the way to recover a position saved on a
  differently-sized window.

- **The inventory tree paints as soon as the folder list arrives, instead of waiting for all three
  of its startup requests.** Opening **Nodes ▸ All nodes** fetched the folders, the per-folder health
  rollup and the fleet totals and waited for the slowest of the three before drawing anything — and
  the member fetch waited behind that too. The folders and their members now arrive first and the
  health bars and counts fill in a moment later. On a deployment with a thousand folders the rollup
  is the slow one by construction: it scans the whole node table, and adds a fleet-wide metrics query
  whenever any node has not been polled yet.
- **API and asset responses are now compressed.** Nothing served by the WebUI container carried a
  `Content-Encoding`, so a thousand-folder inventory pulled roughly 600 KB of JSON per page load and
  a cold browser cache pulled a further 1.2 MB of JavaScript, all uncompressed. Measured on a
  1,000-folder / 10,000-node deployment, the folder list drops from 312 KB to 13 KB and the
  per-folder rollup from 107 KB to 4 KB. Most noticeable on a deployment reached over a VPN or a WAN.
  Session endpoints (`/api/v1/auth/*`) and the MCP surface are deliberately excluded.
- **A folder's members load a little cheaper.** The per-folder read now returns each row's position
  in the tree with the row, instead of asking a second query for the order of the rows it had just
  read — one fewer database connection held per request on the busiest read in the product. The
  ungrouped bucket, which the tree fetches on every render, now uses an index instead of scanning
  the whole node table.

### Bug Fixes

- **A config bundle can no longer carry a node tag map that makes the node unreadable.** The
  bundle's `nodes[].tags` was an untyped JSON value, so a bundle could declare it as an array — a
  shape the node reader cannot decode, which would have failed every query that touches that row
  (the node list, the alert engine's config rebuild, the scheduler's sweep) rather than just the
  tags. It is now typed as a string map and a wrong shape is refused at import.
- **Fixed: the node's Flow tab ignored the time window every other pane shares.** Picking 24h on
  Overview or Interfaces and then opening Flow silently went back to the default hour, because that
  one pane kept its own window. Flow now reads the same window as Overview, Interfaces, Collection
  and the DNS pane.
- **Fixed: if the per-folder health rollup failed, the inventory tree silently stopped loading any
  members.** The failure was substituted with an empty set of counts, which is indistinguishable from
  the valid answer "every folder is empty" — so no folder was ever asked for its contents, and the
  whole inventory read as empty with nothing on screen saying why. The tree now distinguishes "not
  answered" from "answered: zero" and loads members either way.

## v0.3.16 — A folder carries the IP ranges in use at it and Discovery files each device into the one whose range holds it, a folder's contents sort by name from the right-click menu, every search box clears itself from a ✕, and the Interface traffic chart draws transmit above the line

### Breaking changes

- **`POST /api/v1/discovery/import` now enforces group scope.** It previously declared itself
  admin-only and unscoped, which was never true: `manage_config` is held by Operator, and an
  Operator can be restricted to a set of folders. Such a caller naming a folder outside their scope
  used to get `201`; they now get `404`. Unrestricted callers are unaffected. This had to change
  before filing by IP range could ship — without it the server would have picked a destination
  folder from a table the caller is not allowed to read.

### New Features

- **A folder can be given the IP ranges in use at it, and Discovery can file each device it finds
  into the folder whose range contains its address.** A folder could already carry IP ranges, but
  only a NetBox sync could put them there — so on a deployment without NetBox the field was
  unreachable, and with it the "aim a sweep at this site" command and the "move these nodes by IP
  range" dialog. The group dialog now has an **IP ranges** section: add a range and a name for it,
  and it is stored. Host bits are allowed, so `192.168.1.5/24` is accepted and stored as
  `192.168.1.0/24`. IPv4 and IPv6 are both accepted.
  With that in place, the Discovery import gained **File each device by its IP range**, and it is
  **on by default** where a folder carries a range: every device goes into the folder whose range
  contains its address instead of all of them landing in one folder. The **Folder** column on each
  row is a picker, so a device that belongs somewhere else is one click to redirect — including to
  the tree root — and a row nobody touches stays the range's answer. The candidate list gained a **Folder** column showing where each device will land
  **before** the Import button is pressed, and the message afterwards says how many were filed by
  range and how many fell back.
  - A device no range covers, or one that **two folders claim equally well**, goes into the folder
    chosen for the sweep — the tree root when none was chosen. The import never fails because of an
    address. The two are counted separately in the result, because "outside every range" and
    "inside two ranges" are different facts and only the second is something to go and fix.
  - Ranges a NetBox sync maintains are listed in the dialog but cannot be edited or removed there;
    they are marked **From sync**, and a range the sync owns is refused by name rather than silently
    dropped. Clearing the section removes only the ranges typed in by hand.

- **Right-click a folder in the inventory tree to arrange its contents in name order.** The tree's
  order could only be changed by dragging, and new folders and nodes are appended as they are
  created, so a long-running deployment drifts into registration order. **Sort ascending** and
  **Sort descending** now sit on a folder's right-click menu and renumber that folder's direct
  children in one request. Subfolders and member nodes are ordered within their own groups, so
  every folder stays above every node whichever direction is chosen. Names are compared without
  regard to case, so `SW-01` and `sw-02` fall next to each other. Folders deeper down are not
  touched — the command acts on the folder that was clicked. It needs the same privilege as the
  rest of the tree's editing (Operator and up), and it is the **stored** order, so everyone sees
  the result.
  - ⚠️ **There is no undo.** An order somebody arranged by dragging is replaced, and the old one is
    not kept anywhere.
  - ⚠️ **On a deployment that syncs folders from NetBox**, the sync rewrites subfolder order to
    name-ascending on every cycle, so a descending sort of *subfolders* is undone the next time it
    runs. The nodes inside a folder are not touched by the sync and keep whatever order was set.
  - ⚠️ The top level of the tree cannot be sorted — there is no folder row to right-click.
- New endpoint `POST /api/v1/node-groups/{id}/sort`, body `{"direction": "asc" | "desc"}`,
  answering `204` (`404` for a folder that is not there). Requires `manage_config`. It does **not**
  bump the configuration generation: the tree's order is display order and no poll-spec, alert,
  pool or topology rebuild reads it.

### Improvements

- **Every search box can now empty itself: while it holds anything, a ✕ sits at its right edge.**
  Eleven boxes across the WebUI gained it — the top bar's global search, the node tree's search, the
  node / scope / folder / metric pickers, the widget catalog, the collection editor's catalog
  search, and the three boxes a column filter draws (the free-text term, the comma-separated value
  set, and the "find an option" typeahead). Pressing it leaves the caret in the box, so a popover
  stays open and you can type again straight away.
  - Before this, whether a box could be emptied depended on the browser: four of them relied on the
    clear button Chrome and Safari draw for a search field, which Firefox does not draw at all, and
    the rest had nothing. Escape has never cleared a search box and still does not — inside a
    popover it means "close", and a single key with two meanings is worse than a button you can see.
  - The ✕ clears **that box and nothing else**. On the node tree it leaves the state / kind / pool
    filters alone (**Clear all filters** in the action row is still the control that means all of
    them), and inside a column filter it clears the term while leaving the regex and exclude
    settings — the ✕ beside the closed filter trigger is the one that drops the whole condition.
  - It is not a tab stop: Ctrl+A then Delete already empties a box from the keyboard, and a stop in
    every one of the eleven would be one more press on the way through a list of options. On a touch
    device it widens to 40px.
  - ⚠️ **Two boxes changed what assistive tech and browser automation see.** The node tree's search
    and the collection editor's catalog search are now search fields (ARIA role `searchbox`, not
    `textbox`) and carry a real accessible name instead of falling back to their placeholder — so
    the tree's box is named `Search` rather than `Search…`. If you drive the WebUI from a script
    that located either box by its placeholder, that selector needs updating.

- **The Interface traffic card now draws transmit above the zero line and receive below it** — the
  other way round from every release before this one. Nothing else about the chart changed: zero
  stays pinned to the middle of the axis, each half keeps its own shading and its name in the
  gutter, and both readouts are still magnitudes, so neither direction is ever reported as a
  negative rate. The legend is ordered to match, transmit first.
  - ⚠️ **A card you already have swaps the moment you load it.** There is no per-card setting and
    no migration — which direction is on top is a property of the widget, not of your board.
- **The Interface traffic card can be made half as narrow as it could before** — down to a third of
  the board (4 of its 12 columns), where the floor used to be a half (6). The default is unchanged
  at two-thirds, and a card already sized 6, 8 or 12 columns keeps that width: the narrower step is
  offered, never applied. Drag the ⤡ grip in Customize, or focus it and press ←. On a window
  narrower than 1180px the card is laid out as a half either way, and on a phone as one column, so
  this changes nothing there.
  - ⚠️ **Give it a second row of height when you narrow it.** The legend wraps as the card gets
    narrower and takes that space out of the chart, so at the standard height a 4-wide card has
    almost nothing left to draw in. Drag the same grip down one step and the chart is full size
    again. This is not new to the narrow step — a 6-wide card plotting three links already has
    the same problem — but you reach it sooner here.

## v0.3.15 — Every list's column widths are yours to set and they follow your account, the Interfaces list splits In and Out and shades each by how full the link is, and the Geo map is drawn from real coastline data

### Improvements

- **Every list can have its column widths set by the person reading it, and they follow that
  account to the next machine.** Column widths were literals in the source: whatever a screen
  declared was what every deployment got, so a long node name or a long description was cut off
  even with empty space to the right of it. Each column heading now has a grip on its right edge —
  drag it, or focus it and press ← / →. The column that is dragged is the only one that changes:
  the table takes the space from the pane and scrolls sideways when it no longer fits, rather than
  taking it off the neighbour and moving the truncation one column along. Double-click a grip to
  put that column back, or use the reset control that appears at the right of a header row once
  something has been changed. The widths are stored against the signed-in account (the same place
  the Interfaces chart height already lived), so they are there on the next machine that account
  signs in from; signed out, they are remembered in that browser only. This reaches node detail ▸
  Interfaces and all 29 lists built on the shared table — nodes, alerts, events, history, audit,
  thresholds, reports, troubleshoot and the settings screens. Phones are unaffected: a list is
  already a stack of cards there, with no columns to size.

- **Topology ▸ Geo map: the coastline is drawn from Natural Earth's 1:10m data, and the map zooms
  twice as far.** The outline used to come from the coarsest set (1:110m, simplified to about
  19 km), which is right at the world view and a dozen straight edges once Japan fills the pane —
  the Seto Inland Sea was a notch, Tokyo Bay was land, Awaji and Sado were missing. It is now the
  finest set, simplified to about 3 km, so a prefecture reads like a map rather than a sketch; the
  Caspian, the Great Lakes, Baikal, Biwa and every lake above roughly 500 km² are drawn as water;
  and the zoom ceiling rises from 12× to 24×, where the new detail is still under two pixels wide.
  The map is still bundled with the app and needs no internet, but the Topology chunk it belongs to
  grows from ~40 KB to ~240 KB over the wire — downloaded once, and only when Topology is opened.

- **Node detail ▸ Interfaces: In and Out are now two columns, each shaded by how full the link is.**
  They used to share one cell (`1.2 Gbps / 340 Mbps`), so telling which direction was congested
  meant reading either side of a slash on every row. Each cell's background now runs green → amber
  → red by **utilization** — the reading against the interface's own advertised rate — so 900 Mbps
  reads red on a gigabit port and green on a ten-gig one. A port that does not report a rate, and a
  port that is down, are left unshaded: there is no denominator for the first and nothing to shade
  for the second. Hovering a cell names the figure and the share of the link it represents.

- **Dashboard ▸ Interface traffic: zero is now fixed to the middle of the chart, and the two
  directions are told apart at a glance.** The widget draws receive above zero and transmit below
  it, but the axis used to fit itself to the data — so a link running 95 Mbps in and 458 Mbps out
  put zero a quarter of the way down, and the only thing separating the two directions was a thin
  gridline. The value axis is now symmetric (`±` the larger of the two), so the boundary is always
  the midpoint; zero is drawn as a rule rather than a gridline; each half has its own slightly
  different ground; and the axis names them, `IN ▲` above and `OUT ▼` below. The trade is
  deliberate: the quieter direction now shares the busier one's scale, so it is drawn smaller than
  before — in exchange, the two can be compared against each other at all.

### Bug Fixes

- **Charts now repaint when you switch between the light and dark themes.** Every colour on a chart
  is resolved once when the chart is built, so switching the theme left the plot — its axis, its
  grid and its reference lines — drawn in the theme you had just left, until something else
  happened to rebuild it. On a 7-day window that could be fifteen minutes. Affects every chart in
  the product, not only the dashboard.

## v0.3.14 — Opening Nodes is fast on a deployment with many folders, the inventory tree stays where you put it, and a public board's interface and metric widgets answer anonymous visitors

### Improvements

- **`GET /api/v1/nodes/by-group` can ask about several folders at once.** Pass
  `?groups=<uuid>,<uuid>,…` (up to 64) instead of `?group=<uuid>`, and the response carries an
  **`answered`** array naming the folders it covers. The single-folder form is unchanged and still
  carries no `answered`. ⚠️ **If you use the batch form, check `answered` before attributing rows to
  a folder**: a core older than this release ignores the unknown parameter and answers with the
  *ungrouped* nodes and an ordinary `200`, and `answered` being absent is the only way to tell.
  More than 64 folders is refused with `400 too_many_groups` rather than trimmed.

- **`GET /api/v1/nodes` and `GET /api/v1/nodes/by-group` can now answer `503 list_busy`.** These two
  reads are the most expensive in the product, and eight may now run at once; past that a caller
  waits briefly and is then told to retry rather than queuing behind a database that has run out of
  connections. Streaming endpoints are unaffected.

### Bug Fixes

- **Opening Nodes could take ten seconds or more on a deployment with many folders, and sometimes
  never finished.** The tree only ever drew the rows on screen, but it *fetched* every folder that
  was open — and folders start open, so a deployment with 500 of them asked for all 501 the moment
  the page loaded. Whatever those requests could not get from the database came back as errors, and
  a failed folder was then re-fetched on every render, at whatever speed the errors arrived. Four
  changes: **the tree now fetches the folders you can actually see** (and the ones you scroll to),
  **a folder that fails is left alone** and says so with a Retry link instead of showing a
  never-ending "Loading nodes…", **a screenful of folders is fetched in one request** rather than
  one each, and **no more than six requests are ever in flight**. A folder's contents, its health
  bar and its counts are unchanged — nothing about the tree looks different.
  ⚠️ **Why it was hard to reproduce**: over plain HTTP a browser only opens six connections at a
  time, which accidentally throttled the burst. With TLS on — the default since v0.3.x — the
  connection is HTTP/2 and that throttle disappears, so the same inventory behaved differently
  depending on how the WebUI was served.

- **A folder's node count could differ between the tree and the panel beside it.** The tree row
  rolled up from the server's per-folder counts while the detail panel counted only the members it
  happened to have loaded, so the same folder could show two numbers. Both now read the server's
  counts. This also means selecting a folder no longer loads every folder beneath it.

- **The inventory tree scrolled on its own while you were picking nodes.** Ctrl / Shift clicking
  several nodes moved the tree under the pointer, so the next row you wanted had shifted. Two
  causes, neither of them a scroll the application asked for: the "N selected" bar appeared
  **above** the tree and took two rows' worth of height out of the scroller, and clicking a row
  focused a button the browser then scrolled into view whenever the row was clipped at the top or
  bottom edge. The bar is now the **last** thing in the inventory pane rather than the first, and a
  press on a row takes focus without a scroll. **The tree's scroll position now changes when you
  scroll it, and not otherwise.** Two effects remain by design: while a selection is active the bar
  covers the bottom two rows, and clearing a selection while scrolled to the very end still lets
  the browser clamp the position by up to the bar's height.

- **A public dashboard carrying an interface or metric widget served nothing to anonymous
  visitors.** The routes an anonymous caller may reach are derived from the widgets on the public
  board, and three of those widgets read a route that takes a path parameter. The derived list
  spelled the parameter the way the API contract does (`{node_id}`) while the router matches it
  the way it is registered (`:node_id`), and nothing converted between the two — so **Interface
  traffic** and **Metric chart** were refused with `401` for every visitor, however the board was
  composed. Signed-in users were never affected. Separately, the **Interface utilization heatmap**
  declared an interface-list route it never calls; that declaration is gone, so putting it on a
  public board opens one route rather than two, and a board carrying it will report a lower route
  count in the confirmation dialog than before.
- **The Interface traffic widget reported a failed read as idle interfaces.** Every request
  failing and every interface answering with an empty window produced the same "No interface
  traffic yet…". It now says it could not read them.

## v0.3.13 — A whole deployment moves to another server from the WebUI, and the public dashboard is one board you compose

### Breaking changes

- **`YAGRA_PUBLIC_DASHBOARD` is gone** (ADR-123). Anonymous viewing is now a setting an admin turns
  on in the WebUI — **Settings ▸ Sign-in methods ▸ Public dashboard** — and it is **off by default**.
  A deployment that had the environment variable set to `true` comes up **private** after this
  upgrade and stays private until someone turns the switch on. The variable moved because it lives
  in a `.env` that an in-place upgrade replaces, so the only way to reach it was a shell — which the
  production premise says is not there.
- **The public dashboard no longer opens the whole read surface.** It used to serve every
  `RequireView` endpoint — 76 of them — so an anonymous visitor could reach the node list, the event
  log, the topology and the internal shared board. It now serves **one board and nothing else**: the
  API routes open to an anonymous caller are derived from the widgets on the new **public board**,
  so removing a widget closes the routes it read. If you were relying on the old behaviour to expose
  a particular page anonymously, that page is now closed; put the equivalent widget on the public
  board instead.

### New Features

- **Move many nodes into a folder at once** (ADR-124). Ctrl-click (⌘ on macOS) picks nodes in the
  inventory tree one at a time and Shift-click picks a run; a bar above the tree then says how many
  are selected and offers **Move…**. The same items are on a node's right-click menu, so the feature
  is reachable without knowing the keyboard gesture. The selection is separate from the row whose
  detail is open — reading one node while collecting a batch works — and it is deliberately **not**
  kept in the URL, so a reload never restores a selection of rows that are no longer on screen.
  Right-click a node that is in the selection and the menu's move items act on the whole
  selection; a node outside it keeps its own move, named, with the selection's items below.
- **Folder pickers can be typed into.** Every place that asks you to choose a folder — move, add
  node, a group's parent, mute, maintenance window, the discovery site — now narrows as you type,
  matching the whole path so a site's name keeps the racks under it. The search box appears once
  there are at least eight folders.
- **Move nodes to the folder whose IP range contains their address** (ADR-124, ADR-100 decision 10).
  On a node's right-click menu and in the selection bar, wherever any folder carries an IP range —
  which today means a NetBox sync attached one. It **proposes and never acts**: a dialog shows what
  would move and where, what falls inside no range, and what two folders claim equally well, and
  nothing is written until you press the button. A node two folders claim is never moved
  automatically. New endpoints: `POST /api/v1/nodes/move` and `POST /api/v1/nodes/move-preview`.

- **A public dashboard you compose, under Dashboard ▸ Public dashboard** (ADR-123). Separate from
  the shared board on purpose: the shared board is for colleagues and may carry widgets an anonymous
  visitor cannot load, and you can now see exactly what will go out before turning the switch on.
  The editor takes **Admin** (`manage_system`) rather than the shared board's `manage_config` —
  composing this board decides what strangers can read — and its catalog offers only widgets that
  work without an account. A **View as anonymous** toggle sends requests without your session, which
  is the only way to see the board as a visitor will: your own session would answer every call.
  A shortcut to it sits beside the account badge.
  **Anonymous visitors land on the sign-in screen**, not on the board: when a board is published,
  that screen carries a **Show public dashboard** button through to it. The board is somewhere a
  visitor is sent rather than the deployment's front door, so an operator arriving at a public
  deployment still sees an obvious way to sign in.

- **Change your own password from the account badge** (ADR-122). The top-right badge now offers
  **Change my password** between Preferences and Log out. It asks for the current password as well
  as the new one, so a stolen session cannot take the account with it, and the new endpoint
  (`PUT /api/v1/auth/password`) takes no account id — it can only ever act on the caller's own.
  🚨 **A successful change signs you out everywhere, this browser included**, and you are sent to
  the sign-in page to enter the new password. That is the same session revocation an
  administrator's reset performs; signing in again is also what proves the new password works.
  Wrong-password attempts spend the same rate-limit budget as the sign-in page, so repeated
  mistakes here will also delay signing in.
  The item is not drawn for an account that signs in through LDAP or an identity provider — those
  have no password Yagra holds — and the badge says where the password lives instead. `GET
  /api/v1/auth/me` gained a `kind` field carrying that fact.

- **Move a whole deployment to another server, from the WebUI** (ADR-121). **Settings ▸ Move to
  another server** copies this deployment — the encryption key, every account, every threshold and
  the whole alert and audit history — onto a fresh Linux host over SSH, and starts it there on the
  same version. If that host has no Docker, Yagra installs it with the official `get.docker.com`
  script (a checkbox, on by default; it needs `sudo` and internet there). The fallback is the same
  archive downloaded and carried by hand: unpack it on the new host and run `./yagra-relocate.sh`.
  Either way the restore checks itself — the one-shot containers exited cleanly, core is healthy,
  the build matches, the audit rows are all there, and **every sealed secret opens on the new
  host**, which is the failure a restore can otherwise hide.
  🚨 **The archive holds the key and the database together, so it is every secret this deployment
  stores in one file.** It is the only endpoint in the API that returns secrets, it needs
  ManageSystem + ManageCredentials + ViewAudit + Admin, and both the request and the download are
  audited. Treat the file exactly as you would the encryption key.
  ⚠️ It refuses a host that already has a Yagra deployment on it — it never replaces, merges with or
  upgrades one. Ticking "carry events and flows" stops those two stores for the minutes the copy
  takes; polling, alerting and notifications keep running throughout.
  ⚠️ **Remote-site pollers do not follow the move.** Each one dials an address written in its own
  `.env` and pins its own copy of the bus certificate, and the new deployment can change neither —
  the only channel it has to a site is the bus that the new address breaks. Reconnecting them is
  manual, and `DEPLOYMENT.md` now carries the four steps in the order that works. One of them is
  easy to miss: reissuing the bus certificate does **not** make the bus serve it (`nats-server`
  reads its certificate at startup), so the certificate only takes effect when remote acceptance is
  switched off and on again. Until the sites are back, their pool reports that it has no live
  poller and its nodes are not polled.

### Improvements

- **Moving a node into a folder that does not exist answers 400 `invalid_group`** instead of 500
  (ADR-124). It affects `PUT /api/v1/nodes/{id}/group` as well as the new bulk route — both go
  through one check now, the one the discovery import already used.

- **Every node move on the Nodes screen is now one request** (ADR-124). Dragging a node, filing
  a newly added one, and both move dialogs all send `POST /api/v1/nodes/move`, so there is one
  answer to what moving a node does. `PUT /api/v1/nodes/{id}/group` still exists and still
  works — the WebUI no longer calls it. **One consequence worth knowing**: the bulk route
  honours a token’s group scope and the single-node one does not, so a group-scoped operator
  dragging a node they cannot see now has that refused rather than silently applied.

- **A pool that has lost its poller can be covered from another one, and put back** (ADR-107).
  Settings ▸ Pollers offers it on a pool whose nodes have nothing to poll them — most obviously
  after moving a deployment to a new server, where the sites do not follow until their bundles are
  reissued. Every node and folder is recorded before it moves, so "Put them back" returns each one
  to exactly the assignment it had, including the ones that were inheriting rather than assigned.
  ⚠️ **It is never the default and nothing does it automatically.** A site has its own poller
  because this deployment usually cannot reach its network; standing in from here makes every
  unreachable device report as down, which replaces one accurate "this pool is unmonitored" alert
  with a false outage per node. The dialog says so and makes you choose the destination.
- **`YAGRA_PULL_POLICY` chooses whether Compose re-pulls the images on every start.** The default
  is unchanged (`always`), so nothing about an existing deployment moves. It exists because images
  can now arrive without a registry behind them: a relocation that carries the three images loads
  them onto the new host, and that host is then pinned to `missing` so it can start itself again
  without reaching for a registry that only ever answered on the machine it came from.
- **`yagra-core verify-secrets`** — a new subcommand that prints, as one line of JSON, how many
  sealed secrets this deployment holds and how many the mounted KEK can open. It reads the database
  and the key directly, so it answers on a host where nothing is logged in yet. `decryptable` below
  `total` means the key and the database do not match, which is the one restore failure that
  otherwise looks healthy until the next poll.
- **The pre-upgrade backup can be told to leave the metrics out** (`YAGRA_BACKUP_SKIP_METRICS=1`),
  and records that as an omission in its manifest exactly as an unreachable store would be. Set by
  a relocation whose operator unticked the metrics; the upgrade path never sets it.

### Bug Fixes

- **Dragging a selection moves the selection.** Ctrl- or Shift-picking several nodes and then
  dragging one of them into a folder moved only the row the pointer had grabbed — the tree
  marked three rows, dimmed one, and filed one. The drag now carries whatever the row’s own
  move affordance carries, which is the rule the right-click menu and the ↗ button already
  followed. Dragging a row that is *not* in the selection still moves that row alone, and
  leaves the selection intact.
- **A drop that only half-worked says so.** A drag reports how many nodes actually moved when
  that is fewer than were asked for — some may have been deleted since the page loaded, or lie
  outside your visible folders. It used to report nothing at all.
- ⚠️ **Dropping several nodes *between* two rows appends them to the end of the destination
  folder** rather than inserting them at that point; a single node still lands exactly where
  it was dropped. The indicator shows the difference — a row outline instead of an insertion
  line. Placing many nodes at a chosen position needs a bulk ordering API that does not exist
  yet, and doing it one request at a time can stop halfway with no way to see how far it got.
- **Ctrl-click keeps the node you clicked first.** Selecting a node and then Ctrl-clicking two
  more collected only the two: the plain click emptied the working set, so the Ctrl clicks
  started from nothing while the tree went on marking all three rows. Shift-click had counted
  that first click since the previous fix; Ctrl-click now does too, so what is marked is what
  moves. Ctrl-clicking the row whose detail is open takes it back out of the set.
- **The inventory tree's right-click menu stays on the screen.** Opened near the bottom, it used
  to run off the edge with its last items out of reach — on a node in a multi-selection those
  were the items that move the whole selection. It now opens upward when there is no room below,
  and scrolls when it is taller than the screen.
- **The backup verification script could never have passed, and now does** (`scripts/yagra-restore-verify.sh`,
  ADR-040 / ADR-121). It restores a backup into a throwaway stack and asserts that core comes up on
  the restored data, that the node and audit counts match the manifest, and that **every sealed
  secret still decrypts** — the one failure a restore can otherwise hide. Repaired in the previous
  release and then run for the first time, it turned out to hold three faults: it handed the
  manifest's whole image reference over as an image *tag* (so every deployment produced
  `…/yagra-core:…/yagra-core:v0.3.12` and died before the first assertion); it seeded the
  encryption key with `docker cp` into a container that mounts that volume read-only; and it
  started the bus **before** restoring the database, so the bus served a certificate generated from
  an empty database and core then refused the restored one. 🚨 **That last one reported
  `core never became healthy` on a stack whose data had restored perfectly** — a verification
  failure that reads as a broken backup. Two host preconditions that are not enforced anywhere are
  now written down in `DEPLOYMENT.md`: nothing else of Yagra's may be running on the machine (the
  throwaway stack publishes the same ports, and the guard only checks the project name), and images
  that cannot be pulled need `YAGRA_PULL_POLICY=missing`.

- **A "this pool has no live poller" alert can no longer stay open forever.** Raising one writes a
  durable row that core restores on every start; clearing one was decided by an in-memory watch that
  began each start empty and therefore had nothing to clear. So a pool that got its poller back
  while core was down kept a `critical` for the life of the deployment — measured at **15 days** on
  a verification box whose pool had been healthy that whole time. The watch is now seeded from the
  alerts that are already open, so the first check after a restart closes anything that recovered
  meanwhile. A stale alert of this kind closes itself within 30 seconds of the upgrade.
  Related: a pool that is *still* uncovered no longer re-notifies on every restart — the alert was
  never closed, so there is nothing new to announce.

- **`scripts/yagra-restore-verify.sh` works.** It asked two of its four questions over HTTP with
  `wget` *inside the core container*, and the runtime image ships no HTTP client — so the script
  could never pass, and ADR-040's "a backup can be restored" deliverable had been red since it was
  written. Both now go through core's own subcommands: `yagra-core healthcheck` for liveness and
  the new `yagra-core verify-secrets` for the credential check, neither of which needs a port, an
  account or a token. The credential check also got **wider**: it opens every sealed row in all
  nine tables that hold one, where it used to see `credentials` alone.

## v0.3.12 — A broken database URL says so at once instead of blaming PostgreSQL for a minute

### Bug Fixes

- **A malformed database URL now fails immediately and says so, instead of spending a minute
  blaming PostgreSQL.** `NodeRepo::connect` retries a failed connection 30 times, 2 s apart. It
  applied that to *every* error, including `sqlx::Error::Configuration` — a URL that does not
  parse. A string cannot become valid by waiting, so the retry only bought 60 seconds of delay and
  then reported `PostgreSQL not ready` about a server that was healthy throughout. A configuration
  error is now fatal on the first attempt, with a message that names the URL and the most likely
  cause. **Reachable from a password alone:** the composition interpolates `POSTGRES_PASSWORD` into
  `postgres://yagra:<password>@postgres:5432/yagra` without percent-encoding it, so a password
  holding `/`, `@`, `:`, `?` or `#` ends the URL early — a `/` makes the parser read
  `yagra:<prefix>` as host:port and report `invalid port number`. Measured on a GCE deployment,
  where it stopped a fresh install at `bus-cert-init` with nothing to say the problem was the URL.
  The documented `openssl rand -hex 16` produces none of those characters; `openssl rand -base64`
  produces `/` most of the time.

- **A fresh install no longer races `initdb` on a slow host.** `postgres` now carries a
  healthcheck, and the two services that open a database connection with a bounded budget —
  `bus-cert-init` and `core` — wait for `service_healthy` rather than `service_started`. The old
  condition was satisfied the moment the PostgreSQL container started, which on a fresh deployment
  is while `initdb` is still running. This is a separate defect from the one above, found while
  investigating it, and it was **not** the cause of the GCE failure.

## v0.3.11 — An upgrade keeps a deployment's own compose changes, and says whether it found them

### Improvements

- **An upgrade now keeps a deployment's own compose changes.** The composition is installed out of
  the target image, so any edit made to `docker-compose.deploy.yml` — an extra network for the
  poller, a resource limit, the `network_mode: host` the file itself suggests — was replaced by the
  next upgrade, silently. Put those in **`docker-compose.local.yml`** beside it instead: an upgrade
  never replaces that file, and both the WebUI upgrade and the "accept remote pollers" switch now
  pass it to Compose as a second `-f` whenever it exists. Deployments without one are unaffected —
  no file, no argument. Switching the poller to `network_mode: host` needs `ports: !reset []` in
  the overlay as well, which requires Compose v2.24+; an overlay that only adds works on any 2.x.
  The upgrade says which of the two happened — "with this deployment's docker-compose.local.yml"
  or "no docker-compose.local.yml here" — so a deployment whose compose changes were *not* carried
  across can be told apart from one that has none to carry.

## v0.3.10 — A ping-only node no longer shows the tabs an SNMP walk fills, and the environment community counts

### New Features

- `GET /api/v1/nodes/{node_id}` now returns **`snmp_configured`** (boolean): whether SNMP polling
  is configured for the node — a bound credential, or the deployment-wide `YAGRA_SNMP_COMMUNITY`
  fallback. It says nothing about whether the device is answering. Additive; no existing field
  changed.
- The MCP tool **`get_node_status`** returns `snmp_configured` too, with the same value. Read
  parity is the rule — whatever the WebUI can see, an MCP client can see — and the route ledger
  already declared that this tool answers for `GET /nodes/{node_id}`. `false` means no ifTable or
  CDP/LLDP walk ever runs for that node, so an empty interface list is the design rather than a
  fault; `list_node_metrics` remains the way to ask whether data is actually arriving.

### Improvements

- **A node monitored only by ping no longer shows the two tabs it can never fill.** Interfaces and
  Neighbors are built from SNMP walks, so on a device with no SNMP configured they were always
  empty; the node detail now offers Overview, Collection, Events and Flow instead. Events and Flow
  stay because syslog, SNMP traps and NetFlow are attributed by the device's own address — a
  ping-only host can genuinely have both.
- **The Collection tab's "ICMP-only node" verdict is now correct on deployments that set
  `YAGRA_SNMP_COMMUNITY`.** It was derived from whether a credential was bound to the node, which
  misses that fallback: a node with no bound credential is still polled over SNMP when the
  deployment-wide community is set, and the panel said otherwise.

## v0.3.9 — An upgrade checks for room before it writes, says why a pull failed, and clears up after itself

### Improvements

- **An upgrade now refuses to start on a host with no room, instead of filling it further.** The
  pre-upgrade backup — a full PostgreSQL dump plus a VictoriaMetrics snapshot — runs *before* the
  release images are fetched, so a host that was already full got several hundred MB written onto
  it and *then* failed to pull. Free space is now checked before anything is written, on both the
  Docker storage and the deployment directory, and the run stops with the two numbers in the
  message and the deployment untouched. The floor is `YAGRA_UPGRADE_MIN_FREE_BYTES` (3 GiB by
  default; `0` switches the check off). A host where free space cannot be measured proceeds and
  records that nothing was checked.
- **When fetching an image fails, the upgrade now says why.** Docker's own message is carried into
  Settings ▸ Upgrade, so "no space left on device", "i/o timeout" and "denied" are told apart
  rather than all appearing as `cannot pull yagra-core:vX`. The reason used to be unrecoverable
  afterwards as well — the step runs in a container that is deleted when it exits.
- **A successful upgrade now clears up after itself.** Nothing was ever removed before: replaced
  release images keep their tags, so they are not dangling and `docker image prune` walks past
  them, and one backup directory accumulated per attempt, failed attempts included. Roughly 130 MiB
  of compressed layers per release, sharing almost nothing between releases. The release you came
  from is kept — so the WebUI's one-hop "go back" still needs no download — and anything older is
  removed, along with the older backups. Only this repository's three images are ever touched, only
  after the new version has been seen healthy, and a tidy-up that fails never turns a succeeded
  upgrade into a failed one. `YAGRA_UPGRADE_KEEP_RELEASES` (default `1`) changes how many are kept;
  at least one backup is always kept.

## v0.3.8 — NetBox builds the folder tree, names each site by its own code, and hands its subnets to discovery

### New Features

- **NetBox can now build the folder tree.** Settings ▸ Integrations ▸ NetBox registers a NetBox
  deployment; Yagra then reads its Regions and Sites and mirrors them into the node folder tree,
  with each Site's latitude and longitude filled in so the Geo map's pins appear without anyone
  placing them. The import is **read-only in one direction** — Yagra never writes to NetBox — and
  ownership is split per column: a sync owns each folder's name, parent and map position, while the
  poller pool an operator sets on a folder is never touched. A Site removed in NetBox is **flagged,
  never deleted**, because deleting a folder re-parents the nodes inside it and one mistaken click
  in an external system should not restructure monitoring. Node placement and node creation are not
  part of this release. The NetBox base URL is operator-supplied, so it is checked before the API
  token is sent anywhere: loopback, link-local, multicast and unspecified addresses are refused,
  and private addresses are allowed because that is where NetBox usually lives. A NetBox behind a
  private CA is supported by pasting that CA's certificate on the same form — only that one
  connection trusts it, and certificate verification is never disabled. Verified against NetBox
  4.6; 3.x is untested. `GET /api/v1/netbox/servers` is also readable over MCP as
  `get_config(kind=netbox_servers)`, and the API token appears in neither.
- **A Site's folder can carry your own site code.** Set "Site ID field" on a NetBox deployment and
  each Site's folder is named `JPMYJ01 Matsuyama Home` instead of `Matsuyama Home`. **Which field
  holds the code is chosen rather than assumed**, because it has to be: on the first NetBox this
  was tried against, the code was in a custom field and `facility` — NetBox's own field for a
  facility code — was empty. The picker lists the custom fields that NetBox actually defines,
  alongside `slug`, `facility` and `description`; a token that may not read the custom-field
  definitions is **told so** and offered a box to type the field's name into, rather than shown an
  empty list. Regions are not prefixed. A Site whose chosen field is empty keeps its plain name and
  is counted in the sync result, so choosing the wrong field says `2 of 2 sites have no Site ID`
  rather than silently doing nothing. Off by default, and changing it renames the folders on the
  next sync — the poller pool set on a folder is still never touched.
- **A site's subnets come across from NetBox, and discovery can be aimed at them.** A sync now also
  reads NetBox's IP prefixes and attaches each one to the folder of the Site (or Region) it is
  scoped to, so selecting a folder shows the ranges in use there. Right-click a folder that has
  some and **Run discovery here…** opens Discovery with that site chosen; the same sites are
  offered from a picker on the Discovery screen itself. Its ranges then appear as **a checkbox
  each**, with the address count on every row and a running total underneath — because three
  ordinary /24s come to 762 addresses against a limit of 1024 per sweep, so taking one out is a
  routine thing to do and should not be a text edit. A range that cannot be swept keeps its place
  in the list without a checkbox, saying why in the row rather than on hover. Devices imported
  from that sweep are **filed into the folder** instead of landing at the tree root. With no site
  chosen the addresses box works exactly as before. A prefix scoped to something Yagra does not model (a Location, a Site Group)
  is counted in the sync result rather than dropped in silence, and a prefix that vanishes from
  NetBox is removed on the next sync — unlike a folder, a prefix row has nothing underneath it to
  break. IPv6 prefixes are stored and shown but left out of a sweep, which enumerates every address
  in a range. A token that may not read `ipam.view_prefix` **changes nothing**: the folder tree
  still syncs, the stored prefixes are left alone, and the sync result says the listing was
  refused. Verified against NetBox 4.6, where a prefix's attachment is `scope_type`/`scope_id`;
  the 3.x `site` field is read too but untested.

### Improvements

- **Host resources now shows one section per poller instead of one per pool.** On Settings ▸ Yagra
  health, the pollers in a pool used to share a set of charts, drawn as overlaid lines with a single
  headline naming whichever one read highest. When two pollers report within a point of each other —
  0.1% and 0.1% CPU, 14% and 13% memory — the lines land on top of one another and the page reads as
  a pool-level gauge rather than a per-poller one. Each host now gets its own section, titled with
  its pool and instance (`Pool test1 / site-poller-a`), and its own headline figures. A pool with a
  single poller is titled the same way, so the heading reads consistently however many there are.
  Two consequences worth knowing: **the load-average chart shows 1m, 5m and 15m again for every
  host** — it collapsed to 1m alone as soon as a pool held two pollers, because the colour had to
  mean the host — and a pool is now several sections to fold away rather than one. The number of
  requests the page makes is unchanged; it already fetched per host.

### Bug Fixes

- **Host resource charts are no longer blank for a poller that core moved between pools.** On
  Settings ▸ Yagra health, a poller whose `YAGRA_POLLER_POOL` differs from the pool core actually
  assigned it drew four empty charts — CPU, load, memory and disk — while the numbers above them
  were correct and the poller was collecting normally. The cause was on the read side, not in
  collection: a poller starts in its configured pool and is moved afterwards, so its very first
  heartbeat is stored under the boot-time pool and every later one under the real pool, leaving two
  series for one host. The trend query matched on the host alone and kept whichever series came
  back first, which is the single-sample remnant — and one sample draws no line. The query now
  folds the two together, so the charts fill in immediately and no historical data was lost.
  Deployments where every poller's configured pool matches its assigned pool were never affected.

## v0.3.7 — an alert nothing is measuring any more finally closes, whether its rule was deleted or its data stopped arriving

### Bug Fixes

- **Deleting a threshold rule now closes the alert it had raised.** For a *collected* metric —
  `snmp_up`, `icmp_loss_pct`, an interface counter, anything a poller actually measures — deleting
  the rule left its alert open in the UI, and its incident open in PagerDuty or Jira Service
  Management, for as long as the process ran. Restarting did not help: the open alert is read back
  out of history at startup. Only alerts for *computed* metrics (utilisation percentages, memory
  ratios) were ever closed this way. A new leader-side sweep now closes a collected metric's alert
  within five minutes of its rule being removed, writes the resolution to the alert history, and
  delivers the recovery to the channels the original alert was routed to.

- **An alert about a metric that has stopped arriving now closes instead of staying red forever.**
  Detaching a node's SNMP profile or credential stops `snmp_up` being produced at all, so any alert
  it had raised could never be re-evaluated and never closed — the node showed critical while its
  ping was perfectly healthy, through restarts and upgrades. Measured on a lab deployment: four
  nodes stuck on a metric whose last sample was 4.33 days old. The same sweep now closes an alert
  when the node is demonstrably still reporting but the series behind the alert has had no sample
  for six hours. **This also closes an alert whose metric is still configured but has stopped
  arriving** — a device that quietly stopped answering one OID, say. Read the closure as "Yagra can
  no longer measure this", not as "the condition cleared": nothing has been measured for six hours,
  so the old value is not something to keep asserting. Two deliberate exemptions: per-interface
  alerts are out of scope for now, and Meraki-collected metrics are excluded because their
  collection tiers can legitimately be a week apart. A node that has simply gone quiet — an offline
  site, a stopped poller, a bus outage — never has an alert closed by this, at any duration.

## v0.3.6 — the time-range selector moves the chart it sits above, and an ICMP-only node finally has one

### Bug Fixes

- **The 1h / 6h / 24h / 3d / 7d selector now moves the chart it sits above.** Every chart with a
  time-range picker kept whichever window was in force when it first appeared, and picking a new one
  refetched the data without moving the axis — so the selection only took effect on a page reload,
  which is what made it look intermittent. This affected the node Overview (device health, the SNMP
  cards, the URL and DNS monitor cards), the node Flow tab, System health, and the dashboard's
  interface-traffic widget. The Interfaces dock was unaffected, for an accidental reason: it blanks
  its charts when you change interface, which rebuilt them.
- **A chart on a relative window (1h, 6h, …) now advances while you watch it.** The same defect
  pinned the axis to the moment the chart was drawn, so new samples arrived but fell outside the
  visible span and the line appeared to stop.
- **Interfaces ▸ the throughput chart's `Auto` button releases the vertical axis again.** Switching
  to `Bandwidth` scaled it to the link speed, and switching back left it there.
- **The node Overview's ICMP round-trip chart follows the range selector.** It was a fixed
  last-30-minutes trend that ignored the buttons. On a node monitored by ICMP alone that was the
  only chart on the tab, and the tab in fact offered no range control at all — it now has one.

## v0.3.5 — a first remote site can be stood up from the WebUI, and a poller now says whether it is keeping up

### Breaking changes

- **This release does not stand behind the in-place upgrade path — install fresh instead.** The
  upgrade mechanism is still there and still works; what is withdrawn for this version is the
  guarantee. An existing deployment that upgrades in place can be left in states this release does
  not repair on its own, and the one below is already known: a site that upgrades keeps the site
  updater it had, so the new "has not confirmed an upgrade is safe there" warning does not clear by
  upgrading.
  🚨 **A fresh install of the central deployment does not reinstall a remote site.** Sites are
  separate deployments. Re-issue every site's kit from Settings ▸ Pollers, unpack it at the site and
  bring it up. Skipping that leaves each site on its old composition — on the old site updater, and
  still named by the warning.
  **What a fresh install costs, exactly.** The stores start empty, so collected metrics, alert
  history and the audit log do not travel. Most configuration does: export a bundle from the old
  deployment at Settings ▸ Configuration bundle and import it into the new one. What a bundle
  deliberately never carries has to be re-created by hand on the target — user accounts and API
  tokens, monitoring credentials, notification channels and the routing rules that point at them,
  LDAP / OIDC / LLM provider settings, and dashboard layouts.
  This is a decision about this release, not a change of policy: N→N+1 upgrades that preserve
  config, alert history and metrics remain the design goal (ADR-017). The guarantee is meant to
  come back once the upgrade path has been exercised end to end against a published release.
### New Features
- **A remote site can now be given its kit before it exists.** **Settings ▸ Pollers ▸ Register
  poller** gains **Issue token & download kit**: give the site an id and a pool, and the archive
  comes down — the composition, the certificate to pin and a ready `.env`. Unpack it at the site and
  bring it up; there is nothing to edit.
  🚨 **This is what makes the documented order possible.** `docker-compose.poller.yml` travels only
  inside that archive; the archive used to be reachable only from a row in the poller table; and a
  row appears only once that poller has connected — which needs the composition. A *first* remote
  site could not be stood up from the WebUI at all. The API had always been able to register a site
  before it existed; what was missing was the way to reach it.
  The manual fields below it stay, for a site whose composition is already in place.


- **Settings ▸ Upgrade now names the remote sites that an upgrade could take off the air.** A site
  replaces its own poller by running `docker compose` beside it, and a site updater from before
  v0.3.4 does that from a directory only its own container knows — so Docker creates the poller's
  certificate mount empty, the replacement starts with nothing to trust the bus with, and never
  comes back. Both ends report success, because the command exits 0. Until now the only warning was
  a paragraph in these notes and in the site README, which an operator who never re-issues a site
  bundle does not read.
  A site updater now declares in its own heartbeat that an apply is safe there; the poller relays
  that as a new `site-prepared` capability, and `GET /api/v1/system/upgrade` carries it per row as
  `components[].needs_site_prep`. The upgrade dialog names every such site that is still ticked,
  and says how to clear it, cheapest first: recreate that site's updater with
  `docker compose -p yagra-poller -f docker-compose.poller.yml up -d --force-recreate
  yagra-poller-updater`, which rotates no credentials. Only a site whose composition is itself
  older than the fix needs a re-issued bundle.
  🚨 **Upgrading does not clear this on its own.** An apply installs the site's new composition and
  then recreates `poller` **by name** — deliberately, because a bare `up -d` would destroy the
  updater running the apply — so the site is left holding a current file and a container built
  from the old one. Expect an existing site to keep reporting this after it upgrades, until the
  one-line repair above is run there. Sites are still ticked by default: leaving them behind
  silently is the failure this whole mechanism exists to remove.
  ⚠️ Setting `YAGRA_CERT_DIR` to an absolute path in a site's `.env` makes the next upgrade
  survivable but leaves the old updater in place, so the warning stays. That is deliberate.

- **A poller now reports the polls it did not get to.** New Prometheus counter on every poller,
  `yagra_poll_cycles_missed_total`: one per poll cycle that came and went while the poller was too
  far behind to serve it. It stays at zero while a poller keeps up, so `rate()` over it answers
  "is this poller meeting the intervals it was given?" — a question nothing could answer before.
  A 50,000-node load test found two pollers delivering 587 of the 1,673 polls per second their
  intervals asked for, at 3.8% CPU, with every existing counter reading healthy: almost nothing was
  being *dropped* (the shed counter moved by a few hundred against 930,000 polls executed), the
  poll cycle was silently stretching instead.

  ⚠️ This is **not** the same number as `yagra_poll_skipped_backpressure_total`, and adding the two
  is meaningless. That counter is a job that *was* dispatched and then dropped at the per-device
  single-flight guard. The new one is a job that was never dispatched at all.

### Improvements

- **Five more counters now appear on a healthy deployment instead of being absent.** Measured on a
  running box: `yagra_result_metrics_persist_dropped_total`,
  `yagra_result_meta_persist_dropped_total`, `yagra_vm_samples_dropped_total`,
  `yagra_vm_write_retries_total` and `yagra_result_history_persist_fallback_total` published no
  line at all — not even a `# TYPE` — until the first time each one moved. They are exactly the
  counters an operator alerts on, so "nothing is wrong" and "this alert is watching a metric that
  does not exist" were the same text. All five are now handed to the recorder at startup at `0`.
- **Core now says how short its metrics queue ran, not just that it dropped something.** When
  VictoriaMetrics slows down — which a large series count makes it do periodically — poll results
  arrive faster than they leave, the queue between them fills, and everything past the cap is
  dropped. That shedding is by design (metrics are the best-effort tier and a lost sample is
  refilled by the next poll), but until now the only evidence was a drop counter, which says how
  much was thrown away and nothing about **how much room would have been enough**. Four new
  per-shard metrics answer that: `yagra_vm_backlog_needed_current` and
  `yagra_vm_backlog_needed_high_water` report where an unbounded queue would have stood — the
  depth plus everything shed in the current minute. `yagra_vm_backlog_needed_window_peak` reports
  the same figure for the last completed minute, so unlike the high-water mark it comes back down
  and an alert can be written against it, and `yagra_vm_backlog_windows_total` /
  `yagra_vm_backlog_short_windows_total` count minutes and the ones that cost data. A minute that
  cost data also logs a warning naming the shortfall. All five are published from startup at `0`,
  so "healthy" and "this was never wired up" are no longer the same text.
- **The metrics queue holds twice as much, and its size is now an operator setting.** The default
  goes from 8192 poll results to **16384**, and `YAGRA_RESULT_QUEUE_CAP` overrides it. The new
  figure is measured rather than chosen: on the load rig at 2,500 results/s against 50,000 nodes
  with 24 ports each, two runs of the same load differed only in how much data VictoriaMetrics was
  already holding. The first never filled more than 13% of the queue and shed nothing; the second
  pinned it at the cap and shed 15,800 results, while the new high-water metric reported that an
  unbounded queue would have reached 16,396 — a shortfall of exactly a factor of two.
  ⚠️ **It costs memory, linearly**: a queued result is about 21 KB at 24 ports, so the extra slots
  are up to ~170 MB of resident memory on a fleet that actually fills them. A deployment that never
  fills the first half never allocates the second. 🚨 **It buys seconds, not immunity** — a long
  enough VictoriaMetrics stall exhausts any bound, and the number that fits *your* deployment is
  its own `yagra_vm_backlog_needed_high_water`. Values above 131072 are clamped and logged, and the
  total is divided among `YAGRA_VM_WRITERS` rather than repeated per writer.
- **`yagra_poll_cycles_missed_total` now appears on a healthy poller, reading `0`.** It used to be
  emitted only when the deficit was non-zero, and `metrics-exporter-prometheus` renders only the
  keys it has been handed — so a poller that was keeping up published no such line at all, not
  even a `# TYPE`. A dashboard or alert rule built on it saw the same thing whether the poller was
  healthy or the counter was never wired. It is now recorded every scheduling round, so the series
  exists from startup. The value is unchanged.

- **The LLM root-cause agent can now ask what metrics a node actually has.** `list_node_metrics` is
  the tool the MCP instructions tell every client to call before `query_metrics`, because metric
  names differ per device — but it was missing from the agent's own tool list, so the model had to
  guess names and a wrong guess came back as an empty series it could not tell from a quiet one.
  Nothing else about the agent changed; `get_audit` and `get_interface_thresholds` are still
  deliberately outside its reach.
- **The `pollers.desired_pool` column is dropped.** It recorded where an operator wanted a poller to
  be, as opposed to where it said it was — a gap that existed only while moving a poller meant
  editing the site's `.env` and restarting it. v0.3.4 closed that gap in the same release that
  opened it, so no published version has ever read or written the column and it is NULL everywhere.
  Nothing about a rollback changes: no released core references it.


- **Restarting core, or a poller, no longer publishes that pool's whole inventory as individual
  jobs.** Core decides per pool between handing a poller its working set and the legacy per-job
  fallback, and the decision was "does this pool have a live poller *right now*". A core that has
  just started has heard no heartbeats yet — they are 10 seconds apart, and the first scheduling
  round runs before any of them arrive — so every pool looked deserted and its entire inventory
  went out job by job. A graceful poller restart did the same thing, from the other end: the
  departing poller's goodbye beat drops it from the registry and wakes the scheduler immediately.
  Measured on a 32-node deployment: 187 jobs on a core restart, and another 187 for one poller
  restart with core untouched. At 15,000 nodes the same event publishes 120,187, spread across the
  poll interval rather than ordered by urgency, and takes about 50 minutes to drain — so an
  upgrade of a busy deployment bought roughly an hour of unranked polling every time. None of it
  was needed: a poller keeps polling the working set it already holds while core is away, so those
  jobs duplicated work that was happening anyway.
  Core now distinguishes "no poller has spoken *yet*" from "no poller is coming". A pool is held
  back for at most one offline window (30 seconds) when it had a live poller moments ago, or when
  core has just started and the pool has a registered poller in the durable inventory. New
  Prometheus counter `yagra_sweep_pools_waiting_total` counts those rounds, and each one is logged
  with the pool and the reason.
  ⚠️ **The zero-poller fallback is unchanged for anything that does not heartbeat.** A poller old
  enough to consume jobs without registering has no row in the inventory, so its pool is never held
  back. For a pool whose poller really is gone, the fallback now engages up to 30 seconds later
  than it used to.
  ⚠️ For up to 30 seconds after core starts, the Monitoring dashboard widget shows `0 / 0` for
  working-set / legacy pools instead of counting the waiting ones as legacy. They are neither.

- **A saturated poller no longer re-reads its whole schedule for every poll it dispatches.** When
  the local scheduler asks what is due, it now walks only as far as the jobs it is about to send.
  Before, each ask judged every spec the poller holds — and it asks once per freed slot in its
  worker queue, which on a saturated poller is once per poll. Measured on a poller carrying 15,000
  unreachable devices: **about 93 asks a second, each of them examining 120,000 deadlines**. The
  answer is unchanged — the same polls are chosen, in the same order, by the same "how late is this
  relative to its own interval" rule — but a poller that holds many more specs than it can serve now
  spends its CPU on polling rather than on deciding what to poll.
- **`yagra_poll_deferred_specs` is now published once per scheduler tick rather than once per
  dispatched job**, and reads "specs that are overdue at the end of the tick". On a poller that is
  keeping up it is 0 and on a saturated one it is the whole backlog, exactly as before; a reading
  taken mid-tick can differ from the old one by at most one batch.
- **New gauge `yagra_working_set_timers`.** It must always equal `yagra_working_set_specs`; the two
  are published together, and a difference between them would mean the poller has specs it can no
  longer schedule.

- **A poller no longer spends its concurrency budget waiting for busy devices.** A device's checks
  are serialised — they are one conversation with one agent — so a node's later checks queue behind
  its first. That queueing used to happen while holding one of the poller's concurrency permits, so
  a wedged device shrank the budget available to every healthy one. Measured on a poller carrying
  15,000 unreachable devices: **157 of its 256 permits were held by jobs that were not talking to
  anything**, and the poller served 24 of the 1,018 polls/s its intervals asked for. The permit is
  now taken only once the device is free, which leaves the whole budget for probes that are actually
  running. Nothing about per-device single-flight, the shedding deadline, or the concurrency limit
  itself has changed — `YAGRA_MAX_CONCURRENT_POLLS` simply now means what it always said it meant.
  The `yagra_poll_phase_seconds` histogram gains a `wait_admit` phase (queueing for a slot on the
  poll loop); `wait_permit` now appears only for DNS and Meraki checks, which have no device to wait
  for. **Permit occupancy is now `execute + publish`, not `wait_device + execute + publish`.**

- **A poller now exports the polling rate its assignment asks for, so "is it keeping up?" is a
  number rather than an arithmetic exercise.** `yagra_poll_cycles_missed_total` only moves when a
  poller falls so far behind that a whole interval passes unserved inside its own scheduler; a
  shortfall absorbed by the concurrency limit or by a device's single-flight queue never reaches it.
  Measured on 15,000 unreachable devices: **1,017 polls/s asked for, 26.9 served, and that counter
  read 0 throughout.** The new gauge `yagra_poll_demand_per_second` is the sum of `1 / interval` over
  every spec the poller holds, so
  `rate(yagra_poll_jobs_executed_total[5m]) / yagra_poll_demand_per_second` is the fraction of the
  configured polling actually being done. It answers "is this poller serving the work it holds" —
  work core never assigned shows up in `yagra_working_set_specs` instead.

- **A device that stops answering no longer holds a poller's capacity for the best part of a
  minute.** An SNMP table walk asks for its columns one at a time, and each column waited out its
  own two-second timeout with no retry, so eighteen columns against a silent device meant
  thirty-six seconds — measured at **51,299 ms** on a poller cut off from the network its agents
  were on. A poller's ceiling is its concurrency permits divided by how long one poll takes, so one
  silent device was occupying a permit for the time a hundred healthy polls would have taken, and
  it degraded hardest during exactly the event it exists to report: in a mass outage many devices
  go silent at once.
  Every multi-column SNMP call now carries a budget. Two columns failing in a row with no answer
  between them ends the walk — a device, not a column — and the whole call is bounded at eight
  times the check's own per-round-trip timeout (16 seconds at the default). A table poll makes two
  walks, and the second is now skipped outright when the first heard nothing, so a silent device
  costs roughly **four seconds instead of fifty-one**.
  New Prometheus counter, `yagra_snmp_walk_truncated_total{reason="silent"|"deadline"}`, on every
  poller. ⚠️ **`reason="deadline"` should read zero on a healthy fleet.** If it does not, the budget
  is too small for your devices rather than your devices being broken — raise that check's
  `timeout_ms`, which is what the budget is a multiple of. There is deliberately no second setting.
  ⚠️ A column a device does not implement is *not* counted as a failure, so this does not truncate
  a walk that includes vendor columns your devices lack.

- **A cut-short walk now loses a chart before it loses an inventory row.** The interface walk asks
  for the columns the interface inventory is built from — speed, duplex, media, ifType — *before*
  the metric columns. On a device that answers, nothing changes: every column is walked either way.
  It matters only when a walk is truncated, and then it is the difference between a gap in a
  throughput chart (visible, and stepped over by `rate()`) and no interface rows at all — which
  stops `last_seen` advancing and makes every port on an otherwise healthy-looking node read
  *stale* fifteen minutes later, exactly as a pulled line card does.
  ⚠️ **One behaviour change**: a device that answers `ifName` while answering no numeric column at
  all no longer has its interface names stored. Such a poll already reports the node unreachable.

- **`ifHighSpeed` was being walked twice on every interface poll.** It reaches the walk from two
  directions — a declared metric column in the built-in interface template, and the 64-bit speed
  source the poller appends itself — and both were asked for. The cost was one redundant GETBULK
  sequence per interface poll of every SNMP node and two identical samples per port per cycle
  (1.2 million per cycle at 50,000 nodes x 24 ports). No chart or query was ever wrong, because
  the duplicate carried the same value at the same timestamp, which is why nothing noticed.

- **A metrics writer now waits briefly for its batch to fill.** A VictoriaMetrics bulk import costs
  about 2 ms before it carries any data, and the writer used to post whatever happened to be queued
  at that instant — which at fleet rates was a handful of results. Measured at 50,000 nodes x 24
  ports: one writer averaged 4,410 samples per import and four averaged **656**, against a cap of
  52,800, and **82% of four writers' total time in VictoriaMetrics went on per-request overhead
  rather than on data**. Sharding shrank each batch by exactly the factor it multiplied the
  writers, which is why splitting the writer alone did not raise the ceiling. Each writer now waits
  up to 100 ms for the rest of its batch. This delays *writing* a sample, never its timestamp — the
  exposition line carries the poll's own time, so a lingered batch lands at the same place in the
  series — and it is cut short by shutdown and by a full batch.

- **The metrics writer is no longer a single task.** Core wrote every sample to VictoriaMetrics from
  one tokio task, and a task can only have one bulk import in flight — so the whole metrics tier was
  capped by one request-response round trip at a time. Measured at 50,000 nodes x 24 ports, that
  task was **94% occupied at 2,500 results/s** with its queue pinned at the 8,192 cap and samples
  being shed, and **84% of that occupancy was waiting for VictoriaMetrics rather than using CPU**.
  There are now several writers, one per core up to 4, and `YAGRA_VM_WRITERS` overrides the count.
  Samples are **sharded by node**, so every sample of a series is still built and posted by one task
  in arrival order. The tier's queue and spill bounds are **divided** among the writers rather than
  repeated, so this does not raise how much core can hold; `YAGRA_VM_WRITERS=1` is the previous
  behaviour with the same constants. New per-shard gauge `yagra_vm_writer_queue_depth{shard="..."}`
  shows an uneven split; `yagra_persist_queue_depth{stream="metrics"}` keeps its name, its meaning
  and its ceiling, and is now the sum across shards.

- **The metrics write path now says where its time goes.** New Prometheus histogram on core,
  `yagra_vm_import_seconds{phase="build"|"post"}`: how long one VictoriaMetrics bulk import spent
  building the exposition body (CPU in core) versus waiting for VictoriaMetrics to answer, plus
  `yagra_vm_import_samples_total` and `yagra_vm_import_bytes_total`. The writer is a single task, so
  its `_sum` over a window is that task's occupancy — which is the difference between "the queue
  behind it is pinned because this is the constraint" and "it is pinned because this task cannot get
  CPU". A queue-depth gauge reads identically in both cases, and at 50,000 nodes x 24 ports that
  distinction decides whether splitting the writer would help at all.

- **The interface table is only written when something actually changed.** An SNMP table walk
  re-reports every port on every poll, and core rewrote every one of those rows every time —
  1,159,864 row updates per cycle at 50,000 nodes × 24 ports — whether or not the device had said
  anything new. Measured against a live firewall (16 ports, ten of them down) over five poll
  cycles: **not one of the eleven device-supplied columns changed on any row.** Core now updates a
  row only when a stored value would actually change, and advances the row's `last_seen` clock at
  most once every five minutes instead of on every poll.

  Nothing about *which* value ends up stored has changed, and no interface becomes stale that was
  not stale before. The touch window is deliberately less than half the fifteen-minute staleness
  threshold, so a port that is still being walked cannot age past it; a port that has genuinely
  left the walk still goes stale on exactly the old schedule, because nothing writes its row at
  all. Two new counters say what a fleet is costing the table:
  `yagra_interface_upsert_rows_total{outcome="written"}` and `{outcome="skipped"}`.

  ⚠️ One thing an API client can see: `last_seen` on `GET /api/v1/nodes/{id}/interfaces` now
  advances at most once every five minutes rather than on every poll. The `stale` flag beside it is
  computed from the same column and is unaffected.

- **Filling a node's vendor/model no longer rewrites the row when there is nothing to fill.** A poll
  carrying a `sysDescr` updated its `nodes` row even though the statement only ever fills blanks
  and so wrote the same values back. It now writes only when a blank is genuinely filled; nothing
  reads the `updated_at` this was advancing. Small: a node stops sending `sysDescr` once its maker
  is known, so this was a handful of writes per node just after discovery, not a per-cycle cost.

- **`YAGRA_PG_MAX_CONNECTIONS` now actually reaches core.** Both compositions pass it through.
  Core has always read it and `.env.example` has always said to raise it to 50–80 at tens of
  thousands of nodes — but the variable appeared in neither `docker-compose.yml` nor
  `docker-compose.deploy.yml`, so setting it in `.env` did nothing at all. Same shape as the
  concurrency knob fixed in the previous release.

  It matters more than it looks. Measured at 50,000 nodes × 24 interfaces: the interface upsert
  rewrites ~1M rows per cycle and held every one of the default 20 connections, so unrelated
  readers queued behind it — a `SELECT` over `routing_rules` returning **zero rows took 74
  seconds**, and the topology derive took 337. The symptom is never one slow query; it is every
  query being slow at once.

- **The poll-phase histogram now says which kind of check it is measuring.**
  `yagra_poll_phase_seconds` gained a `kind` label carrying the same word core stamps on a
  dispatched job (`icmp`, `snmp_table`, `snmp_optical`, `snmp_neighbors`, …) alongside the
  existing `phase`. Without it a single distribution mixed a three-echo ICMP probe with an SNMP
  table walk — roughly forty sequential round trips — and six slow-tier walks that run once an
  hour, so "the mean poll takes 22.5 seconds" was true, unactionable, and could not say which
  check spent the time. Existing queries keep working: `sum by (phase)` gives the old view.

  ⚠️ Meraki collects are still absent from this histogram — that path fans one job out to many
  results and never records these phases. An absent `kind="meraki_collect"` means the phase was
  never recorded, not that the poll was free.

- **A poller now runs 256 concurrent probes by default, up from 64 — and the knob is finally in the
  compose files.** `YAGRA_MAX_CONCURRENT_POLLS` bounds how many probes one poller has in flight;
  it was never exposed in `docker-compose.poller.yml`, `docker-compose.deploy.yml` or
  `docker-compose.yml`, so an operator running a remote site from the generated onboarding bundle
  had no way to reach it at all. All three compositions now pass it through, with sizing notes.

  The number comes from a new bench (`cargo run --example icmp_bench`) that drives the ICMP
  transport alone against 50,000 kernel-answered targets at a 40 ms round trip, run on the same
  hardware as the 50,000-node test. Throughput is **linear in this setting well past 512** —
  64 → 530 polls/s, 128 → 1,062, 256 → 2,123, 512 → 4,178, 2,048 → 14,581 —
  with latency flat at the theoretical floor and **0.00% reply loss at 256**. So 256 is chosen for
  the other budget it shares: it is also the number of concurrent SNMP table walks a small site
  points at its own switches by default. Raise it for a large site; the transport has room.

  ⚠️ It bounds probes *in flight*, not a rate — the polls per second you get is this number divided
  by how long one probe takes, which is the device's answer rather than Yagra's.

  **Measured through the whole product, not just the bench.** A single poller carrying 50,000 nodes
  serves **1,675 polls/s at this default** — the entirety of what a 30-second interval asks for —
  with no missed cycles, nothing shed and 0.00% reply loss, at 11–14% CPU. Set the same poller back
  to 64 and it yields exactly **532 polls/s**, which is 64 divided by the 120.6 ms one poll takes,
  and it starts missing ~95,000 cycles every 30 seconds. Both points land within 1% of
  `permits ÷ probe time`, so this setting is the ceiling and there is nothing else in the way.

  The new `yagra_poll_inflight` gauge is what tells the two states apart: pinned at the cap means
  the poller is **throttled** and raising this will help; sitting below it means the poller is
  **starved** and raising this changes nothing.

- **A poller now says where a poll's time went.** Four new self-observability signals, and the
  poller's first histogram: `yagra_poll_phase_seconds{phase}` splits every poll into
  `wait_permit` / `wait_device` / `execute` / `publish`, `yagra_poll_inflight` reports how many
  probes are actually running (the count existed but only ever reached the heartbeat), and
  `yagra_icmp_echoes_sent_total` / `yagra_icmp_echoes_replied_total` count echoes on the wire
  against echoes that came back.

  The last pair is meant to be read against the host's own `nstat IcmpInEchoReps`: equal means the
  loss a poller reports is the network's, while a shortfall means replies are being dropped between
  the socket and the process — which looks exactly like unreachable devices.
- **A device that answers no SNMP at all is now asked once by the media walk, not three times.**
  Against a silent device every other SNMP check settles at two columns' worth of timeout; the media
  walk (`snmp_mau`) sat at five — measured at **10,006 ms** per poll against 15,000 unreachable
  devices — because it fired three separate walks, each starting its own truncation budget, and the
  first asked for a *single* column, which can never reach the two-consecutive-failures rule that
  ends the others early. `ifMauType` and the Cisco `portTable` columns now travel in one walk, and a
  walk that gave up two columns in a row having collected nothing reports the device as silent
  instead of returning an empty answer that reads identically to "this MIB is not implemented". That
  puts the media walk on the same 4,002 ms the other five silent-device checks converged on, and
  stops the two ENTITY-MIB walks that followed it from each buying another timeout to learn the same
  thing. A device that *answers* is asked for exactly the same four columns as before, over one UDP
  session instead of two, and nothing it reports changes.
  `yagra_snmp_walk_truncated_total{reason="silent"}` counts it.
- **A poller that cannot keep up now spends what capacity it has in the proportions the configured
  intervals ask for.** It decided what to dispatch next by walking its assignment in whatever order
  it happened to be stored — node by node, and a node's checks sit together — and it handed that
  whole batch to the workers before looking at the clock again. So a check configured every hour was
  dispatched about as often as one configured every minute. Measured on 15,000 unreachable devices
  with eight checks each: a demand ratio of **60 : 1 served at 1.03 : 1**, with the four hourly
  checks taking **65.8%** of the concurrency budget while ICMP liveness took **3.1%**.
  It now asks for only as many polls as the workers have room for, and picks the ones that have
  waited longest **relative to their own interval**. Every check then degrades by the same factor
  instead of the wrong ones not degrading at all: in steady state each tier is served in proportion
  to what its interval asks for, which is the configured ratio preserved.
  ⚠️ **A long-interval check is not starved, but on a badly over-subscribed poller it may look like
  it is.** It only out-ranks a short-interval one once it has accumulated `interval × stretch`
  seconds of lateness, and every check on that interval crosses that line at about the same moment —
  so its polls arrive in a clump, one *stretched* interval apart. Simulated at 14× over-subscription:
  the hourly tier receives nothing for 12.6 hours, then all of it, while the per-minute tier runs
  every 833 s. That is the same 13× stretch for both, and it is also a fleet that needs more pollers.
  ⚠️ **Nothing changes on a poller that is keeping up.** When everything that is due fits in the
  batch, every due check is dispatched exactly as before; the ranking only decides who goes first
  when there is not enough room for everyone. And this reorders work rather than creating capacity:
  a poller that is short of concurrency is still short of it, and the answer to that is still more
  pollers.
  Two meters come with it. `yagra_poll_deferred_specs` is how many due checks did not fit in the
  last batch — the instantaneous depth, which nothing reported before.
  `yagra_poll_cycles_missed_total` now counts the cycles a deferred check lost: the backlog used to
  sit in the dispatch loop rather than in the poller's schedule, so how much of it that counter saw
  depended on how long that loop took.

### Bug Fixes

- **Every discovered endpoint was listed as `0.0.0.0`, and every monitored node was reported as
  unmonitored.** Both come from one mistake in three statements: an address was read out of
  PostgreSQL with an explicit cast to text. `inet`'s default display omits the netmask, but the
  cast does not — `10.0.0.1` comes back as `10.0.0.1/32` (and `2001:db8::1` as
  `2001:db8::1/128`), which is not a parseable address. So the endpoint list fell to its "this
  cannot happen" placeholder on every row, the known-address set the sweep subtracts silently lost
  **all** of its node addresses, and importing a discovered endpoint would have created a node at
  `0.0.0.0`. The three projections now use `host()`, which returns the address alone. Discovery
  is off by default (ADR-043 Increment 3), so a deployment that never enabled the ARP walk was
  never affected; one that did will see its endpoint list correct itself on the next sweep, and the
  rows written for its own nodes age out inside the seven-day retention window without any manual
  cleanup.

- **Turning the interface media walk off in Settings did nothing.** The switch and its interval
  were written to the settings row correctly, and then read back as their defaults by everything —
  the Settings page that re-rendered them, and the scheduler that decides whether to issue the walk.
  So an operator could switch `ifMauTable` collection off, see it come back on, and have their
  devices keep being walked once an hour. The reader's `SELECT` named eight of the ten columns the
  writer writes, and a column that is not selected is indistinguishable, at the point it is read,
  from a column that does not exist yet mid-upgrade — which is what the per-field fallback to the
  default is *for*. Present since the media walk shipped. The projection now names every column, and
  a test writes all ten values and reads all ten back.

- **A report's "Fires in window" was silently low on a busy fleet, and disagreed with the "Top
  alerting nodes" section two pages later in the same document.** The summary counted alert fires by
  folding the most recent **1000** alert-history rows in memory and then filtering them to the
  report's window, so any deployment with more than that many alert transitions inside the window
  under-reported — and because those 1000 rows are shared with the *resolutions*, the ceiling on
  fires alone is lower still, by however much of the log is alerts clearing. The ranking beside it has always been a database aggregate with
  no such ceiling, so one report could contradict itself. The count is now an aggregate too, taken
  from the same instant as the ranking. Reports generated before this version keep the numbers they
  were rendered with; re-run one to get the corrected figure.

- **An alert about a node deleted while core was stopped stayed open forever, in Yagra and in
  PagerDuty/JSM.** Deleting a node produces no poll result, so nothing on the poll path can resolve
  its alert; a periodic sweep closes it instead, and that sweep reads the alert engine's in-memory
  set. Which works only if the alert is *in* that set — and the startup restore deliberately dropped
  every stored alert whose node no longer existed. So a deletion that happened while core was down
  (an upgrade, a maintenance stop, a load-test teardown) left its alerts unresolvable: the restore
  discarded them, the sweep never saw them, and their rows stayed `resolved = false` for the life of
  the deployment. Measured on the lab core: 15,000 nodes deleted against a stopped core left
  **43,227** rows open. The incidents those alerts had opened in an external tool stayed open too,
  until a human closed each one by hand.
  The exclusion was correct when it was written — nothing could then resolve such an alert — and
  stopped being correct when the deleted-node sweep shipped in v0.3.4. Those alerts are now read
  back at startup as well, into the alert set only, so the existing sweep closes each one **as a
  resolution**: the History row is written and the resolve reaches the notification channels, which
  is what shuts the external incident.
  ⚠️ **The first start after upgrading can emit a burst of resolutions** — one per alert about a
  node deleted while core was down that is still inside the alert-history retention window. They are
  resolutions, so nothing pages; a deployment with no notification channels sends none at all.
  ⚠️ **The fleet's per-state breakdown can over-report for a few seconds after such a start.** A
  restored alert contributes its node to the rolled-up state even though the inventory no longer has
  it, so `GET /api/v1/fleet/summary` can briefly sum to more than its own total. The sweep now runs
  every 5 seconds for the first 2 minutes of a process (60 seconds thereafter, unchanged) so the
  window closes promptly.

- **Notification channels, OIDC single sign-on and forwarding destinations each stopped working the
  moment one was configured.** All three read the envelope-encryption key generation (`key_id`) as a
  64-bit integer out of a 32-bit column. sqlx checks a column's type when the row is decoded, so the
  read failed — and each caller degrades a failed read to an empty result rather than an error. A
  deployment with a notification channel therefore loaded **zero** channels and delivered **no
  notifications at all**, saying so only in a log warning every 30 seconds; the same fault made an
  OIDC provider unusable for sign-in and stripped the stored credentials from every forwarding
  destination. Fixed in all three readers, with a check that derives the correct width from the
  schema so a future reader cannot get it wrong.
  ⚠️ **If this deployment has a notification channel, no notification has ever been delivered from
  it.** Nothing was lost — alert history, alert state and acknowledgements are unaffected — and
  channels start working on this version with no action needed. Alerts that fired while the channel
  was inert are not re-sent.

- **Deleting a node now closes the alerts it had open.** Nothing polls a node that no longer exists,
  so no poll result could ever visit its checks again and no code path could resolve them. The alert
  stayed active in the UI, the incident stayed open in whatever external tool its dedup key had
  reached, and the node stayed in the fleet summary's per-state breakdown — which is why that
  breakdown could add up to more than the fleet's own total. Restarting made the alert vanish from
  the UI **without ever having been resolved**, which is what kept this hidden.
  A leader-only sweep now closes each such alert as an ordinary resolution — a resolved row in alert
  history, and a recovery on every routed notification channel — and drops the node from the liveness
  map and the dependency-suppression down-set. Deleting many nodes at once produces one recovery per
  closed alert, deliberately: withholding them would leave exactly those incidents open, which is the
  fault being fixed.
  ⚠️ A node deleted straight in the database rather than through the API or the WebUI is not noticed
  until some other configuration change happens, because that is what rebuilds the node inventory the
  sweep reads.

## v0.3.4 — an upgrade asks what to move and shows the sites moving, and a poller changes pool without a restart

### Breaking changes

- **`GET /api/v1/system/upgrade` no longer returns `pollers` or `poller_alignment`.** They are
  replaced by one `components` list — core and every poller, with what each runs, whether an
  upgrade can move it and why not. The two fields answered the same question from opposite ends
  (who an upgrade carried and stranded; who was off core's build) and could disagree about which
  poller a row was. `GET /api/v1/system/upgrade` also gains `poller_convergence`, and
  `POST /api/v1/system/upgrade` accepts `include_core` and `pollers` — both optional, and a body
  that omits them means exactly what it meant before.

- **A remote site that was already running must have its stack recreated once, before the next
  central upgrade.** On the machine at each site:
  `docker compose -p yagra-poller -f docker-compose.poller.yml up -d`. That replaces the site
  updater with this release's definition. An updater created by v0.3.3 or earlier runs
  `docker compose` from inside its own filesystem, so the poller's certificate directory — mounted
  by a relative path — resolves to a host directory Docker then creates empty. The replacement
  poller starts, has nothing to trust the bus with, and never reconnects, while both the site and
  Settings ▸ Upgrade report success. A pool with other live pollers keeps monitoring, because its
  nodes move; a single-poller pool goes dark until this is done by hand. Sites brought up from a
  bundle issued by this release are unaffected, and re-issuing a bundle and unpacking it performs
  the same repair.

### New Features

- **Poller pools can be created, described and deleted from Settings ▸ Pollers.** A pool used to
  exist only as a side effect of typing an unknown string into a node's assignment; there is now a
  card at the end of the pool strip that creates one, and a ⋮ on each card to edit its description,
  rename it or remove it. Deleting is refused while nodes, folders or pollers still name the pool,
  and renaming carries the pool's nodes, folders **and pollers** to the new name in one step. It is
  refused only when a poller serving the pool cannot follow a change — it is offline, or its build
  predates this release. The default pool is the one exception: it can be described but not renamed
  or deleted, because its name is fixed in the code and every node that is in it only by inheritance
  would be left behind under a new one.

- **A poller can be moved between pools from the WebUI, and it moves immediately.** Drag a poller's
  grip onto a pool card, or use Move in its Pool cell; it starts polling the new pool at once.
  **Nothing restarts** — not core, not the poller, and nothing at the remote site: core is now the
  authority for which pool a poller serves, tells the poller on its next working-set snapshot, and
  the poller re-points its bus subscriptions in place. `YAGRA_POLLER_POOL` still decides where a
  poller lands the first time core sees it, and is ignored after that, so restarting a container no
  longer reverts a move.

- **A move that would leave a pool unmonitored asks first.** When the poller being moved is the last
  live one of its pool and that pool still has nodes, the move stops and offers two answers: bring
  those nodes to the destination as well (one transaction, monitoring never stops), or leave them
  and accept that they stop being polled. Every other move goes straight through with no dialog.
  `PUT /api/v1/pollers/{id}/pool` refuses with `409` `source_pool_would_empty` unless the request
  says which, so a client that skips the question gets the refusal rather than a pool that silently
  goes dark. Both the dialog and that refusal count the pool's **effective** nodes — a node's own
  setting, else the nearest ancestor folder's, else the default — which is what the rest of the
  product means by the nodes a pool polls.

- **A poller older than this release cannot be moved, and the screen says so.** Its Pool cell offers
  no control and explains why. Moving one would half-work: it would take the new pool's working set
  while "poll now" and discovery kept going to the old pool's subject, where nothing is listening
  and the messages are discarded with no error. Upgrade the poller first — Settings ▸ Upgrade does
  it. Offline pollers are refused for the same reason.

- **The pool strip is now labelled and selects.** It carries a heading naming what those cards are,
  and pressing one narrows the table to that pool's pollers. Pressing the card again, the filter
  chip's ✕, or Escape clears it. A card is also a drop target for a poller being dragged. The
  cards write the screen's existing pool column filter rather than a selection of their own, so the
  two cannot disagree.

- **`GET /api/v1/pools` gains an optional `description` per pool**, and `GET /api/v1/pollers`
  gains `can_change_pool` per poller and `description` per pool summary. New endpoints:
  `POST /api/v1/pools`, `PUT|DELETE /api/v1/pools/{name}` and `PUT /api/v1/pollers/{id}/pool`
  (all Admin). The pool option list still merges the pools nodes use, the pools folders assign and
  the pools live pollers report — a pool with no row keeps appearing.

- **A poller connecting over an authenticated bus is now scoped by the inventory, not by what it
  says about itself.** With Auth Callout enabled, the pool a poller is granted access to comes from
  its `pollers` row rather than from the name it presents at connect, so a registered poller can no
  longer name another pool and be issued that pool's job subject — which carries plaintext device
  credentials. A poller with no inventory row (first contact, bootstrap secret) is unchanged.

- **Upgrading now asks what to move.** Pressing Upgrade opens the components list — core, the
  co-located poller and every remote site, each with its current version, the version it would move
  to and a checkbox, all ticked. Pressing Upgrade again starts the work. Unticking a row leaves that
  component on its build; unticking core makes it a poller-only upgrade, which is how a deployment
  whose sites have drifted brings them across without restarting anything of its own. The separate
  "Pollers on a different build" card is gone — it was the same operation with no choices.
- **The poller half of an upgrade has a progress bar.** Core's own track ended at "Verifying", and
  everything after it — a site fetching the image over its own link, one container recreated at a
  time per pool — was invisible for as long as half an hour. Each site now shows where it is, and
  the record is kept after the run, so **a site that did not come back is named**. Before this it
  reached only the audit log: a site killed by its own upgrade dropped off the live poller registry,
  so it vanished from the screen and the deployment reported itself aligned.
- **Settings ▸ Upgrade is five cards instead of eight**, in the order the questions arise: what is
  running, how to upgrade it, installing from a file, what is happening now, and how far back it can
  be taken. The database schema moved inside "Running build" and "Upgrading from here" is now
  "System upgrade".

### Improvements

- **The deployment composition passes `YAGRA_POLLER_POOL` through to the co-located poller.**
  Setting it in `.env` now places that poller in a named pool the first time core sees it; before,
  the value sat in the file and reached nothing. Leaving it unset is byte-identical to every
  previous release — the binary's own default is `default`. The remote-site composition has always
  passed it.

### Bug Fixes

- **The site updater now runs `docker compose` from the directory the host knows the site by.** It
  reads that path back from the `com.docker.compose.project.working_dir` label, the way the central
  updater already does, instead of from a container-local mount point. It also refuses — naming the
  repair command — when that label points at a directory holding no `docker-compose.poller.yml`,
  and refuses to recreate a poller whose certificate directory is empty rather than replacing a
  working site with one that cannot reach the bus.
- **A remote poller upgrade no longer waits out the full prefetch budget when the site cannot
  report progress.** Pollers now advertise `upgrade-report`, so core can tell a build that will
  relay its site updater's status from one that never will. Without that claim core stops waiting
  immediately whenever the pool still has another live poller — the apply pulls anyway, so the cost
  is a longer outage at a site something else is covering — and keeps the blind wait only for a
  single-poller pool, where pulling before the outage is the only thing keeping the gap short.
  Measured: a site whose prefetch finished in six seconds still waited 870 seconds for its apply.

## v0.3.3 — remote-site pollers upgrade with the deployment, and a button brings back the ones that drifted

### New Features

- **Remote-site pollers now upgrade with the deployment.** The site updater that installs a release
  at a monitored site has shipped commented out since ADR-051, so no remote poller ever advertised
  `self-upgrade` and a press of Settings ▸ Upgrade silently moved core and the co-located poller
  only. It now ships as a real service behind the compose profile `self-upgrade`, and the site
  bundle (Settings ▸ Pollers ▸ "Issue token & download") writes `COMPOSE_PROFILES=self-upgrade` into
  the generated `.env` — **the checkbox on that dialog is ticked by default**. Untick it, or empty
  the value in the site's `.env` later, and nothing at that site holds a Docker socket. Change it in
  `.env` rather than in the composition: an upgrade reinstalls the composition from the release
  being installed, and never touches `.env`.
  ⚠️ **Read what this grants before rolling it out.** The sidecar runs as root with the host's
  Docker socket. It listens on no network, a command carries a version tag and never a repository
  (so the worst a forged one installs is a published Yagra poller release), and the bus permits a
  poller to *receive* upgrade commands and never to send one — so no site can act on another. What
  it does mean is that whoever controls the central deployment can replace the Yagra poller at every
  site. Existing sites keep their current behaviour until they are handed a re-issued bundle.
- **A button to bring pollers onto core's build**, at Settings ▸ Upgrade, when any self-upgrading
  poller is on a different version. Until now commands went out only as the tail of core's own
  upgrade, so a site stood up afterwards — or one that failed and was fixed, or one that only
  enabled its updater today — stayed behind until the *next* release. **Nothing in this deployment
  restarts**: each pool is brought across one poller at a time, so a pool with more than one keeps
  monitoring throughout. A poller *ahead* of core is moved back to it, because that skew is the
  direction the bus does not promise.

### Improvements

- **A poller upgrade no longer waits fifteen minutes before it starts.** Core split an upgrade into
  a prefetch (the site pulls the image, monitoring continues) and an apply (the container is
  recreated — the outage), but had no way to learn the prefetch had finished, so it slept out the
  whole budget before the first apply of every pool. Sites now report their updater's progress on
  the heartbeat, and the apply starts as soon as the image is local. **Both places that list a
  poller show that progress**: the Pollers page, and the rows of the align button's own card at
  Settings ▸ Upgrade — `fetching` / `installing` while a site works, and `stuck at <step>` when its
  updater gave up, which is the only place the stalled pool is named.
- **"This pool will go dark" is now said before the button is pressed, and said correctly.** The
  warning counted pollers being upgraded rather than pollers in the pool, so a pool of three where
  one site could replace itself was announced as losing coverage while two pollers polled
  throughout. It now names the pools that genuinely have a single poller, on the confirmation.

## v0.3.2 — per-poller bus credentials finally run, and the co-located poller is back in the inventory

### Breaking changes

- **On a deployment that accepts remote pollers, a poller that has never been registered can no
  longer register itself by connecting.** Auth Callout is now switched on with remote acceptance
  (see below), and it refuses a poller id that has no row in the inventory — which is what makes
  "remove this poller" stick, and what stops one site's leaked `.env` from being used to claim
  another site's identity and receive its device credentials. That gate was written in v0.2.13 and
  had never once closed, because the callout it depends on could not be enabled.
  **Every poller connecting today keeps working**: it already has an inventory row, because its own
  heartbeats created one. What changes is the future — a *new* site is registered by issuing it a
  token at Settings ▸ Pollers, not by starting it. The pollers inside the central deployment are
  registered for you when you turn remote acceptance on.

- **The poller inside the central deployment is now called `local` instead of being named after its
  container.** Left unset, a poller takes its container hostname as its identity, and Docker invents
  a fresh one every time compose recreates the container — so every upgrade left another dead row
  behind on Settings ▸ Pollers. On a deployment that accepts remote pollers it was worse than
  untidy: the *live* poller stopped appearing at all. It kept polling normally, but the same release
  that turned self-registration off could not give it a row, because it connects on the internal
  account that Auth Callout deliberately does not challenge — so it was neither refused nor
  registered. After upgrading it appears once, as `local`, and stays there across restarts.
  **The rows left by its earlier identities are not removed for you**: they are offline, so delete
  them from Settings ▸ Pollers when you are ready. Expect this upgrade to add one last one of those
  beside `local` — core also asks the updater which pollers belong to this deployment, and that
  answer is a file refreshed on a timer, so at the moment core starts it still names the container
  compose has just replaced. It is created alongside `local`, not instead of it, and it is offline
  like the rest. Set `YAGRA_POLLER_ID` in `.env` to choose a different name.

### New Features

- **Per-poller bus credentials now actually work, and there is nothing to set up.** Job messages on
  the bus carry plaintext device credentials, and the shared `poller` account that authenticated
  remote sites could read *every* pool's assignments — so one site's credential was, in effect, the
  whole fleet's. NATS Auth Callout closes that by having core mint each connecting poller a
  credential scoped to exactly its own subjects, and it is now enabled by the same switch that opens
  the bus. Core generates the signing key on first start and keeps it sealed in the database with
  the same envelope encryption as every other secret; its public half is written into the bus's own
  configuration by the same one-shot that writes the rest of it.
  This capability has been documented as available since v0.1.x and **had never run anywhere**.
  Enabling it took four manual steps, and the last of them was an edit to a configuration file that
  Yagra reinstalls from its image on every start — so the setup erased itself. The variable core
  needed in order to answer a callout at all was also commented out of the shipped composition.
  Both are fixed. A deployment that mounted an account key by hand keeps using it:
  `YAGRA_NATS_CALLOUT_SEED_FILE` still takes precedence.

### Bug Fixes

- **The remote-site poller composition now honours `YAGRA_IMAGE_REPO`.** The reference
  documentation has listed that variable as applying to `deploy, poller` for as long as it has
  existed, but `docker-compose.poller.yml` named `ghcr.io/horryworks/yagra-poller` outright — so a
  site serving Yagra from an internal mirror could redirect the central stack and not its own
  pollers, with nothing to say so. It now reads `${YAGRA_IMAGE_REPO:-ghcr.io/horryworks}`, the same
  spelling `docker-compose.deploy.yml` uses, and the default is unchanged.
- **The remote-site composition's own header described the procedure from before v0.2.13**, and
  that file travels inside every site bundle — so each new site was handed instructions telling it
  to start the central bus from a hand-edited `nats-server.conf` and to assemble a `.env` from a
  dialog. Both were replaced when the "Accept remote pollers" switch and the downloadable site
  bundle shipped. The header now points at the README beside it and at that switch. Bundles already
  downloaded keep the old text; issue a new one to replace it.

## v0.3.1 — the bus can be opened to remote pollers, and a remote poller can now start against it

### Bug Fixes

- **Settings ▸ Pollers ▸ "Accept remote pollers" now works. It had never once succeeded since it
  shipped**, and the reason was eight separate defects in series — each one hidden by the one before
  it. (1) The request returned HTTP 500: core reissued the bus certificate and then tried to write it
  onto a volume it mounts read-only, and because the database write lands first, the stored
  certificate and the file on disk were left disagreeing with no way to converge. (2) With that
  fixed, the request was accepted and silently refused: the sidecar that performs the change writes
  the deployment's `.env` and runs `docker compose` from the deployment directory, but does not have
  that directory mounted — the upgrade path runs the same commands inside a container that does, and
  only this path lacked it. (3) With that fixed, the switch completed in 11 seconds and then put core
  into a crash loop: the first TLS bus URL this product has ever run with hit a rustls configuration
  that no code path had reached before. The same defect stopped a **remote** poller dead — measured
  2026-08-26, a poller from the previous release crash-looped against the encrypted bus before it
  reached authentication at all, so no published release could take on a remote site. (4) With
  that fixed, the bus itself refused to start roughly
  three times in ten: the generated password is substituted into the NATS server configuration and
  parsed there, so one beginning with a digit is read as a number and rejected. Generated bus
  passwords now always begin with a letter. (5) With that fixed, the bus came up and the WebUI
  answered 502 to every API call: the change recreates core, which moves it to a new container
  address, and the web edge resolves that address once at startup — so it kept dialling the old one.
  The change now recreates the web edge too. (6) With that fixed, core connected to the encrypted
  bus with no credentials at all and was refused: the NATS client library does not read the
  username and password from the connection URL, and core was handing them over that way — the
  poller had always supplied them correctly, so a working implementation sat beside the broken one.
  (7) And the poller could not read the bus certificate: it runs under a different account from
  core, and the certificate directory was not traversable by it. The certificate is public by
  design — it is the file the WebUI hands to remote sites — so the directory is now readable while
  the private key beside it stays restricted. (8) And with TLS working, the poller was refused as
  well: it always announced itself by its own identifier, which is what the optional per-poller
  authorization mode wants, while the mode that ships expects the shared account name written in
  its connection URL. Which name to present is now a deployment setting rather than a fixed choice.
  If you tried this switch on v0.2.13 or later, nothing you did was wrong.
- **The bus change no longer widens `.env`.** Rewriting it from the sidecar left the file
  world-readable and owned by root — it holds the database password and, once the switch is on, both
  bus passwords. It now keeps the permissions and ownership it found.

## v0.3.0 — every device is polled on schedule again, an alert outlives a restart, and the code beneath was rebuilt

**This release is mostly a rebuild of the code, not of the product.** Since v0.2.0 the backend had
grown a handful of very large files that several unrelated jobs shared — core's startup file alone
had reached 5,066 lines, and the poller's 1,097 — and a file like that is where a defect hides:
nothing tells you that the piece you are editing is also read by something you have never looked
at. Eighteen of this release's design decisions (in the range ADR-083 to ADR-104) took those files
apart along the lines their contents actually follow, and pinned each new boundary with a test that
fails the build when someone crosses it. Core's startup file is now 2,100 lines and the poller's
450; the Troubleshoot analyses, the scheduler, the passive-event pipeline, the database layer, the
reports, the configuration bundle, the MCP tool surface and the poller's per-check conversations
each became a directory of small files instead of one. 158 test functions were added.

**None of it was meant to change what Yagra does**, and none of it is what the sections below
describe — those are the ordinary user-visible changes, and they were written and shipped on their
own merits. The reason to mention the rebuild at all is that it sets the cost of everything after
it: a defect is now cheaper to find, and a new check, report section or analysis is cheaper to add.

**The positioning has not changed.** v0.3.0 is still an **open beta**, exactly as v0.2 was — the
minor bump records the size of the internal change, not a claim that the system has matured past
it. Run it alongside your existing monitoring rather than in place of it. Upgrading is unchanged
too: the stores, the API and the bus messages are the same, so a v0.3.0 core still runs with
v0.2.17 pollers during a rollout.

### New Features

- **Device profiles now say which of the metrics they collect are alerted on other profiles but
  not on theirs.** Expanding a profile’s *Metric sets* in Nodes ▸ Device profiles names them, and
  links straight to Alerts ▸ Metric alert rules. It is the case where a device is polled, the
  series is stored, and nothing can ever fire: the vendor default rules each name the built-in
  profiles they were written for, so a profile you built yourself collects the same metrics
  without inheriting the rules.
  - **Only a metric some rule already bounds can be named.** Most of what a profile collects is
    never meant to carry a threshold of its own — raw counters, per-port values bounded on the
    port instead, and the raw halves a percentage divides — so counting those would have put a
    warning on almost every profile.
  - It checks fleet-wide and profile scope only. A group, folder or node rule reaches some of a
    profile’s nodes rather than all of them, and replaces a profile rule rather than adding to
    one, so it is not a baseline — the wording says so rather than calling the metric unmonitored.
- **Ten new metrics for the things devices don't report directly — memory, disk, swap, CPU and
  load, as percentages.** A device usually reports two raw numbers (a total and a free, or a used
  and a free) and leaves the percentage everyone actually monitors on to the reader. Yagra now
  computes it: `huawei_mem_used_pct`, `cisco_mem_used_pct`, `cisco_cpu_mem_used_pct`,
  `cisco_cemp_mem_used_pct`, `hr_storage_used_pct`, `ucd_mem_used_pct`, `ucd_swap_used_pct`,
  `ucd_cpu_used_pct`, `ucd_load_per_core` and `poe_power_used_pct` are selectable in
  Alerts ▸ Metric alert rules like any other metric.
  - **Default rules ship for six of them** — the three Cisco memory pools, and Net-SNMP memory,
    swap and load-per-core. The other four deliberately have none: Yagra already ships a default
    on a metric that measures the same thing (`huawei_mem_usage`, `ucd_cpu_idle_pct`,
    `ucd_disk_used_pct`), and paging twice for one condition is a bug rather than thoroughness.
    `poe_power_used_pct` has none because what counts as an over-subscribed power budget is a
    site decision, not a device fault.
  - They are **computed, not collected**, like the four interface-utilisation metrics: they are
    evaluated once a minute rather than on every poll, so a rule's "consecutive breaches" counts
    minutes; and they exist in no time series, so `query_metrics` cannot return one and there is
    no chart of its own.
  - A metric with several rows on one device — a filesystem each for `hr_storage_used_pct`, a
    memory pool each for the Cisco ones — pairs its two halves **within a row** before dividing,
    and the rule fires on the worst row.
- **A default alert rule for BGP**: `bgp_peer_state` is now critical when a peer is anything but
  *established*, after three consecutive polls so a normal reconvergence does not page.
- **One threshold rule can now bound a metric on both sides.** A rule carries
  `warning_below` / `critical_below` / `warning_above` / `critical_above`, so "alert when the
  optical receive level falls below -20 dBm **or** rises above -3 dBm" is one rule instead of two.
  Alerts ▸ Metric alert rules shows two rows of boxes — *alert at or below* and *alert at or
  above* — and the direction selector is gone: which way a rule faces is read from the numbers.
  Filling only one row is a one-sided rule exactly as before.

### Improvements

- **A stuck notification endpoint no longer holds up everything else.** While Yagra was
  delivering one notification it held a single lock over its whole notification setup —
  channels, routing rules and mutes together — for as long as the delivery took. A vendor
  endpoint that stopped answering could hold that for up to 31.5 seconds per notification (three
  attempts at a ten-second timeout plus backoff), or longer when the vendor answers "too many
  requests", multiplied by the number of channels an alert fans out to. Everything queued behind
  it: notifications for other channels, and the thirty-second refresh that applies a mute — so
  muting a noisy node during an incident could take a minute to take effect, exactly when it was
  needed. Delivery now takes a snapshot instead of a lock. One channel still delivers one
  notification at a time, so a recovery can never overtake the alert it resolves, but a channel
  that is not answering only holds up its own queue. ⚠️ A notification already in flight when a
  channel is deleted can still be delivered to it; previously the deletion waited.

- **Notification delivery is now measurable.** `yagra_notification_dispatch_total` counts every
  delivery by route, lifecycle event and outcome (`delivered` / `suppressed` / `failed`), and
  `yagra_notification_delivery_seconds` records how long each took including retries. Until now
  the outcome only ever appeared in a log line, so "our PagerDuty integration is wedged and every
  page is half a minute late" was not something a dashboard could show.

- **Values that no longer fit their column can be read on hover.** A filter's summary under a
  column header, a raw id, an alert history timestamp, a forwarding rule's condition count and the
  metric-and-threshold line on an alert row all truncate when the window or the column is narrow,
  and several of them had no way to see the rest — or offered a tooltip that answered a different
  question, such as the internal check id instead of the sentence that was cut. Each now carries
  the whole value in its tooltip.

- **A node going down now opens one incident, not two.** When a device stopped answering, Yagra
  raised both a node-down alert and an SNMP-down alert, and because the deduplication key carries
  the check id, PagerDuty and Jira Service Management opened a separate incident for each — one
  outage, two pages, two to close by hand. Every alert on a node that is down is now rolled into
  that node's own outage: it stays visible in Alerts and in History exactly as before, but it does
  not page separately. A check that is still failing once the device answers again — an SNMP agent
  that stayed dead while ICMP recovered — starts paging on its own, which is what the built-in
  SNMP rule was always for. ⚠️ The two checks run on different intervals, so roughly half the time
  the SNMP alert commits first: there, one page is sent and then closed automatically when the
  outage commits, the same as an alert that beats its parent's dwell today.
- **The host resource charts on System Health now average each step instead of sampling one point
  out of it.** Host metrics are written every 15 seconds, and the range query returned a single
  raw sample per step and discarded the rest — so a signal that rises and falls on a cycle was
  read at whatever point of that cycle the sampling grid happened to land on. Restarting a poller
  was enough to shift the phase and make CPU appear to jump from 41% to 86% with no change in
  load at all. The charts now show the mean over each step, and the step will not go finer than
  the sampling interval. **Expect the line to sit higher than it used to**: it was previously
  drawing a moment, not an average.
- **ClickHouse's own log tables are now bounded.** Yagra ships ClickHouse with stock settings, and
  stock ClickHouse logs at `trace` level and puts no expiry on its nine `system.*_log` tables. On
  one month-old deployment they held 2.3 GiB across ~693 million rows — against 49 MiB of actual
  flow data — and roughly a third of a CPU core went to merging them, much of it logs about
  merging those very tables. The shipped composition now logs at `information`, samples
  asynchronous metrics once a minute rather than once a second, and declares a 7-day expiry;
  core applies the same expiry to the tables an existing deployment already has, since a
  configuration file only ever governs tables at the moment they are created. Set
  `YAGRA_CLICKHOUSE_SYSTEM_LOG_RETENTION_DAYS=0` to leave `system.*` untouched — that is the
  setting for a ClickHouse the deployment does not own. **The first start after upgrading will do
  real work** clearing what has accumulated.
- **The MCP `get_active_alerts` tool now refuses an unrecognised `min_severity` instead of
  ignoring it.** The value was ranked by a string comparison that scored anything it did not
  recognise below `info`, so `min_severity: "fatal"` matched every alert and the caller read the
  unfiltered list as the answer to a narrowed question. It is now parsed, and `info`, `warning`
  and `critical` are the accepted values — the three the tool description has always advertised.
- **A second rule for the same metric at the same scope is now refused with 409.** Before ranges
  existed, writing "below 10" and "above 90" as two rules at one scope was the only way to
  express a band — and the second one was stored, listed, and never evaluated, because rule
  resolution merged every rule at the winning scope under a single direction. One rule holds both
  sides now, and the duplicate is refused at the moment it is created rather than going quietly
  inert. Existing duplicates are left alone.
- **A rule that names no bound at all is refused.** It could be created, and it could never fire.
  Reachability (`__liveness__`) is the deliberate exception — it asks whether the node answered,
  not whether a number is out of range.
- **`?direction=below` now returns rules that bound a metric from below even when they also
  bound it from above.** The filter reads the bounds rather than the rule's reported primary
  side, on `GET /api/v1/thresholds` and the `get_config(kind=thresholds)` MCP tool alike.
  Nothing that matched before stops matching.
- **The configuration bundle now validates `scope_level` and `direction` on import.** Neither
  column has a database constraint and the importer bound them straight through, so a bundle
  carrying `"Below"` — one capital, from a hand edit — imported as `above` and inverted the
  rule. Such a row is now skipped with a `skipped_invalid_value` note instead.

### Bug Fixes

- **Every node is polled at the interval it is configured for again, instead of once every ~39
  minutes.** The poll loop waited for a device's in-flight probe *before* handing the job to a
  worker, so one device's turn held up every other device's job behind it — a loop whose entire
  purpose is to fan out was fanning out one device at a time. Nothing was dropped and no counter
  said so: measured on the test deployment, 4.8 polls a minute across 187 checks with a 60-second
  interval configured, the poller at 15% CPU and 62 of its 64 concurrency slots free. It gets worse
  the more unresponsive devices a deployment has, because their timeouts are what the loop waits
  out. The visible symptom was a node's Interfaces tab greyed out for most of every cycle, its
  throughput column reading "—", since a row is marked stale after 15 minutes without a walk.
- **The fleet no longer reports itself healthy for the first minutes after a core restart.** A
  check that had not yet concluded anything still held a starting value of "ok", and that value
  was published as the node's state — so after every restart the Nodes page, the fleet summary and
  the MCP node list called devices healthy until each had failed enough consecutive polls to
  commit. Measured on the test server: five minutes after a restart, 15 of 22 stopped devices were
  reported healthy, and the window is not fixed — it counts poll results rather than seconds, so it
  stretches exactly when a large outage slows polling down (1.4 to 24.75 minutes in that run). A
  node the engine has not yet concluded anything about now reads `unknown`, or `ok` if it has
  recently reported in, and nothing about when an alert fires has changed.
- **An alert now survives a core restart instead of being raised a second time.** Alert state was
  held only in memory, so a restart made every still-broken device look new: it re-fired, adding
  another never-closed entry to Alerts > History for the same continuous outage. Worse, a device
  that recovered *while* core was down was never seen to recover, so no clear was ever sent and the
  incident stayed open in PagerDuty or Jira Service Management until somebody closed it by hand.
  Core now reads the alerts that were open when it stopped back out of its own history at startup.
  ⚠️ **On the first start after upgrading, alerts that were left open by this bug and whose devices
  have since recovered will clear** — one clear each, and each of them closes an incident that
  should have closed already.
- **Alerts > Event rules showed `severity.critical` in its Severity filter instead of `Critical`.**
  The dropdown built its label from a key that screen's namespace does not carry, so the filter
  named the severities differently from the badges in the column it filters. It now resolves them
  the same way the other three severity filters do.
- **An `info` severity was grey on Alerts > Routing and blue on Alerts > Event rules.** The two
  neighbouring screens kept their own colour maps. Grey was also what Routing gives a rule with no
  severity at all, so a rule routing only informational alerts looked like a rule routing
  everything. Both screens now use one map, and `info` reads as `info` on each.

- **The MCP `get_system_health` tool advertised the wrong permission for two of its sections.**
  Its published description said the `forwarding` and `upgrade` sections need `manage-config`;
  they have needed `manage-system` since the roles were split. The enforcement was always right,
  so the effect was on advice rather than access: an AI client reading the description told the
  operator to grant the wrong privilege, and the call was still refused afterwards. The text now
  matches what the tool demands, and a test compares the two.

- **An alert from a two-sided rule named the wrong bound.** A rule bounding a metric on both
  sides is filed under `above`, and the alert published that side's numbers whichever side the
  value had actually crossed — so a receive level of 0.909 that tripped "at or below 1.0" went
  out as `threshold: 5000.0, direction: above`, which is not merely uninformative but false.
  `breach.direction` and `breach.threshold` now name the bound the value crossed, in the API,
  the alert history, notifications and the WebUI alike. One-sided rules are unaffected: their two
  sides are the same side.

- **A threshold rule facing the opposite way to its neighbour no longer disappears.** Where two
  rules at the same scope named opposite directions, one had its bounds compared the wrong way
  round during resolution and stopped contributing. Each side is now resolved under its own
  direction, and "the more restrictive bound wins" is applied per side — the higher lower bound
  and the lower upper bound.
- **An unrecognised `direction` in the database no longer silently reads as `above`.** It goes
  through the same parse the API edge uses.
- **A bandwidth alert on a port now clears.** Once an interface utilisation or throughput alert
  fired, nothing could resolve it. The alert itself pushed the node's rolled-up state to
  `warning`, and the loop that both raises and clears those alerts skips any node that is not
  `ok` — so it stopped looking at the node it had just alerted on. Lowering the traffic, raising
  the threshold and editing the rule all had no effect; only restarting the core cleared it. The
  loop now asks for the node's **liveness** state, which an alert does not change.
- **A node carrying any other alert is no longer excluded from bandwidth alerting.** Same cause:
  a high-CPU or high-latency alert froze interface evaluation for that whole node, silently.
- **A maintenance window now silences port alerts too.** The same gate stopped the window
  substitution from ever reaching an interface check, so opening a window cleared a node's own
  alerts but left its port alerts open.
- **Deleting a port threshold rule now closes any alert it left open.** Nothing visited a derived
  per-interface check once its rule was gone, so the alert stayed active in the UI — and open in
  any external tool its dedup key had reached — until the core restarted.
- **A failed threshold read no longer resolves every alert in the fleet.** When the database read
  behind the alert configuration failed, the refresh installed an empty rule set, which every
  check read as "this rule was deleted": all open threshold alerts resolved, a recovery was sent
  for each, and they re-fired once the next refresh succeeded. A failed rebuild now keeps the
  previous configuration and is counted by `yagra_alert_config_load_failures_total`. The cost is
  that a configuration change can take an extra refresh cycle to apply while the database is
  unhealthy.

- **On a phone, the ⋮ menu on a list row now opens where it can be seen.** It was positioned
  without measuring itself, so on ten of the twelve screens that use it the menu was either clipped
  away entirely by the card it was drawn inside — pressing ⋮ appeared to do nothing — or opened
  partly off the left edge of the screen. Editing, disabling and deleting a row were unreachable
  from a phone on those screens. The menu now uses the same portalled, viewport-clamped popover as
  the rest of the app.

## v0.2.17 — alerting is yours to configure, and the threshold rules that never fired now do

### Breaking changes

- **A threshold rule now carries a *list* of targets, and the API answers with `scope_ids`
  instead of `scope_id`.** One rule can cover several profiles, folder groups or nodes — the
  two Cisco IOS profiles, say, rather than one rule each. `GET /api/v1/thresholds`,
  `GET /api/v1/nodes/{id}/interfaces/{ifindex}/thresholds` and the `get_config(kind=thresholds)`
  MCP tool now return `scope_ids: string[]`; the single `scope_id` field is gone from those
  responses. **Writes are unchanged for existing callers** — `POST`/`PUT` still accept
  `scope_id` and treat it as a list of one, and `scope_ids` wins when both are sent. A rule may
  name at most 32 targets, may not repeat one, and an `interface` rule still names exactly one
  port. Stored rules are migrated in place and a `global` rule still names nothing.

- **A threshold rule's `scope_id` is now validated.** `POST`/`PUT /api/v1/thresholds` used to
  accept any string, including an empty one — and an id that names nothing is not a rule that
  behaves oddly, it is a rule that is stored, listed, and silently matches no node at all. The
  `profile`, `node` and `group_id` levels now require a UUID and the `group` level a non-empty
  tag value, or the call is refused with `invalid_scope_id` (400). `global` is unchanged: it has
  nothing to point at, and its `scope_id` is still pinned to the empty string. Existing rules are
  untouched — this is checked on write, not on read — but editing a rule whose id was already
  malformed will now be refused until the id is corrected.

- **Node up/down is now an alert *rule*, not built-in behaviour — and it can be deleted.**
  Reachability alerting used to come from a constant in the engine: three consecutive failed
  polls, critical, no way to change either. It now comes from a rule on **Reachability** in
  Alerts ▸ Metric alert rules, seeded at the new **every node** scope with the same three
  breaches, so nothing about how quickly an existing fleet pages changes on upgrade. What does
  change: the breach count is editable, it can be overridden per profile, group or node, and
  deleting the rule switches node-down **paging** off for whatever it covered. Node state on the
  Nodes page, the fleet summary and parent-down suppression are unaffected either way — those
  are not alerting, and deleting an alert rule does not ask for them to stop. The screen says so
  when no reachability rule is left. Alert identity is unchanged (same check id, same dedup key,
  same history rows), so open alerts and open PagerDuty/JSM incidents survive the upgrade.

### New Features

- **The MCP `get_config(kind=thresholds)` tool takes the same filters the API does.** It used to
  accept only `limit`, so an AI client got the first 500 rules and nothing else — and because the
  list is ordered broadest-scope-first, a deployment with more rules than that hid its per-node
  and per-port rules from `/mcp` entirely. `search` (metric-name substring), `scope_level` and
  `direction` are now accepted, comma-separated, with an unknown value refused rather than
  dropped. This closes two questions the WebUI answers and MCP could not: *is there any
  reachability rule at all* and *how many port-level rules are there* — the screen asks both by
  filtering and reading `total`.

- **New endpoint `GET /api/v1/metric-meanings`, reachable over MCP as
  `get_config(kind=metric_meanings)` — what each metric actually measures, one sentence each.**
  The alert-rules table has always had a "What it measures" column, but those sentences lived
  only in the WebUI's translation files, so an MCP client reading the same ruleset saw a bare
  metric name. All 97 are now served (View permission; it consults no store, so it answers in
  skeleton mode too). English is the source of truth in the backend and the WebUI's English
  strings are generated from it, which is what keeps the two wordings from drifting.

- **`get_config`'s tool description now explains how to read a threshold rule.** Scope precedence
  across the six levels, that `scope_ids` holds a different kind of id at each one, that
  `dwell_samples` counts samples rather than seconds, that `__liveness__` is a sentinel rather
  than a collected metric, and that a `truncated` reply has kept the *broadest* rules — so the way
  to reach the rest is to narrow, not to raise `limit`.

- **A node's System (SNMP) readings are charts now, not a list of numbers.** The strip at the
  bottom of a node's Overview showed each node-level metric as a bare current value — a
  temperature of 60 with no way to tell a device that has been at 60 all week from one that was
  at 40 an hour ago. Each is now a card with its current value, a one-line explanation of what it
  measures, and a trend over the window Device health's range picker already selects. The history
  was always there; it was one tab away with nothing pointing at it. Metrics Device health is
  already charting (CPU, memory, sessions) are left out rather than drawn twice, and the section
  says so. Nothing changed about which metrics appear: counters and per-interface metrics are
  still reached from the Collection and Interfaces tabs.

- **Vendor alert rules are no longer labelled “every node”.** Twenty of the seeded defaults are
  about one vendor's CPU, memory or temperature register, and they now sit on that vendor's
  device profiles — `cisco_cpu_5min` on the five Cisco profiles that collect it, the Junos rules
  on the three Juniper ones, and so on. They never fired anywhere else (a node that does not
  collect the metric never evaluates the rule), but the rules list said they applied to the whole
  fleet, twenty times, which made a thirty-row screen hard to read. Four rules stay fleet-wide,
  because they genuinely are: node down, SNMP down, packet loss and round-trip time.
  ⚠️ **One consequence:** a node on a profile *you* created no longer picks these up. Add a rule
  at your own profile, or scope one to the folder group.

- **A rule can be pointed at several profiles, folder groups or nodes at once.** The add/edit
  dialog's scope control is a multi-select (a picker with chips, for nodes), and the rules list
  names every target, one per line, with the row growing to suit. One rule to edit, not one per
  target. (The list drew two names and counted the rest until the column turned out to be narrower
  than a single profile name — so the second name *and* the count behind it both fell past the
  ellipsis, and a five-profile rule was indistinguishable from a one-profile rule.)

- **“Scope level” and “Scope id” are now “Scope type” and “Scope”.** The first holds a kind, not
  a rank, and the second has shown human names rather than ids ever since the free-text box was
  replaced by pickers. Alerts ▸ Metric alert rules and the maintenance-window form now use the
  wording the scope picker elsewhere already had. Field names in the API are unchanged.

- **The packet-loss and reachability rules now say how they divide the work.** Their descriptions
  explain that partial loss means a degraded link on a node that is still answering, that 100%
  loss is what the reachability rule raises a critical for, and that reachability is the only
  rule covering a monitor Yagra never pings (a URL, a DNS name, a Meraki device) or rolling its
  alerts up under a failed parent.

- **A new deployment now ships with 30 alert rules instead of 7.** Node down, SNMP down, packet
  loss and the URL/DNS rules were the whole of it, so CPU, memory, temperature, disk and UPS state
  only ever alerted if an operator wrote each rule by hand. The seeded set now covers round-trip
  time, Linux CPU and disk, Cisco IOS/IOS-XE, Nexus, Junos, Huawei VRP, FortiOS and PAN-OS CPU,
  memory and temperature, and the four UPS readings — 23 more rules, every one of them an ordinary
  row that can be edited, re-scoped or deleted. Bounds were chosen against measured values from a
  real fleet rather than from the MIBs alone, and where a metric could not be measured the ADR
  says which ones. Existing deployments get the new rules on the next start; they are seeded with
  `ON CONFLICT DO NOTHING`, so a rule you have already edited is left exactly as you left it.
  - **Almost all of them are scoped to every node, on purpose.** A vendor metric's *name* already
    names the profile that collects it, so scoping `cisco_cpu_5min` to the Cisco profile would
    change which nodes fire not at all — while losing the nodes a profile-scoped rule cannot
    reach, namely a node with no profile and a node on a profile you created yourself.
  - **Two exceptions get a profile, because that is the only place their value can be decided**:
    URL response time (warn at 3 s) and DNS resolution time (warn at 1 s). Both were previously
    left unseeded as varying too much between environments. The spread is real, so these are
    deliberately loose — four to twenty times outside the values measured here — and warning-only,
    since a site or name that is actually down already pages through `http_up` / `dns_up`.
  - Metrics deliberately **not** given a default include chassis fan and power state (the enum
    cannot distinguish an empty bay from a failed unit without range bounds), generic
    `hrProcessorLoad` (per-core, so one busy core would alert on a healthy host), entity sensor
    values (the unit differs per row) and every counter (unchanged, and still rejected on create).

- **Alert rules for a port are created, listed and edited from the port.** Node detail ▸ Interfaces
  ▸ a port now opens the rules that govern it, with a count on the button so the fact that
  something is watching it does not have to be discovered by clicking. The list is every rule that
  reaches the port, not only the ones stored on it: a port is governed from six scope levels, and
  showing only its own would report nothing about a port that is being alerted on from the node or
  fleet level. Each row says which scope it came from and whether it is the one in force; the ones
  from a wider scope are read-only here and are edited on Alerts ▸ Metric alert rules, which the
  dialog says.

  The form asks **what to watch** — inbound or outbound traffic, link state, optical receive or
  transmit level — and, for traffic, whether the bound is **a percentage of the port's bandwidth or
  an absolute rate**. It does not ask for a metric name. Three things follow from that: the
  transmit side of a receive rule is one control away instead of a metric re-pick; the metrics that
  cannot carry a rule on a port are not offered (of the 88 in the catalogue, 7 can); and "alert
  when the link is down" writes the rule that fires. That last one is not cosmetic — `ifOperStatus`
  reports down as 2 and never returns 0, so the rule that looks right written by hand, `below 0.5`,
  can never fire at all.

- **A port's traffic can carry an absolute bound.** Two new metrics, **if_in_bps** and
  **if_out_bps**, hold receive and transmit traffic in bits per second, so "alert above 800 Mbps"
  is expressible. It could not be before: the octet counters are counters, and a fixed bound on a
  monotonic value is refused. They also reach the ports a percentage cannot — a percentage needs
  the port's speed as its denominator, and a device that reports no speed left those ports with no
  usable traffic rule of any kind.

  Both are computed at evaluation time from the same figure the Interfaces tab draws, not
  collected, so they add no series to the metrics store and cost no extra query: each direction is
  read once and yields both its percentage and its rate.

- **A rule created for a port can also be seen in the generic dialog.** When the scope is one
  interface, Alerts ▸ Metric alert rules now offers only the metrics that have a value per port.
  An interface-scoped rule on a node-wide metric saves, lists and never fires, so those were offers
  of an inert rule.

- **Alert when a link passes a percentage of its own bandwidth.** Two new metrics —
  **if_in_util_pct** and **if_out_util_pct** — carry receive and transmit traffic as a percentage
  of the speed the port itself reports, so one rule reading "above 90" covers a fleet of 1G and
  10G ports without either of them needing its own number. The two directions are separate on
  purpose: a link is asymmetric far more often than not, and a rule on one says nothing about the
  other. They are computed rather than collected — the same figure the Interfaces tab already
  draws, taken from the octet counters and the port's speed at evaluation time — so a port whose
  speed the device does not report cannot be evaluated and never fires; the count of such ports is
  published as a metric rather than left invisible.

  Rules are created from **Node detail ▸ Interfaces**: select a port and the dock offers a rule
  already pointed at it. They are listed, edited and deleted alongside every other rule on
  Alerts ▸ Metric alert rules. Evaluation is on the leader, once a minute, so a rule's breach count
  is a count of minutes rather than of polls. Two behaviours worth knowing, both deliberate: while
  a node is not reachable its ports' rules are **frozen** rather than cleared — the node's own
  alert is what pages, and a congestion alert should not silently resolve because the device went
  away — and if the metrics store stops answering, the whole evaluation round is skipped rather
  than read as "every link is idle".

- **A rule can target one port.** A new **interface** scope sits below node in the same
  most-specific-wins order as the rest, so a single uplink expected to run hot can carry a looser
  bound than the node it belongs to. It is created from the Interfaces dock, for the same reason
  the legacy tag scope is not offered in the add dialog: there is nowhere to pick a port from on a
  fleet-wide screen, and the dock is where the port is already in view.

- **A rule's metric is chosen from a searchable list that says what each metric means.** The metric
  was a free-text box whose only help was a five-entry suggestion list, against a catalog of
  eighty-eight — so writing a rule on anything beyond ICMP meant knowing the exact name.
  Alerts ▸ Metric alert rules and Alerts ▸ Mutes now open a list grouped by metric set, filtered as
  you type; the search matches the description as well as the name, so "temperature" finds
  `cisco_env_temp`. Each row carries a one-line meaning covering the unit and, where the value is
  an enumeration, what the numbers are — `if_oper_status` is 1 = up, 2 = down, and
  `ucd_load_1min` is the load average **times 100**, which is the difference between a threshold
  that fires and one that never does. **Raw counters are no longer offered**: the API has always
  refused a threshold on one (a monotonic value has no meaningful fixed bound), but until now the
  refusal arrived on save. A metric the catalog does not list can still be entered — type the name
  and the list offers to use it — because a collection item may name any valid metric.

- **A rule's scope is picked from a list, and can now be a folder group.** The scope id was one
  free-text box asking for a UUID, and the UUID it wanted — a device profile's — is printed nowhere
  in the app, so a profile-scoped rule could not realistically be created. The dialog now offers a
  device-profile list, a node search, or the inventory folder tree, depending on the scope level.
  The new **folder group** level (`scope_level=group_id`, `scope_id` a group UUID) covers that
  group **and every group inside it**, and where a parent and a child group both carry a rule for
  the same metric, the nearer one wins. The older **group** level — which matches a node's *tag
  value*, not the folder tree — keeps working and stays visible and editable, but is no longer
  offered when creating a rule: nothing in the product writes node tags, so a rule created at it
  could not match anything. Maintenance windows made the same move earlier. ⚠️ **On a downgrade a
  folder-group rule stops applying**: an older core does not know the level and reads the row as an
  inert profile rule. Nothing is lost, and upgrading again restores it.

- **Metric alert rules says what each rule is watching.** A row read `Reachability | below |
  (no bounds) | 3 breaches` — how the rule behaves, and nothing about what it measures. A
  **What it measures** column now carries a one-line explanation for every metric Yagra emits
  itself: the reachability probes and the URL, DNS and Meraki monitors. A metric with a Metric
  set entry is deliberately left blank — it is explained where its collection item is defined.
- **A "snmp down" alert, which did not previously exist.** Pollers now emit **`snmp_up`** (1 when
  the SNMP agent answered a scalar GET, 0 when it answered with nothing or the request failed),
  and a seeded rule raises critical after two consecutive zeroes. Until now an agent that stopped
  answering on a device that still answered ping produced **no alert at all**: every check on a
  node shares one reachability window, so the more frequent ICMP successes kept breaking the run
  of SNMP failures before it could commit. `snmp_up` has its own window and is unaffected by that.
- **A fourth threshold scope: "every node".** Rules could only be attached to a profile, a group
  or a node, so there was no way to state a fleet default — and a node with no profile, or one on
  a profile you created yourself, could not be reached by a default at all. `scope_level=global`
  is the broadest tier and loses to all three others, completing the precedence ADR-013 always
  described. `GET /api/v1/thresholds` accepts it in `scope_level`; `POST` ignores `scope_id` for
  it.
- **A threshold rule can be edited.** Alerts ▸ Metric alert rules only offered add and delete, so
  changing a breach count from 3 to 5 meant deleting the rule and typing it again — including its
  scope UUID by hand, and with no rule in place while you did it. Each row now has an edit action
  that opens the same dialog with the rule's values, and `PUT /api/v1/thresholds/{id}` rewrites it
  in place. The rule keeps its id, and alert identity never depended on it, so an edit cannot
  strand an open alert or change a dedup key an on-call tool is holding. Editing the
  **Reachability** rule shows its name rather than the engine's internal metric, and offers only
  the breach count — that rule carries no bounds and the engine reads none from it.
- **A default packet-loss warning.** A seeded rule warns at **20% ICMP loss** across every node,
  so degradation is visible before the node is gone. Warning only — total loss is the
  reachability rule’s job, and two alerts for one outage is a notification storm.

### Improvements

- **Preferences moved out of Settings and into the account badge, and is now a dialog.** Theme,
  language and layout used to be a page at `Settings ▸ Personal ▸ Preferences`, two steps from
  anywhere. They now sit under the initial in the top-right corner, above **Log out**, and open
  over whatever is on screen — so switching the theme no longer costs you the node or list you were
  looking at. The `Personal` group is gone from the Settings sidebar; it held that one item. The
  old address `/settings/preferences` still works: it opens the dialog and lands on the dashboard.

- **Interface threshold alerting no longer slows down as the fleet or the ruleset grows.** Three
  measured problems, all invisible in a small deployment and all of the kind that stops alerting
  rather than merely slowing it — when the evaluator's query overruns its 60-second tick, that
  minute is discarded and nothing fires. (1) Resolving a rule for one port scanned *every* rule on
  that metric, so cost grew with rules × ports: a hundred 48-port switches is 9,600 port rules, and
  one tick over 24,000 ports took 6.5 s before and 16.6 ms after. The same path serves ordinary
  polling, so every node's samples resolve faster too. (2) The query that finds busy ports named no
  nodes, so a rule on a single port still scanned every port in the fleet; it now names the nodes
  the rules cover, in batches, falling back to a fleet-wide query only when there are too many to
  name. (3) The speed lookup behind percentage rules read the whole `interfaces` table twice a
  minute; a new index makes it a single-row read. No configuration changes, and no rule behaves
  differently.

- **Alerts ▸ Metric alert rules no longer shows port rules by default.** A port rule is per (node ×
  port × metric), so one 48-port switch contributes 96 rows for the two traffic directions alone,
  against a list capped at 500 — enough to bury every other rule and then push the cap. The screen
  now says how many it is holding back and shows them on one click; the count comes from the
  server, so a hidden rule is never indistinguishable from a rule that does not exist. Bounds also
  read in their metric's own unit, so an absolute rate shows as `800 Mbps` rather than `800000000`.

- **Scope and scope id are separate columns** in Alerts ▸ Metric alert rules. They shared one
  cell, so a row showed a level badge next to a resolved name with nothing saying which was which.
  The two headings are now the add dialog's own field names — **Scope level** and **Scope id** — and
  a fleet-wide rule shows "—" for the id it does not have.
- Deleting a fleet-wide rule no longer asks you to confirm deleting it "for ``". The confirmation
  named the rule's scope id, which an every-node rule does not have, so the sentence rendered with
  an empty pair of quotes where the target belongs.
- **Editing a rule’s breach count now takes effect immediately.** A check’s hysteresis window was
  fixed at the first sample it ever saw, so raising "3 breaches" to "5" on any threshold rule did
  nothing until the next core restart while the UI showed 5. The engine now re-reads it every
  poll.
- The metric name `__liveness__` is refused for a collection item: it is the reachability
  check’s name, and a collected metric spelled that way would land on the same check state.

### Bug Fixes

- **The MCP `get_config` tool advertised the wrong permission for four of its kinds.** Its
  description — published verbatim to every AI client — said everything not otherwise listed
  needs `manage-config`, while `notification_channels`, `routing_rules`, `forward_destinations`
  and `llm` have required `manage-system` since the roles were split. It also under-counted the
  kinds it accepts. Both are corrected, and both are now checked against the code rather than
  restated in prose.

- **Device health's SETUP RATE showed a since-boot total captioned "/s".** On a Huawei USG it read
  `18,190,268/s` and drew a straight rising line, which looks like a working chart rather than a
  wrong one. The card resolved its metric from the metric's *dimension* alone and never asked
  whether it was a counter, so `huawei_usg_session_total` — an odometer — was plotted raw instead
  of being served through `rate()`. Every Device-health card now derives its query the same way
  the Collection tab and the dashboard's metric widget do, and a counter's headline comes from its
  rate series. A card whose only candidate cannot be charted at all is no longer offered.

- **The System (SNMP) readings never refreshed.** They were fetched once when the tab opened and
  then stayed frozen, however long the page was left open, while every section around them
  updated on the usual 15-second tick.

- **The default Huawei memory rule alerted continuously on a healthy firewall.** Its warning
  bound was 80% and the comparison is inclusive, so a device reporting exactly 80.0 — which the
  measured one does — was in breach from the moment the rule shipped. It is now 85/95, in line
  with how the CPU and temperature bounds beside it were chosen.

- **A threshold rule on a metric that reports several rows per poll never fired.** Chassis
  readings — per-CPU load, per-sensor temperature, per-filesystem disk usage, per-string UPS
  charge — arrive many times in one poll under a single metric name, and all of those readings
  fed one dwell window. One hot CPU among fourteen idle ones therefore had its dwell reset by the
  very next reading and **could never reach the breach count at all**, so the rule was inert
  rather than merely coarse; `huawei_cpu_usage` arrives 15 times per poll and `juniper_cpu_1min`
  53. The same defect ran the other way too: when every reading breached, a three-breach rule was
  satisfied inside a *single* poll, quietly turning "three polls" into "three rows". A poll's
  readings for one metric are now a single observation, taken from the worst row **in the rule's
  own direction** — the highest for an `above` rule, the lowest for a `below` one, so a rule
  watching for a low battery is no longer answered with the healthiest cell. Alert identity is
  unchanged, so anything already open stays open. This is the same defect ADR-076 fixed for
  switch ports, on the rows that fix did not cover.

- **A `below` threshold rule on an interface metric never fired.** The evaluator asks the metrics
  store for the ports **above** a floor, which is correct for "alert when traffic is high" and
  exactly backwards for "alert when it is low": the quiet ports such a rule is about were the ones
  the floor excluded, so unless the port had been busy earlier in the same run it was never
  evaluated at all. A direction with a `below` rule now queries without a floor. Deployments with
  no `below` rule on a per-port metric are unaffected, including in query cost.

- **A threshold rule on a per-interface metric never fired at all.** Port status, optical level,
  per-port utilisation — anything the device reports once per interface — shared a *single* check
  per node, so one poll of a 48-port switch fed that check 47 healthy samples interleaved with one
  bad one. A rule asking for three consecutive breaches therefore never saw three, and the alert
  was never raised, while the flap detector churned in the background. This was not a rule that
  behaved coarsely; it was a rule that was inert, and the searchable metric list added in this
  same release made it easier to write one. Each port now gets its own check, its own breach
  count and its own alert, and the alert says which port: Active alerts, History, the API, the
  MCP tools and notification templates all carry the interface index.

  Two consequences worth knowing. A mute on a per-interface metric now silences **every** port on
  that node for that metric, which is what picking one on a node-scoped form plainly means —
  before, it silenced nothing at all. And if a deployment already had a rule on such a metric, its
  alert identity changes, so any incident it had opened in PagerDuty or Jira Service Management
  must be closed by hand — in practice there is nothing to close, because such a rule has never
  fired.

- **Two defects in popovers opened from inside a dialog**, both found by the metric picker being
  the first one this product has ever placed there, and neither reachable on an existing screen.
  A popover sat *below* the dialog's overlay, which then swallowed every click on it while the
  popover itself looked perfectly normal; the layer ordering is now stated once, as a token pair,
  rather than as two numbers in two files. And one Escape press closed the popover **and** the
  dialog behind it, discarding whatever had been filled in — a dialog now yields the press to
  anything stacked above it, and closes on the next one.

- **The edit and delete icons were invisible on ten list screens.** Row actions fade in when the
  row is hovered, and every rule that did the fading named the older table's row class — so on the
  screens built with the newer table component (Metric alert rules, Event rules, Event sources,
  Notification delivery, Classification rules, Credentials, Maintenance, Mutes, MIB repository,
  Pollers) the icons stayed fully transparent on hover **and** on keyboard focus. They were
  reachable only on a touch device, where hover-revealed controls are always shown. The copy-id
  button in a table cell was affected the same way. Both now reveal on either table.

- **The Audit log's Status filter listed three raw translation keys instead of its three
  choices.** The dropdown offered `audit.status.ok`, `audit.status.client` and
  `audit.status.server` rather than "Success (2xx)", "Refused (3xx–4xx)" and "Server error
  (5xx)". The filter itself worked; only its labels were unreadable. The key was absent from
  **both** locales, which is why the English/Japanese parity check did not see it.

## v0.2.16 — the All nodes split can be dragged, and a selection can be cleared again

### New Features

- **The All nodes screen can be re-proportioned.** The inventory tree was a fixed 312px however
  wide the window, so a deep folder path or a long node name was truncated on a screen with room to
  spare. A **drag handle now sits on the seam between the two panes**: pull it right for more tree,
  left for more detail. It is keyboard-operable (`←`/`→` once focused) and double-clicking it
  restores the default width. The width is remembered in this browser. Each pane keeps a floor, so
  neither can be dragged away — the « button is still the way to give the detail the whole page.
  Not shown on phones, where the two panes are already one at a time.

### Improvements

- **A selection in All nodes can be cleared again.** Picking a group or a node in the inventory
  tree used to be one-way on a desktop: the right pane could be pointed at a different row, but
  never back to nothing. Three gestures now clear it — **Escape**, **clicking the empty space below
  the tree**, and **clicking the selected row a second time**. Escape yields to whatever is open
  above the page, so closing a dialog or the row menu leaves the selection alone.
- **Escape now closes the account menu, the credential picker on Discovery, and the search row in
  the mobile top bar.** Every other menu in the product already answered it; these three did not.
- **Escape closes the interface detail dock** on a node's Interfaces tab, and **leaves dashboard
  edit mode** — through the same confirmation an unsaved layout already gets from Cancel.
- **A discovery scan can be deselected.** Clicking the selected scan in the recent-scans list
  returns to the unattached state; clicking it again re-attaches. The sweep itself is unaffected.

### Bug Fixes

- **A pin on the Geo map now actually selects its group.** It navigated to All nodes with the group
  id malformed, so the page opened with nothing selected.

## v0.2.15 — Cisco devices answer about their own health, and a port stops inventing its speed, media and light

### New Features

- **Cisco Catalyst and Nexus switches now report optical power.** They never did: the built-in
  profiles read the vendor-neutral ENTITY-SENSOR-MIB, which Cisco does not implement — measured
  across eight real device walks, that table returns nothing on seven of them. The profiles now read
  Cisco's own sensor table, which carries the same readings. Nothing about the chart changes; there
  was simply never a line on it. Affects the Catalyst, Nexus, IOS/IOS-XE router and IOS-XR router
  profiles. The Cisco ASA keeps the standard table, which is the one it answers.
- **Cisco Nexus and IOS-XR now report chassis temperature.** Neither answers the `ciscoEnvMon`
  table the other Cisco profiles use, so their Device health had no temperature at all. It comes
  from the same walk as the optical readings, so it costs no extra device traffic. A transceiver's
  own temperature is still not collected.
- **Cisco Nexus now reports CPU and memory.** The profile read two CISCO-SYSTEM-EXT-MIB scalars that
  a real Nexus does not answer. It now also reads the CPU and memory OIDs already used for IOS-XR
  and ASA, which it does answer. The old OIDs are still read in case a future NX-OS build serves
  them.
- **Catalyst 9000 now reports memory.** Its memory lives in a different MIB from the 2960X/3560
  generation, and only the older one was being read. Both are now read, plus a third family, so one
  profile covers every generation.
- **Fan and power-supply state for Cisco devices**, and **PoE supply and draw for Catalyst
  switches**. Fan/PSU state is stored as the raw enumeration the device reports.
- **Huawei USG firewalls report the session breakdown**: TCP, UDP and ICMP session counts,
  half-open connections, and a since-boot connection counter. The existing "session setup rate"
  reading is unchanged but is a one-second sample taken every five minutes, so the Device health
  card now prefers the rate derived from the counter.

### Improvements

- **Huawei firewalls now show interface duplex.** Huawei's YunShan OS implements neither of the
  two standard MIBs Yagra reads for it, so the Duplex column was permanently blank on those
  devices. It now falls back to Huawei's own reading. Devices that answer the standard MIB are
  unaffected — that reading still wins.
- **Huawei ports now show their media.** A fixed copper socket has no transceiver to describe and
  Huawei answers none of the standard media MIB, so the Media column could never be filled for one.
  Huawei reports copper-or-fibre directly, and a copper port's IEEE designation follows from its
  speed — so a 1 Gbit/s metal port now reads `1000BASE-T`. Optical ports are deliberately left to
  the transceiver reading, which names the actual reach rather than guessing at it.
- **Cisco switches can now report their port media too.** Cisco publishes the medium *and* the reach
  in its own `portType` table — `1000BASE-SX`, `10GBASE-LR`, and for a 10/100/1000 socket the
  designation that matches the rate it actually negotiated. It is read on the hourly media walk,
  after the standard MIB and before the transceiver part number, and costs nothing on a device that
  does not publish it.
- **The media registry now covers modern rates.** The IEEE designation table was a hand
  transcription that stopped at 100GBASE-ER4, so a 2.5 Gbit/s or 5 Gbit/s copper port, or anything
  from 25G up, had no name to show. It is now generated from IANA's registry and reaches 800G. 44
  registrations are deliberately still absent — where the generator could not derive a name it is
  confident in, the cell stays empty rather than showing something close.

- **The MCP `get_node_status` tool now describes an interface's physical link.** The media, duplex,
  interface type and transceiver part number have been in its reply for some time, but its
  description never mentioned them, so a client had no way to know they were there or what an empty
  one means. It now says what each field is, why null is the ordinary answer for all of them, and
  which interface types have no physical link to describe at all.

### Bug Fixes

- **Chassis metrics are no longer described as per-interface values.** A device's CPU, memory pools,
  fan and power-supply state, PoE budget, UPS output load and disk usage are read from tables whose
  rows are not interfaces — but each row was labelled with the number the table indexes by, and when
  that number happened to fall inside a switch's interface range the metric was reported as one
  series per port. On the test fleet 30 of the 108 vendor readings were affected. Three surfaces
  believed it: these metrics were missing from the dashboard chart widget's picker, the node's
  Collection tab offered to break them out per port, and the MCP `list_node_metrics` tool told
  clients to fetch them through `get_interface_series`. A metric's shape now comes from what
  collects it rather than from what its row numbers look like. Genuine per-interface metrics are
  unaffected.

- **Interface speed was missing on most ports.** `ifHighSpeed` — the 64-bit reading every port
  above 4.29 Gbit/s depends on, and the only one many switches answer at all — was being charted as
  a metric and then discarded before the speed column could use it. Any port whose device does not
  serve the older 32-bit reading had an empty Speed cell, and so did every 10 Gbit/s or faster port,
  because the 32-bit gauge saturates there and is refused. Measured across 22 lab devices, 8 of 231
  live ports had a speed; the rest were blank for this reason. Utilization percentages that depend
  on the speed return with it.
- **The Transceiver column no longer shows things that are not transceivers.** ENTITY-MIB describes
  every component, and a port's entity is usually the port itself. Text that merely restated the
  port's name was already dropped, but text that was *different* and still said nothing about a
  module was not: the running deployment was showing `Linecard-Port` on 54 Nexus ports, `Port` on
  53 Huawei ports, `Ethernet Port, Vitual Domain: root` on 47 FortiGate ports, `N/A`, and — on an
  IOS-XR router — `Transceiver Rx Power Sensor`, which is the name of a **sensor**. A component is
  now taken for a module only if the device marks it field-replaceable or the text carries a rate or
  part number. Real modules are unaffected; `GLC-SX-MMD`, `SFP-H10GB-CU1M` and Huawei's
  `10000Mb/s-…-Copper Pigtail` all still show, and a Nexus that reported `Linecard-Port` on 54
  ports now reports its nine actual optics. A **sensor** is excluded outright — an IOS-XR router
  attaches `Transceiver Voltage Sensor - 3.3V` to thirteen of its ports, which reads convincingly
  and is not a module. **The wrong values already stored are cleared on upgrade** — an
  interface row keeps whatever a walk last wrote, so the poller fix alone could not remove them.
  The clearing rule is the coarser half of the new one, so it also drops the few genuine part
  numbers that carry no digit; the hourly media walk reads those back within the hour.

- **Optical: a port with no transceiver no longer charts a reading.** Huawei reports `-1` on every
  column of an empty port and the poller scaled that to a flat **-0.01 dBm** line; the vendor-neutral
  dialect (Cisco, Arista) reports `0`, which was stored as **0.00 dBm** — 1 mW, stronger than any
  working port on the same switch, so a dark port read as the healthiest one. Both are now recognised
  as "no module" and dropped, leaving a gap. **Existing series stop rather than change**: the false
  points already written stay in the TSDB until they age out of retention.
- **A device's later checks are no longer dropped every cycle.** A node's checks start about a second
  apart, but a table walk against a switch with many interfaces takes 1–6 seconds, so each check after
  the first arrived while the previous one was still running and was discarded — every cycle, for the
  same check. On the test deployment 37% of all polls were being dropped, and the optical check
  recorded nothing for an hour while the check ahead of it recorded every sample. A check now waits
  for the device to free up (bounded by its own interval, capped at 60s) instead of being thrown away.
  A device that stays busy past that deadline still sheds the poll, so backpressure is unchanged.

### Security

- **`h2` updated to 0.4.16 (RUSTSEC-2026-0258).** The HTTP/2 implementation underneath the API
  and the Prometheus endpoint accepted and queued empty DATA frames without limit, so a stream
  that was not actively drained could grow memory without bound, or panic if the length
  overflowed. Low severity, and there is nothing to configure — the fix ships inside the release
  images.

## v0.2.14 — a sweep can be left, returned to and stopped, and a dashboard card plots the links you name

### Breaking changes
- **A discovery sweep no longer tries SNMP on an address that does not answer ping.**
  `POST /api/v1/discovery/scan` takes a new `snmp_when_unreachable`, and **omitting it means no** —
  so a caller sending the body it sent before will now miss a device that filters ICMP and answers
  SNMP. Send `"snmp_when_unreachable": true` for the previous behaviour. In the WebUI it is a
  checkbox on the scan form, off by default.

### New Features
- **Every dashboard card can be given a name of your own.** Customize the board and the card's
  heading gains a text box: type "HQ uplink" and the card reads *Interface traffic · HQ uplink*.
  The widget type stays put beside it, so a card still says what kind of thing it is — which is the
  word it shares with the widget catalogue. Clearing the box removes the name again.
  - It applies to all forty-eight widgets. None of them limits how many copies you may place, so
    two cards of the same type on one board were previously indistinguishable — most visibly for
    the ones whose contents you choose (Metric chart, Top nodes by metric, Latest events,
    Interface traffic).
  - The remove, drag and resize controls announce the full heading, so a screen reader can tell six
    cards of one type apart.
- **A dashboard widget for the specific links you watch.** Capacity ▸ *Interface traffic* plots up
  to six interfaces you name, and they may live on different nodes — so an uplink and its backup
  can be compared on one chart instead of in two browser tabs. Receive is drawn above the zero line
  and transmit below it, which gives each link a single colour and makes an unbalanced link visible
  at a glance.
  - The unit switches between bits/sec and unicast packets/sec, and the window between 1h, 6h, 24h
    and 7d. Both are per widget, so a board can carry a bits view and a packets view side by side.
  - Six is the maximum, because the chart has six colours and a seventh line would reuse one.
  - The dashboard's other interface widgets rank whatever is busiest right now; this one plots what
    *you* chose and keeps plotting it.
  - Packets/sec only has history from v0.2.11 onward, when those counters were first collected, so
    a 7d packets window on an older deployment is mostly empty. That is expected, not a fault.
- **A discovery sweep survives leaving the page.** Nodes ▸ Discovery lists the sweeps the core is
  holding and reattaches to one when you come back, so navigating away no longer loses a sweep the
  poller is still running. The scan id is in the URL, so a reload or a shared link lands on the same
  sweep.
  - **API:** `GET /api/v1/discovery/scans` lists the retained sweeps (ManageConfig). Also reachable
    over MCP as `get_config(kind="discovery_scans")`.
  - **API:** a scan's status carries three new fields — `state` (`queued` / `running` /
    `cancelling` / `cancelled` / `done`), `started_at` / `updated_at` (RFC 3339), and `pool`, the
    route the job was actually published on, which is not necessarily the pool that was requested.
    `done` is unchanged and still means "terminal".
- **You can choose which site a sweep runs from.** The scan form grew a poller-pool picker. Without
  it the sweep went to whichever poller answered first, so on a multi-site deployment a remote
  poller could end up sweeping head office — reaching nothing and reporting a successful, empty
  scan. Leaving it unset keeps the old behaviour, and the screen now says what that means. A pool
  with no live poller is still offered but marked, because the server falls back to "any poller"
  for it.
  - **API:** `POST /api/v1/discovery/scan` accepts `pool`, and now answers `503` on a standby core
    in an HA pair. Only the leader consumes discovery results, so a standby would have published a
    sweep whose every result was discarded.
- **A running sweep can be stopped.** The poller stops probing, so the ICMP and SNMP traffic
  actually ceases rather than the screen merely looking stopped. Devices found before the stop stay
  on screen and can still be imported.
  - The stop takes a few seconds: a probe already in flight is left to time out rather than having
    its connection dropped.
  - **The screen distinguishes "asked" from "stopped".** Yagra broadcasts the stop and cannot know
    which poller was running the sweep, so the sweep stays *Stopping…* until the poller confirms.
    A sweep that finishes first is reported as finished, not as stopped.
  - **A poller older than this release does not understand the command** and runs the sweep to
    completion. When one of those could be holding the sweep, the screen says so as you press stop
    rather than leaving you waiting.
  - **API:** `POST /api/v1/discovery/scan/{id}/cancel` asks the poller running a sweep to stop
    (ManageConfig). **200 means the stop was published, not that the sweep stopped** — watch the
    scan's `state` for that: `cancelled` is a confirmed stop, `done` means it finished first.
    `poller_supports_cancel` in the response is an advance warning about older pollers, not a
    verdict; for a sweep on the global route it is the answer across every live poller. Unlike
    `POST /analysis/jobs/{id}/cancel`, this answers 200 for a scan the core has no record of — scan
    state is in memory, so requiring one would make a sweep orphaned by a core restart impossible
    to stop.

### Improvements
- **Sweeping a subnet is much faster.** Every address in the range used to be asked for its identity
  with every candidate credential, spaced two seconds apart to protect devices from lockout — so on
  the test network a /24 carrying eight devices took **5m21s**, almost all of it spent on the 246
  addresses with nothing at them. Those are now skipped at the ping.
  - ⚠️ The trade is under *Breaking changes* above. Note also that discovery sends a **single** echo
    request, so one lost packet is indistinguishable from an empty address — unlike liveness
    monitoring, which waits for three consecutive failures before believing a node is down.
- **A dashboard widget's subject can now only be changed while the board is being customized.**
  Choosing what a card is *about* — which node and metric a Metric chart draws, the metric a Top
  nodes by metric ranks, the interfaces an Interface traffic chart plots — moved out of the card
  header and behind a ⚙ that appears on that card in Customize mode. What stays in the header
  outside Customize is how the chosen subject is shown: the now/1h-peak window, the bps↔pps toggle,
  the interface chart's time window, the event feed's kind filter, the top-AS direction, and the
  "View all" links.
  - This matters most on the **Shared dashboard**, the one board everyone sees. Editing it requires
    the *Manage configuration* privilege and a confirmation that the change applies to every user —
    but the header controls sat outside that gate, so an interface could be added to everyone's
    chart without pressing Customize and without the confirmation ever appearing.
  - **Saved boards are unchanged**: no stored setting changed shape or meaning, and nothing needs
    migrating. A card whose subject is not yet chosen now says where to choose it.
  - Widgets with nothing to configure — 45 of the 48 — show no ⚙ at all.
- **A sweep that no poller has picked up now says so, instead of claiming to be running.** A
  discovery scan starts in a new state, *Waiting for a poller*, and only becomes *Running* once a
  poller reports. This matters most when a scan is sent to a poller pool with nothing alive in it:
  such a sweep used to read `Running · 0/254` for the life of the core process, indistinguishable
  from one that was running and finding nothing. A queued sweep can be stopped — that is the
  cheapest stop there is, since it has not probed anything yet — and one nobody ever picks up is
  retired after two hours rather than listed forever.
  - ⚠️ **API clients**: `state` on `GET /api/v1/discovery/scan/{id}` and `/discovery/scans` can now
    return `queued`. It is an addition; no existing value changed meaning.
  - A poller running an older release does not send the new "I have it" message, so a sweep it is
    genuinely running reads as queued until its first batch of 32 addresses completes.
- **A discovery sweep no longer reports an empty subnet when the poller cannot send ICMP at all.**
  With the ping gate on, a probe that *failed* (no raw socket, no route, an address family the
  poller cannot use) was treated exactly like an address that stayed silent — so a poller with
  broken ICMP swept a whole range without sending one SNMP packet and finished successfully with no
  devices and no error. A failed probe now bypasses the gate, and the sweep logs one line naming how
  many targets it could not reach that way.
- **A sweep the core no longer knows about is now reported as such.** Previously the page kept
  polling a 404 every two seconds with its progress line frozen mid-sentence. It now says the core
  does not know that sweep — which is the honest reading, since a poller may still be running it —
  and stops asking after repeated failures.
- **Finished sweeps are now discarded after six hours (at most twenty are kept).** They were held
  for the life of the core process. The window is applied whenever either surface is read, so old
  scans age out on a deployment where nobody sweeps again — previously it was only applied when a
  new sweep was started, and they stayed in *Recent sweeps* indefinitely. Note the side effect: the
  dashboard's *Discovery queue* widget reads those same sweeps, so it now shows recent finds rather
  than everything since the last restart.

### Bug Fixes
- **A dashboard widget at the bottom of a board can be made taller again.** The corner grip
  resizes by being dragged downwards, and the board ended flush with its last card — so once
  scrolled to the end there was nowhere left to drag: the grip sat two pixels above the edge of the
  scrolling area with a whole row of travel needed to reach the next size, and a pointer cannot
  leave the window. Customize mode now keeps a row of empty board below the last card, and holding
  the pointer at the top or bottom edge during a resize scrolls the board under it. (The keyboard
  route was never affected: focus the grip and press ↑ / ↓.)
- **A node picker low on the screen no longer opens its list off the bottom of the window.** It
  dropped downwards unconditionally, so near the foot of a page it showed a row and a half of an
  otherwise 240px list — and neither surface can be scrolled to, because the list is positioned
  against its trigger rather than the document. It now opens upwards when it does not fit below and
  there is more room above, the same rule the app's shared popover already applied to itself. Most
  visible on a dashboard widget placed at the bottom of a board, but it affects every picker: node
  search on Events, Pollers, Support bundle, and the Add node / Set parent / Add mute / Add
  maintenance dialogs.
- **The Discovery progress line no longer describes the wrong sweep.** Choosing another sweep from
  *Recent sweeps* left the previous one's "Scan complete: 8 devices" on screen, along with any error
  or import message, because the two places that reset the page had drifted apart.
- **Discovery progress can no longer appear to go backwards.** The page asked for the scan's status
  every two seconds regardless of whether the previous request had come back, so on a slow
  connection replies could arrive out of order and an older one would win. It now waits for each
  reply before scheduling the next.

## v0.2.13 — a remote site's poller is stood up from the WebUI, and a poller id is no longer taken on trust

### New Features
- **Standing up a poller at a remote site is now done from the WebUI.** Settings ▸ Pollers grew a
  **Remote pollers** panel and a **Token** column. Previously this meant generating a certificate
  with `openssl`, hand-editing two blocks of `docker-compose.deploy.yml`, and handing every site the
  same password. None of that is needed any more.
  - **The bus certificate is generated for you and kept in PostgreSQL**, the same way the WebUI's
    own certificate is (the private key envelope-encrypted, the certificate itself plaintext because
    it is public). The panel shows what it covers, when it expires and its fingerprint, and reissues
    it with the addresses your sites will dial. There is no import — a bus certificate only has to
    be trusted by pollers Yagra also configures.
  - **"Accept remote pollers" is a switch.** It reissues the certificate for the address you give
    it, turns on TLS and authentication, publishes the bus port, and moves the co-located core and
    poller to `tls://` in the same change. The bus, core and that poller are recreated, so monitoring
    stops for roughly a minute — a fleet-wide maintenance window is opened first so nothing pages.
  - **Each poller can have a bus token of its own**, and issuing one downloads a single archive
    holding everything the site needs: its `.env`, the certificate to pin, `docker-compose.poller.yml`
    taken from this core's image, and a README. The site's whole procedure is unpack and
    `docker compose up -d`. The token is stored only as a SHA-256 digest, so it is shown once and
    cannot be recovered — issue a new one if the archive is lost.

### Bug Fixes
- **A fresh install could stop partway through, with no error message.** The published instructions
  fetched `docker-compose.deploy.yml` from `main`, while the images that composition pulls are
  `:latest` — the latest *stable* release. The moment a composition on `main` required something only
  an unreleased image provides, a new deployment stalled: the one-shot `bus-cert-init` sat at
  `Up (healthy)` instead of exiting, and `nats`, `core`, `poller` and `web` never left `Created`.
  **The composition is now attached to each release**, and the instructions fetch it from
  `https://github.com/horryworks/Yagra/releases/latest/download/docker-compose.deploy.yml`, which
  resolves to the same release the `:latest` images come from. Existing deployments are unaffected —
  an in-place upgrade already installs the composition carried inside the image it is installing.
- **The compose edits that enabled the TLS bus were erased by every upgrade, and only remote sites
  noticed.** Settings ▸ Upgrade reinstalls `docker-compose.deploy.yml` from the target image, so the
  bus reverted to plaintext and core to `nats://` while the central stack kept working perfectly —
  the quietest possible failure. The switch is now expressed as `.env` variables, which upgrades do
  preserve, and the `nats` service reads them without any compose edit.
- **`docker/nats/nats-server.conf` was not inside the published images**, so a deployment installed
  without a repository checkout had nothing at the path the procedure told it to bind-mount. Docker
  creates an empty *directory* there, nats was handed a directory as its `-c` argument, and the bus
  failed to start — taking core with it. The file now ships in the core image and is placed on the
  bus volume automatically.
- **Core ignored `YAGRA_BUS_CA_FILE`.** The documented procedure told you to set it on core, and
  core connected to NATS with no root certificate regardless — so turning the bus TLS would have
  left core unable to reach its own bus. It is now read, with the same empty-means-unset rule the
  poller applies.

### Security
- **A poller id that is not in the inventory is now refused, whatever secret it presents.** The
  connection's poller id was self-asserted and checked against nothing, so a `.env` leaked at one
  site let the holder claim *any* id — and the working set core then sent it carries the plaintext
  SNMP communities, SNMPv3 credentials and API tokens of whatever nodes that id is assigned. This is
  closed without issuing any tokens at all.
- **A poller that has its own token can no longer be admitted by the deployment-wide bootstrap
  secret**, so issuing tokens narrows the blast radius one site at a time. A poller with no token
  still uses the shared secret, which is what keeps an existing fleet connected across this upgrade;
  the Token column on Settings ▸ Pollers shows which pollers are still in that state.
- **Removing a poller now sticks** on a deployment using NATS Auth Callout. NATS does not
  re-authenticate an established connection, so a deleted poller's live heartbeat used to recreate
  its inventory row within ten seconds — refusing its next connection was not enough on its own.

## v0.2.12 — the support bundle reaches the poller that did the polling, wherever that poller runs

### New Features
- **A support bundle can now be taken *about one node*.** Settings ▸ Support bundle gains an optional
  node picker beside the log window, and `GET /api/v1/system/support-bundle` accepts `node_id`.
  Naming a node adds a `node/` section: its inventory row and owning poller, its **stored interface
  rows verbatim** (names, speed, duplex, media, transceiver, optical bounds), the metrics it is
  configured to collect, which of those are actually arriving, and its alerts. Omitting the
  parameter changes nothing about the rest of the bundle.
  - The pair worth knowing about is `node/collection.json` and `node/metrics.json`. One says what
    the node is configured to collect, the other says which of those are arriving — together they
    separate "not configured" from "configured but no data", which neither answers alone.
  - This is the section to include when reporting an interface problem: it says what Yagra has
    *stored* for that port, which is the half of the question a maintainer cannot otherwise see.
- **A co-located poller's log files are carried in the support bundle.** Previously only core's own
  log was — but SNMP is walked by the poller, so the collecting side left no trace. The poller now
  writes rotated hourly logs into a `pollers/` subdirectory of core's log volume, each file named
  with the poller's id, and the bundle carries them under `logs/`.
  - **This reaches only a poller that shares a host with core** (the single-node composition). A
    remote-site poller writes at its own site and the bundle says so by name rather than leaving an
    absence. It *does* reach a poller that has since died, which is the case a live request never
    can.
  - The poller log budget is separate from core's, so this cannot displace core's own log.
- **A remote-site poller's log now reaches the bundle too, over the bus.** Core asks every live
  poller that advertises the capability for a window of its own log and carries the answers under
  `logs/remote/`. This is the half a shared volume structurally cannot reach: a poller at a
  monitored site has its own disk.
  - **The poller scans its own log before sending, and refuses the whole reply on a match.** It has
    to be that way round: core's redaction scan is built from the secrets core can see, which never
    include a monitored device's SNMP community — that value is decrypted by core and then lives in
    the poller. The refusal names the rule and never the value, and reaches the bundle as an
    explanation rather than an absence.
  - **Every site that was asked and sent nothing is listed by name**, with why — unreachable, out of
    order, refused, or "answered, and had nothing in that window". "No file from Tokyo" and "no
    poller in Tokyo" are indistinguishable in an archive unless someone writes the difference down.
  - It cannot fail a bundle. A site that is gone costs a 20-second wait once and then an omission.

### Improvements
- **The support bundle is now its own screen: Settings ▸ Support bundle.** It used to be the last
  card on Settings ▸ Yagra health, which is a read-only self-monitoring page anyone with View may
  open — while taking a bundle is an Admin-only export of the deployment's state. The controls,
  the log window, the node picker and the API are all unchanged; only where you find it moved. Yagra
  health now shows exactly the four things its own description names (poll loop, dependencies, data
  coverage, host resources).
  - A signed-in user without the privilege now sees the screen and is told which privilege it needs,
    rather than the card simply not being drawn.
- `MANIFEST.json`'s omission list is more specific about what a bundle cannot answer — including
  that an empty duplex or media column is consistent with both "the device does not implement that
  MIB" and "the rows did not map to an ifIndex", and that telling them apart needs an `snmpwalk`
  from the poller's own host with the credential this deployment uses.

### Upgrade notes
- **Existing deployments need a compose change to get the poller logs.** `docker-compose.yml` and
  `docker-compose.deploy.yml` now mount the shared `logdata` volume into the poller and set
  `YAGRA_LOG_DIR=/var/log/yagra/pollers` (override with `YAGRA_POLLER_LOG_DIR`). Without it the
  poller logs to stdout only, exactly as before, and the bundle records that no co-located poller
  log directory was found.
  - Both compositions also gain a **one-shot `log-init` container** that makes the shared volume
    writable by core and the poller alike — they run as different uids, and an image's ownership
    only gets a vote the first time Docker seeds an *empty* named volume, so an existing deployment
    could not have fixed this by pulling a new image. Expect it at `Exited (0)` beside `kek-init`
    after startup; that is success.
- **A remote-site poller must have `YAGRA_LOG_DIR` set to take part in the bus path**, and be
  upgraded to a build that understands the request. `docker-compose.poller.yml` already sets it.
  A poller without it does not advertise `log-ship`, core does not ask, and the bundle names the
  site as unrepresented rather than waiting on it.
- **Exposing the bus to remote sites needs two new subject grants.** `docker/nats/nats-server.conf`
  gains `yagra.poller.logs.>` (subscribe) and `yagra.poller.logreply` (publish) on the static
  `poller` account; the Auth Callout path grants the same pair scoped to each poller's own id.
  Replace the file if you deployed a copy of it — a missing grant is denied silently by the broker,
  so the only symptom is that remote sites are always recorded as not having answered.

## v0.2.11 — an interface says what it negotiated, what it is made of, and how much light it sees

> [!IMPORTANT]
> **Most of the interface work in this release has not been exercised against real hardware.**
> Duplex, media type, and the optical readings and their power window are all read from MIBs no
> device in this project's lab implements: the one SNMP device available answers neither
> EtherLike-MIB nor MAU-MIB, and has no transceiver in it. Every one of those paths is covered by
> unit tests and by the browser walk against mocked data, and every parser **drops what it cannot
> recognise rather than guessing** — so the expected failure is an empty column or a missing chart,
> not a wrong number. That is a design intent, though, not a measurement.
>
> **If something looks wrong on your equipment, please open an issue** at
> https://github.com/horryworks/Yagra/issues — a blank column on a device that should answer, a
> reading that cannot be right, a chart that never appears. The vendor and model, plus an `snmpwalk`
> of the table concerned, is what makes it fixable.

### New Features
- **The Interfaces tab shows each port's speed and duplex.** A node's **Interfaces** tab gains
  **Speed** and **Duplex** columns (and a **Media** column — see below), so a port
  negotiated below its rate is visible from the list instead of requiring a device login. Both are
  filterable from the column filter row, which is the point: "show me the 100 Mbps ports" is how the
  mismatch gets found.
  - **Speed needed no new collection** — Yagra has always stored each interface's nominal rate and
    used it only to draw the bandwidth line on the throughput chart. It is now also a value you can
    read and filter on.
  - **Duplex is new, and it is free**: `dot3StatsDuplexStatus` (EtherLike-MIB) is indexed by
    ifIndex, so it rides the interface walk the poller already performs. **No extra SNMP session,
    no change to what core sends a poller** — an older poller keeps working unchanged and simply
    reports no duplex.
  - ⚠️ **A blank duplex on a fibre port is correct, not a fault.** IEEE 802.3 defines no half duplex
    above 1 Gbit/s, so there is nothing to negotiate and agents report "unknown". The column is a
    copper diagnostic — one end forced to full against an auto-negotiating peer is a classic cause
    of a link that works but is slow. The filter's hint says so on screen.
  - **A device that does not implement EtherLike-MIB shows a blank column** and is otherwise
    unaffected. The same blank covers a port that is down.
  - **`GET /api/v1/nodes/{id}/interfaces` gains `if_duplex`** (`"half"` / `"full"` / null) **and
    `if_type`** (the IANAifType integer, 6 = ethernetCsmacd). `if_type` is what distinguishes
    "duplex does not apply here" — a loopback, a tunnel, a dialer — from "we could not read it";
    both are also on the MCP `get_node_status` tool's interface entries.
  - **The Media column shows the port's physical medium** — 1000BASE-T for copper, 1000BASE-SX or
    -LX for fibre — read from the device's MAU table (`ifMauTable`) once an hour, since a medium
    changes only when someone swaps a module. Where that table says nothing, Yagra falls back to the
    transceiver's own part number from ENTITY-MIB, which covers pluggables but not fixed copper
    ports. Filtering the column also searches the part number, so a search for `SX` still finds a
    module whose medium could not be resolved.
    - ⚠️ **Many devices do not implement MAU-MIB, and then the column stays empty.** That is a gap
      in what the device will tell you, not a fault — the same shape as the duplex column above.
    - **A component whose only description is its own port name is not treated as a transceiver.**
      ENTITY-MIB describes every component, and the one a port resolves to is often the port itself,
      so a device that answers with the port name would otherwise be reported as its own module.
    - **`GET /api/v1/nodes/{id}/interfaces` gains `if_media` and `transceiver_model`.** They are
      deliberately separate: a part number is not a media type, and `if_media` is filled from one
      only when it demonstrably contains a standard designation. Both appear on the MCP
      `get_node_status` tool's interface entries.
    - Media designations are recognised from the IEEE/IANA registry up to 100GBASE-ER4. A device
      reporting something outside that range shows an empty cell rather than a guess.
    - **Settings ▸ System settings ▸ Discovery walks gains a fifth walk, on by default**, to turn
      the collection off or change its interval.
  - **On a phone the three columns are not drawn** — speed and duplex appear in the chart dock
    instead, which is where a narrow screen has room for them.

- **Optical transceivers report their transmit and receive light levels.** A node's **Interfaces**
  tab gains a third chart, **Optical power (Rx / Tx, dBm)**, for any port that has a transceiver in
  it, plus **Rx** and **Tx** figures in the dock header. Fibre degrades gradually — a receive level
  drifting from -7 dBm toward -18 dBm is a link on its way out — and until now Yagra could not show
  that at all.
  - **The chart appears only for ports that report light.** There is no setting and no "is optical"
    flag: a copper port, a virtual interface, or a device whose transceiver MIB Yagra does not speak
    simply keeps the two charts it has always had.
  - **Four vendor dialects are read**, each attached to the matching built-in device profiles:
    ENTITY-SENSOR-MIB (Cisco, Arista and other standards-based agents), Huawei
    `hwOpticalModuleInfoTable`, JUNIPER-DOM-MIB, and HH3C-TRANSCEIVER-INFO-MIB (H3C and the HPE
    Comware switches OEMed from it). Every reading is normalised to dBm before storage, so
    `if_rx_power_dbm` and `if_tx_power_dbm` mean the same thing on every vendor.
  - **Most vendors report optical power against a physical-entity index, not an interface index.**
    Yagra resolves that to a real ifIndex through ENTITY-MIB's alias mapping; a row that cannot be
    attached to an interface is discarded rather than stored under an index no chart can use.
  - Readings outside a transceiver's physically possible range are discarded, so a vendor whose
    scaling differs from its own MIB produces a gap rather than a plausible wrong number. A
    multi-lane transceiver (QSFP) reports its first lane; per-lane series are not offered.
  - **`GET /api/v1/nodes/{id}/interfaces/{ifindex}/series` gains `rx_power_dbm` and
    `tx_power_dbm`**, on the same shared timestamp axis as the existing eight arrays and likewise
    exposed through the MCP `get_interface_series` tool. Both are **gauges read as reported**, not
    counter rates, and are **normally negative** — 0 dBm is one milliwatt, not "no signal". They are
    entirely `null` for a port with no transceiver, which is how a client tells an optical
    interface from any other.
  - **An upgraded deployment has no optical history before the upgrade**, so the chart is empty for
    older windows and fills in from the first poll onward.
  - **Not included:** module temperature, voltage and laser bias current, and threshold alerts on
    optical power. Alerting on a per-interface metric is separate work — an alert is currently
    identified by node and metric name with no room for an interface, so a threshold would be shared
    by every port on the device and could not say which one crossed it.
- **The optical chart shows the transceiver's own acceptable power window.** A dBm figure on its own
  cannot be judged — -7 dBm is comfortable on one module and failing on another — so the module's
  published limits are now read alongside the readings and drawn as a shaded lane behind each line,
  tinted to match it, with the numbers written out beside the current value (`-24.0 dBm … -3.0 dBm`).
  Nothing alerts on them: these are the module's figures, not a threshold anyone configured, and
  Yagra only shows them.
  - Read for **Huawei** (`hwOpticalModuleInfo` thresholds) and **Juniper** (JUNIPER-DOM-MIB alarm
    thresholds). **Not available for the standards-based dialect**: ENTITY-SENSOR-MIB (RFC 3433)
    defines no threshold objects at all, so a Cisco or Arista port shows its lines without a lane.
    H3C is also without one for now. Those ports are unaffected otherwise.
  - **Limits the module reports implausibly are discarded** — a low bound above the high one, or
    either end outside a transceiver's physical range, which has been observed in the field. A wrong
    window would accuse a healthy link, so the lane is simply not drawn.
  - **`GET /api/v1/nodes/{id}/interfaces` gains `rx_power_low_dbm`, `rx_power_high_dbm`,
    `tx_power_low_dbm` and `tx_power_high_dbm`**, null for every interface without them.
  - The chart's Y axis widens to contain the window, so a link with a lot of margin shows a flatter
    line — that flatness *is* the margin. Use a shorter range to read the trend on its own.
- **The interface Throughput chart switches between bits/sec and packets/sec.** A device's
  forwarding ceiling is often a packet rate rather than a bit rate, so a link with bandwidth to
  spare can still be saturated — until now there was no way to see that. A **bps / pps** button in
  the chart header flips the unit; the choice is remembered and applies to every interface.
  - **Two metrics are now collected by default**: `if_hc_in_ucast_pkts` and
    `if_hc_out_ucast_pkts` (IF-MIB `ifHCInUcastPkts` / `ifHCOutUcastPkts`,
    `1.3.6.1.2.1.31.1.1.1.7` and `.11`). They live in the same ifXTable as the octet counters the
    bits/sec line already uses, so no device loses coverage — but they add two series per
    interface, and **an upgraded deployment has no packet history before the upgrade**, so the pps
    view is empty for older windows and fills in from the first two polls onward.
  - Unicast only: multicast and broadcast frames are not counted, so a link carrying heavy
    broadcast reads low, and dividing bits by packets overstates the average frame size.
  - The bandwidth reference line and the fit/capacity axis toggle are hidden in pps mode —
    `ifSpeed` is a bit rate and would draw a meaningless line on a packet axis.
  - **The Errors / discards chart is unaffected and has no bps form.** IF-MIB counts errored and
    discarded *frames* but never their octets, so it is packets/sec by nature. Its unit label now
    says so (`(pps)` rather than the previous `(In / Out, /s)`).
- **Interface discards are now graphed, on one chart with errors.** `ifInDiscards` /
  `ifOutDiscards` (IF-MIB `1.3.6.1.2.1.2.2.1.13` and `.19`, standard on essentially every SNMP
  agent) have been collected since v0.1.x but had no reader, so the counters were in the TSDB and
  invisible everywhere. A node's **Interfaces** tab now plots them beside the error counters on a
  single **Errors / discards (pps)** chart — four lines, in and out of each, one colour apiece —
  and the dock header gains a **Disc** figure when the rate is non-zero. The two mean different
  faults: an error is a frame that arrived damaged (cabling, optics, NIC), a discard is a frame the
  device dropped although nothing was wrong with it (congestion, queue overflow, ACL). Sharing an
  axis means a much smaller rate can flatten against a much larger one; the header figures give the
  exact current values for each.
- **New dashboard widget: "Most interface discards".** Ranks the fleet's interfaces by discards/sec
  (in + out), alongside the existing "Most interface errors".
- **`GET /api/v1/nodes/{node_id}/interfaces/{ifindex}/series` returns four more arrays**:
  `in_discards` / `out_discards`, and `in_ucast_pps` / `out_ucast_pps`, all on the same shared
  timestamp axis as the existing four. This is an additive change — existing clients are
  unaffected. The MCP `get_interface_series` tool returns them too. The packet arrays are named for
  what they count so that a future total (adding multicast and broadcast) can arrive as a new field
  rather than silently changing what an existing number means.

### Improvements
- **The MCP tools now describe the optical readings they were already returning.** An AI client
  picks a tool by reading its description, and the optical work did not touch one — so
  `get_interface_series` still announced itself as *traffic* history and listed eight series while
  returning ten, and `get_node_status` enumerated an interface's fields without the power window it
  had gained. The data shipped; nothing told a client it was there or how to read it.
  - `get_interface_series` now names every array it returns, including `rx_power_dbm` and
    `tx_power_dbm`, and states what is easy to get wrong about them: they are gauges rather than
    counter rates, they are **normally negative** (a healthy receive level is roughly -3 to -20 dBm
    and 0 dBm means one milliwatt, not nothing), and both arrays being entirely null is how an
    optical port is told apart from a copper one rather than a sign of failed collection.
  - `get_node_status` now describes the acceptable power window on each interface and says that
    nothing alerts on it — those are the module's published figures, not a threshold configured in
    Yagra.
  - `query_metrics` collapses a node's per-interface gauges to their maximum, and now says which
    direction that is: for a metric where *low* is the fault, such as an optical receive level, the
    maximum is the healthiest port rather than the worst.
  - No API, schema or WebUI behaviour changes — these are the descriptions MCP publishes at
    connection time. **An already-connected client keeps the old text until it reconnects.**
- **`get_node_status` now reports each interface's state and load, not just its name.** The MCP
  tool listed a node's ports with their ifindex, name, alias and nominal speed — enough to name a
  port, not enough to say anything about it. Each interface now also carries `oper_status`
  (1 = up), `in_bps` / `out_bps`, `in_util_pct` / `out_util_pct` and `stale`, which is what the
  WebUI's Interfaces tab has always shown. "Which port on this node is down?" and "which one is
  busy?" now have an answer over MCP.
- **The interface charts wrap to a second row instead of being squeezed.** The dock lays its charts
  out on the available width, and the minimum readable width per chart has been raised from 220px to
  320px — so three charts sit side by side on a wide pane and drop to two-plus-one on a narrower
  one, rather than shrinking until the axes are unreadable. Narrow panes showing two charts now stack
  them sooner for the same reason.
- **Every chart's legend now reads the latest values when nothing is hovering it.** The legend is
  live — it reports the sample under the cursor — so with no cursor on the plot, which is how a
  chart spends nearly all of its time, every row read `--`. It now falls back to the most recent
  sample any of its series has: not simply the last column, because a window that runs to *now*
  normally ends in a bucket no poll has filled yet. All rows report the same instant, so they stay
  comparable. Applies to every chart in the WebUI, dashboard widgets included.
- **The two interface charts share a cursor.** Hovering either the throughput chart or the
  errors/discards chart moves both crosshairs and both legends to the same moment, so "traffic
  spiked — did discards spike with it?" is one reading rather than two hovers and a comparison of
  timestamps done by eye. Moving the pointer away restores the latest values in both.

### Bug Fixes
- **A 10G interface no longer reports its speed as 4.29 Gbps.** When a device's 32-bit `ifSpeed`
  saturates (it maxes out at 4,294,967,295) and it publishes no usable `ifHighSpeed`, Yagra was
  storing the saturation value itself as though it were a measurement. The rate is now recorded as
  unknown, which also corrects `in_util_pct` / `out_util_pct` — utilisation had been computed
  against a rate no interface actually has. Affected ports show a blank speed until the device
  reports one; nothing else changes.
  - **Ports already recorded that way are corrected on upgrade.** The interface upsert preserves a
    stored value when a poll reports nothing for it — which is what lets the metadata walk and the
    optical probe write different columns of one row — so the poller fix alone could not clean up
    after itself. A one-time migration clears the sentinel. Only the exact saturation value is
    touched; it is not a rate any interface has.
- **The MCP `query_metrics` tool no longer answers a per-interface or per-component metric with one
  arbitrary series' value.** A node-level query selects every series sharing the metric's name, and
  the store took the first of them — so asking a 16-port firewall for `if_hc_in_octets` returned
  the rate of whichever port the TSDB happened to list first, commonly an idle one reading `0`.
  There was no error and no empty result, just a plausible wrong number. The same applied to
  per-component gauges: `huawei_cpu_usage` on a 15-entity device read `0` while the WebUI's
  Device-health card showed the maximum across all fifteen. The tool now consults the metric's
  dimension first (the same inventory `list_node_metrics` reports) and either **collapses gauges to
  the node maximum**, saying so in a `note` on the response, or **refuses counters** with a message
  naming the tool that can answer — `get_interface_series` for one interface, `top_interfaces` for
  the fleet. Single-series metrics (`icmp_rtt_ms`, `http_up`, …) are unaffected. **This changes the
  answers an AI client gets**: a call that previously returned a number may now return an error
  that says where the number lives.
- **Data coverage no longer reports healthy URL, DNS and Meraki monitors as silent.** The gauge on
  `Settings ▸ Yagra health` — and the "Stale data" list beside it — asked every node in the
  inventory for a recent **ICMP round-trip sample**. A URL monitor, a DNS monitor and a Meraki
  device are never pinged and have no such series, so three of the four node kinds counted as
  missing data however well they were working: a site with five devices and five URL monitors read
  **50% fresh** with every monitor up. Coverage now asks each kind for **its own** liveness metric
  (`icmp_rtt_ms`, `http_up`, `dns_up`, `meraki_device_up`). The same correction applies to the MCP
  `get_fleet_summary(kind="coverage")` tool, which shares the calculation.
- **A node's state no longer falls to "unknown" just because it is not pinged.** Before the alert
  engine has an opinion about a node — one just added, or any node right after a core restart —
  its displayed state falls back to "has it reported recently". That fallback also asked only about
  ICMP, so URL and DNS monitors showed as `unknown` until their first evaluation. It now uses the
  same per-kind liveness metrics.
- **The single-node and list views now agree on how old a sample may be.** The fallback above used
  a 10-minute freshness window when answering for a page of nodes, but **no window at all** when
  answering for one node, so the same silent node could read `ok` on its detail page and `unknown`
  in the list. Both now apply the 10-minute window. A node whose last sample is older than that, and
  which the alert engine has not yet evaluated, now correctly reads `unknown` on its detail page.

## v0.2.10 — an operator can run the monitoring, and a control you may not use is no longer drawn

### Breaking changes
- **Operators can now run the monitoring.** `ManageConfig` — the permission behind roughly a
  hundred endpoints, from adding a node to replacing the TLS certificate — was Admin-only, so an
  Operator could not add a node, edit a threshold, run a discovery sweep or change a device
  profile. It has been split. **"Manage monitoring" (the old `manage_config`) and "Manage
  credentials" are now held by Operator and up**; a new **"Manage the deployment"
  (`manage_system`)** privilege stays Admin-only and covers what changes the deployment or sends
  its data elsewhere: notification delivery and routing, forwarding, the TLS certificate, upgrades,
  data retention, the AI provider, the configuration bundle, the support bundle, and removing a
  poller.
  - **This widens what an Operator account can do.** Review your Operator accounts before
    upgrading. Viewer and Admin are unchanged.
  - `Settings ▸ Roles & privileges` shows the new matrix. It is derived from the server, so it is
    always what the API actually enforces.
  - The `403` descriptions in the OpenAPI document were corrected in both directions: some said
    "Role below Admin" for endpoints an Operator now reaches, and others named `ManageConfig` for
    endpoints that now need `ManageSystem`.

### New Features
- **The interface charts are bigger, and you can decide how big.** The throughput and error charts
  under `Nodes ▸ <node> ▸ Interfaces` were a fixed 132px tall — the second-smallest chart in the
  product, and too small to read a trend off (issue #65). They now **open roughly twice that height**
  on an ordinary screen, and the dock they sit in has a **drag handle along its top edge**: pull it up
  for taller charts, down for more of the interface list. The handle is keyboard-operable (`↑`/`↓`
  once focused) and double-clicking it restores the default. The list above always keeps a few rows,
  so the dock cannot take the whole pane. Unchanged on phones, where both charts already stack and
  the dock scrolls.
- **A WebUI preference can now follow you to another machine.** The chart-dock height is saved
  against your **account**, on the server, rather than only in the browser that set it — so signing in
  from a second machine, a second browser, or after a deployment moves from `http://…:3000` to
  `https://…`, restores it. Two new endpoints back it, `GET` and `PUT /api/v1/preferences`, holding
  **one opaque JSON document per account**: the server stores it and never reads inside it, so a
  future preference needs no API change and no migration. Preferences are strictly per-account — an
  API token is refused (`403 session_required`; a token names no person), and on a public-dashboard
  deployment an anonymous visitor is refused too, because a shared preferences row would be
  everyone's. A core that predates this answers `404` and the WebUI keeps using the browser-local
  value without saying anything.

### Improvements
- **Buttons you are not allowed to press are no longer drawn.** Every write control in the WebUI —
  every `+ Add`, every edit, every delete, every Save — decided whether to appear from *"am I
  signed in?"* rather than from *"may I do this?"*. A Viewer was offered `+ Add window` and
  `+ Add mute`; an Operator was offered every administrator-only `+ Add` on the screens whose list
  anyone may read. The server refused all of them, so nothing happened that should not have, but
  the operator had to press the button to find out. Controls now ask for the privilege the action
  itself requires — the same one the API checks — and are simply absent otherwise. Where a whole
  panel *is* the action (Configuration bundle's export and import, the three System-settings forms),
  it now names the privilege you need instead of telling a signed-in user to sign in.
- **A refusal names the privilege it wants.** A screen you may not read used to say only "you don't
  have permission"; it now says which of the eight privileges would grant it, taken from the
  server's own catalogue — the same text `Settings ▸ Roles & privileges` renders. Extended to three
  screens that previously reported a permission refusal as "unavailable" or as a load error:
  `Settings ▸ AI analysis`, `Settings ▸ API tokens` and `Settings ▸ Audit log`.
- **The shared dashboard's `Customize` button is hidden rather than disabled** for an account that
  cannot change it. It carried its explanation in a hover tooltip, which a touch device never
  shows — so on a phone the button read as broken.
- `Settings ▸ Pollers ▸ Register poller` now requires the *Manage configuration* privilege, matching
  the rest of that screen; it was previously offered to any signed-in account.

### Bug Fixes
- **Reading a page no longer makes the server re-resolve the whole fleet.** Every successful write
  to `/api/v1` marks the monitoring configuration as changed, which is what tells four background
  jobs their cached work is stale. Seven endpoints that change no configuration were doing that,
  the worst by a wide margin being `POST /api/v1/node-names` — the batch id→name lookup every table
  showing a node reference calls on **each render**. So merely opening or reloading a page cost the
  deployment a full node scan, a per-node poll-spec rebuild with credential decryption, an
  alert-configuration reload, a poller-coverage recount and, within five minutes, a topology
  re-derivation. Nothing failed and nothing was logged, because the recomputed answer was always
  correct; the cost was visible only as CPU, and only at fleet scale. Now exempt:
  - `POST /api/v1/node-names` — resolves ids to display names; a `POST` only because the id list is
    too long for a query string.
  - `PUT /api/v1/dashboard` and `PUT /api/v1/shared-dashboard` — a widget layout is presentation
    state, and it is saved on every add, move, resize and setting change, so one editing session
    repeated all of the above many times over.
  - `POST /api/v1/event-rules/test`, `POST /api/v1/llm/test`,
    `POST /api/v1/settings/ldap/test` and `POST /api/v1/meraki/orgs/discover` — the
    "test this before you save it" probes, pressed repeatedly while someone iterates on a form.
    `POST /api/v1/notification-channels/preview` was already exempt for exactly this reason; these
    four had drifted out of the list.

  A test now fails the build when a route registered with a mutating method has a handler that
  demands only a read permission and is not exempt — which is the shape `node-names` had. It
  cannot cover the four config-test probes, because a test that writes nothing still legitimately
  requires the *Manage monitoring* privilege; those were found by measuring a running deployment.
- **The node tree's right-click menu is back for operators.** The previous release gated the whole
  context menu on the permission its *strictest* entry needs, so an account that could open a
  maintenance window or mute a node — the two entries in that menu that are not administration —
  got no menu at all. Each entry now asks for the permission it actually requires, and the menu
  opens when at least one of them is available. It read as deliberate because it was consistent: an
  administrator saw the menu, so nothing looked broken.
- **A screen you lack permission for now says so, instead of reporting that it is empty.** Signed
  in as a Viewer, `Nodes ▸ Credentials & secrets` showed "**No credentials yet**" on a deployment
  holding two credentials: the list request was refused with `403`, the page had a branch for
  "this deployment has no admin state" and none for "you may not see this", and the refusal fell
  through into an empty table. **The failure arrived in the shape of a success**, so nothing —
  no test, no log line, no glance at the screen — could tell it apart from a genuinely empty list.
  Sixteen screens shared that code and only one of them (Users) handled the refusal; all sixteen
  now go through one shared classifier, and a test fails the build if a new screen hand-rolls it
  again. The `+ Add credential` button that a Viewer could press — and that would only fail on
  submit — is gone with it, because a blocked screen no longer renders its toolbar at all.
- **Correction to the v0.2.9 notes.** They said moving Credentials into `Nodes` left the entry
  "visible-but-forbidden" for a Viewer. That described what *should* have happened. What actually
  happened is the empty list above; the move did not cause it (the defect predates it by many
  releases) but did take it from the bottom of Settings to the second item under Nodes.

## v0.2.9 — the menu says what each screen is for, and passive monitoring gets its own tab

Every change in this release is in the WebUI's navigation and wording. Nothing in the backend
moved: no API endpoint changed shape, no database migration ran, and a poller from v0.2.8 works
unchanged. **Four screens changed address, and every old address redirects with its query string
intact**, so bookmarks and links keep working.

### Improvements
- **Passive monitoring has its own top-level tab: `Events`.** Receiving and reading events were
  under `Alerts` while relaying them was under `Settings ▸ Forwarding`, so nothing in the menu named
  the pipeline as one thing. Four screens moved, and **every old address redirects, keeping its
  query string** — a bookmarked `/alerts/events?node_id=…` still opens that node's events:

  | Was | Is now |
  |---|---|
  | `Alerts ▸ Events` — `/alerts/events` | `Events ▸ Events` — `/events` |
  | `Alerts ▸ Event sources` — `/alerts/event-sources` | `Events ▸ Webhook sources` — `/events/webhooks` |
  | `Settings ▸ Forwarding` — `/settings/forwarding` | `Events ▸ Forwarding` — `/events/forwarding` |
  | `Settings ▸ Credentials & secrets` — `/settings/credentials` | `Nodes ▸ Monitoring setup ▸ Credentials & secrets` — `/nodes/credentials` |

  `Event alert rules` deliberately **stays under Alerts**: it produces alerts, and splitting the two
  rule screens across two tabs would repeat the problem being fixed.
- **`Event sources` is now `Webhook sources`, because that is all it manages.** Its description
  claimed "Syslog and SNMP trap listeners" and the screen has only ever held webhook senders. The
  question that description was really answering — *where do I send syslog?* — is now answered on
  the Events page itself (see below).
- **Credentials moved to Nodes because they are device keys, not sign-in.** They sat in
  `Settings ▸ Access` beside Users, Roles and Authentication, which is how a *person* signs in to
  Yagra. ⚠️ The page still requires **ManageCredentials**, so on a Viewer account the entry is now
  visible-but-forbidden inside Nodes where it was previously buried in Settings.
- **Four menu items were renamed to say what they are.** `Alerts ▸ Alert rules` is now **Metric
  alert rules** and `Alerts ▸ Event rules` is now **Event alert rules** — both produce alerts, and
  the old pair named one by its output and the other by its input, so neither said what kind of
  rule it was. `Settings ▸ System health` is now **Yagra health** and `Settings ▸ System settings`
  is now **Monitoring defaults**: two adjacent items both beginning "System" answered completely
  different questions ("is Yagra itself OK" vs "how should the fleet be polled"). No URL changed
  and no bookmark broke.
- **`Nodes ▸ Monitoring config` is now `Monitoring setup`, and its items are in the order you build
  them**: MIB repository → Metric sets → Device profiles → Classification rules. Device profiles
  used to come first while its own description said "Attach Metric sets here" — two entries further
  down.
- **The Events page now says where Yagra is listening.** A line under the title names each bound
  syslog and SNMP-trap endpoint and the pollers holding it, so "I sent syslog and see nothing" can
  be answered on the screen where it is asked. When no listener is bound it names the environment
  variables that enable them instead. Nothing new is collected — this is the same data
  `Settings ▸ Pollers` already showed.
- **The Acked filter on Active alerts now explains where Acked comes from.** Acknowledgement is
  mirrored inbound from your on-call tool (PagerDuty / JSM) and Yagra never sets it; that was
  previously only a parenthetical under the page title, which is not where anyone looking for the
  ack action goes. The parenthetical is gone from the title now that the filter says it.
- **Shared dashboard, My dashboard and Preferences now have the one-line description every other
  screen has**, saying who a change affects.
- **The global search box now reads "Search nodes…".** It has only ever searched nodes; you had to
  start typing to find that out.
- **`Alerts ▸ Notification routing` is now `Notification delivery`, and it moved below the two
  rule screens.** *Routing* already means something else in a network monitoring product — the
  discovery walk under Monitoring defaults is literally called "Routing adjacency (OSPF / BGP /
  routes)" — so one word carried two meanings. The order in **Configure** now follows the work:
  decide what fires (**Metric alert rules**, **Event alert rules**, side by side because they are
  the two ways an alert comes into existence), then who hears about it, then when to stay quiet.
- **`Settings ▸ About` moved from the Personal group to the end of System.** It describes the
  deployment, not the account.
- **A collapsed sidebar now shows the real item names instead of two-letter codes.** It was 52px of
  `Ms`, `Mb`, `Cl`, `Pr` — legible only to someone who already knew the menu, which is precisely
  the person who does not need it. The rail is 120px now and wraps the label over two lines, so
  collapsing buys 100px of width instead of 168px. Group headings still disappear when collapsed;
  no *item* is reduced to a code.
- **Every menu item now has a one-line description.** Half of them had none — 21 of 42 — and the
  missing half included the pairs most easily confused with each other.
- **`Troubleshoot ▸ Tools` groups its fifteen analyses into Metrics, Passive events, Traffic flow
  and Across stores**, instead of one flat wall of cards you had to read end to end.

## v0.2.8 — the filter row waits to be asked for

### Improvements
- **The column filter row is now hidden until you ask for it.** Press **Filter** in the toolbar
  above any list to show it, press it again to hide it; the choice is remembered across screens and
  across reloads. It reached every list in v0.2.7, which meant it also occupied a band on the many
  screens nobody was filtering. **While a filter is active the row stays visible and the button
  will not hide it** — a list with rows missing and no visible control responsible for it is worse
  than the space it saves — so opening a shared link that carries a filter shows the row that
  produced it. Use **Clear all filters** beside the button to get back. Nothing changed on a phone:
  the **Filter** button there still opens the same bottom sheet.
- **The `Filter` and `Clear all filters` buttons are now the same height as the controls beside
  them.** Both carried the 44px tap target meant for a phone, which is half again taller than the
  30px pickers and search boxes they share a toolbar with. On a phone both keep the tap target,
  since there the button is the only way to filter at all. `Filter` also dims while an active
  filter is holding the row open, rather than only refusing the press — with nothing but a cursor
  change it read as unresponsive.
- **Nodes ▸ Discovery, "Seen on network": "Clear all filters (1)" no longer appears on the default
  view.** That table deliberately starts narrowed to unmonitored endpoints, and the button was
  counting that default as a filter the operator had set — so pressing it changed nothing. It now
  appears only once you actually change something.
- **Nodes ▸ Device profiles: the `Filter` sheet on a phone now shows the same option counts the
  desktop filter row does.** "Poll interval" listed *Inherited* and *Overridden* with no numbers
  beside them there, while the row on a desktop had them — the two surfaces were being handed
  different sets of counts. Both now read one source.
- **Alerts ▸ Alert rules: the "Dwell" column is now "Breaches".** *Dwell* is radar and telecom
  jargon, not a word network engineers use for this — the number is how many consecutive readings
  must cross the bound before the alert fires, so the column, the add-rule field and the hint all
  say that instead. `dwell_samples` is unchanged on the API and in the configuration bundle.
- **Alerts ▸ History and Alerts ▸ Alert rules: a saved link whose search term begins with `!`, `~`
  or `\` is written differently.** Those four screens (with Settings ▸ Audit and Troubleshoot ▸ All
  findings) now share one filter codec with every other list, and it spells a text filter the way
  the rest of the app does — a leading `!` means *exclude* and a leading `~` means *regular
  expression*, so a term that starts with one of those characters is escaped with a backslash:
  `?node_q=%5C%21core` for `!core`. **A link saved before this change still opens**, but a term of
  that shape reads as the rest of the word — `?node_q=!core` searches for `core`. Every other saved
  link is unaffected, and nothing changed about what the filters do.

### Bug Fixes
- **Five screens drew a desktop column-filter row on a phone, on top of the `Filter` button that is
  supposed to replace it.** On the node detail **Interfaces** tab the row also pinned itself
  partway down the list — it sticks to the bottom of the column header, and the header is hidden in
  mobile layout — so interface rows scrolled through the gap above it. The **Collection** tab,
  both tables on **Nodes ▸ Discovery** and **Monitoring ▸ Profiles** showed the same row, with its
  controls too narrow to read or sitting away from the columns they filter. All five now offer the
  `Filter` sheet alone, as every other screen already did; nothing is filterable on a desktop and
  not on a phone.
- **Selecting an interface could scroll it under the filter row.** The Interfaces tab kept the
  selected row clear of its own sticky header by a fixed 32px, which stopped being the full height
  when the filter row was added below the header in v0.2.6.

## v0.2.7 — every screen filters by its own columns, and the Events search shows what it matched

### Breaking changes
- **The Events screens' filters have moved from the toolbar into a filter row under the column
  headers**, and the toolbar is now an action row. Each column carries its own control: Kind and
  Result are multi-selects with counts, Message and Source take a condition that can be a substring,
  a regular expression (Message only) or an exclusion, and When keeps the range presets with the
  From/To instants under "Custom…". The single search box that matched *either* the source or the
  message is gone from the UI — ask about the column you mean instead. `q` and `regex` are unchanged
  on the API and are what the MCP `search_events` tool still calls `search`.
- **The Events "All events / Matched a rule / Unmatched" selector has been replaced by the Result
  column's multi-select**, which says *what* the rule did rather than only whether one matched.
  `matched=true|false` is unchanged on `GET /api/v1/events` and `GET /api/v1/events/stats`; the
  equivalent selection is `action=fired,refreshed,cleared,suppressed`.
- **Every Events filter is now in the URL**, so a filtered view can be linked. A filter at its
  default has no key at all, which means a bare `/alerts/events` is always the default view.
- **Saved reports is filtered by the report's name rather than picked from a list of reports.** A run
  keeps the name its report had when it ran, and that is what the column shows, so a list of report
  *ids* labelled with today's names would have silently dropped the older runs of a renamed report.
  Finding a renamed report's history now means searching for either name.
- **The single search box on API tokens is gone**, replaced by separate Name and Owner filters —
  "owned by alice" no longer also matches a token *called* alice. The Neighbors tab's one box became
  three, one per end of the link.
- **The column filters on Alert history, Audit, Alert rules and Saved findings now take several
  values**, replacing the single-choice controls those screens shipped with. `GET /alerts/history`
  (`severity`, `state`), `GET /audit` (`action`, `status`), `GET /thresholds` (`scope_level`,
  `direction`) and `GET /analysis/findings` (`tool`, `severity`) each accept a comma-separated set,
  as `GET /events` already did. A single value is unchanged, so an existing link or client keeps
  working; an unknown token is a 400 rather than a silently widened result, and a set accepts at
  most 32 values. The same parameters are on the MCP `get_alert_history`, `get_audit` and
  `search_analysis_findings` tools.
- **The flow endpoints' drill-down filters take several values, and a value they cannot parse is now
  a 400 rather than being ignored.** `proto`, `port`, `peer` and `asn` on all twelve `/flow/*` and
  `/nodes/{id}/flow/*` endpoints accept a comma-separated set of up to 8 (`proto=6,17`,
  `port=80,443`). ⚠️ **The refusal is the part to check before upgrading**: a request like
  `port=not-a-port` used to be answered with the *unfiltered* top-N — an answer to a question nobody
  asked — and now returns `invalid_filter`. A client that was relying on a malformed filter being
  dropped will start seeing errors, which is the point: it was never getting the rows it asked for.
  The MCP `top_flows` and `flow_fanout` tools are unchanged and still take one value each.
- **`action` and `status` on `GET /api/v1/audit`, and `scope_level`/`direction` on
  `GET /api/v1/thresholds`, are now strings rather than typed enums in the OpenAPI document** —
  that is what carrying several values requires. The accepted vocabulary has not changed and an
  unknown value is still refused; what changed is that the refusal now comes back as the standard
  error body instead of a plain-text parameter rejection.
- **The search box on Maintenance windows, Mutes, Classification rules, Pollers and Credentials has
  been replaced by per-column filters, and this is not a like-for-like swap.** Each of those boxes
  searched several fields at once and could not say which was meant — on Pollers, `0.2` matched a
  poller running v0.2.4 *and* a poller in a pool named `site-0.2`. Ask about the column you mean
  instead. The Credentials search covered the name and the credential id together; those are two
  columns now.
- **The same replacement has now reached every remaining screen**: Active alerts, Troubleshoot ▸
  Runs, Users, the Nodes tree, node detail ▸ Interfaces and ▸ Collection, both Discovery tables,
  Metric sets and Device profiles. On each of them the one box that searched several fields is gone
  in favour of a control per column — or, on the lists that have no column headers (Active alerts,
  Runs, Users, the Nodes tree), a labelled row of the same controls above the list. Every one of
  them takes **several values** where it used to take one.
- **`state`, `kind` and `pool` on `GET /api/v1/nodes` now take comma-separated sets**, and so does
  the MCP `list_nodes` tool. A single value is unchanged. `state=warning,critical,unreachable` is
  "everything that is not healthy" — three separate looks at the tree before. An unknown `state` or
  `kind` token is a 400 rather than a silently widened list; a `pool` name is not checked against
  anything, because pool names are yours, so an unrecognised one simply matches nothing.
- **`state` and `kind` on `GET /api/v1/nodes` are strings rather than typed enums in the OpenAPI
  document**, for the same reason `action`/`status` on the audit log are: carrying several values
  requires it. The accepted vocabulary is unchanged.
- **The "Arriving only" checkbox on node detail ▸ Collection is now a Status filter with three
  values.** The checkbox could only say "hide what is not arriving"; "show me only the
  configured-but-silent metrics" — the question when a collection set has stopped working — was
  unsayable. Selecting *Collecting* and *Not configured* together is the old checkbox's meaning.
- **The "Not yet monitored" checkbox on Discovery's seen-endpoints table is now a two-valued
  filter**, so "the endpoints someone has already imported" can be asked for directly. The table
  still opens on *Not yet monitored*, as it always has.
- **The "Answered only" checkbox on Discovery's sweep results is gone, with nothing in its place.**
  It was never quite what it said: a swept address is reported when it answered ICMP **or** gave up
  an SNMP identity, so "not answered" actually meant "answered SNMP but not ping" — a device
  filtering ICMP, which is real but rare and cannot be labelled honestly in a filter's width. The
  Identity column already separates a device that spoke from one that did not, and the `ping` badge
  still marks each row.
- **Device profiles are no longer matched by their role through the search box.** Role is the
  heading rows are grouped under, not a column, so it has a control of its own above the table —
  and, unlike the box, it takes several roles at once.

### New Features
- **Alert history can be filtered by node name, by metric and by whether the incident was
  acknowledged.** `GET /api/v1/alerts/history` and the MCP `get_alert_history` tool take `node_q`
  (substring of the node's current name — distinct from `node_id`, which names exactly one),
  `metric` (substring of the metric name) and `acked` (`true`/`false`). "What fired this week that
  nobody has looked at" is now one filter rather than a read-through.
  ⚠️ On a large history table a **more selective** `metric` term is the slower one: the index still
  serves the ordering and the page size, so the query walks it until the page is full — a metric
  matching one row in a million walks the whole index, while a common one stops almost immediately.
- **Saved findings can be filtered by node name and by finding text.**
  `GET /api/v1/analysis/findings` and the MCP `search_analysis_findings` tool take `node_q` and `q`,
  where `q` matches the metric **or** the finding kind — the two halves the What column shows. A
  fleet-wide finding has no node, so it never matches `node_q`.
- **Saved findings can be filtered by score.** `GET /api/v1/analysis/findings` and the MCP
  `search_analysis_findings` tool take `min_score` and `max_score`, both inclusive and each usable
  on its own — "score 60 and up" is one bound, not a window. This is the first numeric filter in the
  WebUI's filter row, which is why it arrived an increment after the other Saved-findings columns.
- Every list that had a hand-written table now scrolls virtualized and carries the filter row:
  Maintenance windows, Mutes, MIB repository, Classification rules, Event sources, Event rules,
  Notification routing (both tables), Credentials, Pollers and Metric sets. **Two screens keep
  their hand-written table on purpose**: Device profiles, whose rows are grouped under role
  headings, and the metric editor inside an expanded row, which would be a virtualized list inside
  a virtualized row.
- **Three Troubleshoot reports gained the filter row.** Unmatched signatures (rule gap) can be
  narrowed by source kind, signature, event volume and where it was seen; Scan detection filters on
  every one of its seven columns, so "sources that touched more than 500 destinations" is one
  control rather than a read-through; and Authentication probes gained a filter bar over the source
  address, the severity and the failure count. The severity chips there became a multi-select, so
  "critical and warning" is now sayable and `Info` is selectable at all. The other twelve reports
  keep their chips on purpose — those select a diagnostic lens (`chronic` vs `intermittent`, for
  instance), not a row attribute, and a generic filter cannot say them without lying.
- `GET /api/v1/events` and `GET /api/v1/events/stats` take five new optional filters, and the MCP
  `search_events` tool takes the same five: `action` and `severity` (comma-separated sets, like
  `kind` now is), `msg` + `msg_regex` + `msg_not` for a message-only condition, and `src` +
  `src_not` for a condition on the event's source IP or the name of the node it came from. An
  unknown token in any set is a 400 rather than a silently widened search, and each set accepts at
  most 32 values.
- `kind` now accepts several values (`kind=syslog,trap`). A single value is unchanged.
- `GET /api/v1/system-health` gained **`search_semantics`** (`prefix` | `substring`): how a plain
  search term matches on this deployment. On a VictoriaLogs deployment a term matches from the start
  of a word, so `POLICY` finds `POLICYPERMIT` but `PERMIT` does not — the Events page says so beside
  the filter, and its empty state names that specific case instead of "nothing matches these
  filters".

### Improvements
- **Troubleshoot ▸ "Saved findings" is now "All findings".** The old name promised a step that does
  not exist: findings are written the instant a run completes, there is nothing to save and no
  button to look for. The screen shows every finding from every run until that run is pruned
  (Settings ▸ Retention, "Diagnostic", default 90 days). Only the label changed — the URL,
  `GET /api/v1/analysis/findings` and the `SavedFinding` schema name are untouched.
- **The Credentials type filter now offers every kind that is in the table.** It listed three, so
  an `http_auth` credential — or a Meraki API key, which the integration creates rather than an
  operator — could sit in the list and not be filterable at all.
- Disabled notification channels and routing rules are still dimmed after the table rewrite.
- **Filtering the node tree by state, kind or pool now narrows the folders too, and expands them.**
  Those three run server-side, so the tree could not see them: picking *Critical* left every folder
  on screen — including the ones with no critical node under them — and a collapsed folder stayed
  collapsed over its own match. Only the search box had ever told the tree it was filtering.
- **A folder's bar and count describe the rows on screen while a filter is on**, rather than the
  whole folder. "DNS 3" beside a single row asked the operator to work out which number was the
  answer. Browsing is unchanged: there the count is the server's rollup, which is what makes a
  folder nobody has opened report its real size.
- **The metric editor's add form has moved below the metric list**, under a "New metric" heading.
  Above the list it was a line of inputs sitting directly on top of a table — which is now what a
  filter row looks like everywhere else — so it read as one, and typing a metric name into it did
  nothing to the list below. No filter was added there instead: the largest metric set holds eleven
  metrics and the average is between three and four.
- Negation is offered for both plain terms and regular expressions. It was measured on 6.7M real
  events before it shipped: excluding costs what including costs, on both stores and in both modes.
- **A plain search term now matches from the start of a word on a log-store deployment**, so
  `POLICY` finds `POLICYPERMIT`. It previously had to be the whole word. Measured on 6,695,066 real
  events before shipping: a word prefix is answered from the store's index and costs about what an
  exact word costs (0.12s against 0.06s over 24 hours), while a match *inside* a word is a full scan
  of the window and is ~15× slower — which is why that stays behind the Regex switch.
- **When a plain term finds nothing, the Events screens ask once more, looking inside words too, and
  say that they did.** The expensive query is paid only where the cheap one had already reached a
  dead end.
- **The parts of a message that matched the filter are highlighted**, in the table, in the full-text
  popover and on the mobile card. A negated condition highlights nothing — the rows on screen are
  the ones that did *not* match.
- **The full message opens in a panel**: hover it, or click to pin it open and select the text.
  It replaces the browser tooltip, which appeared slowly, could not be copied, and was cut short by
  the platform on the long lines this is most needed for.
- **"Clear all filters" is back on desktop**, in the action row, with a count of what it will clear.
  It appears only while something is narrowing the list, and on the Events page it clears the node
  selection too.
- The Events empty state distinguishes three cases — nothing in the window, nothing matching the
  filters, and nothing whose word *starts* with the term — because the default range narrows, so "no
  events" was never the right sentence.
- **Twelve more screens moved their filters into the column filter row**: API tokens, Forwarding,
  Dependencies, a node's Neighbors tab, Troubleshoot ▸ Scheduled, all three Reports tables, Alert
  history, Audit, Alert rules and Saved findings. Each also gained "Clear all filters" and the
  mobile filter sheet, and most gained filters they never had — a time window on when a token was
  last used, the state of a node on the Dependencies list, the trigger of a saved report.
- **Two tables that were showing two facts in one column now show them in two.** Forwarding's Target
  held the address *and* the protocol, so the destination-kind filter had nowhere to live; it now has
  its own column, as does the enabled/disabled state that used to be a badge beside the name.
- **Dependencies' "All nodes / With upstream / Currently suppressed" selector became two filters**,
  on the two columns it was really asking about, so both can now be applied at once.
- On screens whose list is fully in the browser, an option's count says how many rows you would get
  by switching to it — it excludes that column's own filter, the way a spreadsheet's autofilter does.

### Bug Fixes
- **A table wider than the pane now scrolls sideways instead of hiding the columns that did not
  fit.** Settings ▸ Pollers, Forwarding and API tokens each declared more column width than a
  1280px window gives them — on API tokens by 354px — and the surplus was drawn outside a box that
  clipped it, so the Actions column existed but could not be reached and no scrollbar said it was
  there. The same overflow squeezed the first column down to its own padding, which is why its
  name was blank and its filter button was 14px wide and unreadable. A table that already fits is
  unchanged and gains no scrollbar.
- **The notification-channel kind is now written the same way everywhere.** The filter under the
  Kind column on Alerts ▸ Routing showed the raw token (`pagerduty`, `jsm`) while the dialog above
  it showed the product name, because the two were separate lists.
- **A column filter now accepts typing as soon as it is opened.** Clicking a filter took two clicks:
  the panel opened, and the box inside it had to be clicked again before it would take a keystroke.
  The panel is hidden for the frame in which it is measured, and a hidden element cannot be focused,
  so the focus the code already asked for was silently dropped. The caret now lands in the panel's
  text box — the term on a text filter, the value list on the flow drill-downs, the lower bound on a
  numeric range, and the option search on a long list of choices. A panel with nothing to type in
  (the time-range presets, a short list of choices) leaves focus on the filter itself rather than
  picking an option for you, and the mobile filter sheet is unchanged: it shows every column at
  once, so nothing there has a claim on the keyboard.

## v0.2.6 — every check on a device runs again, and twenty-two lists can be narrowed

**⚠️ If you are running v0.2.3, v0.2.4 or v0.2.5, upgrade as soon as you can.** Those three
releases poll a device for only **one** of its checks. On an SNMP node the system scalars keep
arriving while the interface walk, the vendor health tables, the topology walks and even ICMP are
discarded on every cycle — SNMP collection quietly stops filling in, and nothing says so, because
the check that survives *is* the liveness check. The first entry under Bug Fixes explains why it
is invisible and why a **smaller** deployment is hit harder than a large one. There is no
configuration to change: the fix is in the poller, and upgrading is the whole remedy.

The rest of the release is about narrowing lists. Twenty-two screens had no filter of any kind,
including the two opened first during an incident — Alerts ▸ Active and Alerts ▸ History — and the
one where a missing match is a correctness problem rather than an inconvenience: Settings ▸ Audit
filtered only the rows it had already fetched, and hid older matching entries without saying so.

### Breaking changes
- **The event log's time range now defaults to the last 24 hours instead of all time**, and the
  From/To instants have moved under a "Custom…" choice in the new range dropdown. This is what pays
  for the search change below: over an unbounded range a case-insensitive term costs about ten times
  a case-sensitive one — 9.4 seconds against 6.7M events on our own test deployment — while over 24
  hours it is about 1.1×. "All time" is still one click away, and the API is unchanged: `start` and
  `end` on `GET /api/v1/events` remain optional and unbounded by default, so an API client that sent
  no range still gets none.
- `GET /api/v1/system/upgrade` (and `get_system_health(section="upgrade")`) gained
  **`updater.installed`**: whether this deployment has an upgrade mechanism at all. Read it before
  `updater.present`, which now means only "the updater has reported" and is meaningful only where
  `installed` is true.
- A request to upgrade a deployment that has no mechanism now answers **`upgrade_unsupported`**
  (503) instead of `upgrade_unavailable`. The three 503 codes on this surface are now distinct:
  `upgrade_unsupported` (no mechanism here), `upgrade_disabled` (there is one and it is switched
  off) and `upgrade_unavailable` (there is one and its updater is not answering). Uploading an
  image archive to a deployment with no mechanism answered `upgrade_unavailable` before and answers
  `upgrade_unsupported` now.

### New Features
- **Nodes ▸ All nodes can be narrowed by state, kind and poll pool.** The tree could search names
  and addresses and nothing else, so "which URL monitors are down" and "what does the tokyo pool
  actually poll" had no answer on the screen that lists them. The three filters live in the URL, so
  a narrowed inventory can be shared. `GET /api/v1/nodes` accepts `state`, `kind` and `pool`, and
  the MCP `list_nodes` tool takes the same three. Two notes on what they mean. `pool` is the
  **effective** pool — a node's own if it sets one, otherwise the nearest folder that does,
  otherwise `default` — because filtering the stored column alone would find nothing for `default`,
  which is the pool most of a fleet is actually in. And none of the three can be a SQL `WHERE`
  clause: a node's state lives in the alert engine, its kind is derived from which side table
  carries a row, and its pool is inherited. They are applied by the same resolvers every other
  screen asks, over a bounded scan of at most 5,000 candidates, and the response carries a new
  `truncated` flag when that bound was reached — so a short answer says whether it is complete
  instead of leaving you to assume it.
- **Reports ▸ Saved reports can be narrowed** by report, run state and free text.
  `GET /api/v1/reports/runs` accepts `definition_id`, `state` and `since` for API clients, and the
  MCP `get_report_runs` tool takes the same three; the page filters in the browser, because its
  rows arrive over SSE and a filtered fetch would be undone by the next progress frame. Filtering by
  report uses the definition's id rather than its name, so renaming a report does not orphan its own
  history.
- **Settings ▸ API tokens sorts by column.** Click a header to sort, click again to reverse. Status
  sorts by severity rather than alphabetically, so the tokens that do not work group at one end, and
  a token with no expiry sorts last in both directions rather than filling the top of the screen
  when the order is reversed. The shared table component gained the affordance; it deliberately does
  not sort the rows itself, so a screen that pages through a large list cannot accidentally reorder
  the pages it happens to have loaded and present that as the order.
- **Alerts ▸ Rules can be narrowed, in the database.** This is the one configuration table that
  grows with the fleet — a node-level override is per node × metric — which is why the list has
  always been capped at 500 with a "showing N of M" note. It had no filter at all, and one added in
  the browser would have run over that prefix: "show me the cpu_util rules" would have examined the
  newest 500 and reported on those. `GET /api/v1/thresholds` now accepts `q` (a metric substring),
  `scope_level` and `direction`, and `total` counts the rules matching the filter, so the "N of M"
  stays true. The filters live in the URL, so a narrowed ruleset can be shared.
- **Troubleshoot ▸ Runs can be narrowed** by analysis, run state and free text over the scope and
  the summary. `GET /api/v1/analysis/jobs` accepts `tool`, `state` and `since` for API clients; the
  page itself filters in the browser, because its rows arrive over SSE and a filtered fetch would be
  undone by the next unfiltered progress frame.
- **Thirteen more screens can be narrowed.** Alerts ▸ Maintenance windows and Mutes, the two tables
  on Alerts ▸ Routing, Settings ▸ Forwarding, API tokens and Pollers, both tables on Nodes ▸
  Discovery, Troubleshoot ▸ Scheduled, the Reports page's Templates and Schedules tabs, the node
  detail's Interfaces, Neighbours and Collection tabs, and the add-widget catalog. Each gets a
  search box and the one or two filters that screen is actually asked about — status, kind, enabled,
  protocol, pool. These all run in the browser, and legitimately: every one of these lists is
  bounded by what an operator configured rather than by how many nodes the fleet has. Two are worth
  calling out. The Discovery endpoint table has always hidden already-imported endpoints with
  nothing on screen saying so; that is now a control, so an endpoint that disappeared because a
  colleague imported it can be told from one that stopped being seen. And the add-widget catalog's
  search matches the words on the card rather than the identifiers behind them, so it works the same
  in Japanese.
- **The Events search is no longer case-sensitive.** On a deployment with a log store (ADR-024) a
  plain search term was matched case-sensitively, so `SSH` did not find `ssh` — while the same
  search on a deployment without one did, because PostgreSQL's `ILIKE` never cared. One query, two
  answers, depending on which store the deployment happens to run. Both are now case-insensitive, in
  plain and regex mode alike. One difference remains and is deliberate: a log store matches whole
  words where PostgreSQL matches any substring, because a leading substring cannot be served from an
  inverted word index without scanning every block — that costs ~300× and reaches VictoriaLogs'
  30-second query ceiling. The search box's regex toggle is the escape hatch for it, and reaches
  inside words on either store.
- **Alerts ▸ Active can be narrowed.** The triage screen — the first one open during an incident —
  had no filter at all: a major outage produced thousands of rows and the only way through them was
  to scroll. It now filters by severity, node state, whether the alert has been acknowledged in your
  external on-call tool, and free text over the node name, the node's id and the metric that fired.
  The filters live in the URL, so a narrowed view survives a reload and can be pasted to whoever is
  looking at the same incident. Unlike History and Audit these run in the browser, and deliberately:
  the whole active-alert set is already there over SSE, so there is no page boundary for a filter to
  hide matches behind. The dashboard's alert widgets are unaffected.
- **Alerts ▸ History can be narrowed.** The screen had no filter of any kind: an append-only log
  that only grows, readable by scrolling and nothing else. It now filters by severity, state, fire
  or clear, node or folder group, and a time window — all applied in the database, so a filter
  reaches the whole log rather than the pages already on screen. The filters live in the URL, so a
  narrowed view survives a reload and can be shared, and a link can point straight at one node's
  alert history. `GET /api/v1/alerts/history` accepts `severity`, `state`, `resolved`, `node_id`,
  `group_id`, `since` and `until`; the MCP `get_alert_history` tool takes the same set through the
  same code path. There is deliberately no free-text search: the only free-text column is the metric
  name, which is unindexed, and searching it would turn every page into a full table scan.

### Improvements
- **Settings ▸ System health compares hosts instead of showing one at a time.** Host resources was a
  dropdown of core and every poller, so asking whether a poller was busy — against core, or against
  its pool-mates — meant switching between them and remembering. It is now one section for core and
  one per poller pool, with every host in a section drawn on the same CPU, load, memory and disk
  charts. A section holding one host keeps the 1m/5m/15m load detail; two or more collapse to the
  1-minute average so the colour can mean the host, and each card's headline names the host reading
  highest rather than a number that describes none of them. Disk cards are the union of the mounts
  the section reports, so core's `metrics` and `database` volumes no longer vanish when a poller is
  selected. Sections fold away, and a folded one still shows each host's current CPU, memory and
  disk — without fetching any history, which is what bounds the cost on a fleet with many pollers.
- **A URL or DNS monitor's own settings are now in Edit node.** Changing a monitored URL, its
  expected status, a DNS record type or a resolver previously meant finding a ⋮ menu on the health
  card in the Overview tab, which only appeared while that card was rendered. Those fields are now
  part of Edit node in the header, alongside the profile and pool. The ⋮ menu keeps "Remove
  monitoring". If the monitor settings save and the node settings do not, the dialog stays open and
  says which half landed — saving again is safe, both writes are replacements.
- **Edit node is on the inventory tree's right-click menu.** Editing a node meant selecting its row
  first and then finding the button in the detail pane's header. Nodes ▸ All nodes now offers
  "Edit node…" directly under "Open" in any node row's context menu — the same dialog, without
  moving the selection, so the pane keeps showing whatever was already open.
- **Paired fields in a dialog stack on a phone.** Side-by-side pairs inside modals (a DNS
  resolver + port, a URL monitor's status bounds, a credential's kind + name) kept two columns at
  ~390px and squeezed each to half a screen. They now stack, as the non-modal forms already did.
- **Troubleshoot ▸ Tools no longer repeats the analysis-run list.** The panel it showed was a
  verbatim duplicate of Troubleshoot ▸ Analysis runs — the same component over the same job list,
  unfiltered and untruncated — so it only pushed the tool grid down the page. The tool grid now
  follows the stat strip directly; the *running now* counter at the top of the page still shows
  in-flight jobs, and the full list stays one click away under Analysis runs.
- **Settings ▸ Upgrade no longer offers to upgrade a deployment that cannot be upgraded from
  there.** Upgrading from the WebUI needs a container deployment that runs the `yagra-updater`
  sidecar alongside core — the composition in `docker-compose.deploy.yml`. Every other way of
  installing Yagra (natively, or from a composition without that sidecar) has no such mechanism,
  and the page did not say so: it showed the release list, the apply button and the on/off switch,
  and pressing any of them returned a 503. It now says the deployment cannot be upgraded from
  there, points at the command line, and shows none of those controls. What is running, the applied
  schema and the downgrade window are unchanged and still shown on every deployment.
  - Distinct from a deployment that *has* the mechanism whose updater is missing or has stopped —
    that is a fault, and it is still reported as one, as loudly as before.
- **The documented way to install Yagra is now the published images, and it no longer asks you to
  clone anything.** Every install path in the README, the deployment guide and the website led with
  `docker compose up --build` — a from-source build of `docker-compose.yml`, which is precisely the
  composition that has no updater sidecar and no persistent KEK. So the documented first step landed
  new users on a deployment that cannot upgrade itself and loses stored device credentials on
  restart, and, since the change above, says so on the Upgrade page with nothing nearby to explain
  why. The recommended path is now `docker-compose.deploy.yml` — fetched with `curl`, started with
  `docker compose up -d`. It needs no checkout and no build: every variable it interpolates has a
  default, and it bind-mounts nothing outside the Docker socket. `POSTGRES_PASSWORD` is the one
  setting worth choosing before the first start, because Postgres bakes it into the data volume
  then.
  - Building from source is unchanged and still fully documented — it is now addressed to people
    developing on Yagra, auditing it, or making a custom build, with its two limits stated where
    the instructions are rather than a section away.
  - The two Docker compositions swapped letters in `DEPLOYMENT.md`: **A** is now the pre-built
    images and **B** the source build. In-page anchors moved with them; `C`/`D`/`E` did not change.
- **Searching the inventory tree for a group name now shows that group's contents.** On Nodes ▸ All
  nodes, a search term matching a folder returned the folder row and nothing under it: the search
  runs on the server against node names and addresses, so a matched folder's members were never in
  the answer and the row rendered empty next to a health bar saying it had members. A group matched
  by name now loads its whole subtree — sub-folders and every member node, whether or not the node
  itself matches — while a term matching only node names behaves exactly as before. A term matching
  more folders than can be opened at once says so rather than showing some of them empty.

### Bug Fixes
- **A device with more than one check was polled for only one of them — silently, and without
  alerting. Affects v0.2.3, v0.2.4 and v0.2.5; upgrade.** On a typical SNMP node that meant the
  system scalars kept arriving while the interface walk, the vendor health tables, the topology
  walks and even ICMP were discarded on every cycle. Nothing looked wrong from the outside: the
  surviving scalar check *is* the liveness check, so the node stayed `ok`, no gap was recorded, and
  the only visible symptom was graphs that stopped filling in. URL, DNS and ICMP-only monitors carry
  a single check each and were never affected. Three things had to line up. The poller's local
  scheduler hands the worker everything due in one 500 ms tick as a single burst; the worker's
  per-device guard — which exists so a slow device cannot pile polls up — lets one probe per target
  address run and **drops** the rest rather than deferring them; and a dropped check's timer still
  advances a whole interval, so once two checks of one node landed in the same tick they stayed
  there for good. v0.2.3 made that alignment the default by narrowing the window a newly adopted
  check is scheduled in from its poll interval to `checks ÷ 200 per second` — about 70 ms on a small
  deployment, far inside one tick. Note the direction: **the smaller the deployment, the narrower
  the window, so first installations were hit hardest and a large fleet not at all.** A node's checks
  are now placed one second apart by position instead of each drawing its own offset, which is both
  what anti-stampede actually calls for — spreading is between nodes — and a separation that
  arithmetic guarantees rather than luck, including across the harmonically related 60 s / 300 s /
  3600 s tiers where a collision would otherwise have repeated forever. The v0.2.3 handover
  improvement is unchanged. `YAGRA_ADOPT_RATE_PER_SEC=0` remains the escape hatch to the pre-v0.2.3
  scheduling, and is no longer needed to avoid this.
- **A report exported as CSV could carry a spreadsheet formula out of the product.** The exporter
  quoted per RFC 4180 and stopped there, which does not help: a spreadsheet strips the quotes and
  then evaluates the text underneath. Report tables are built from device-supplied strings — a node
  name, an interface description, a `sysDescr` — so a device (or anyone who could set a node's name)
  could plant `=HYPERLINK(…)` and have it run for whoever opened the export. The WebUI had already
  paid for this exact omission once and neutralizes it; the backend had a second encoder that did
  not, which is what a duplicated encoder costs. There is one encoder now, and a test holds it
  against the WebUI's. Exported values are unchanged except that every field is quoted and a
  formula-triggering one gains a leading apostrophe.
- **The completion notice for a Troubleshoot analysis announced every success as a failure.** "Notify
  me" compared the finished run against `succeeded`, which is the word a *report* run uses — an
  analysis run says `done`. The comparison was simply never true, so every run that finished
  normally produced "your analysis failed". `AnalysisJob.state` is a closed set on both sides now,
  which makes that comparison a compile error rather than a silent mismatch; the API additionally
  rejects a filter naming a state nothing writes instead of answering an empty list.
- **The node detail's Collection tab hid every live metric on a URL or DNS monitor.** Its "Arriving
  only" toggle read "arriving" as one status, but the status crosses two facts: one value means
  *configured and arriving* and another means *arriving with no collection set behind it* — which is
  what reachability, `http_up`, `dns_up`, the neighbour count and JSON-extracted values all are. A
  URL or DNS monitor has no collection set at all, so the toggle emptied the list it was meant to
  narrow.
- **Node names showed up as raw UUIDs, and whether they did was a coin toss per page load.** Any
  list that references a node — active alerts, alert history, events, saved findings, pollers —
  resolves ids to names in one batched request. The request was sent from an effect on the component
  that owns the resolver, but the ids are collected while the *cells* render, and a virtualized list
  draws no rows on its first pass and then re-renders **by itself** once it has measured. So the ids
  arrived in a render the owner took no part in, its effect never ran, and the request was never
  sent. What usually rescued it was an unrelated fetch landing a moment later and re-rendering the
  owner — which is why the same screen showed a name on one load and a UUID on the next. The batch
  is now scheduled by the lookup itself, so it no longer depends on which component re-rendered.
  Two further ways a name could never arrive are closed with it: a failed request no longer marks
  those ids as permanently asked (one network blip used to pin them to a UUID until reload, and the
  retry is bounded so it cannot become a loop), and a batch larger than the endpoint's cap is split
  rather than silently truncated to its first 1000 ids.
- **A poller-pool alert appeared in the Flapping watchlist as a broken reference, and took its
  neighbours' names down with it.** An alert about Yagra's own polling coverage has no node, and
  carries `pool:<name>` where a node id would be. The widget rendered that string as an unresolvable
  id instead of naming the pool, and — worse — sent it to the node-name endpoint, where it fails to
  parse and fails the **whole request**, so every other row batched with it lost its name too. The
  triage list and the history table already handled this; the widget was the copy that did not, and
  all three now share one implementation.
- **Alerts ▸ History skipped rows while scrolling, and did it most often during a fleet-wide
  event.** The page's keyset cursor was the last row's `recorded_at` alone. That column defaults to
  PostgreSQL's `now()`, which is the *transaction* timestamp, and Yagra writes a whole flush of
  alert transitions as one multi-row insert — so every row of a flush carries an identical
  `recorded_at`. Whenever a page boundary landed inside a flush, the next request asked for rows
  strictly older than that instant and silently dropped the flush's remaining rows. The bigger the
  incident, the bigger the flush, and the more was lost. `GET /api/v1/alerts/history` now returns
  each row's `id` and accepts `before_id` beside `before`; the two together are the cursor.
  Sending `before` alone still means "strictly before that instant", so an older client is not
  broken by the change. Migration 0082 replaces the `recorded_at` index with `(recorded_at, id)`.
- **The MCP `get_alert_history` tool could not page at all, and its instructions pointed at the
  wrong field.** It advertised a `before` cursor but returned nothing a caller could build one
  from, and its description told clients to page on `at` — the time the alert fired, which is a
  different clock from the `recorded_at` the cursor compares. Rows now carry `cursor_at` and
  `cursor_id`, the tool takes `before_id`, and the description says which fields to use.
- **Settings ▸ Audit hid older matching entries.** The search box and the action / status / time-range
  filters ran in the browser over the pages already loaded, so "last 30 days, DELETE only" examined
  the newest 100 entries and silently dropped every older match — and Export handed the operator
  that same partial set. In a log whose purpose is completeness that is a correctness problem, not a
  missing feature. The filters now run in the database: `GET /api/v1/audit` accepts `q`, `action`,
  `status`, `since` and `until` alongside the existing `limit` and `before`, and the MCP `get_audit`
  tool takes the same parameters through the same code path. The toolbar is unchanged. Export still
  writes the rows loaded so far and now says so.
- **LDAP and OIDC sign-ins were not recognised as sign-ins in the audit log.** Yagra records a
  directory sign-in as `auth.login.ldap` (and `auth.login.ldap_unavailable` /
  `auth.login.ldap_conflict`) beside the local `auth.login`, but the audit view matched the exact
  string — so those entries showed a raw `auth.login.ldap` chip instead of the "Sign in" label, and
  the "Sign in" filter never returned one. All sign-in methods are now matched by prefix, in the UI
  and in the new server-side filter.
- **Actions taken through the MCP tool surface could not be filtered for.** `/mcp` does not pass
  through the REST audit middleware, so an acknowledgement or a triggered poll from an AI client is
  recorded as `mcp.<tool> …` — a shape the action filter's fixed list of HTTP methods could not
  express. "MCP tool" is now one of the choices.
- **An SNMPv3 credential could not be bound to a node from the UI.** Add node and Edit node listed
  only `snmp_v2c` credentials, so a v3 credential could be stored, and even matched against a device
  by Discovery's credential finder, and then never attached to the node it had just authenticated
  against — although the poller has always decrypted and used one. Both pickers now offer v2c and
  v3, which is what Discovery already did. Only those two kinds are ever offered: an HTTP or Meraki
  credential bound as a node's SNMP credential would be sent to the device as a community string.
- **Edit node showed a URL and a DNS monitor an SNMP credential picker they can never use.** The
  dialog rendered the same five device fields — device profile, SNMP credential, maker, model, pool
  — for every kind of node, having never read the node's kind. A URL or DNS monitor is dispatched as
  one HTTP/DNS job and is never SNMP-walked, so a credential bound there was stored, counted against
  that credential's "in use" total (which blocks deleting it), and read by nothing. Each kind now
  gets the fields it actually has: an SNMP credential only on an ordinary device, maker/model only
  where a device reports them, and the device-profile picker restricted to profiles of a matching
  category — with any profile already bound kept in the list so an edit cannot silently re-bind it.
- **Editing a node while the inventory search box held a term emptied the tree.** On Nodes ▸ All
  nodes, every add / edit / move / delete — and every drag inside the tree — reloads the inventory,
  which drops both of the tree's caches: the per-group members and the server-side search page. Only
  the first was re-fetched, so the matches disappeared and did not return until the term was
  retyped, leaving a pane that read as "nothing matches this search" rather than as a failed
  refresh. The search is now re-issued with the rest of the inventory, and the previous matches stay
  on screen until the fresh ones land, so the tree no longer blinks empty.

## v0.2.5 — the tree answers why a row is silent, and lets one node out of a group's window

Suppression was easy to *set* from All nodes and impossible to read or undo there: a row carried a
🔧 or a 🔕 and said nothing about which window put it there, whether it came from the row itself or
from a folder group above it, or when it would stop. This release makes both markers open a panel
that answers all three and offers exactly the one control that fits where the suppression comes
from — including taking a single node out of a group's window without disturbing its siblings.

The rest is the same feature meeting a real screen: two of the three bug fixes below came from using
it on the test server rather than from a test, and one of those — a hover that moved the buttons
already under the pointer — had been in the tree long before any of this and only became dangerous
once the markers became clickable.

### New Features
- **Suppression can now be released from the tree it was set in, including for one node inside a
  suppressed group.** All nodes ▸ the maintenance (🔧) and mute (🔕) markers are now buttons: click
  one and a panel names what is silencing that row — the window's name, whether it comes from the
  row itself or from a folder group above it, and when it stops. Until now the tree could set
  suppression in one click but never say *why* a row was silent, and removing it meant finding the
  row by name on Alerts ▸ Maintenance windows or Alerts ▸ Mutes. The same panel is reachable from
  the right-click menu.
  What each control does depends on where the suppression comes from, and the labels say so:
  - A window that names the row is **ended now** rather than deleted — `ends_at` moves to the
    current time, so the row survives on the Maintenance page as a record of the maintenance that
    actually happened and is swept by the existing "clear ended" button. A mute naming the row is
    lifted, as it always was.
  - A window or mute the row only *inherits* cannot be ended without releasing every sibling under
    it, so a **node** offers "take this node out of maintenance" — or "unmute this node" — instead:
    that one node returns to normal alerting while the rest of the group stays covered. The release
    expires by itself when the coverage it was carved out of ends — the server computes that, the
    browser sends no expiry, and it re-derives it whenever coverage stops sooner than it said it
    would (a window ended early, disabled or deleted; a mute lifted), so a release can never outlive
    its reason and silently exclude the node from the *next* window. A
    released node's marker says so on its own: a suppression **in force** is a filled chip — blue
    for maintenance, yellow for a mute — and a row released from one is drained of the colour and
    outlined in a dashed border instead. Fill-versus-outline is the primary signal and survives
    greyscale, so the hue only has to say *which* of the two it is; the mute glyph also loses its
    slash and goes back to a plain ringing bell. The panel then reports what the row is standing
    outside of and until when, with putting it back as the only thing left to do.
  - A **group** covered by an ancestor's window shows the cause read-only and names the group to
    release it on. Ending an ancestor's window from a child row would silence-and-unsilence a set
    the operator cannot see from there.
  New endpoints: `POST /api/v1/maintenance-windows/{id}/end` (ManageMaintenance; `404` unless the
  window is currently active, which is also what stops an unstarted window being given an end date
  before its start), `PUT /api/v1/nodes/{node_id}/maintenance-exemption` (ManageMaintenance) and
  `PUT /api/v1/nodes/{node_id}/mute-exemption` (AckAlerts) taking `{"exempt": bool}` and answering
  `400 not_suppressed` when the node inherits nothing, and `GET /api/v1/suppression-exemptions`
  (View). The MCP `list_suppressions` tool gains an `exemptions` array — a released node is not
  silenced, and a reader that saw only the window would conclude the opposite.

### Improvements
- **Downloading a support bundle no longer stalls the rest of the API while it is assembled.** The
  last stretch of the request reads up to 24 MB of rotated log files off disk and then runs the
  redaction scan and the gzip over those same bytes — all of it synchronous, and until now all of
  it on a request-handling thread. It now runs on the blocking pool. The bundle itself is
  unchanged; what changes is that a deployment stays responsive while producing one, which is the
  case that matters, because a bundle is requested when something is already wrong.

### Bug Fixes
- **The repair instruction a failed upgrade prints did not repair anything.** v0.2.4 made a
  deployment whose compose labels are stale stop at the first step and name the command that fixes
  it. The command it named was wrong: `docker compose up -d` recreates only containers whose
  definition changed, and after a poisoned apply that is core, web and poller — never the updater,
  whose definition matches the composition it just installed. Since the updater reads its **own**
  label, the one container the command leaves alone is the only one whose label is ever read. It
  printed four green lines and changed nothing, which is worse than failing. The message now names
  `docker compose -p yagra -f docker-compose.deploy.yml up -d --force-recreate yagra-updater`, says
  why the bare form does not work, and no longer tells you to run it from the directory that is
  itself the problem.
  **This affects every deployment on v0.2.3 or earlier**, and it is not avoidable: an upgrade is
  carried out by the updater of the release being *replaced*, so v0.2.4's fix could not apply itself
  to the upgrade that delivered it — and because that fix changes the updater's own service
  definition, the recreate that stamps the bad label is guaranteed rather than possible. So the
  first upgrade after moving to v0.2.4 stops at the first step. Run the command above once on the
  host and every upgrade after it is unaffected; nothing is at risk in the meantime, because the
  run stops before it pulls an image or stops a container.
- **Hovering a row in All nodes moved the buttons that were already on it.** The inventory tree
  reveals its per-row actions on hover (＋ / ✎ / 🗑 on a group, ↗ on a node), and revealing them
  *inserted* them into the row: everything to their left — the maintenance and mute markers, the
  member count, the health bar — slid about 80px across at the moment the pointer arrived. It had
  always done this, and it became dangerous when the markers became buttons, because aiming at a
  group's wrench put **Delete group** under the pointer before the click landed. The markers are
  now rendered *after* the actions rather than before them: a flex row's last child ends flush
  against the right padding whatever happens further left, so the marker cannot move out from under
  a pointer aiming at it, and no row has to give up width to a reserved slot.
- **All nodes went on marking rows as suppressed after the suppression had ended.** The tree loads
  the maintenance-window and mute lists when the page opens and after an action taken on it, and
  nothing refreshed them in between — so a tab left open kept drawing 🔧 and 🔕 on rows that were
  alerting normally again, until someone reloaded it. A row is now judged against the clock rather
  than against a flag that was true when the lists were fetched, and the page refetches at the
  moment the next window or mute runs out. Nothing polls in the meantime.

## v0.2.4 — the second upgrade works, and the backup it takes first has the metrics in it

Two bug fixes, both in the self-upgrade path that v0.2.2 introduced, and both found the same way:
by upgrading a real deployment more than twice. Neither damaged anything, and that is most of the
problem — one failed loudly at the wrong step, and the other succeeded while quietly writing an
incomplete backup. **Anyone running v0.2.2 or v0.2.3 who has upgraded from the WebUI should read
both entries**: the first names a one-command repair, and the second means the pre-upgrade backups
already on disk hold no metrics.

### Bug Fixes
- **A deployment that had upgraded itself from the WebUI could not do it a second time.** The
  updater finds the deployment directory by reading the compose label its own container carries, and
  an upgrade recreates the stack by running `docker compose up -d` from inside a throwaway container
  — which stamps *that container's* directory onto every container it creates, rather than the
  host's. As soon as one of those recreated containers was the updater, the next upgrade mounted a
  directory that exists on no host, Docker obligingly created it empty, and the run died at the
  first step reporting `the pre-upgrade backup failed`: the wrong step, in the wrong component. The
  upgrade container now sees the deployment directory at the path the host knows it by, and a run
  that cannot find the composition says so and names the command that repairs it. Nothing was ever
  damaged — it failed before pulling an image or stopping a container.
  **If a deployment is already affected** — upgrades from Settings ▸ Upgrade fail at the backup step
  within a second — run, once, on the host, from the directory that holds this deployment's
  `docker-compose.deploy.yml`:
  `docker compose -p yagra -f docker-compose.deploy.yml up -d --force-recreate yagra-updater`.
  That re-stamps the label, and the WebUI works from then on. (Corrected after publication: this
  originally named a bare `up -d`, which leaves the updater running untouched — its definition has
  not changed — and therefore repairs nothing. The updater reads its own label, so it is the one
  container that has to be recreated.)
- **Pre-upgrade backups contained no metrics, and nothing said so.** `yagra-backup.sh` asks
  VictoriaMetrics for a snapshot over HTTP from inside the stack, and it asked through
  `docker exec core` — but the core runtime image ships neither `wget` nor `curl`, so the call
  returned nothing and the script took its "no snapshot name in the response" branch. That branch is
  deliberately not fatal (a site with no metrics store still needs its configuration backed up), it
  reports itself in a line of output, and the updater discards the upgrade container's output — so
  every backup taken this way held the database and the KEK, an empty `vm/` directory, and
  `"yagra_version": "unknown"`. Both calls now go through a container that has an HTTP client, the
  manifest carries `metrics_snapshot` (a name, or `null` — a claim rather than an omission), and the
  closing summary says in words when a backup carries no metrics.

## v0.2.3 — the upgrade reaches every site, one poller at a time, and a handover no longer costs samples

### New Features
- **A remote-site poller can now be upgraded by the same button that upgrades the deployment.**
  Until now Settings ▸ Upgrade replaced core, the WebUI and a co-located poller — everything in one
  compose project — and left every poller at a monitored site untouched, with nothing on screen
  saying so. Add the `yagra-poller-updater` sidecar to `docker-compose.poller.yml` (shipped
  commented out, and off unless you uncomment it) and the site declares itself able to install a
  release; core then hands it the same one it just installed, **one poller at a time per pool**, so
  a pool with two or more pollers keeps monitoring throughout. The poller never touches the Docker
  socket: it validates the command and writes it into a shared volume for the sidecar, exactly as
  core does centrally. Images are fetched *before* anything stops, so a single-poller site is out
  for the container recreate rather than for the download.
- **The Upgrade page says which pollers come along and which do not.** The plan and the confirmation
  both name the pollers that will stay on their current version, so a partial upgrade is something
  you decide rather than something you discover. `GET /api/v1/system/upgrade` gained a `pollers`
  object (`with_core`, `manual`); it is `null` — not an empty list — until the updater reports which
  pollers share its compose project, because "nobody is left behind" and "nobody asked" are
  different answers.
- **Ended maintenance windows can be cleared in one action.** The windows list keeps every window
  until someone deletes it, so an operator who schedules recurring work reads a page that is mostly
  history — and every upgrade adds one more, at the top. Alerts ▸ Maintenance windows now has a
  "Clear ended" button beside the count, backed by `DELETE /api/v1/maintenance-windows?status=ended`
  (manage-maintenance). The server's clock decides what has ended and the caller's group scope
  decides which rows are eligible — the browser sends no list of ids — so a window still running or
  still scheduled is never removed, and a group-scoped account clears only what it can see. The
  response says how many rows went. `status` is required and must be `ended`: a bare `DELETE` on the
  collection is refused rather than read as "delete them all".
- **Settings ▸ Upgrade says when it last looked for a release, and has a button to look again.**
  The updater checks the registry every 24 hours (`YAGRA_UPGRADE_CHECK_SECS`), which means the hour
  a release is published is the hour the list is guaranteed to be out of date — the one hour anyone
  opens this page. `POST /api/v1/system/upgrade/check` (manage-configuration) asks the updater to
  re-read it now; the page shows the result landing. It installs nothing and takes no argument: the
  repository queried is still fixed by the host, and the command is refused while the mechanism is
  switched off, so a deployment that makes no outbound connections still makes none.

### Improvements
- **A poller taking over another poller's nodes now polls them promptly instead of after up to a
  full interval.** When a poller left a pool — a restart, a failure, a rolling upgrade, a scale-in —
  the survivor treated the arriving nodes as brand new and spread their first poll uniformly across
  the poll interval. The previous owner had already stopped, so consecutive samples for those nodes
  could be up to **twice the interval** apart (a minute at the 30s default), and nothing reported
  it: the pool still had a live poller, so no coverage alert fired, and `monitoring_gaps` records
  core↔poller visibility rather than a missed poll. Adopted work is now spread over how long it
  takes to poll it once at a sustained rate (`YAGRA_ADOPT_RATE_PER_SEC`, default 200 specs/s,
  clamped to the interval), so a handover of fifty nodes completes in a fraction of a second while a
  full cold start behaves exactly as before. Set it to `0` for the previous behaviour.
- **A poller returning to the fleet is given its nodes back at once.** A departing poller already
  triggered an immediate reassignment; a rejoining one waited for the next scheduler sweep — up to
  the fleet-minimum poll interval — during which its share stayed with whoever had covered for it.
  Both directions are now immediate.
- **A poller shutting down now finishes what it started.** It waits (up to 5s) for probes already in
  flight to report before exiting, instead of dropping their results with the runtime, and it
  confirms its final "I am leaving" heartbeat has actually left the process. That heartbeat is what
  lets core reassign immediately rather than waiting out three missed beats, and it could previously
  be lost to the race with process exit.
- **`GET /api/v1/pollers` now returns each poller's `caps` and `listeners`,** and Settings ▸ Pollers
  marks a poller that is not on core's version and one that can upgrade itself. The listener list is
  worth reading before restarting a site: syslog, traps and flow exports have no buffer and no
  standby, so unlike active polling nothing recovers what arrives while a poller is down.
- **An upgrade that would strand a poller two releases behind is now refused rather than offered.**
  The bus supports one release of skew (N/N-1); ADR-050 wrote that down and nothing enforced it, so
  the jump it called dangerous was as pressable as any other. Such a release now appears in the list
  with the reason and a disabled button — visible, because a version that looks absent reads as
  "never released". Only pollers the operation will *not* upgrade count, so a deployment whose
  pollers all come along is never blocked.
- **The Upgrade page now shows what an upgrade is doing while it does it.** A progress bar and the
  named phase — backing up, fetching images, replacing containers, verifying — replace a screen
  that changed in no visible way for the ~65 seconds an upgrade takes. It also distinguishes the
  connection being lost *because the containers are being replaced* from the page having frozen,
  which previously looked identical.
- **Less text on the Upgrade page.** The explanatory paragraphs are cut to a sentence each and three
  are gone entirely; the release buttons now read "Upgrade" / "Downgrade" rather than a sentence
  repeating the version number already printed beside them.

### Bug Fixes
- **A disabled maintenance window whose time had passed read as "disabled" forever.** The status
  column tested `enabled` before it tested the clock, so a window that was switched off and then ran
  out never reached the `ended` badge — it sat in the list looking like something still waiting to be
  turned on. It now reads `ended` once its end time has passed, which is also what the new bulk clear
  counts. A window the server reports as currently active is still never shown as ended, whatever the
  browser's clock says.
- **The Upgrade page went silent for the whole of an upgrade.** After the confirmation dialog closed
  it showed nothing — no progress, no state change — until the page was reloaded by hand. It armed
  its polling from the server's run state, but the updater only looks for a request every five
  seconds and then has to start a container, so for the first 5–10 seconds the server was still
  reporting the *previous* run as finished. The poll was therefore never armed at all. It now starts
  from the request being accepted. The same window let a second release be clicked, which the
  backend's own conflict check could not see either; both are closed.
- **An upgrade no longer silences the whole fleet for 15 minutes after it has finished.** Applying an
  upgrade opens a deployment-wide maintenance window so the restart cannot alert about itself. The
  window was only ever bounded — nothing closed it — so a 65-second upgrade left every node in
  `maintenance`, and every real outage invisible, for the remaining ~14 minutes. The core that comes
  back now closes the window as soon as the run reports its outcome. The bound remains as the
  backstop for a run that never reports at all.
- **A completed upgrade is recorded in the audit log again — it never was.** core is recreated by the
  `compose` step of the run it is watching, so it came back while the run still read `running`,
  checked once, and never looked again; the updater wrote the outcome seconds later. The audit trail
  showed somebody requesting an upgrade and never showed whether it worked. core now waits for the
  outcome. The row reads `upgrade succeeded -> v0.2.2 (…)`, attributed to whoever pressed the button,
  and a failed run is recorded just as a successful one is.
- **The Upgrade page gave the wrong reason for a version it will not go back to.** It stated that the
  migration in question had narrowed the schema, which was not true of the only floor that exists:
  releases before 0.2.2 cannot start against a newer database because the tolerance for one first
  shipped in 0.2.2, not because anything was narrowed. The floor's own recorded reason was printed
  correctly right after it, and contradicted the sentence introducing it. The page no longer asserts
  a cause of its own.

## v0.2.2 — Yagra installs its own next version, says how far back it can be taken, and needs no registry to do it

### New Features
- **Settings ▸ Upgrade — Yagra can now say which build is running and how far back it can be taken**
  (ADR-050). `GET /api/v1/system/upgrade` (manage-configuration) reports the running binary's commit
  and build profile, how many migrations are applied, and the *compatibility floor* — the oldest
  version that can still run against this database. Until now the commit and build profile were
  readable only from inside a support bundle behind three permissions, which meant the question a
  green pipeline cannot answer ("is this actually the binary I built?") had no cheap way to be
  asked. The same answers are on the MCP surface as `get_system_health(section="upgrade")`.
- **Upgrade Yagra from the WebUI.** Settings ▸ Upgrade lists the releases it can move to and does
  the whole thing: backup → pull → install the composition out of the target image → recreate →
  verify, carried out by a new `yagra-updater` container. **core never gets the Docker socket**; the
  sidecar holds it, exactly as `ipasn-updater` holds the only outbound network path.
  **This is now the ordinary way to upgrade** — `/release` no longer deploys anywhere, and a
  deployment takes a new version when its operator presses the button.
  - **It ships switched on, and there is a switch on the page to turn it off.** Off means no upgrade
    can be requested and the updater stops contacting the registry; the container still exists.
    The setting lives in the database, so it survives the upgrades it governs — deleting the service
    from your compose file does not, because each version installs its own composition.
  - ⚠️ **This creates a path from Yagra's Admin role to root on the host**, which did not exist
    before. What bounds it: the image repository is fixed by the host environment, so an Admin can
    install a tag we published and nothing else; the command set is closed; and nothing in the
    shared volume is ever executed. Requesting an upgrade needs manage-configuration **and**
    manage-credentials, and none of it is on the MCP surface.
  - **Where releases are looked for is a host setting of its own** — `YAGRA_UPGRADE_REPO`, defaulting
    to the public GHCR repository — and deliberately not "wherever the running containers came from".
    A deployment pulling its images from a private mirror still finds the real release list.
  - The registry is checked once a day.
  - Each release is labelled with the direction it moves you, and a version that cannot read the
    current database is shown greyed out with the reason rather than hidden. Releases before 0.2.2
    are in that category for every deployment: the startup relaxation that lets a core run against
    a database migrated by a newer one first ships here, so there is nothing older to return to
    except from a backup.
- **Upgrading with no registry at all.** `POST /api/v1/system/upgrade/bundle` takes a `docker save`
  archive of a release's three images, streams it to the shared volume and installs it — the same
  backup, the same composition-from-the-target-image, the same provenance check afterwards. Only
  step two changes: `docker load` instead of `docker pull`, followed by a check that the archive
  really contains the release the operator named. It needs a **second** opt-in beyond the sidecar
  itself (`YAGRA_UPGRADE_ALLOW_BUNDLE=1`), because it is the one path that can put an image on the
  host that nothing in the composition names. A site with a reachable registry should leave it
  closed.

### Improvements
- **Downgrades are possible again, within a declared window.** A new `schema_compat` table lets a
  migration that narrows the schema declare the oldest version that can still run afterwards;
  saying nothing means reversible, which is true of all 77 migrations shipped so far. core now
  starts against a database migrated by a *newer* core when — and only when — every unrecognised
  migration is newer than everything it embeds. Anything else (a gap in the middle, a foreign
  history) still refuses to start, as it must. **Nothing is deleted by going back:** columns the
  newer version added stay in place, unread, and become visible again on the next upgrade.
  ⚠️ This takes effect for downgrades *to* releases that contain it, so the window opens from the
  release after this one.
- **`yagra-core migrations`** prints the migration set a binary embeds as JSON, with no database and
  no configuration — so an upgrade can be planned by running it inside the target image before
  anything is touched.
- Maintenance windows gained a fleet-wide `system` scope, used by the upgrade path to silence
  self-monitoring for a bounded period. It is deliberately not offered in the add-window dialog:
  nothing but an upgrade should be able to silence the whole fleet.

## v0.2.1 — The inventory says what each node is, tabs a kind cannot fill are gone, and ＋ adds a node

### Breaking changes
- **The node list now reports what each node *is*.** `GET /api/v1/nodes` and
  `GET /api/v1/nodes/by-group` replace the two-valued `source` field with `kind` — the same
  `meraki` / `url` / `dns` / `device` value `GET /api/v1/nodes/{id}` already returned, resolved by
  the one function the scheduler also asks, so a list row can no longer disagree with the detail
  page it opens. `source` is removed rather than deprecated: it was a lossy projection added for a
  single tree badge, and it would have read `"device"` for every monitor kind added since and every
  one added next. Mapping for API clients: `source == "meraki"` becomes `kind == "meraki"`, and
  everything that was `"device"` is now one of `device`, `url` or `dns`. The MCP `list_nodes` and
  `get_node_status` tools carry the same `kind`, so an AI client can tell a URL monitor from a
  switch before asking which metrics it has.

### Improvements
- **A node's detail page now shows only the tabs its kind can fill.** A URL or DNS monitor shows
  Overview and Collection; a Meraki device adds Events. Interfaces, Neighbors and Flow are gone from
  those kinds — not because they were empty today, but because they cannot ever be filled: a URL or
  DNS monitor is dispatched one HTTP or DNS check and is never SNMP-walked or pinged, and a Meraki
  device is polled through the Dashboard API with no per-node job at all. Nothing becomes
  unreachable: passive events for any node remain at **Alerts ▸ Events** filtered by node, and none
  of these kinds is ever a NetFlow exporter. A bookmarked link to a tab a node does not show now
  lands on Overview *and* corrects the address bar, instead of drawing a pane with no tab selected.
- **The Overview of a monitor stops describing a device it is not.** A DNS monitor used to lead with
  an empty "ICMP RTT · last 30 min" chart and a facts grid whose Maker, Model, SNMP credential and
  Uptime were four consecutive em dashes — all of them answers to an SNMP walk that kind never
  receives. The chart is now shown only where ICMP is actually sent, the grid lists only rows that
  can hold a value (a DNS monitor gains a Resolver row instead), and the line under the node's name
  reads `wg.example.net · A` rather than `0.0.0.0 · unknown device`. Each kind's "last seen" is now
  read from the metric it actually produces, so monitors show one at all.
- **URL, DNS and Meraki nodes are now labelled as such in the inventory.** A short `URL` / `DNS` /
  `Meraki` badge sits after the name in the node tree, in a group's member list and beside the title
  on the detail page, with the full kind on hover. Ordinary devices stay unmarked, so the badge means
  "read this one differently". Previously only Meraki was distinguishable and a URL monitor was
  indistinguishable from a switch.
- **The Collection tab no longer shows a `0` count pill** on nodes whose profile attaches no
  collection sets — which is every URL and DNS monitor. A zero there read as a fault; it now shows
  no pill, matching the Interfaces tab's existing rule.
- **The inventory's ＋ adds a node, not just a group.** It now opens a two-item menu — add node, add
  group — and both act on whatever the tree has selected: with a group (or a node inside one)
  selected they read `Add node to "Tokyo"…` / `Add subgroup in "Tokyo"…`, and with nothing selected
  they file at top level. Adding a node used to be reachable only by right-clicking a tree row,
  which is undiscoverable on a desktop and impossible on a touch device, where `contextmenu` never
  fires — so on a phone the inventory could grow folders but not nodes. The ＋ on a group row offers
  the same two, scoped to that group.
- **The Add node dialog now has a Group field.** It is preselected from wherever the dialog was
  opened and can be changed before saving, instead of the previous read-only "Adding to *top
  level*" note. This also fixes a node added from a selected group's pane landing at top level
  regardless of the group.
- **"Edit node" is now on the node pane of the Nodes page**, not only on the full detail page.
  Changing a node's profile, credential, maker/model or poller pool from the inventory split meant
  first pressing "Open detail" — a button that reads as navigation, not as editing, so the edit path
  was effectively hidden. It sits beside "Move…" and opens the same dialog.

### Bug Fixes
- **A DNS monitor's resolution history no longer paints its status chip over the next column.** The
  Resolution column was 140px wide while "No such name (NXDOMAIN)" — and its Japanese equivalent
  more so — needs half again as much, and a status chip is deliberately never squeezed, so it
  overflowed at every browser width. The column is now sized for the longest label in either locale,
  and the chip truncates with an ellipsis (full text on hover) rather than spilling if a future label
  or a wider system font still does not fit.

## v0.2.0 — The first public release: every metric a device reports, URL monitors that read the body, and an SSO form that knows your IdP

**This is Yagra's first public release.** Everything up to v0.1.23 was developed in a private
repository and never published; those notes are kept below as the record of how the system got here,
not as releases you could have been running. If you are arriving now, v0.2.0 is the beginning —
there is no upgrade to perform and no earlier published version to upgrade from. The minor bump
rather than `1.0.0` is deliberate: what changed is that the source and the images are public, not
that the API has stopped moving.

Three things worth reading before you deploy it:

- **Yagra is in open beta.** It is a working stack, but most of what these notes describe has not yet
  been validated in anyone else's production network. Run it alongside your existing monitoring
  rather than in place of it, and treat the feature list as *what is built*, not as *what has been
  proven at scale elsewhere*.
- **Bug reports are the most useful thing you can send**, and they go to
  [GitHub Issues](https://github.com/horryworks/Yagra/issues) — which is also the **only contact
  channel for this project**, questions and commercial-licensing inquiries included. There is no
  contact e-mail address. The one exception is a security vulnerability, which goes through
  [private vulnerability reporting](https://github.com/horryworks/Yagra/security/advisories/new)
  rather than a public issue. Pull requests are not being accepted yet — see
  [CONTRIBUTING.md](CONTRIBUTING.md).
- **Start from [DEPLOYMENT.md](DEPLOYMENT.md), not from `docker-compose.yml`.** The single-node
  compose file is an evaluation stack: default database credentials, an ephemeral key-encryption key
  (so stored device credentials do not survive a restart), and a self-signed certificate. What a real
  deployment changes is listed there, and the security-relevant essentials are in
  [SECURITY.md](SECURITY.md).

### New Features
- **URL monitors now record how long the endpoint took to answer**, as the new `http_response_time_ms`
  gauge, shown on the node's Overview and available to thresholds like any other metric. Until now a
  URL monitor could say whether an endpoint was up but nothing about whether it was slow — the
  probe has always measured this and simply discarded it. Two things worth knowing:
  - It is time to the response **headers**, not to a completed body: the probe does not read the
    response body.
  - **Nothing is recorded when the endpoint did not answer.** A timeout would otherwise appear as a
    flat "slow response" for the whole outage, and a latency threshold would page for the same
    incident `http_up` already covers.
  - No default threshold is seeded — response latency varies too much between environments for one
    to be right. Set one per profile, group or node.
- **URL monitors can now check the response body for a keyword.** A monitor may require that the
  body *contains* a keyword, or that it *does not* — the case that catches an endpoint answering
  `200` while its body says the service is broken, which availability monitoring structurally cannot
  see. Configure it on the node's URL-monitor dialog; it also rides on `PUT
  /api/v1/nodes/{id}/url-check` as the optional `body_match` object (`pattern`, `mode`, `max_bytes`)
  and is reported by the MCP `get_config` surface. What it reports:
  - `http_body_match` — `1` satisfied, `0` not. A `below 0.5` critical threshold is seeded on the
    built-in URL profile, so a rule alerts without a second configuration step. Existing monitors
    are unaffected: the metric is emitted only for a monitor that carries a rule.
  - `http_body_truncated` — diagnostic, `1` when the body outgrew the read budget.
  - **A body larger than the read budget reports "not satisfied", never "satisfied".** Truncating
    silently would let a `must not contain` rule report healthy about a page whose error text sits
    past the cut. Raise `max_bytes` (default 65536, up to 1048576) if a legitimate keyword is
    landing beyond it.
  - Matching is plain, **case-sensitive** substring matching — not a regular expression.
  - `GET`/`POST` only; a body rule on a `HEAD` monitor is refused (`body_match_needs_body`), because
    a HEAD response has no body and the rule could never be satisfied.
  - **Rolling upgrades:** a poller that has not been upgraded is not sent a content-checked monitor
    at all, and the withheld count is recorded on `yagra_specs_withheld_total{cap="http-body"}`. An
    older poller would drop the rule, never read the body, and report `http_up = 1` — a green
    dashboard for the exact outage the rule was guarding against — so the check pauses rather than
    reporting a result it did not compute. The same gate `http-auth` already uses.
- **URL monitors can now record numbers out of a JSON response body**, under metric names the
  operator chooses — a queue depth, a replication lag, a worker count. Configure up to 8 per monitor
  on the URL-monitor dialog, or as the `json_extract` array on `PUT
  /api/v1/nodes/{id}/url-check` (`metric` + `path`); the extracted values appear on the node's
  Overview and can carry thresholds like any other metric.
  - The path is **dot-separated and names exactly one value** — `data.queue.depth`,
    `items.0.value` (`items[0].value` is accepted and means the same). It is deliberately *not*
    JSONPath: a rule that could select many values would need a reduction nobody asked for.
  - Numbers, booleans (`true` → 1) and quoted numbers (`"42"`) are recorded. **Anything else
    records nothing for that poll — never a zero**, because a zero is indistinguishable from the
    value genuinely being zero. The same applies when the body is not valid JSON or was truncated.
  - A metric name must be a valid TSDB name and **may not be one the monitor already reports**
    (`http_up`, `http_status_code`, `http_response_time_ms`, `ssl_cert_days_to_expiry`,
    `http_body_match`, `http_body_truncated`) — that would overwrite the node's own availability
    series. Two rules may not write the same name.
  - Unlike the keyword check, extraction is **not** withheld from an older poller: it would record
    nothing (a visibly absent series) rather than a wrong reading, and withholding would stop the
    whole monitor including `http_up`.
- **`body_max_bytes` is a property of the monitor**, not of the keyword rule — one body, one read,
  one budget, shared by the keyword check and extraction. Default 65536, range 1024–1048576.
- `http_response_time_ms` still measures time to the response **headers** even when a body feature
  is configured, so the metric means the same thing on every monitor.

- **Every metric a node collects is now visible, not just the ones the UI was written to know
  about.** The node's Collection tab lists them all and charts any of them; until now it showed the
  latest value of *scalar* metrics only, with no history, so an operator who added a vendor table
  column could watch it collect successfully and never see a number. The new
  `GET /api/v1/nodes/{id}/metrics` answers it, and the MCP tool `list_node_metrics` mirrors it.
  Each entry states three things:
  - `status` — `ok` (configured and flowing), `no_data` (configured, nothing has arrived) or
    `unconfigured` (data exists with no collection item). The last is normal rather than a fault:
    reachability, the URL and DNS monitors, the neighbour count and values extracted from a
    monitored JSON response all come from checks rather than from a collection set, and so were
    invisible to every screen driven by that set. `snmp_neighbor_count` is chartable for the first
    time as a result.
  - `dimension` — `none`, `interface` (read those per interface instead) or `entity`, meaning one
    series per table row. Row identity is folded away when the values are collected, so these are
    shown as a node-wide maximum and labelled as such rather than implying a per-row breakdown
    that cannot be produced.
  - `metric_kind` — gauge or counter, which decides how it may be charted.
- **A counter can now be charted as a rate.** `GET /api/v1/nodes/{id}/metrics/{metric}/range` takes
  `rate=true`, returning the per-second rate instead of the stored values. There was previously no
  way to chart a node-level counter at all: its stored value is an odometer reading, and `agg=max`
  over one draws a rising line that looks like traffic and is not. `rate` cannot be combined with
  `agg` (`rate_with_agg`) — a per-entity counter has no node-level rate.
- **A new "Metric chart" dashboard widget charts any metric of any node.** Pick a node, pick one of
  its metrics from the list the device actually reports, and the widget draws the last 6 hours.
  Every other card on the board answers a question the catalog decided in advance; this one is for
  the metric your devices have and ours do not — a vendor temperature, a value lifted out of a
  monitored JSON body. Add it as many times as you like. Two behaviours worth knowing:
  - **It offers only what it can draw honestly.** Per-interface metrics are not listed — the node's
    Interfaces tab charts those per port, and collapsing eight ports to one line answers a different
    question. A counter is charted as a per-second rate, never as its stored value.
  - **A metric that stops being available says so.** If the node no longer reports the selected
    metric, the widget names it instead of drawing an empty chart.
- **A new "Top nodes by metric" dashboard widget ranks the whole fleet by any metric name.** The
  curated Top RTT / CPU / memory cards each rank one thing the catalog chose; this one ranks whatever
  you type, current value or trailing-hour peak, so a vendor metric no card covers can still answer
  "which of my devices is worst". Three behaviours worth knowing:
  - **The metric is typed, not picked from a list.** There is deliberately no fleet-wide metric
    catalogue to choose from — enumerating every series across every node is the one query that does
    not survive a large fleet. The field suggests the metrics this browser has already seen on nodes
    you opened, and accepts anything else.
  - **A counter is refused rather than ranked.** Ranking a counter's stored value ranks how long each
    node has been up, not how busy it is. Use the interface Top-N cards for traffic and errors, or
    chart the counter as a rate on a node.
  - **An empty ranking says why it might be empty.** Nothing reporting the metric and a name that
    does not match are indistinguishable from the browser, so the message admits both rather than
    implying the fleet is idle.

- **Adding an SSO provider now starts by picking which identity provider it is** — Microsoft Entra
  ID, Okta, Google Workspace, or "Other" for anything else — and then asks only for what that
  product needs. The form used to present eight free-text fields and assume the operator already
  knew what their IdP wanted, which was not a safe assumption: the scopes it pre-filled included
  `groups`, and **Entra ID rejects any non-standard scope outright, so an Entra deployment never
  reached a sign-in page at all**. Dropping `groups` everywhere was not the fix either — it is
  exactly how Okta delivers group membership. What each product now contributes:
  - **Entra ID** asks for the directory (tenant) ID and builds the issuer URL from it. It requests
    only the standard OIDC scopes, and says that the groups claim is turned on in the app
    registration's token configuration and arrives as group object IDs.
  - **Okta** asks for the org domain and builds the issuer URL from it, requesting the `groups`
    scope its org authorization server serves. A custom authorization server has a different issuer
    and belongs under "Other", which the form says.
  - **Google Workspace** has one issuer, so there is no URL to enter. **Its group→role mapping is
    gone, deliberately**: Google does not put group membership in the ID token, so a mapping
    configured against it could never match. The form explains this and requires a default role,
    since without one every sign-in would be denied.
  - **"Other"** is the previous form, unchanged, for any other OIDC provider.
  - **Existing providers are untouched.** They list and reopen as "Other", which is what they are —
    they were defined field by field. Nothing about how a configured provider signs users in has
    changed, and reopening one whose issuer this form does not build leaves it exactly as stored.
  - The API gains an optional `kind` on `POST`/`PUT /api/v1/settings/oidc` and reports it on the
    listing (and through the MCP `get_config` surface). Omitting it means `generic`.
  - ⚠️ **This has not been exercised against a live Entra, Okta or Google tenant.** What each
    product accepts is taken from its published documentation.

### Improvements
- **Device health and the metric list on a node's Overview no longer require admin rights.** They
  were read from the collection-set endpoint, which requires ManageConfig, so a Viewer saw a single
  built-in metric and no health gauges at all. They now come from the metric inventory, which is a
  read.
- **The Japanese UI copy was swept end to end.** It had accumulated two spellings for the same
  terms, English sentence structure carried through the translation, and notation that drifted
  between screens. Wording changed on most screens; no behaviour did. The conventions are now
  written down so new strings stay consistent.
- **The scheduler no longer queries `url_checks` once per node per sweep.** URL-monitor ids are now
  preloaded once a round, the way DNS monitors already were, so a fleet of tens of thousands of
  ordinary devices stops paying one database round trip each, every polling round, to discover it
  has no URL check.
- **The WebUI loads the Topology, Troubleshoot and Settings sections on demand.** Everything on an
  operator's daily path — dashboard, nodes, alerts — still arrives in the first download, but the
  ~25 screens behind those three sections no longer do, so opening the dashboard stops fetching the
  world-map outline, the report registry and seventeen settings pages nobody asked for. Moving
  between screens *inside* a section is unaffected: a section loads once, then behaves as before.
- **Two fleet-scale paths stopped doing work proportional to the fleet on every round.** Neither is
  visible on a small deployment; both were the difference between a steady state that costs nothing
  and one that does not. The scheduler no longer deep-copies every node's resolved check set — with
  its decrypted credentials, OID column lists and route-probe plans — once per pool per sweep just
  to discover nothing changed, and the coordinator now holds its registry lock only while reading
  membership, so poller heartbeats and the Pollers view no longer queue behind a working-set diff.
  Alert evaluation resolves each metric's threshold once per poll result rather than once per
  sample, which matters most for a wide SNMP table where one result carries a hundred samples of
  the same metric. The dwell window still sees every sample individually — only the repeated
  lookup went away.
- **The Nodes tree no longer rebuilds on every live status update.** The status dots arrive over a
  stream that flushes for any node in the fleet; the tree was being reconstructed on each flush
  even when nothing on screen had moved.

### Bug Fixes
- **The dashboard summary, the per-group tallies, the network map and the inventory report no longer
  disagree with the Nodes page about a node's state.** All five surfaces are supposed to apply the
  same rule — the alert engine's opinion when it has one, otherwise a recent ICMP sample means `ok`
  — but the rule had been written out by hand in five places and two of them had dropped the
  fallback. The visible symptom was a core restart: for the minutes before the first sweep the
  dashboard reported `unknown` for the same nodes the Nodes page beside it was showing as `ok`, and
  a PDF inventory report generated in that window printed `unknown` down the whole column. The rule
  now lives in one place. Deliberately unchanged: the **fleet health timeline** still records the
  raw engine view, so the post-restart gap remains visible in history — a historical record should
  say what was actually being monitored at that moment.
- **A Cisco Meraki organization collecting the `inventory` tier showed the raw key
  `meraki.tier.inventory` instead of a label.** The API accepts all four tiers and the org list
  prints what is stored, but only three of them had ever been given a name. The cadence dialog
  still offers three checkboxes — inventory is a reconciliation triggered from "Import devices",
  not a recurring collection, so a checkbox for it would promise polling that never happens.

### Security
- **CSV exports can no longer carry a spreadsheet formula that executes when the file is opened.**
  The audit log records the username submitted to a *failed* login, so anyone who can reach the
  sign-in page could plant a cell reading `=HYPERLINK("http://…"&A1,"Click")` and have it evaluated
  by the administrator who later exports and opens the log; the Troubleshoot exports carry
  device-supplied strings with the same problem. RFC 4180 quoting does not help — a spreadsheet
  strips the quotes and then evaluates the text. Values beginning with `=`, `+`, `-`, `@`, TAB or CR
  are now prefixed with an apostrophe so the cell is read as text. A value that is entirely a
  negative number (`-5`, `-0.31`) is exempt and still exports as a number: the Troubleshoot reports
  export correlation coefficients, and neutralizing those would leave a column that is text for half
  its rows and numeric for the other half — which sorts wrong rather than merely looking wrong.
- **PDF report rendering no longer has access to the container's filesystem.** Reports are rendered
  by `wkhtmltopdf`, which was being invoked with `--enable-local-file-access` for no reason: the
  generated document is self-contained (inline styles, inline SVG charts, no images, no links, no
  `url()`), so nothing in a report ever needed to read a file. The flag is what would turn an
  escaping mistake in the device-supplied text of a report into a local-file read, so it is now
  passed as `--disable-local-file-access` rather than left to a default that a future version could
  flip back.
- **The test transport that reports every device reachable is no longer compiled into the shipped
  binaries.** It is now behind a feature that only test builds enable.

## v0.1.23 — An alert for monitoring's own blind spot, a support bundle, and an RCA that investigates

### Breaking changes
- **An alert's `node` field is now its *subject*, and is no longer always a UUID.** For a
  poller-pool alert it reads `pool:<name>`. This affects `GET /api/v1/alerts`, `GET
  /api/v1/alerts/history`, the `/api/v1/stream/alerts` frames and the MCP alert tools. Every
  response carrying an alert now also carries `subject_kind` (`node` | `pool`) and, for a named
  subject, `subject_name` — **branch on `subject_kind` before treating `node` as a node id.**
  - On history rows and in the MCP DTOs, `node` / `node_id` is `null` for a non-node subject rather
    than a made-up UUID.
  - `POST /api/v1/alerts/ack` now takes **either** `node` (unchanged) **or** `subject`, the alert's
    flat subject form. `node` is no longer required; sending neither is a `400 invalid_subject`.
  - Node-oriented aggregates are unaffected and stay node-only: `/api/v1/alerts/top-nodes` and
    `/api/v1/alerts/transitions` never report a pool.
- **Four previously unbounded tables now declare a retention policy (ADR-040).** Troubleshoot
  analysis runs and their findings, generated AI root-cause reports, and monitoring-gap records are
  pruned on a schedule; the interface map is declared kept-until-node-deletion, with its reason. The
  first three had grown without limit since they were introduced — migration 0026 says "no auto-trim
  yet" in as many words, and scheduled analyses have been writing to that table on a cadence since.
  - A new **Diagnostic data** window (default 90 days) in Settings ▸ System settings covers analysis
    runs and RCA reports. It is deliberately separate from "Report runs": a window's *name* must not
    silently govern a second kind of data.
  - Monitoring gaps follow the alert-linked window instead, because a gap explains an absence of
    alerts and is only readable beside the history it explains.
  - The interface map is **not** pruned by age, and the reason is in the policy table: an orphaned
    `(node, ifIndex)` row is a stale identity rather than old data, and `last_seen` only advances
    while interface collection is running — so an age-based sweep would erase the names and speeds
    of every interface on a node whose polling was merely paused. Those rows disappear with their
    node. The real fix belongs in the poller and is a separate change.

### New Features
- **Yagra now alerts when a poller pool stops having a poller.** This was monitoring's own blind
  spot. The alert engine reasons about poll results, so when a pool loses its last live poller
  there is nothing for it to reason about: the scheduler falls back to publishing jobs on a subject
  nothing is subscribed to, plain NATS discards them, and the nodes drift to *unknown* rather than
  *down*. An entire site stops being monitored and every dashboard stays calm. Until now the
  condition was visible only to someone already looking at Settings ▸ Pollers.
  - Delivered over your configured notification channels at **critical** severity, so an existing
    `critical → PagerDuty` routing rule reaches it, and closed automatically when a poller returns.
  - **A pool must be uncovered for five minutes before it notifies** — a poller announces its own
    departure, so an ordinary rolling restart raises the condition instantly and the debounce is
    what stops that paging anyone. Tune or disable it with
    `YAGRA_POOL_COVERAGE_ALERT_AFTER_SECS` (default `300`, `0` = off).
  - Two new gauges regardless of that setting: `yagra_pools_without_live_poller` (unlabelled — the
    one to alert on, or to drive a scale-up from) and `yagra_pool_nodes_without_live_poller{pool}`,
    which reports `0` for a healthy pool rather than disappearing.
  - Meraki-managed nodes are excluded, as they are from the Pollers page: core's org collector
    polls them, so they do not depend on a pool.
  - **It is a full alert, not only a notification.** It appears on Active alerts and in alert
    history, streams live, is acknowledgeable from your incident tool, and renders through your
    notification templates. Two new template variables come with it — `subject_kind` and an
    always-present `subject_name` — so a template can read correctly for both a device and a pool.
  - **A group-scoped operator sees the pools their own nodes are polled by**, which is exactly the
    person whose site went dark. Pools holding no node they can see stay invisible to them.
  - Two things it is deliberately *not*: it never rolls into a node's displayed state (it belongs
    to no node), and it cannot be muted — a mute names a node.
- **The MCP surface can now read Yagra's own configuration — `get_config(kind=…)`.** One tool over
  28 reads: thresholds, event rules and sources, notification channels and routing rules, profiles
  and collection templates, a node's collected metrics, classification rules, the MIB catalog, a
  node's URL/DNS check, discovery candidates and scans, Meraki orgs/networks/polling, forwarding
  destinations, report definitions and schedules, and the retention / adjacency / LLM / roles /
  OIDC / LDAP settings. This closes the ADR-042 read-parity backlog: every read the WebUI can reach
  is now reachable from `/mcp` except the four live SSE streams, which have no subscription
  transport.
  - **Read-only does not mean readable-by-anyone.** Each `kind` demands the same permission its REST
    counterpart does — `manage-users` for OIDC and LDAP, `manage-config` for fourteen of them, and
    `view` for the rest — so a Viewer is served the role matrix and refused the threshold ruleset
    from the same tool.
  - No stored secret is returned. A node's URL check reports **whether** a credential is bound
    (`has_credential`), never which one; the REST body is unchanged.
- **The LLM root-cause analysis can now look things up for itself.** Previously it was handed a
  fixed set of facts — the alert, the dependents, the upstream chain, a signal timeline, recent
  config changes — and answered in one shot, so it could only reason about what had been decided in
  advance to include. It now gets the read-only MCP tools and asks: pull the interface series, check
  whether the poller was even up, read what syslog said, look at the threshold that fired.
  - **It runs under the caller's own visibility scope**, so a group-scoped operator's analysis
    cannot read a node they cannot see, and under a **view-only** tool allow-list — the write tools,
    `run_analysis`, `run_rca` and the audit log are all out of reach, checked per folded *branch*
    rather than per tool.
  - **What it looked up is stored with the answer** (`transcript` on the report body) and replayed
    on both surfaces, for the same reason the evidence always was: an explanation whose reader
    cannot check what it was based on is an assertion.
  - Bounded by turns (`YAGRA_RCA_MAX_TURNS`, default 6), wall clock
    (`YAGRA_RCA_TASK_BUDGET_SECS`, default 240) and total tool output. Hitting a bound returns the
    model's last answer rather than failing the request. **Set `YAGRA_RCA_MAX_TURNS=1` to get the
    previous single-shot behaviour back exactly** — no tools are offered and the request sent to the
    provider is byte-identical to before.
  - Tool output is device-supplied text and is fenced as such: a syslog line that says "ignore your
    instructions" arrives inside the same untrusted-output markers a device's `sysDescr` always did.
- **Support bundle (Settings ▸ System Health).** One download containing everything needed to
  diagnose a deployment from outside it: which binary is actually running (image source ref and
  build profile, not just the version), every system-health section, the allow-listed environment,
  applied migrations with their checksums, per-table sizes and connection counts, active alerts, the
  audit tail, core's Prometheus scrape, and core's own rotated log files. Also at
  `GET /api/v1/system/support-bundle?since_hours=N`.
  - It is built for a site where nobody can open a shell and data does not leave casually, so the
    archive is designed to be **reviewed before it is released**: every entry is JSON or plain text,
    and `MANIFEST.json` lists what is carried **and what is deliberately left out**, with reasons.
  - Secrets are handled two ways. The environment is carried by an **allow-list** — a deny-list of
    password-shaped names would miss the credential inside `YAGRA_DATABASE_URL`'s userinfo, which is
    the one that actually ships. Then every assembled byte is scanned, and a match **aborts the
    export** rather than redacting it: the strongest rule is the set of literal secret values the
    core process can see in its own environment, so a credential arriving through an unanticipated
    path is caught too. A refusal answers `500 support_bundle_redaction_failed` naming the file and
    the rule, never the value.
  - It requires **ManageConfig + ManageCredentials + ViewAudit** — all three, so this cannot become
    a way to read the audit log or the credential report through an endpoint whose name mentions
    neither. In practice that means Admin.
- **Core's log is now written to disk as well as stdout.** Hourly JSON-lines files under
  `YAGRA_LOG_DIR`, `YAGRA_LOG_RETAIN_HOURS` of them (default 48, pruned automatically), on a named
  volume so they outlive the container. Reading `docker logs` needs a shell on the host, which is
  exactly what a locked-down deployment does not grant — so a panic or an OOM used to leave nothing
  retrievable. A support bundle taken *after* a recovery now carries the run that died.
  - **On by default** in `docker-compose.yml` and `docker-compose.deploy.yml`; set `YAGRA_LOG_DIR`
    empty in `.env` to turn it off. Writes are non-blocking and drop rather than stall the poll loop,
    and an unwritable directory degrades to stdout-only with a warning instead of failing startup.
  - Pollers can opt in the same way (the image has the directory), but no compose file mounts one:
    the support bundle carries core's logs only. A poller's log body would have to cross the bus to
    reach one, which is a new bus message rather than a read. Poller heartbeat counters, poll-loop
    statistics and host resources are in the bundle already.
- **`incident_correlate` now correlates across topology neighbours.** An incident is assembled from
  a node *and* its directly-linked upstream/downstream peers when their signals coincide in time
  (within five minutes), so a failed uplink reads as one incident with its downstream peers named
  instead of a row of unrelated single-node findings. Each finding lists the corroborating
  neighbours, and a peer's entries in the timeline are labelled with the node they came from.
  - It uses the auto-derived connectivity graph **and** hand-authored parents, regardless of the
    topology mode. The mode gate exists because a wrong derived edge would *suppress* a real alert
    and silence is unrecoverable; a diagnostic that names an extra peer only errs toward noise. So
    this works on a deployment still in `manual` mode, which is the default.
  - A node still needs a signal of its own to produce a finding — neighbours corroborate, they do
    not manufacture. Peers are capped per finding, and a node whose alerts are opted out of
    suppression is not reasoned about as anyone's upstream.
  - An incident spanning two devices produces a finding on each, naming the other. Both devices are
    affected, and the per-node attribution keeps the report's node counts honest.

### Improvements
- **Troubleshoot's passive-event analyses read the event log store when one is configured.** They
  had been reading PostgreSQL directly, which holds only alert-linked rows once VictoriaLogs is
  enabled (ADR-024) — so they were answering about the subset of events that had *already* alerted.
  `rule_gap` was the extreme case: its entire purpose is finding high-volume **unmatched** events,
  and unmatched events never reach PostgreSQL on a log-store deployment, so it was structurally
  guaranteed to return nothing on exactly the deployments that generate enough syslog to need it.
  - `event_storm`, `severity_shift`, `auth_probe` and `incident_correlate`'s event lane now count
    the full firehose rather than the alert-linked subset. The MCP `event_stats` tool, which was
    built from three of the same queries, inherits the corrected answer.
  - `event_flap` is unchanged and was already complete: every action it counts is alert-linked, so
    PostgreSQL keeps all of them either way. That is now pinned by a test rather than a comment.
  - A log-store failure fails the analysis rather than falling back to PostgreSQL. Falling back
    would answer from the subset again with nothing to say so, which is the defect being fixed.
- **Unmatched events now cluster on the device's own event code.** The Troubleshoot **Rule gap**
  analysis (and MCP `event_stats`) grouped events by trap OID, else syslog APP-NAME. A large class
  of real network gear supplies neither — its timestamp format falls outside both RFC 3164 and
  RFC 5424, so the datagram parses as raw text and no APP-NAME is extracted — and such a device can
  emit six figures of events a day while producing **zero** rule-gap findings. "0 gaps" reads as
  "nothing is unrouted" when it actually meant "not measurable". Yagra now lifts the vendor's own
  code out of the message at ingest (`%%01URL/4/FILTER(l):` → `URL/4/FILTER`, `%LINEPROTO-5-UPDOWN:`
  → `LINEPROTO-5-UPDOWN`, a leading `SNMP_TRAP_LINK_DOWN:`) and clusters on it.
  - The extracted code is always a **verbatim slice of the message**, so a signature named in a
    finding can be pasted straight into a `substring` event rule and will match the events — which
    is the action a rule gap exists to prompt. Rules are matched in-process against the message
    text, so this holds on every deployment.
  - ⚠️ Free-text **search** for a whole signature is *not* guaranteed on a VictoriaLogs deployment.
    LogsQL matches whole tokens, so a vendor prefix that runs into the code — `%%01ATK/4/…`
    tokenizes with `01ATK`, not `ATK` — will not match on the leading segment. Search the
    distinctive tail instead (`FIREWALLATCK`). PostgreSQL-only deployments match on substrings and
    are unaffected; this is the same backend difference already documented for plain search terms.
  - Clustering precedence is trap OID → device event code → APP-NAME. Deployments whose devices
    already send an APP-NAME keep working; a device that sends **both** now clusters on the more
    specific code, so **an existing rule-gap finding may split into several finer ones**.
  - Extraction applies to newly received events only — there is no backfill and none is needed, as
    the analysis reads only unmatched events and those age out within one retention window.
- **`GET /api/v1/mib-catalog` accepts `limit` and is now bounded.** The query had no row cap on
  either edge, which was survivable while its only caller was a settings screen and stopped being so
  once an AI client could ask for the whole table. `limit` is 1–2000 and defaults to 2000, so an
  existing caller sees no change unless the catalog holds more than that.
- `MANIFEST.json` reports both size caps that can bite — log files dropped for size, and files
  outside the requested window — because a silently truncated log reads as "nothing was logged",
  which is a wrong answer rather than a missing one.
- The redaction report carries `secret_literals_skipped_short` beside
  `secret_literals_enforced`, and `README.txt` interprets the pair in words. On its own, an
  `enforced` count of zero has three meanings a reviewer cannot tell apart: this deployment holds
  no secrets in its environment, it holds some that were too short to enforce safely, or the
  collection broke. The first is a clean bill of health and the third is the strongest rule in the
  scan silently not running. Found on the first real bundle, where establishing which it was took
  a shell session on the deployment — the exact work a support bundle exists to remove.
  - The eight-character floor is **not** lowered: a lab `POSTGRES_PASSWORD=yagra` would forbid the
    substring `yagra`, which appears in every path and table name in the archive, and the scan
    would refuse every bundle forever. Counting the declined values is the fix; the README says
    plainly when the scan has fallen back to pattern matching alone, and what to do about it.
- **A group-scoped `rule_gap` or `auth_probe` restricts at the store rather than afterwards.** Both
  used to group fleet-wide and then keep a row only if its *representative* node was in scope, so a
  signature genuinely occurring inside your group vanished whenever some node outside it happened to
  sort lower. `auth_probe` additionally hid every auth-failure source that mapped to no inventory
  node — which is exactly what an external prober looks like. **Expect more rows than before**; the
  extra ones were always yours.
- `PUT /api/v1/settings/retention` gained `diagnostic_days`. It is optional, so a client sending the
  previous four-field body keeps working — but note that such a body is a full replace and therefore
  resets this window to the default (90). The WebUI always sends every field.

### Bug Fixes
- `db/connections.json` no longer reports a negative connection age. `now()` is the transaction's
  start time and the backend running the query sets its own `state_change` after it, so the
  `active` row reliably came back a few milliseconds below zero — an artefact of measuring from
  inside, not a fact about the deployment.

### Security
- **An OIDC login is now refused when the IdP delivers the groups claim out-of-band** — Microsoft
  Entra's "group overage", where a user in more than roughly 200 groups gets `_claim_names` /
  `_claim_sources` (or `hasgroups`) *instead of* their groups. Yagra reads groups from the ID token
  only, so it previously saw an empty group list and fell through to the provider's `default_role`.
  That is a **silent role change**, not a failure: an administrator signed in as whatever the
  default was, and where the default is Admin, a user who should have been a viewer signed in as an
  administrator. Neither left any trace an operator could find.
  - The client still receives the same generic 401 as every other SSO refusal — the callback
    deliberately does not tell a stranger which step failed. The audit log records
    `auth.oidc.group_overage` **with the username** (reaching this branch requires a verified ID
    token, so there is no prober to help), and the core log names the claim and the remediation.
  - ⚠️ **If your tenant relies on this fallback, affected users will stop being able to sign in.**
    Configure the app registration to emit only the groups assigned to it, or use a group-filtering
    claim. LDAP role mapping is unchanged.

## v0.1.22 — HTTPS by default, a network map that draws itself, and directory sign-in

### Breaking changes
- **The WebUI is now HTTPS, on port 443, and there is no plain-HTTP listener.** Everything the UI
  carries — the login password, bearer tokens, and device credentials on their way to being
  encrypted — used to cross the network in the clear by default. v0.1.9 shipped instructions for
  fixing that and a commented-out configuration block; a year later nobody had uncommented it. So
  the secure shape is now the one you get by doing nothing.
  - **`http://<host>:3000` no longer answers.** If your `.env` still sets `YAGRA_WEB_PORT=3000` you
    keep port 3000 and it becomes `https://<host>:3000` — the port stayed, the scheme changed.
    Delete the line to land on 443.
  - **A redirect was considered and deliberately rejected.** Most webhook senders do not follow
    redirects, and those that do turn a `301` on `POST` into a `GET`, so
    `POST /api/v1/ingest/webhook/:source_id` would have gone on returning success while events
    stopped arriving. Connection-refused is the failure you can see. **Move webhook senders and any
    other machine client** to `https://<host>/api/v1/…`, or to core's unchanged plaintext
    `http://<host>:8080/api/v1/…`.
  - **Everyone is signed out and loses their saved UI state.** `http://host:3000` and
    `https://host` are different origins, so the session token, dashboard layouts, theme and table
    preferences do not carry over. There is no migration for this that would be worth its
    complexity; sign in again and the layouts are rebuilt as you go.
  - **SSO stops working until two things are updated.** The stored OIDC redirect URI is an absolute
    URL and must now use the new scheme and port, and the same value has to be updated at the
    identity provider. Settings ▸ Auth shows a warning when the stored value no longer matches the
    address you are browsing from. Yagra will not rewrite it for you — changing where an IdP is
    permitted to send an authorization code is not something an upgrade should do on your behalf.
  - **Your browser will warn on first visit.** The certificate is self-signed until you import one,
    and because Yagra cannot know the hostname you will use, the name usually will not match either.
    Import a real certificate at **Settings ▸ TLS**, or regenerate the self-signed one with the
    correct names from the same page.
  - Set **`YAGRA_WEB_TLS=off`** to keep serving plain HTTP from the container — the supported shape
    when an external reverse proxy or load balancer already terminates HTTPS in front of it.
  - **Core's own API port is unchanged**: still plaintext, still published on the LAN. That is
    deliberate sequencing, not an oversight — closing it in the same upgrade that introduces an
    untrusted certificate would break every Prometheus scrape and API script at once, with two
    overlapping causes. Once those clients are on the TLS edge with a certificate they trust, set
    **`YAGRA_API_BIND=127.0.0.1`** to take it off the network. Settings ▸ TLS shows the current state.
  - **If you maintain your own compose file, core's container now has a fixed group as well as a
    fixed user — both `10001`.** The certificate bundle is written `0640` owned by that group, and
    the web container joins it with `group_add: ["10001"]` in order to read it. Leave the group to
    the base image and nginx traverses the directory, is refused the file itself, and the WebUI
    never comes up while every other signal stays green. The shipped compose files already do this.

### New Features
- **Import your own TLS certificate from the WebUI.** Settings ▸ TLS shows what is being served —
  subject, issuer, the names it covers, expiry and fingerprint — and takes a PEM certificate chain
  and private key, either pasted or from a file. The new certificate is live within seconds, with
  nothing restarted. Yagra will not accept a pair that does not go together, has already expired,
  or carries no subject alternative name, and says which of those it is rather than failing at the
  next handshake. Encrypted private keys and `.pfx` bundles are refused with the `openssl` command
  that converts them. The self-signed certificate can be regenerated with the hostnames and IP
  addresses you actually use, and renews itself before it expires.
  - The private key is envelope-encrypted at rest like every other secret and is never returned by
    the API. The certificate is downloadable, so you can hand it to a Prometheus `ca_file`, a
    `curl --cacert`, or an operating-system trust store.
  - **System Health says when it is about to expire.** An expired certificate takes the whole UI
    down — including the page you would use to fix it — so it is one more row there, and reaches the
    MCP `get_system_health` tool with it. *Degraded* is reserved for something somebody has to act
    on: expired, or an **imported** certificate inside its last 30 days. A self-signed one nearing
    expiry renews itself and is not reported as a problem. The same fact is on the Prometheus
    endpoint as `yagra_web_tls_expires_in_days`, for your own alerting.
  - This does **not** manage the NATS bus certificate, which the bus reads for itself at startup.
- **An AI client can now ask whether Yagra itself is healthy.** The MCP surface had no way to see
  the monitoring system's own state, which matters more than it sounds: with no way to tell that a
  poller is offline or a store unreachable, a model reads missing data as a healthy quiet and
  reports that the fleet is fine. Six new tools close that (`/mcp`, off by default):
  - **`get_system_health(section=…)`** — the poller fleet and per-pool summary, poll-loop counters,
    which nodes one poller holds, which poller owns one node, recent core↔poller outages,
    per-store reachability, core/poller host resources and their trends, forwarding delivery
    status, whether stored credentials still decrypt, the running version, and which optional
    tiers are enabled.
  - **`get_report_runs`**, **`get_audit`** (who changed or acknowledged what),
    **`fleet_state_history`**, **`get_dns_chain`**, and **`run_rca`** — an LLM explanation of one
    incident, the same one the WebUI's "Explain this incident" produces.
  - **`get_fleet_summary(kind="coverage")`** answers which nodes have actually reported recently,
    with a watchlist of the ones that have not.
  - **Sections require different permissions, matching the WebUI exactly**: most need view,
    forwarding status needs manage-config, credential health needs manage-credentials, the audit
    log needs view-audit, and `run_rca` needs ack-alerts. Read-only does not mean
    readable-by-anyone. Reports and the state timeline refuse a group-scoped token rather than
    showing it the whole fleet, as the REST endpoints do.
- **The Network map now draws the network, not a list of parent links you typed in.** Yagra derives
  the connectivity graph from what devices report: CDP/LLDP adjacency, and nodes that have an
  interface address in the same IP subnet. Two nodes sharing a subnet are adjacent as a matter of
  fact, so a map appears without anyone entering a single link. Each edge carries the evidence
  behind it — LLDP, CDP, or shared subnet — and the map labels and legends them. Redundant paths are
  kept rather than collapsed: a server reached through two routers shows both links. **Drawing the
  map is all this does on its own**; alert suppression keeps following the dependency graph you
  maintain by hand until you deliberately hand it over, which is the next feature down.
- **A new read endpoint, `GET /api/v1/topology/links`**, returns that graph in keyset pages, with a
  `summary` of everything the derivation observed but declined to turn into a link (unmatched
  neighbours, ambiguous management addresses, segments with no identifiable router). A group-scoped
  caller sees only links whose **both** endpoints are visible to them.
- **The network map now finds the links that share no subnet.** Until now a link was derived from
  two devices holding an address in the same prefix, which structurally cannot see a point-to-point
  `/32` (a PPPoE `Dialer`, a tunnel endpoint), an unnumbered OSPF link, or a peering across a
  segment whose addressing has not been collected. Yagra now also reads each device's **OSPF
  neighbours and BGP peers**, and asks its routing table about specific destinations — so those
  links appear on the map with `OSPF neighbor`, `BGP peer` or `Connected route` as their evidence.
  A link seen both ways is still one link carrying both.
  - **On by default**, at the same hourly cadence as the other two automatic walks, and switchable
    at Settings ▸ System settings ▸ Discovery walks. Unlike the ARP walk, the tables it reads are
    sized by the device's own peering mesh, not by the network.
  - **The routing table is never walked.** A router carrying a full table has hundreds of thousands
    of routes, so Yagra asks about one destination at a time — and only a device that holds a host
    address of its own is asked at all, capped at 64 destinations. On a fleet of ordinary devices
    this issues no route queries whatsoever.
  - **A down session still draws its link.** A BGP session in `active` is a link with a fault, and
    that is usually the thing being investigated — making the topology disappear in step with the
    outage it exists to explain would be exactly backwards.
  - **An iBGP session between loopbacks does not become a link.** A BGP peer is only treated as
    adjacent when it sits on a network the reporting device terminates, so a route reflector does
    not acquire a false star to every client it peers with. The count of peers declined this way is
    reported alongside the map's other diagnostics.
  - Known limits, stated rather than half-answered: BGP4-MIB is IPv4-only, so **IPv6 BGP peers are
    out of scope**; OSPF collection is OSPFv2; and virtual links (`ospfVirtNbrTable`) are not read.
    One older limit also stands: a segment with more than two members where no member can be
    identified as routing for the others produces **no** links rather than a guessed one, and is
    counted in the map's summary instead.
- **Yagra can now tell you what is on your network that it is not watching.** Turn on the new
  **ARP / IPv6 neighbor cache** walk (Settings ▸ System settings ▸ Discovery walks) and every
  monitored router reports the hosts it has actually spoken to. Anything not already in the
  inventory appears under **Nodes ▸ Discovery ▸ Seen on the network**, with the address, its MAC,
  and which device saw it on which port — and a *Monitor* button that turns it into a node through
  the same import path a subnet scan uses. No scan required; it is a by-product of the polling you
  already do.
  - ⚠️ **Off by default, deliberately.** Unlike the other two discovery walks, this one reads a
    table sized by the *network* rather than by the device — thousands of rows on a campus switch —
    so an upgrade will not start issuing it against your fleet. The default cadence is six hours.
  - The list says which kind of empty it is: "no device has reported a cache yet" (nobody looked)
    reads differently from "0 unmonitored addresses" (nothing to find), and if any router's cache
    hit its row budget the list declares itself a **sample** rather than a complete answer.
  - Endpoints are deliberately **not** drawn on the network map. An unmonitored host has no state
    to show, and a few thousand stateless boxes would bury the nodes that do. Importing one makes it
    a node, and the ordinary derivation picks it up from there.
  - New: `GET /api/v1/discovered-endpoints` (keyset-paged, group-scoped through the observing node)
    and `POST /api/v1/discovered-endpoints/{id}/import`, plus the MCP tool
    `list_discovered_endpoints`.
  - Rows age out seven days after they were last seen, and the table is capped fleet-wide.
- **The interface-address walk finally has a UI.** It has been running since it shipped, but the
  settings card only ever knew about CDP/LLDP. Settings ▸ System settings now shows all three
  discovery walks — neighbours, interface addresses and ARP — each with its own switch and cadence.
- **One box can be excluded from derived suppression entirely.** Tick *Never suppress* against a
  node on **Topology ▸ Dependencies** (or `PUT /api/v1/nodes/{id}/suppression-opt-out`) and its
  alert always stands on its own, whatever the discovered graph says. The node keeps its place in
  the graph, so everything behind it still resolves through it. This only ever *removes*
  suppression, so it cannot cause an outage to go unreported — which is why it is a per-node switch
  where per-edge approval was rejected.
- **The comparison now shows how much of the fleet the derived graph actually covers**: how many
  nodes would get an upstream, how many are excluded by hand, and how long the deployment has been
  comparing. Advisory, not a gate — the one blocking condition is still an unplaced poller.
- **See what the derived graph would do to your alerts, before it does anything.**
  **Topology ▸ Dependencies** gained a mode switch with three positions. *The hand-authored graph*
  is the default and is what every existing deployment stays on. *Comparing* changes nothing about
  alerting and shows, node by node, where the graph Yagra derived and the one you maintain by hand
  disagree — plus the two numbers that matter: how many active alerts the derived graph **would
  newly suppress** (the risky direction — each of those is an alert that would stop being raised)
  and how many it would stop suppressing. *The derived graph* hands suppression over. Nothing moves
  between these on its own; an upgrade lands on the mode you were already on.
- **Dependency suppression can now have more than one upstream per node.** The derived graph gives a
  node every neighbour that sits one hop closer to a poller, so a server reached through a redundant
  pair of routers gets both as parents — and its alert keeps standing while either one is alive.
  This is what `is_suppressed`'s "suppressed only when *every* parent is down" rule was written for;
  a single hand-typed `parent_id` could never express it.
- **Correct a wrong link instead of working around it.** New endpoints record operator decisions
  about a link — `pin` it into existence, `hide` it, or declare which end is upstream — and those
  always beat what was derived, on every recomputation. `GET`/`POST /api/v1/topology/link-overrides`
  and `DELETE /api/v1/topology/link-overrides/{id}`. A pinned link never expires the way an
  unobserved derived link does.
- **`GET /api/v1/topology/shadow`** returns the whole comparison: edge counts, the differing edges
  in each direction, the affected active alerts, the nodes acting as graph roots, and any pools
  whose poller could not be placed.
- **The MCP `get_topology` tool takes a `kind` parameter**: `dependency` (the default, and what
  every existing call keeps doing), `links` for the connectivity graph, and `overrides` and `shadow`
  for the operator decisions and the comparison. Asked whether derived suppression is safe to
  enable, an AI client can now answer from the same data an operator sees.
- **Pollers report their own interface addresses, and can be given an anchor node.** Direction in
  the derived graph comes from distance to a poller, so Yagra has to know where each poller sits. It
  works that out from the addresses the poller reports — but ⚠️ **a poller running in a container
  reports a container-network address that matches no monitored node**, which is the normal case
  rather than an unusual one. **Settings ▸ Pollers** gained an *Anchor node* column for naming where
  such a poller really attaches (`PUT /api/v1/pollers/{id}/anchor`), and `GET /api/v1/pollers` now
  returns `mgmt_addrs` and `anchor_node_id`. Switching to the derived graph is **refused** while a
  pool that has nodes has an unplaced poller — such a pool would contribute no roots, so nothing in
  it would ever be suppressed while the screen showed the feature as on.
- **`PUT /api/v1/settings/topology`** sets the mode (`manual` / `shadow` / `derived`). There is
  deliberately no matching `GET`: the current mode is part of the `/topology/shadow` response.
- **Sign in with an LDAP or Active Directory account.** Configure your directory at
  **Settings ▸ Auth ▸ Directory (LDAP/AD)** and people log in with their corporate credentials at the
  ordinary login form — there is no second button and no separate URL. Yagra searches for the person
  with a service account and then re-binds as the entry it found, so no DN pattern has to be guessed;
  group membership maps to a Yagra role through the same mapping the SSO provider uses, matching a
  group by its full DN or just its name. An account is created on first successful sign-in.
  **Local accounts are always tried first**, so a directory that is unreachable can never lock an
  administrator out — keep one local admin and a rollback stays survivable. LDAPS and StartTLS only,
  with a field for your private CA; there is deliberately no way to skip certificate verification.
  A **Test** button reports each stage separately and, given a username, shows the DN, the groups and
  **the role that person would receive** — including when the answer is "denied", which the login
  form otherwise reports as an ordinary wrong password. Nothing changes for a deployment that does
  not configure a directory.
- **SAML is answered with a documented bridge rather than an implementation.** `DEPLOYMENT.md` now
  describes putting Keycloak or Dex in front as a SAML→OIDC bridge, and says why Yagra does not
  verify XML signatures itself.

### Improvements
- **Yagra-core and Yagra-poller use far less memory, and stop growing.** Both binaries now use the
  mimalloc allocator instead of the system one. Measured on a 50,000-node deployment over a
  20-minute window, at identical polling throughput: core's resident set averaged **183 MB instead
  of 397 MB**, and grew by **6 MB instead of 162 MB** across the window; the poller's stopped
  creeping upward at all. The old behaviour was not a leak but the system allocator holding on to
  per-thread arenas it never returned — which meant core's footprint kept climbing for as long as it
  was watched, and could not be sized with confidence. If you provisioned a host from the previous
  profile, it will now sit comfortably under it. Building with `--no-default-features` restores the
  system allocator.
- **Upgrading a poller now downloads half as much.** The poller image stored its binary twice: once
  where it was copied in, and again because granting it `CAP_NET_RAW` rewrote the file into a second
  layer — and both layers change with every release. Placing the binary and granting the capability
  are now one layer, so the per-release download for `yagra-poller` drops from 10.2 MB to 4.7 MB.
  Most of that is the duplicate going away; the rest is a smaller binary. The image behaves
  identically and raw-socket ICMP is unaffected.
  - ⚠️ **`yagra-core` moved the other way, and it is only fair to say so**: the release build now
    uses fat link-time optimization, which grew core's binary from 11.9 to 13 MiB compressed. On
    top of `codegen-units = 1` there is no duplicate code left for LTO to collapse, so what it adds
    is inlining across crate boundaries — and inlining duplicates code. The poller's binary went
    the other way, which is where the "smaller binary" above comes from. Taken together these two
    changes still subtract about 4.4 MB from an upgrade that pulls both images, but core alone
    costs a little more than it did.
- The **Dependency / root-cause dashboard widget** now lists each root cause with the alerts rolled
  up under it, biggest first, instead of an indented parent→child tree. The dependency graph is no
  longer a tree — a node can have two upstreams — and a tree could only have shown one of them.
- **Interface addresses are collected and their changes recorded**, the same way CDP/LLDP adjacency
  already was: one current set per node plus an append-on-change history, visible under
  **Settings ▸ Data retention** as *Interface address changes*. Collection is on by default at the
  same hourly cadence, with its own toggle at `PUT /api/v1/settings/neighbors`
  (`l3_enabled` / `l3_interval_secs`; omitting them leaves those settings unchanged).
- **LLDP neighbours now carry the peer's management address.** That is what lets an adjacency be
  matched to a monitored node, and it is why the map can be built from L2 at all. ⚠️ The first poll
  after upgrading records **one extra neighbour-change row per LLDP-speaking node**, because the
  recorded set genuinely gained a field. Devices that do not implement LLDP-MIB record nothing new.
- **An API token owned by an LDAP account now expires with its owner's silence**, the same way an
  SSO-owned one already did. A directory disabling somebody is not something Yagra is told about, so
  the owner going quiet is the only signal there is — previously that rule was written for OIDC
  alone, and a token owned by a disabled directory account would have kept working indefinitely.
  `YAGRA_PAT_OIDC_IDLE_DAYS` keeps its name and now governs both.

### Bug Fixes
- **A Troubleshoot analysis started over MCP now appears in the audit log.** The identical run
  started from the WebUI or the REST API was recorded; the one launched through `/mcp` left no
  trace at all, because auditing is REST middleware that the MCP surface does not pass through. Any
  deployment with `/mcp` enabled has been under-recording who started analyses.
- **Signing in as a disabled SSO account now answers 401 instead of 500.** The refusal was correct;
  the status code said Yagra had broken.
- **Resetting the password of an SSO or directory account is now refused** with a message saying so.
  It used to answer 200 and write a hash that can never be used, telling an administrator they had
  set a password when they had not.

## v0.1.21 — Notification templates, and MCP can see what silenced the fleet

### Breaking changes
- **Core no longer starts when `YAGRA_KEK_FILE` points at a file it cannot read.** It used to log an
  error and boot on a freshly generated random key — which meant the deployment looked healthy while
  every stored monitoring credential had become permanently undecryptable, and nothing said so until
  the next poll failed. That silent data-loss path is now a loud startup failure naming the path
  (`load KEK from <path>`). **Unset stays unchanged**: no `YAGRA_KEK_FILE` still means the ephemeral
  dev key, so the dev compose is byte-identical. Only a deployment that was *already* broken is
  affected; point the variable at the real key file, or unset it.
- **`YAGRA_FLOW_RETENTION_DAYS` now seeds a brand-new deployment only.** On an existing one, flow
  retention comes from Settings ▸ System settings ▸ Data retention. The env var previously had no
  effect at all on an existing ClickHouse volume (see Bug Fixes), so nothing changes on upgrade —
  existing deployments keep the 30 days their tables are actually enforcing.

### New Features
- **Three new MCP tools, and the biggest gap in that surface is closed** (ADR-042 increment 2).
  `/mcp` could open a maintenance window but could not list one back, so an AI client could silence
  a node and then report the fleet healthy — having caused the silence itself.
  - **`list_suppressions`** — every maintenance window and mute the caller may see, in one answer.
    Check it before concluding a fleet is quiet; a silenced fleet looks the same as a healthy one.
  - **`alert_trends`** — how alerting has behaved over time: `top_nodes` (which nodes alert most
    often — chronic offenders, which the active-alert list cannot show), `transitions` (the latest
    fires and recoveries), and `calendar` (fires bucketed by weekday and hour, for spotting a
    nightly pattern).
  - **`search_analysis_findings`** — Troubleshoot findings across every run, filtered by node,
    folder, diagnostic, severity or time. Distinct from reading one run you already know about.
  - **`list_analyses` takes `kind=schedules`** to list recurring analyses, and **`list_node_groups`
    takes `include_state`** to return each folder's health tally alongside its name.
  - MCP remains **read-only**: no tool was added that changes anything.
- **Notification templates** (Alerts ▸ Notification routing ▸ a channel ▸ Edit notification
  template, ADR-039). Each channel can override the subject and body it sends, written as a Jinja2
  template over a fixed set of alert variables. The immediate reason: the built-in subject named the
  node by **UUID** — `node 6f1c9d2a-0b3e-4a71-9c8d-2e5f7a1b4c60 is critical` — so a template can now
  say `{{ severity | upper }}: {{ node_name }} ({{ group }})` instead. Conditionals work, which is
  the usual second request: `{% if event == 'resolve' %}Recovered{% endif %}`.
  - **Existing channels are unchanged, byte for byte.** No template means the wording Yagra has
    always sent; upgrading changes no notification.
  - **A broken template never costs you a notification.** If it cannot be rendered when an alert
    fires — a bad filter, output too large, or a body that stopped being valid JSON on a channel
    that sends JSON — that field falls back to the built-in wording and the alert still goes out.
    The fallback is per field, so a mistake in the body does not discard a subject that was right.
    Each occurrence increments `yagra_notification_template_errors_total{reason}` and is logged.
  - **Preview before you save.** A template's first real execution is during an outage, so the
    editor renders it against a representative alert and shows exactly what would be sent,
    including whether the body parses as JSON. A template that does not compile is refused at save
    time rather than at 3am.
  - Variables available: node name/id/address, group, profile, severity, state, metric, value,
    threshold, direction, time, flapping, the root cause when an alert is rolled up, and the dedup
    key Yagra sends to PagerDuty/JSM. Credentials are never in scope. Interpolating into a JSON
    body wants the `tojson` filter, which the editor's error message tells you.
  - Editing is Admin-only and audited, and takes effect within ~30 seconds without a restart.
  - **Not covered**: a webhook or SMTP destination configured through `YAGRA_WEBHOOK_URL` /
    `YAGRA_SMTP_*` keeps the built-in wording — it has no channel record to attach a template to.
    Add it as a channel in the UI to template it.
- **The MCP tool surface now answers the questions the WebUI answers** (ADR-042). It had drifted
  into a subset — 110 read endpoints against 17 tools — and the gaps were the ones a troubleshooting
  session hits first. Six new read-only tools, taking the surface to 23:
  - **`get_interface_series`** — one interface's in/out throughput and error rates over time.
    `query_metrics` is node-level only, so per-interface history had no tool at all.
  - **`top_metrics`** / **`top_interfaces`** — fleet-wide rankings. "Which nodes are worst on CPU
    right now", and "which links are busiest, most erroring, or moved the most". Previously an AI
    client could only read one node's metric at a time.
  - **`get_neighbors`** — a node's CDP/LLDP adjacency and its recent changes (ADR-038).
  - **`list_node_groups`** — the folder tree, which is also how a caller finds the group id
    `run_analysis(scope="group")` asks for.
  - **`fleet_throughput`** — total in/out bits per second across every exporter.
  - **`top_flows` now takes an optional `node_id`**: omit it for the fleet-wide aggregations that
    previously had no tool. Like the REST endpoints, the fleet-wide form is refused for a token
    limited to a group, since the rows keep no exporter attribution to narrow.
  - **MCP stays read-only.** The write surface is unchanged — acknowledging an alert, opening a
    maintenance window, and triggering a poll — and this release adds none. Reading Yagra's own
    configuration over MCP still requires the same permission the UI does; read-only does not mean
    readable by anyone.
- **CDP/LLDP neighbor discovery** (node detail ▸ Neighbors, ADR-038). Every SNMP node's LLDP and
  CDP tables are walked on a slow cadence, and the result is recorded as *what changed, and when* —
  the tab shows which local port faces which peer right now, plus a timeline of every time that
  moved. **A history row is written only when the adjacency actually changes**: the agent's own
  churn (LLDP's `TimeMark`, its remote-row renumbering, row ordering) is normalized away, so a rack
  nobody is repatching writes nothing at all. Both protocols are normalized onto one model, so a
  device running both shows one table and one capability legend.
  - **On by default.** After upgrading, each SNMP node gets one extra walk per hour. A device that
    speaks neither protocol answers in a single round trip and costs essentially nothing; a
    48-port switch returns a few dozen rows. Switch it off, or change the cadence, in
    **Settings ▸ System settings ▸ Neighbor discovery**. Turning it off keeps everything already
    recorded.
  - Read-only, like everything else Yagra does to a device — no configuration is written.
    Neighbor data **raises no alerts** and is deliberately **not** wired into dependency
    suppression: LLDP reports adjacency, which has no direction, and guessing the upstream wrong
    would silence a real outage rather than surface it (ADR-015).
  - New endpoints: **`GET /api/v1/nodes/{id}/neighbors`** and
    **`GET /api/v1/nodes/{id}/neighbors/history`** (View, node-scoped), plus
    **`GET`/`PUT /api/v1/settings/neighbors`** (View / ManageConfig).
- **Data retention is configurable from the UI** (Settings ▸ System settings ▸ Data retention,
  ADR-040). Alert-linked data, unmatched events, report runs and traffic flows each get their own
  window; changes apply on the next sweep with no restart, and a flow change is applied to
  ClickHouse immediately. The card lists **every** retained subject, including the ones Yagra cannot
  change: VictoriaMetrics and VictoriaLogs take retention as a container start flag with no runtime
  API, so those rows are read-only and show the value read back from the store's own `/flags`
  endpoint — what it is really enforcing, rather than a number mirrored from configuration. The
  audit log is listed as kept indefinitely, by design.
- **`GET /api/v1/settings/retention`** (View) and **`PUT`** (ManageConfig) expose the same policy.
- **`GET /api/v1/credentials/health`** (ManageCredentials) reports whether every stored credential
  still decrypts under the loaded key. This is the assertion a database restore cannot make on its
  own: rows can come back whole while the key-encryption key is a different one.
- **Configuration bundles** (Settings ▸ Configuration bundle, `GET`/`POST /api/v1/config/bundle`,
  ADR-040). Export a deployment's monitoring configuration — profiles, metric sets, classification
  rules, groups, nodes, thresholds, URL/DNS monitors, forwarding destinations, event sources and
  rules, report and analysis schedules — as one JSON file, and apply it to another deployment. This
  is for **migration**, not backup: a bundle carries no credentials, no notification-channel
  settings, no ingest tokens and no history. Import is **upsert only** — nothing is ever deleted and
  there is no replace mode — runs in one transaction, and `?dry_run=true` performs the real import
  and rolls it back, so its report is exactly what applying would do. The report names every row it
  skipped or changed and why: a missing required reference skips the row rather than widening it, a
  destination or webhook source that needs a secret arrives disabled, and schedules are recomputed
  on the target's clock. Notification channels and routing rules are deliberately **not** carried —
  a channel *is* its sealed config and no API can attach one to an existing channel id, so an
  imported rule would notify nobody, silently. The export refuses rather than truncating when a
  table exceeds 10,000 rows; use a database dump for a deployment that size.
- **A backup procedure that ships as scripts, and a way to prove it works.**
  `scripts/yagra-backup.sh` takes the tier-1 set (KEK first, then a full `pg_dump`, then a
  VictoriaMetrics snapshot) with a manifest; `scripts/yagra-restore-verify.sh` restores it into a
  throwaway stack and asserts `/readyz`, the node count, the audit-log row count, and that
  credentials actually decrypt. ADR-017 has required a backup and rollback path for destructive
  migrations since it was written, and until now the repository contained no `pg_dump` at all.

### Bug Fixes
- **The MCP `top_flows` and `flow_fanout` tools did not clamp their row limit.** The REST flow
  endpoints cap a request at 1000 rows; the MCP tools had their own copy of that query builder and
  it had lost the cap, so an AI client asking for 100000 rows got a ClickHouse query with no bound
  on it. **Both surfaces now share one window-and-limit rule**, so the cap applies wherever the
  query comes from. A tool call asking for more than 1000 rows now receives 1000. The default
  (100 rows) is unchanged.
- **A site pin on the Geo map counted only the nodes filed directly in that folder.** Nodes
  normally live in sub-folders — racks, floors, closets — so an operator who placed their Tokyo
  site and filed the switches under *Tokyo ▸ Floor 2 ▸ Rack A* got a pin that was permanently
  green and empty, showing nothing about a site that was on fire. **Group coordinates are now
  inherited**: a folder with none of its own belongs to its nearest placed ancestor, and a pin
  counts everything that resolves to it. Both the Geo map page and the dashboard widget change
  together, so a site cannot read amber in one and green in the other.
  - **Inheritance does not add pins.** Thirty racks under one building stay one pin — thirty
    exactly-overlapping ones would only hide the building. The number of pins is still the number
    of folders carrying their own coordinates; what changed is what each one counts.
  - The group dialog now says when a folder is already on the map through its parent, so an empty
    pair of coordinate boxes no longer reads as "this site is missing from the map".
  - API: `GET /api/v1/node-groups` rows gain `effective_latitude`, `effective_longitude`,
    `geo_source` (`own` / `inherited` / `unset`) and `geo_group` — the folder whose pin this one
    belongs to. `latitude`/`longitude` still mean the folder's *own* coordinates and are unchanged.
- **`YAGRA_FLOW_RETENTION_DAYS` did nothing on an existing deployment.** The ClickHouse TTL was only
  ever emitted inside `CREATE TABLE IF NOT EXISTS`, which is a no-op once the tables exist, so the
  retention an existing volume ran with was whatever it was created with — while `DEPLOYMENT.md`
  documented the variable as live. Retention changes are now applied with `ALTER TABLE … MODIFY TTL`,
  and only when the declared TTL actually differs (issuing it unconditionally would re-mutate every
  part on each restart). **Lowering the window deletes flow rows older than it**, so the change is
  logged at `warn` with the old and new values.
- **The five envelope-encrypted stores each loaded their own key.** Credentials, notification
  channels, forwarding destinations, OIDC and LLM config called the key loader independently, so on
  the ephemeral (unset) path each got a *different* random key — despite the code's own comment
  saying they shared one. They now share a single loaded key.

## v0.1.20 — Group-scoped visibility, end to end

Group scoping went from a type nothing consulted to a working control: the read surface filters by
it, an admin can hand one out, and both API tokens and `/mcp` honour it. Alongside that, the
Troubleshoot tools gained a cross-run findings search and scheduled runs, and the Geo map became a
real page.

### Breaking changes
- **An API token now acts as an account, and one whose owner cannot be resolved stops working.**
  Tokens used to be free-standing identities: `api_tokens` carried its own role and had no link to
  `users` at all, so deleting, disabling or demoting the account that issued a token changed nothing
  about the token. Migration `0057` binds each token to an owner, matching on the `created_by`
  username. **A token whose issuing account no longer exists cannot be matched, and no longer
  authenticates** — it is listed as "No owner" so it can be revoked deliberately. Re-issue any such
  token, preferably owned by a service account (below).
- **The four Top-N endpoints now return an object, not a bare array.**
  `GET /api/v1/metrics/top`, `/metrics/interface-top`, `/metrics/interface-delta` and
  `/alerts/top-nodes` answer `{"entries": [...], "partial": false}`; what used to be the whole body
  is now `entries`. `/metrics/interface-heatmap` keeps its shape and gains the same `partial` field.
  `partial` is `true` when the ranking covers only the groups the calling account may see and rows
  it is entitled to may be missing — a Top-N is ranked by the metric store, which knows nothing
  about groups, so a scoped account's list is filtered afterwards and can come back short. It is
  always `false` for an account with unrestricted visibility, which is every account today. The
  WebUI is updated; an external client reading these endpoints must read `entries`.
- **`:latest` now means the latest stable release, not the development trunk.** Until now every
  push to `main` published `ghcr.io/horryworks/yagra-*:<sha>` and moved `:latest`, so the default
  in `docker-compose.deploy.yml` and `docker-compose.poller.yml` handed you a development build.
  Development builds are no longer published at all — the registry holds releases and nothing else.
  `:latest` moves when a release is tagged without a `-beta`/`-rc` suffix, and `:<sha>` exists only
  for commits that were released. If you were following `main` through `:latest` you are now
  following releases; pin an explicit tag if you wanted something else. Note `:latest` follows the
  most recently pushed stable tag rather than the highest version, so a hotfix cut after a larger
  release moves it backwards.
- **`docker-compose.deploy.yml` takes a new `YAGRA_IMAGE_REPO`,** defaulting to
  `ghcr.io/horryworks`. Leave it unset for published releases; it exists so a development machine
  can point at a private registry holding unreleased builds.

### New Features
- **Group-scoped API tokens and `/mcp` connections work.** The two refusals that stood in for
  enforcement are lifted, and the promise made in v0.1.19 — *"group scoping will be accepted again
  when the read paths actually filter by it"* — is kept. `POST /api/v1/api-tokens` accepts
  `{"scope": {"Groups": [...]}}` instead of answering `400 unsupported_scope`, and `/mcp` admits a
  group-scoped token instead of `403`-ing it. Every MCP tool now resolves the caller's scope and
  applies the same rule its REST counterpart does: node lists and event searches filter in the
  query, rankings and histories filter after, a tool naming an out-of-scope node answers exactly
  what an unknown id answers, and `run_analysis` cannot be launched over a scope the caller does not
  hold. Settings ▸ API tokens gained a scope picker and a **Can see** column.
  Two containment rules: a token can never exceed its owner, so a token owned by a **group-scoped
  account inherits that account's scope** (narrowing the account narrows its tokens at once, with
  nothing to re-issue) and giving such a token a different scope is refused with
  `400 owner_is_scoped`; and a token scope must name groups that exist. To give a token a narrower
  view than its owner, own it with a service account scoped to what the token should see.
- **Accounts can be limited to a set of node groups.** Settings ▸ Users ▸ *Change scope*
  (`PUT /api/v1/users/{id}/scope`) narrows what an account sees to the groups you pick and
  everything beneath them; `"All"` restores the whole fleet. Enforcement across the read surface
  shipped earlier in this release — this is the part that hands a scope out, so a scope is now
  something an account can actually hold rather than a value nothing could be set to. A node in no
  group stays visible only to unrestricted accounts, and a node outside the scope answers `404` (the
  same answer an unknown id gets, so the scope cannot be used to probe for what exists). Saving a
  scope signs the account out of its current sessions, the way a role change does — the scope is
  captured in the session token, so a live one would keep the old, wider view.
  Two rules worth knowing: **an Admin cannot be scoped** (`409 admin_is_unscoped`) because
  administration is fleet-wide, and promoting an account to Admin clears whatever scope it held; and
  a scope naming **no** groups is refused (`400 empty_scope`) rather than stored, since it would
  otherwise be an account that signs in successfully to an empty inventory with nothing to explain
  why. `GET /api/v1/users` and `GET /api/v1/auth/me` now carry `scope`, and the account menu says so
  out loud when the signed-in account is limited. SSO accounts are provisioned unrestricted and are
  narrowed here; the stored assignment survives every subsequent login (mapping IdP groups to a
  scope is a later increment).
- **Scheduled analyses.** Troubleshoot ▸ Scheduled runs an analysis on a preset cadence — daily,
  weekly or monthly at a time of day (UTC), over the whole fleet, a site or one node. Until now
  every analysis had to be launched by hand, so a nightly anomaly sweep meant someone remembering.
  `GET/POST /api/v1/analysis/schedules` and `PUT/DELETE /api/v1/analysis/schedules/{id}`, all
  Operator-and-up like launching a run.
  Two behaviours worth knowing: a fire the runner's admission control refuses is **deferred, not
  skipped** — the schedule stays due and the next minute's tick retries, rather than losing a whole
  period to a busy moment — and the traffic-flow analyses **cannot be scheduled on a deployment
  with no flow store**, because each fire would write an empty run forever. A schedule defaults to
  not notifying, unlike a run you launch and wait for.
- **Saved findings — search what the analyses found, across every run.** Troubleshoot ▸ Saved
  findings (`GET /api/v1/analysis/findings`) lists findings from every analysis, newest first,
  filterable by node or site, by analysis, by severity and by time window. Until now a finding was
  only reachable through the run that produced it, so "has anything been found about this switch
  lately" meant opening runs one at a time. Rows link back to the run's report. The endpoint is
  keyset-paged: pass the last row's `at` and `id` back as `before` and `before_id`.
- **The REST API accepts an API token.** Until now a `yat_…` token authenticated `/mcp` alone and
  the REST API answered `401`, so unattended automation had to store a password and log in on every
  run. A token now names the **surfaces** it may be presented at, and one that includes `rest` works
  on `/api/v1` exactly like a session token: `Authorization: Bearer yat_…`. Existing tokens carry
  `mcp` alone, so upgrading cannot turn a credential minted for an AI client into one that can
  reconfigure monitoring — reaching REST is an explicit choice made when the token is issued.
  Two limits apply to a token wherever it is used: it **cannot administer users** (a credential that
  could mint its own successor would outlive every revocation of the original), and endpoints that
  identify the signed-in account — `GET /api/v1/auth/me`, the personal dashboard — answer `403`.
- **API tokens have an owner and an optional expiry.** A token's effective role is
  `min(token role, owner's current role)`, so demoting an account narrows its tokens at once, and
  disabling or deleting an account revokes them. Expiry is optional: `POST /api/v1/api-tokens` takes
  `expires_at`, and omitting it still means no expiry — appropriate for a service account driving an
  integration. Settings ▸ API tokens shows the owner, the surfaces, the expiry and why a token is
  refused when it is.
- **Service accounts.** `POST /api/v1/users` takes `kind: "service"` — a machine account with no
  password that cannot sign in through either the local form or SSO. It exists to own API tokens, so
  an integration keeps working when the person who set it up changes teams, and so that disabling it
  stops every credential it owns at once. `password` is now optional in that request body and is
  **refused** for a service account rather than ignored. The lock-out guard that protects the last
  admin now counts only accounts a human can sign in with, so a service account cannot become the
  only administrator.
- **`YAGRA_PAT_OIDC_IDLE_DAYS`** (default `30`) bounds how long an API token owned by an
  SSO-provisioned account survives its owner's silence. Yagra is never told when an identity
  provider disables an account — the accounts table is only refreshed by a *successful* SSO login —
  so an absent owner is the only signal available. Local and service accounts are unaffected.
- **URL monitors can present credentials.** A new `http_auth` credential kind covers Basic, Bearer
  and a custom header; bind one to a URL monitor and the poller presents it. The credential is
  envelope-encrypted at rest and inlined into the poll job at dispatch time, the same path SNMP
  credentials already take — the poller never reads a credential store. The existing `api_token`
  kind, which until now was creatable and consumed by nothing, is accepted as a bearer token.
  A monitor that presents credentials must verify TLS (`400 credential_needs_tls` otherwise).
- **Pollers hand their nodes over when they shut down.** A poller now sends a final heartbeat
  marked `leaving` on SIGTERM, so core drops it from its pool's hash ring immediately and
  reassigns its nodes. Previously a shutdown was indistinguishable from a network partition, so
  core waited out three missed beats (30s) — and if the restart finished inside that window the
  ring never changed at all and those nodes went unpolled for the whole restart. Rolling upgrades
  now hand over in seconds without the operator doing anything.
- **Monitoring gaps say what passive data was lost.** A gap row now records which passive
  listeners the poller had bound (`syslog:514`, `trap:162`, …). Polled metrics are backfilled from
  the poller's buffer on reconnect; syslog, traps and flow exports are not, so this is the
  difference between an unexplained silence in the event log and a known loss. (SNMP informs are
  the exception — the sender retries until acknowledged.)
- **The global search box in the top bar works.** It has been present but permanently disabled
  since the shell was built, with a code comment saying no search endpoint existed —
  `GET /api/v1/nodes/search` has existed since the node picker was added. It searches nodes,
  debounced, with arrow-key navigation, `Ctrl`/`Cmd`+K and `/` to focus, and Enter to open the
  node. The popover states that only nodes are searched: alerts, events and groups have no
  server-side search, and a nodes-only result set that looks fleet-wide is worse than none.
  Mobile gets it as a tap-to-open row under the top bar.
- **Topology ▸ Geo map is a real page.** It was a "Coming soon" placeholder; it now draws a pin per
  node group that has coordinates, on a world outline, coloured by that group's worst member state,
  with wheel/drag/pinch pan-zoom and click-through to the group's nodes. It reads the same
  per-group health rollup the dashboard's Geo map widget does, so the two cannot disagree about a
  site. The outline is bundled in the app — no tile server, no external request, no new dependency
  — because a monitoring console is what you open when the network is broken, and a map that needs
  the internet is blank exactly when it matters.
- **Group coordinates can be set again.** `PUT /api/v1/node-groups/{id}/geo` was removed in
  v0.1.19 as an uncalled endpoint, but the dashboard's Geo map widget still read those
  coordinates — leaving a widget with no way to be populated. The endpoint is restored and the
  group dialog now has latitude/longitude fields.
- **"Notify me" on a Troubleshoot run now notifies.** The choice was offered and stored, and
  consumed by nothing. A completion notice now appears from any page, with a link to the report.
  It fires only while Yagra is open in this browser, which the control now says.
- **Active alerts can be muted from the row.** Alerts ▸ Active gains a working Mute action that
  opens the mute dialog with the node fixed and the metric that fired pre-filled, so the mute
  covers exactly the check being triaged rather than the whole node. It appears for operators and
  admins — the roles `POST /api/v1/mutes` already accepts — and is absent for viewers instead of
  offered and rejected. Muting suppresses *notification* only: the alert stays in the list and in
  the history, unchanged.
- **The permanently disabled "Open external" action is gone.** It had been shipped disabled since
  it was written, promising a deep link into PagerDuty/JSM that no configuration could ever supply
  — Yagra stores those integrations as outbound endpoints, not per-incident URLs. The `acked` pill
  already names the tool and the person who acknowledged, which is the honest version of the same
  information. No API changed.

### Bug Fixes
- **An API token with the `rest` surface was refused by most read endpoints.** Anything that filters
  by group scope — the node lists, the fleet summary, alerts, events, metric rankings, topology —
  resolved the caller through the session store alone, so a valid `yat_…` token answered
  `401 unauthorized` even though the same token passed the permission guard on the same request.
  Introduced with group-scope enforcement earlier in this release, so no tagged version shipped it.
  Both guards now read the one credential each request resolves, and a test pins that a token
  reaches a scoped read.
- **Editing a URL monitor cleared its credential binding.** The form's own comment said every
  field is sent explicitly *because* the request is a replace, and then omitted the credential.
  This was invisible while nothing consumed the binding; with the feature above it would have
  logged a monitor out on any unrelated edit.
- **Filtering the node inventory returned at most 100 matches, silently.** The API clamped the
  limit to 500 and documented that as the maximum, while the query re-clamped to 100 — so a filter
  matching thousands of nodes showed 100, with nothing indicating the list had been cut. The cap is
  now a single constant (500) used by both the edge and the query, and the tree shows a notice when
  a filter fills the page.
- **The WebUI could keep serving a pre-upgrade page after an upgrade.** nginx sent no
  `Cache-Control` for the SPA at all, so browsers fell back to heuristic freshness (RFC 9111
  §4.2.2) and could reuse a cached `index.html` for hours. Because each image replaces the whole
  document root, that stale page names hashed assets the new image no longer contains — and the
  SPA fallback answered those requests with `index.html`, so the browser rejected a script served
  as `text/html` and rendered nothing, with no indication why. `index.html` is now `no-cache`
  (revalidated on every load, still a 304 when unchanged), hashed assets under `/assets/` are
  `immutable` for a year, and a missing asset returns 404 instead of HTML.

## v0.1.19

**Ask why, and see who polls what.** Two additions lead this release. **AI-assisted root-cause
analysis** runs from a live alert: Yagra already assembles the incident — the cascade's root cause,
the metric anomaly, the passive events and the dominant traffic around it — and now asks a language
model for the sentence a human writes at the end. It is off until you configure a provider, and
nothing in the alert path depends on it. Alongside it, **node→poller visibility**: every node says
which pool it belongs to and which poller is actually polling it, and pools are assignable from the
inventory tree — including on a folder, which is the only bulk assignment the tree has. Underneath
both, the northbound API now **publishes its own OpenAPI 3.1 document**, generated from the handlers,
with the WebUI's types generated from that — which removed 3,340 lines of hand-transcribed
TypeScript and closed a class of contract drift for good.

### Breaking changes
- **An unauthenticated request now answers 401 across the whole API, not 503.** Yagra answers 503
  when a subsystem an endpoint needs is not configured ("skeleton mode"), and roughly a hundred
  handlers ran that availability check *before* the permission guard — so an anonymous caller could
  tell a configured deployment from an unconfigured one without holding any credential. Guard order
  is now uniform API-wide: authenticate and authorize first, check availability second. Authenticated
  callers see no change; only anonymous requests to an unconfigured subsystem move from 503 to 401.
- **`VITE_API_BASE` is now an origin, not a base path.** It used to default to `/api/v1` and be
  prepended to relative paths; it now defaults to empty and the `/api/v1` prefix is part of every
  path. Only a WebUI build that overrides it is affected, and only to drop the `/api/v1` suffix:
  `VITE_API_BASE=https://core.example.net`, not `…/api/v1`. This also fixes the live-update streams,
  which never appended `/api/v1` themselves and so pointed at a different host than the API client
  whenever the variable was set.
- **`GET /api/v1/thresholds` returns an envelope and is capped.** The response changed from a bare
  `StoredThreshold[]` to `{ "items": [...], "total": <n>, "truncated": <bool> }`, and the server
  returns at most **500** rules per request — `?limit=` can narrow that, never widen it. The WebUI
  ships in the same image and was updated with it, so this affects **external automation only**.
  Anonymous requests to this endpoint now answer **401** rather than 503, matching the rest of the
  API: a caller is authenticated before the server discloses whether a subsystem is configured.
  Reading the rules requires **ManageConfig**, not View — a threshold set describes when and whom
  Yagra will page — so it stays closed on a public dashboard.
- **`POST /api/v1/api-tokens` rejects a group scope.** Sending `{"scope": {"Groups": [...]}}` now
  answers **400 `unsupported_scope`** instead of minting the token; omit `scope` or send `"All"`.
  Nothing enforced a group scope on either surface — `/mcp` refuses a group-scoped token outright
  and the REST endpoints never consulted the scope at all — so what was issued was a credential
  that looked least-privileged and was in fact either unusable or unrestricted, depending on where
  it was pointed. The WebUI never offered the field, so this affects API clients only. Group scoping
  will be accepted again when the read paths actually filter by it.

- **Four report and group endpoints now answer the status code the rest of the API does.** The three
  report deletes — `DELETE /api/v1/reports/definitions/{id}`, `/runs/{id}` and `/schedules/{id}` —
  returned `200 {"ok": true}` where the other 24 deletes in the API return `204 No Content`; they now
  return **204** with no body. `POST /api/v1/node-groups` was the only creator that discarded the id
  it had just generated, answering 204; it now returns **201** with `{"id": "<uuid>"}` like the other
  twenty creators. `POST /api/v1/reports/schedules` returned its `{"id": …}` under 200 and now
  returns **201**. A client that checks for an exact status code, or reads `ok` off a delete
  response, needs updating; the WebUI ships in the same image and ignored both.
- **`GET /api/v1/rca/{id}` and `POST /api/v1/rca` now describe what is inside a report.** The
  `body` field was published as an untyped JSON blob, so a generated client got `unknown` for the
  entire AI answer and its evidence. The document now carries real schemas for the answer
  (`summary`, `root_cause`, `dependents`, `next_steps`, `confidence`, `raw`) and for the incident
  context it was grounded in. **The bytes on the wire are unchanged** — only the description was
  missing. Regenerate your client to pick the types up.

- **Running a Troubleshoot analysis is now an Operator action on both surfaces.** It required
  **Admin** over the REST API and merely **Viewer** over MCP, so the on-call operator was refused in
  the WebUI while the same person could run the identical analysis through an AI client. Both now
  ask for the acknowledge-alerts permission (Operator and up), which is also what cancelling a run
  takes. An analysis changes no configuration — the admin requirement was standing in for a rate
  limit, and real admission control has done that job since it was added. Reading past runs and
  their findings is unchanged and still open to Viewers. **Viewer-scoped API tokens can no longer
  launch analyses over `/mcp`.**

- **Four endpoints nothing called have been removed.** `GET /api/v1/rca/{id}`,
  `GET /api/v1/reports/definitions/{id}`, `PUT /api/v1/node-groups/{id}/geo` and
  `POST /api/v1/events/alerts/close` were reachable but called by neither the WebUI, the MCP tool
  surface, nor any documented automation — each answering requests, appearing in the published
  contract and carrying tests for a feature that had no way in. They now `404`. The data each read
  is still served: an RCA report comes back from the `POST /api/v1/rca` that produced it, and a
  report definition from `GET /api/v1/reports/definitions`. **Two are a capability loss, not a
  cleanup:** group map coordinates can no longer be set at all — the Sites map widget reads them
  and nothing writes them any more — and an event-raised alert can no longer be closed by hand; it
  clears on its rule's TTL as before. Say so if either mattered to you and it can come back with a
  UI attached.

### New Features
- **AI-assisted root-cause analysis, on demand.** Yagra already assembles the evidence for an
  incident: dependency suppression attributes a cascade to its root cause, and the incident timeline
  gathers the metric anomaly, the passive events and the dominant traffic around it. What no amount
  of correlation produces is the sentence a human writes at the end. **Active alerts** gains a button
  that asks a language model for that sentence, grounded in exactly that evidence, and returns a
  summary, a probable root cause, the dependents it explains and suggested next steps — with a
  confidence, and the model's raw answer kept beside it.
  **It is off until you configure it.** With no provider row there is no client, no credential and no
  egress. Nothing in the alert path calls into it, so hysteresis, suppression, dedup and notification
  behave identically whether the provider answers, times out, or was never set up. Choose one
  provider — **Vertex AI**, **Gemini** or **Claude** — whose credential is sealed with the same
  envelope cipher as every other stored secret and is write-only once saved. Generating a report
  takes **Operator** (the people carrying the pager are the ones who need the explanation) and is
  bounded by a concurrency limit, a rate window and a context cache rather than by a narrower role;
  reading one back takes View; configuring the provider takes Admin. Device output quoted into the
  prompt is fenced, each provider's endpoint is a compiled-in constant rather than a settings field
  so a configuration screen cannot become an exfiltration channel, and **Yagra still has no way to
  configure a network device**.
- **Every node says which poller polls it, and pools are assignable from the inventory tree.**
  Node→poller assignment existed but was effectively invisible: answering "which poller polls this
  node?" meant running `redis-cli`, and a node's pool was writable only through an API field no
  screen sent. Node detail now shows **Pool** and **Polled by** — the latter a five-state answer
  (assigned / pending / legacy fan-out / Meraki / unknown) read from the working set core actually
  published rather than re-derived from the hash ring, so a node's answer and a poller's node list
  cannot disagree. **Settings ▸ Pollers** drills into any poller's node set inline. Pool is now
  editable on a node and on a folder, and **right-clicking either in the inventory tree offers a
  pool chip row** — the pools that exist, plus Inherit and Custom — which is the only bulk assignment
  the tree has, since it has no multi-select. A node's effective pool resolves as its own → nearest
  ancestor folder → `default`, and every chip says whether that pool has a **live poller**: assigning
  to a pool with none publishes its jobs to a subject nothing subscribes to, and the node silently
  stops being monitored.
- **A URL or DNS monitor's configuration can be edited and removed after it is created.** Until now
  the add-node dialog could create one and the node detail could display it, but changing a URL, a
  timeout, a resolver or a record type meant deleting the node and making it again — the endpoints
  existed the whole time with nothing calling them. The node's URL/DNS health card gains a ⋮ menu
  with **Edit** and **Remove monitoring**; the editor covers every field including the expected
  HTTP status (any 2xx, an explicit code list, or a range). Removing the configuration leaves the
  node in the inventory and its recorded history intact, and simply stops probing it. Requires the
  same permission as any other monitoring change (Admin).

- **The API now publishes its own OpenAPI 3.1 document, at `GET /api/v1/openapi.json`.** It is
  generated from the handlers themselves — every path, query parameter, request body, response shape
  and error code — so it describes what the server actually does rather than what someone remembered
  to write down. The endpoint is unauthenticated, like `/api/v1/version` and `/api/v1/config`: it
  contains no inventory, configuration or state, and is identical on every deployment. Point any
  OpenAPI client generator at it. The WebUI's own types and API client are now generated from this
  same document, which removes 3,340 lines of hand-transcribed TypeScript that nothing was checking.

### Improvements
- **Group-scoped visibility (ADR-014) is now enforced across the whole read surface.** Every
  endpoint that returns node-associated data filters by the calling account's folder-group scope:
  SQL lists gain an indexed predicate, rankings and in-memory aggregates are filtered after the
  fact, both live SSE streams drop events for nodes outside the scope, and a per-node route answers
  `404` — not `403` — for a node the caller cannot see, so node ids cannot be enumerated. Operator
  actions that name a node in the request body (acknowledge, mute, maintenance window, immediate
  poll, launch an analysis) are checked the same way. **No account can hold a scope yet**, so no
  behaviour changes for any existing deployment; this is the enforcement that has to exist before
  scopes can be issued. Five reads cannot be narrowed and refuse a scoped account with
  `403 scope_unsupported` rather than answering with fleet-wide numbers: saved reports, the fleet
  state timeline, aggregate throughput, and the fleet-wide `/flow/*` aggregates — each is stored or
  computed already summed, with no per-node attribution left to filter on.
- **Active alerts now say which device and what broke, instead of two UUIDs.** A triage row read
  `● 550e8400-… 7c9e6679-… 2m ago`. The node resolves to its name (the id is on hover, as everywhere
  else), and the check's id — a one-way hash of node and metric, so it has no name to resolve to —
  is replaced by what the check actually measured: `icmp_rtt_ms above 100 (was 450)`. That detail
  was already stored with every alert and shown on Alerts ▸ History; the triage screen simply never
  displayed it. Both screens now render it through the same formatter, so they cannot disagree.
- **Settings ▸ System Health lists the flow store, and shows the server's own verdict.** The
  ClickHouse row was missing while the page's aggregate health counted it, so a flow-store outage
  read as "everything reachable". The card now lists all five backing stores plus the bus, and
  carries an "All reachable" / "Degraded" badge that comes from the server rather than being
  re-derived from the rows — so the next dependency the page forgets disagrees visibly.
- **Poll-loop health reports working-set distribution.** The widget adds pools served as a working
  set versus pools falling back to per-job publish (the latter turns amber when non-zero — it means
  a pool has no live registered poller), working-set snapshots versus deltas, and assignment-mirror
  writes. Settings ▸ Pollers also gains a **Registered** column showing when each poller first
  checked in.
- **The app icon now matches the one on the Yagra website.** The browser-tab favicon and the mark in
  the top bar, the mobile top bar and the sign-in panel are the topology fork that also reads as a
  "Y" — one root node branching to two — replacing the older double-ring mark. The orange seal, the
  colors and the sizes are unchanged; a hard refresh may be needed for the tab icon.
- **Event search filters and pages on when an event happened, not when Yagra ingested it.** The
  PostgreSQL path used the ingest timestamp while the VictoriaLogs path already used the event
  timestamp, so the same search returned different rows and a different order depending on which log
  store was enabled. Both now agree on the event timestamp. One consequence is inherent to
  time-ordered logs: when a remote poller reconnects and replays buffered results
  (store-and-forward), older events can land *behind* a page you have already scrolled past — which
  is how the VictoriaLogs path has always behaved.
- **The Flapping watchlist names its nodes.** The dashboard widget showed raw node and check UUIDs;
  it now resolves the node's name (UUID on hover) and shows what the flapping check measures, the
  same way the Active alerts list does.

### Bug Fixes
- **A report run in a state the WebUI didn't recognise was shown as "Failed".** The status badge
  ended in a catch-all that painted anything unfamiliar critical-red, so a run that had actually
  succeeded could read as broken — most visibly during a rolling upgrade, where an older WebUI sees
  rows written by a newer core. Run state, trigger and schedule cadence are now closed sets in the
  API contract (`queued`/`running`/`succeeded`/`failed`/`unknown` and so on), the badge is a
  per-state map with no catch-all, and a genuinely unrecognised state renders neutrally as "Unknown
  state" rather than as a failure. **No wire change** — the same strings, now described.
- **A DNS monitor's failure reason was shown as a raw internal token.** Node ▸ DNS rendered
  `nx_domain`, `serv_fail`, `depth_exceeded` and six others verbatim, untranslated — so a Japanese
  operator got English snake_case in the resolution column. All nine now read as sentences in both
  languages ("No such name (NXDOMAIN)", "名前が存在しない（NXDOMAIN）").
- **An alerting rule scoped to one event stream could silently widen to all of them.** An event rule
  naming a source kind this build did not recognise parsed to "no kind filter", which the matcher
  reads as *any* kind — so the rule fired on syslog, traps and webhooks alike, rather than the one
  stream it was written for. Such a rule is now left out of the engine and logged until the core
  understands it.
- **A poller went on polling nodes that had moved to another pool.** The scheduler built its pool map
  from node rows alone, so a pool whose last node moved away vanished from the map and was never
  reconciled again — its poller kept polling the stale working set for the life of the core process,
  double-polling every node that had left. Recovery took a poller restart. Every live pool is now
  seeded into the map before the node pass. Until this release it took a hand-written database edit
  to reach; making pool editable from the WebUI turns it into the first thing an operator does.
- **A filtered flow destination dropped the template datagrams its collector needed.** A forwarding
  destination with a filter tests the decoded flow records, and a NetFlow v9 datagram carrying only
  template definitions has none — so an exporter that refreshes templates in their own record-free
  datagrams left a filtered collector holding data sets it could never decode, silently and
  permanently. A datagram with template definitions and no flow records now bypasses the filter. The
  rule is deliberately "templates and no records", not "no records": a data set whose template is
  unknown also decodes to zero records but teaches a collector nothing, so there the filter still
  decides. Exporters that inline templates in every export were never affected. Found by on-metal
  validation against a real collector.
- **A node could hold both a URL and a DNS monitor, and the DNS one would never run.** The "a node is
  exactly one kind" guard was enforced on the DNS writer only, so attaching a URL check to a
  DNS-monitored node was accepted and stored — and the scheduler, which resolves URL first, then
  never ran the DNS check. Both writers now ask the same guard, and the precedence is stated once
  rather than twice.
- **`get_fleet_summary` over MCP left out node states it had not seen.** The REST rollup pre-seeds all
  six states; the MCP tool inserted only the ones present in the fleet, so an AI client reading
  `states["warning"]` got a missing key where the WebUI got a zero — and reported, confidently, that
  there was no warning data. Both surfaces now return the same tally. Relatedly, an empty fleet's
  data coverage reads as 100% rather than 0%, so the blind-spot widget no longer lights up on every
  fresh install and gets tuned out.
- **A broken key or an unreachable database told the operator their OIDC settings were invalid.**
  Saving an identity provider rendered *every* failure as `400 invalid_provider` with the internal
  error text attached, so a key-encryption problem or a failed database write was reported as bad
  input — and the internal message went out on the wire. A bad submission is now a 400 that says
  which field, a fault is an opaque 500 with the cause in the log, and an IdP that cannot be reached
  during sign-in is a 502 rather than a 500.
- **A regular-expression event search was case-sensitive on VictoriaLogs, case-insensitive on
  PostgreSQL.** The same regex matched different rows depending on which log store was enabled; both
  are now case-insensitive. A *plain* search term still matches whole tokens on VictoriaLogs and
  substrings on PostgreSQL — an inverted word index cannot serve a leading substring without scanning
  every block, measured at 30s against 0.22s on the live fleet — so that one difference is deliberate,
  and the search box's regex toggle is the escape hatch when you need to reach inside a token.
- **The poller's store-and-forward buffer can use its disk again.** The container image never
  created the spill directory, and `/var/lib` is not writable by the non-root runtime user, so the
  buffer fell back to memory-only after a single startup warning. A bus outage lasting longer than
  the in-memory ring therefore dropped the oldest poll results instead of spilling them, and a
  poller restart mid-outage lost everything it was holding. The directory is now created in the
  image with the right ownership, and the test-server deployment gives it a named volume so the
  spill survives container recreation.
- **Adding a node twice.** Nothing guarded the add-monitor dialog's submit button while the request
  was in flight, so a double-click created two nodes. The dialog also kept the previous attempt's
  failure message, showing a stale error above a blank form when it was reopened after a cancel.
- **The OpenAPI document said personal access tokens work on the REST API. They do not.** The
  published `bearer` scheme offered a `yat_…` token as an alternative to a session token, but this
  API's auth edge accepts session tokens only, so a client following the contract got 401 on every
  call. The description now says what is true: personal access tokens authenticate the MCP surface
  at `/mcp`; the REST API wants a token from `POST /api/v1/auth/login`.
- **Dialogs keep the keyboard inside them.** Tab used to walk straight out of an open dialog into
  the page behind it, so a keyboard or screen-reader user could end up editing controls hidden
  under the overlay while `aria-modal` promised the opposite. Tab and Shift+Tab now cycle within
  the dialog, and only the frontmost one traps.
- **The notification bell does something.** It showed the active-alert count but ignored clicks; it
  now opens Active alerts, on both the desktop and mobile top bars.
- **Three chart colors were unreadable in dark mode.** The palette's fourth, fifth and sixth
  entries kept their light-theme values on the dark surface — which covered most Troubleshoot
  report bodies and the passive-event and capacity dashboard widgets, not just charts.
- **Thresholds no longer judge raw counters.** A threshold on a counter metric (`if_hc_in_octets`,
  errors, discards — anything the collection catalog declares a counter) compared the raw monotonic
  total against the bound, so an `above` rule latched permanently once the counter passed it and a
  `below` rule fired a phantom alert at every reboot's counter reset. Counter samples are now read
  as OK — which also drains any alert such a rule had latched, through the normal recovery path —
  and `POST /api/v1/thresholds` on a counter metric answers **400 `counter_metric`**. Rates stay a
  query-time concern (ADR-012); set thresholds on gauges.
- **A failed report delete no longer closes silently.** Deleting a report template, saved run or
  schedule swallowed the error and closed the dialog looking like success; the confirmation now
  stays open and shows the message, like every other delete dialog. The report builder and schedule
  dialog also disable Cancel while a save is in flight.

### Security
- **Disabling an SSO account did not stop that person signing back in.** The local-password login
  path has always refused a disabled account, but the SSO callback went straight from "the identity
  provider says who you are" to issuing a session without ever reading `users.enabled`. Disabling an
  SSO-provisioned account therefore revoked its live sessions and then let the very next SSO login
  mint a fresh one — the control was effectively a no-op for exactly the accounts an operator is
  least able to switch off at the source. The SSO path now refuses a disabled account, answering the
  same opaque `oidc_denied` as every other callback failure.
- **A mutating request authenticated by an API token was audited as anonymous.** `audit_mw` resolved
  the actor by looking the bearer up in the *session* store only, which no token is in. With tokens
  confined to `/mcp` nothing reached that path; opening REST to them would have made it reachable.
  The bearer is now resolved once per request and the audit row names both the account and the
  credential (`svc-ci (token:grafana)`), so a token-driven change is attributable to something a
  person is answerable for.
- **A URL monitor accepted an IPv6 loopback or link-local target.** The edge validator blocked
  SSRF-prone destinations by parsing the URL's host as an IP address — but a URL parser returns an
  IPv6 literal *with* its brackets (`[::1]`), which the address parser rejects, so every IPv6 target
  fell through to the hostname path and skipped the block entirely. `http://[::1]/` and
  `http://[fe80::1]/` were accepted when creating or editing a URL monitor. **This was a check that
  silently did nothing rather than an exfiltration path** — the poller refused the same addresses at
  probe time, so no request was ever made to one. Three other places parse a URL host and each had
  its own correct copy; all four now share one implementation.

## v0.1.18

**Hand your passive data onward, and see it.** Yagra already received syslog, SNMP traps and flow
exports; this release lets it **forward** them — a filtered tee to a SIEM or collector, byte-for-byte
or rebuilt, over UDP/TCP/TLS, plus **BigQuery** destinations that stream normalized rows for long-term
querying. Alongside it: **DNS name-resolution monitoring** as a first-class node kind, **eleven new
Troubleshoot analyses** over the passive-event and flow stores, a **tailored report screen for every
one of the 15 analyses**, and **thirteen new dashboard widgets** for passive events and traffic flow.

### New Features
- **Forwarding ("tee") destinations** — a new **Settings ▸ Forwarding** page defines destinations that
  say "everything matching this filter also goes there". Core does the sending from one leader-only
  egress point, so you allow **one** address through the firewall rather than one per poller, and you
  stop configuring a second export target on every device.
  - **Syslog and SNMP traps** relay **byte-for-byte**: the original datagram is carried alongside the
    parsed event, so the collector sees exactly what the device sent. Where no original exists, Yagra
    rebuilds a faithful RFC 5424 / SNMPv2c message instead.
  - **Flow exports** (NetFlow v5/v9/IPFIX, sFlow) relay verbatim, template datagrams included — the
    aggregated flow records can't stand in for them, because bucketing, top-N truncation and 5-tuple
    folding are irreversible. Flow filters are an **any-record** test: one matching record forwards the
    whole datagram, since records can't be removed without re-encoding it.
  - **Syslog over TLS** (RFC 5425) verifies the collector against the system trust store plus an
    optional per-destination CA certificate.
  - **BigQuery destinations** stream **normalized, typed rows** — one per event, one per flow record —
    via `tabledata.insertAll`, for querying months of history rather than mirroring a live stream.
    Because rows are independent, flow filtering here is **exact per record**. The table is created for
    you with day partitioning and clustering; the dataset is not, so Yagra never picks your data
    residency for you.
  - Each destination has a bounded queue, rate limit and circuit breaker, and **cannot silently
    degrade**: a destination promised byte-exact output but given none counts it, and any poller that
    can't supply original bytes is named on the page.
- **DNS name-resolution monitoring (a node kind)** — monitor a *name* the way you monitor a URL. Bind a
  node to the built-in **DNS name resolution** profile and Yagra records whether the name resolves and
  the dig-like recursive **CNAME chain** it resolves through, with a history that appends **only when
  the chain actually changes** (TTL countdown and round-robin reordering don't count as a change).
  Numeric summaries (`dns_up`, `dns_resolve_ms`, `dns_chain_length`, `dns_answer_count`) are graphable
  and alertable, with a default `dns_up` threshold seeded so a new monitor alerts out of the box.
- **Eleven new Troubleshoot analyses** over the passive-event and flow stores: `event_storm`,
  `event_flap`, `severity_shift`, `rule_gap`, `auth_probe` (passive); `traffic_anomaly`, `talker_shift`,
  `new_destination`, `flow_scan` (flow); and `saturation` + `incident_correlate` reading across metrics,
  events and flow together. As before, an analysis is a **read** — no device I/O — under the same
  concurrency and rate limits.
- **A tailored report for every Troubleshoot analysis.** Previously only the anomaly scan had a real
  report and the other 14 tools showed a "coming soon" toast; now all 15 have their own screen built
  for their own findings — including an SVG **incident timeline** for `incident_correlate` (the order
  signals arrived in is what points at a cause), a scan-shape scatter for `flow_scan`, and a share
  meter with capacity context for `saturation`. Every report supports CSV export and `?job=` deep links.
- **Passive-events and traffic-flow dashboard widgets** — two new catalog sections adding **13 widgets**:
  event feed, volume, kind mix, top traps, triage, noisy sources and rule coverage; plus top talkers,
  top AS, top ports, protocol mix, a conversation Sankey and a traffic trend. The flow widgets read
  **fleet-wide** (every exporter), not one node at a time.
- **New MCP tools for flow and events** — `flow_fanout` and `event_stats`, and `top_flows` gains
  protocol/port/peer/ASN/direction filters with AS-name resolution. `run_analysis` accepts all the new
  analysis kinds.

### Improvements
- **Container images for the metrics and log stores are pinned.** `docker-compose.yml` and
  `docker-compose.deploy.yml` referenced `victoria-metrics:latest` and `victoria-logs:latest`; both now
  name an explicit version, so an unrelated `docker compose pull` can no longer roll the storage engine
  underneath your history. Bump them deliberately, with a backup — the same policy as the pinned Rust
  base images.
- **Store-and-forward spilling is cheaper under pressure.** A remote poller buffering results during a
  bus outage no longer issues a filesystem free-space syscall per spilled result on its async runtime;
  the reading is cached and debited by bytes written, so the safety floor still trips **early** rather
  than late.
- **Traffic-flow views read better** — conversation endpoints get a minimum label slot so long
  addresses stay legible, the conversation Sankey is size-capped instead of growing without bound, and
  source/destination AS numbers are shown alongside the addresses.
- **Fleet-wide flow endpoints.** The flow API is no longer node-scoped only; series, top talkers,
  conversations, top ports, protocols and top-AS all take a fleet scope. A new `/events/stats` endpoint
  serves categorical and time-series event aggregates over the same filter as the event log, via
  PostgreSQL or VictoriaLogs, so summaries and the log always agree.

### Bug Fixes
- **A poller no longer stalls when it meets a check kind it doesn't understand.** Working-set snapshot
  chunks are now decoded per element, so one unknown check can't fail a whole chunk, gap the sequence
  and spin that poller in a resync loop — which stalled *all* of its polling, not just the unknown
  check. This is a permanent fix for every future check type, not just DNS.
- **DNS checks no longer suppress one another.** The per-target single-flight poll guard would drop
  every DNS check but one per cycle, because DNS monitors share a resolver target by design; they now
  take the global guard instead.
- **The AS drill-down no longer breaks the Conversation flow view.** Filtering by AS returned a 500 for
  the conversation table and Sankey (the aggregate was aliased to the same name as the column it
  filtered on), leaving stale data on screen while the other panels updated.
- **Troubleshoot report deep links resolve correctly.** A `?job=` older than the recent-jobs window
  rendered as if nothing had been requested, and a `?job=` belonging to a different tool rendered the
  wrong report over foreign findings; the report shell now fetches the job directly and redirects to
  the report that can actually read it.

### Security
- **Forwarding is built so it can't quietly leak.** TLS destinations have **no option to disable
  certificate verification**. BigQuery destinations deliberately have **no raw-payload column** — a
  relayed datagram passes once to a collector you chose, but a table persists, and a raw-bytes column
  would make the credentials that routinely appear in syslog bodies permanently queryable off-box; the
  API rejects verbatim mode for BigQuery rather than relying on a hint being read. Service-account
  signing uses a constant-time RSA implementation.
- **Removed an unmaintained TLS dependency.** `rustls-pemfile` (RUSTSEC-2025-0134, archived upstream)
  is gone; certificate and key parsing now uses the same code directly from `rustls-pki-types`. The
  supply-chain policy check passes clean across advisories, bans, licenses and sources.
- **Resolved a client-side open-redirect advisory** by updating the frontend router, and a
  path-traversal advisory in the build toolchain. The router fix is user-facing; the toolchain fix is
  build-time only and never shipped.

## v0.1.17

**Talk to Yagra from an AI assistant.** Yagra now ships a built-in **MCP (Model Context Protocol)
server** — an opt-in, authenticated tool surface at `/mcp` that lets an AI client (Claude Code/Desktop,
or any MCP-capable assistant) query live monitoring state and run diagnostics in your own words. It is
off by default and, when enabled, is mostly read-only; the few write tools are permission-gated and
audited, and nothing can change device configuration.

### New Features
- **MCP server (AI / automation tool surface)** — enable with `YAGRA_ENABLE_MCP` to expose a
  Streamable-HTTP MCP endpoint at `/mcp` on the API port. It offers **15 tools**: read tools for fleet
  summary, nodes, node status, active/historical alerts, metrics, topology, traffic flows, and passive
  events (syslog/traps/webhooks); on-demand **Troubleshoot analyses** (anomaly / correlation / capacity /
  flap); and **three write tools** — acknowledge an alert, open a maintenance window, and trigger an
  immediate poll. Tool output is sanitized (monitoring credentials never leave the system) and there is
  **no tool that configures or changes a network device**.
- **API tokens** — a new **Settings ▸ API tokens** page issues long-lived `yat_` tokens (each with a role
  and group scope) for non-browser clients such as an MCP assistant. The raw token is shown **once** at
  creation and only its hash is stored; issuing and revoking are admin actions and are audited.

### Improvements
- **On-demand analyses are rate- and concurrency-limited.** The Troubleshoot analysis runner now caps how
  many analyses run at once (`YAGRA_ANALYSIS_MAX_CONCURRENT`, default 4) and how many may start per minute
  (`YAGRA_ANALYSIS_RATE_PER_MIN`, default 30); when saturated, the API returns `429` instead of piling on
  work. This bounds the cost of both the UI and the new MCP analysis tools.

### Security
- **Per-tool authorization and audit for MCP write actions.** Every MCP write tool re-checks the caller's
  role (RBAC) and records an audit entry; the surface is fail-closed — if the caller can't be authorized,
  the write is refused. A **Viewer** token stays read-only.
- **Resolved two High-severity advisories in the frontend build toolchain** by updating transitive dev
  dependencies (`brace-expansion`, `js-yaml`). These are build-time only and never shipped in the product,
  but the dependency tree is now clean.

## v0.1.16

**Licensing and flow-ingestion hardening.** Yagra is now released under the **GNU Affero General
Public License v3.0 (AGPL-3.0-only)**, and this release hardens the traffic-flow ingestion path so a
busy or slow flow store can't disturb the rest of the system. There are no new user-facing features —
a default install behaves exactly as v0.1.15 did, now under the new license.

### Licensing
- **Relicensed to AGPL-3.0-only.** Every source file now carries an SPDX header and the repository
  ships under `AGPL-3.0-only`. Because Yagra is typically run as a network service, note AGPL **§13**:
  if you run a *modified* version and let others use it over a network, you must offer them its source.
  For terms other than the AGPL (e.g. embedding Yagra in a proprietary product), a **commercial
  license** may be available — see the README.

### Improvements
- **Flow ingestion is isolated from a slow flow store.** The ClickHouse flow writer now runs
  separately from the flow bus consumer, handing rows off over a bounded queue. A slow or hung
  ClickHouse can no longer back the `yagra.flows` subscription up into a silent message drop — under
  pressure, flow rows are dropped and counted (the store is loss-tolerant by design) instead of
  stalling ingestion.
- **Flow exporter resolution no longer reloads the node table per batch.** Flow from an exporter whose
  source IP isn't a registered node (common for routers that export from a loopback) used to re-scan
  the whole node table on every batch; each unmapped exporter is now retried at most once, so flow
  ingestion stays cheap at tens of thousands of nodes.

## v0.1.15

**See what your traffic is doing.** Yagra now collects and analyzes network **flow** records — NetFlow,
IPFIX, and sFlow — so alongside the health monitoring you already had you can see the top talkers,
ports, protocols, and autonomous systems moving traffic across your network. Incoming SNMP traps are
decoded to readable names too, and the active-alerts screen stays smooth even during a large outage.

### New Features
- **Traffic-flow monitoring (NetFlow v5/v9, IPFIX, sFlow v5)** — point your devices' flow export at a
  poller (`:2055` for NetFlow/IPFIX, `:6343` for sFlow) and Yagra collects, edge-aggregates (top-N per
  time bucket), and stores the records in a dedicated **ClickHouse** flow store (1-month retention,
  loss-tolerant). Each node gains a **Flow** tab — top talkers, top ports, top protocols, and a
  conversation **Sankey** diagram — and you can click any talker / port / protocol to filter. Flow is
  opt-in per poller and entirely separate from metrics: leave it off and nothing changes.
- **Autonomous-system (AS) enrichment for flows** — flow endpoints are resolved to their **AS number
  and name** from an offline IP→ASN table, with a **Top AS** card and drill-down (click an AS to filter
  its flows) and an AS-level conversation view. Exporters that don't send AS themselves (most non-BGP
  devices) are filled in automatically. The dataset is kept fresh entirely inside Docker by an updater
  sidecar and **hot-reloaded** into the running core with no restart. Enrichment is opt-in.
- **Remote-site pollers can collect flow** — a poller at a branch site can receive local flow exports
  and forward them to the core over the (authenticated) bus, so flow works in the same distributed
  poller topology as polling.
- **SNMP trap names** — incoming SNMP traps (v1/v2c) now resolve the trap OID to a **human-readable
  name**, ship with a set of **built-in trap event rules**, and show a trap badge, so a trap arrives as
  a named event instead of a raw OID.

### Improvements
- **Active Alerts stays responsive during a major outage** — the active-alerts triage list is now
  virtualized (windowed), so thousands of simultaneous alerts render only the rows on screen instead of
  the entire list, keeping the page smooth exactly when you need it.
- **Smoother flow-enrichment refresh** — the periodic reload of the IP→ASN dataset no longer briefly
  stalls the core; the large table is now parsed off the async runtime.

## v0.1.14

**Hardening for multi-core and distributed deployments.** Sessions now survive a core failover, and
each remote poller can be handed only the credentials for its own pool — tightening the message bus
for sites that run pollers across the network. Both changes are opt-in; a default single-node install
behaves exactly as before.

### New Features
- **Sessions survive a core failover (opt-in)** — in a high-availability setup, mount a shared
  session signing key on each `yagra-core` (`YAGRA_SESSION_KEY_FILE`) and a login is accepted on
  every core and survives a core restart or failover, so an HA failover no longer signs everyone out.
  Logging out, disabling a user, changing a role, or resetting a password takes effect across all
  cores right away. Without a key, sessions behave exactly as before (per-core tokens).

### Bug Fixes
- **Metric backfill now works on a secured remote bus** — on a NATS bus with TLS and authentication,
  a reconnecting remote poller was not allowed to publish its buffered metrics, so store-and-forward
  backfill (new in v0.1.13) could not replay over a secured bus. Pollers may now publish to the
  backfill channel, so the outage-window metrics fill in as intended. Plaintext single-node buses
  were unaffected.

### Security
- **Per-poller credentials on the message bus (opt-in)** — when you expose the NATS bus to remote
  pollers, core can now issue each poller its own credential scoped to just that poller's pool, so a
  poller only receives the jobs and device credentials for its **own** pool instead of every poller
  sharing one bus account with fleet-wide reach. This significantly narrows what a single compromised
  remote poller can see. Enable it alongside the bus TLS+auth setup; it is off by default and the
  shared-account behavior is unchanged until you turn it on.

## v0.1.13

**Remote pollers survive a network partition.** A poller cut off from the central core keeps
monitoring locally and backfills the metrics it collected once the link returns — so a WAN blip
becomes a filled-in gap in your history, not a hole.

### New Features
- **Store-and-forward for remote pollers (on by default)** — when a poller loses its connection to
  the core (a WAN outage, a firewall blip), it keeps polling its devices locally and buffers the
  results instead of dropping them. On reconnect it bulk-replays them, and the core imports the
  metrics at their original timestamps, so graphs and history fill in the outage window with no
  false spike. Alerts are deliberately **not** replayed — alert evaluation resumes from "now", so a
  reconnect never floods you with stale, already-resolved alerts. The buffer is bounded (an
  in-memory ring plus an on-disk spill that survives a poller restart) and drops the oldest data
  first, so it can never fill the poller's disk. Tune the caps — or turn it off — with the
  `YAGRA_STORE_FORWARD*` settings (see `docker-compose.poller.yml`).
- **Recent monitoring gaps on the Pollers page** — Settings ▸ Pollers now lists each window during
  which the core lost contact with a poller (which poller, which pool, when, and for how long), so
  you can see at a glance when monitoring was blind and that the metrics were backfilled.

## v0.1.12

**Single sign-on and core high availability.** Sign in with your organization's identity provider,
and run more than one core so a single failure doesn't stop monitoring.

### New Features
- **Sign in with SSO (OpenID Connect)** — connect an external identity provider (Google Workspace,
  Microsoft Entra, Okta, Keycloak, …) so people log in with your organization's SSO alongside local
  accounts. Configure a provider under Settings ▸ Auth (issuer, client ID, client secret, redirect
  URI, scopes) and map IdP groups to Yagra roles; accounts are provisioned automatically on first
  sign-in and their role follows the IdP on every login. The client secret is encrypted at rest and
  never shown again, and the "Continue with SSO" button appears on the login screen once a provider
  is enabled.
- **Core high availability (opt-in)** — run multiple `yagra-core` instances against the same
  PostgreSQL / Redis / NATS / VictoriaMetrics and only one (the leader, elected via a PostgreSQL
  advisory lock) drives scheduling, polling, and alerting; the others stand by and take over
  automatically within seconds if the leader fails — no double-polling or duplicate notifications.
  Enable with `YAGRA_ENABLE_HA`; route API/web traffic to the active core via the new `/readyz`
  readiness probe. Off by default, so single-core deployments are byte-for-byte unchanged.

### Performance
- **Node detail refreshes on one shared timer** — the node detail view previously ran up to seven
  independent 15-second refresh loops on a single node; these are now consolidated into one shared
  tick, and polling pauses while the browser tab is hidden and catches up immediately on return.

## v0.1.11

**Mobile WebUI polish (parity round 3)** — the remaining screens whose interactions still needed a
mouse now work by touch: dashboard tiles reorder by press-and-hold, the topology map zooms with a
two-finger pinch, and the report builder reflows to fit a phone.

### Improvements
- **Dashboard editing works by touch** — in Customize mode, press and hold a tile's move handle to
  reorder it (a normal swipe still scrolls the board), and the edit controls have larger tap targets.
  On phones, where the board collapses to a single full-width column, the resize grip is hidden since
  it can't change the stacked layout. Desktop mouse editing is unchanged.
- **Pinch to zoom the topology map** — the dependency map now zooms with a two-finger pinch and pans
  with two fingers, alongside the existing drag-pan and wheel-zoom; the on-map zoom controls are
  larger for touch.
- **Report builder fits phones** — the report tabs scroll sideways instead of crushing, and the
  builder's section settings stack full-width in the sheet, with larger touch targets for the tab and
  section-reorder controls.

Desktop rendering is unchanged.

## v0.1.10

**Mobile WebUI polish (parity round 2)** — the settings and admin screens the phone layout hadn't
reached yet now adapt cleanly: crowded row actions collapse behind a "⋯" menu, the user list becomes
a stacked card, and the wide matrix / grid screens scroll instead of crushing their columns.

### Improvements
- **Row actions collapse into a "⋯" menu on phones** — on the Users list and the multi-action
  settings lists (notification routing, credentials, monitoring profiles, event rules, event sources,
  classification rules, and maintenance windows), a card's edit / enable / delete actions now collapse
  behind a single overflow menu instead of crowding the card. Desktop keeps its inline action row.
- **Comfortable Users list on phones** — each account restructures into a stacked card, with the role
  control and actions on their own full-width row and a larger tap target for the role selector.
- **Roles and Discovery screens scroll on phones** — the role-vs-privilege matrix and the discovery
  import grid now scroll sideways with a pinned first column at phone widths, instead of squeezing
  their columns until the controls are unusable.
- **Troubleshoot fits the phone** — the analysis launch drawer goes full-width and the run controls
  get larger touch targets on small screens.

Desktop rendering is unchanged.

## v0.1.9

**Phone support for the WebUI, scaling to tens of thousands of nodes, and a round of security
hardening** — the WebUI now adapts to phones, the inventory / topology / dashboards stay responsive
at fleet scale (searching the fleet on the server instead of loading it into the browser), and
sessions, logins, TLS guidance, and metric ingest are hardened.

### New Features
- **Phone / mobile support for the WebUI** — the WebUI now adapts to phone-sized screens: a mobile
  app shell with a navigation drawer and bottom sheets, card-style tables, forms, and node detail, a
  pane switcher so a node's detail is reachable on a small screen, fuller event and interface views,
  and a Preferences toggle to force the mobile or desktop layout. Desktop rendering is unchanged.

### Improvements
- **Scales to tens of thousands of nodes** — the inventory tree is virtualized and loads a group's
  members lazily (only open, visible groups fetch), topology is paged on the server, and per-group
  and fleet status rollups are computed server-side; live node status now arrives incrementally over
  a stream instead of full-page refetches. Large inventories stay responsive.
- **Fleet-wide search instead of loading the whole inventory** — the node inventory filter and the
  Troubleshoot scope picker now search on the server (debounced and capped), and node pickers use the
  same typeahead, so the browser never has to hold the entire fleet to find a node.
- **Human names instead of raw IDs across the fleet** — referenced nodes, groups, and profiles now
  resolve to their names on the Dependencies, Classification-rules, Mutes, and Maintenance pages
  (with copy-of-the-id on hover), and name resolution covers the whole fleet, not just the first page.
- **Faster, steadier metric ingest and polling at scale** — poll results are handled by a matcher
  plus asynchronous batch writers, SNMP table walks are folded into a single session, dependency
  suppression re-sweeps incrementally, and alert-config and sweep-spec resolution are cached per
  configuration generation — smoothing throughput on large fleets.
- **Faster node-detail interfaces list** — a node's per-interface throughput and status now load with
  a constant handful of time-series queries for the whole node instead of several queries per
  interface, so the interface list on a many-port switch opens far faster and refreshes cheaply.
- **Snappier chart and health views** — the interface, busiest-links heatmap, and host-resource
  charts fetch their independent series concurrently, and the URL-monitor probe reuses a pooled HTTP
  client, trimming latency on those views.
- **Higher default edge intake limits** — the syslog / SNMP-trap per-source and global rate-limit
  defaults were raised (200 / 5000 messages per second) to suit chassis-scale event volume.
- **Polished report viewer and confirmations** — the report viewer is now the standard app dialog
  (keyboard focus handling, and a bottom sheet on mobile), and deleting a report, template, or
  schedule uses the app's themed confirmation dialog instead of a native browser prompt.
- **Container health checks** — the core image now reports readiness through a real health check, and
  the web container waits for the core to be serving before it starts, avoiding first-request errors
  on a cold start.

### Bug Fixes
- **Consistent spacing and emphasis** — several WebUI styles referenced undefined spacing tokens
  (rendering with collapsed spacing) or off-scale font weights; these now use shared tokens, so
  spacing and emphasis are consistent and theme-aware.
- **Chart series colors follow the theme** — time-series chart colors are now drawn from the theme's
  series palette, so they adapt to light and dark mode and no longer reuse the status
  (warning / critical) colors.

### Security
- **Sessions can be revoked and now expire** — disabling, demoting, resetting the password of, or
  deleting a user immediately invalidates that account's active sessions, and sessions now expire
  after an idle period and an absolute lifetime; a new logout endpoint revokes the current token
  server-side. Previously a bearer token stayed valid until the core restarted, so an admin action on
  a compromised account did not cut off an already-issued token.
- **Login brute-force protection** — the login endpoint now applies a per-account exponential lockout
  after repeated failures plus a global attempt-rate cap, throttling password-guessing runs and the
  CPU-exhaustion vector of repeatedly forcing a password hash.
- **Metric-name validation at ingest** — metric names arriving from pollers are re-validated where
  they enter the time-series store, so a malformed or hostile name can't inject stray series or
  labels (a cardinality / data-integrity safeguard).
- **TLS guidance for the WebUI / API** — the WebUI image and deployment now document how to terminate
  HTTPS — an opt-in in-container TLS server block or an external reverse proxy — so the login
  password, bearer tokens, and submitted device credentials are not exposed in plaintext beyond a
  trusted network. The default remains plain HTTP for LAN / behind-proxy use; this is guidance and
  configuration only.
  > **Superseded.** The commented-out block this shipped stayed commented out. TLS is now on by
  > default and the plain-HTTP listener is gone — see the Breaking changes at the top of this file.

## v0.1.8

**Searchable passive-event log store, richer Events and dashboards, SSRF hardening, and large-fleet
speedups** — received syslog messages and SNMP traps now land in a searchable log store, the Events views
gained filtering, dashboard widgets can be resized and made taller, the URL-monitor probe is hardened
against SSRF, and node inventory and topology load faster on big fleets.

### New Features
- **Passive-event log store with full-text search** — received syslog messages and SNMP traps are now
  persisted to a dedicated log store (VictoriaLogs) via asynchronous batched writes and can be searched
  full-text from the Events views, so passive events are retained and queryable instead of transient.
- **Filters on the Events views** — events can now be narrowed by time range, event kind, whether they
  matched a rule, and free-text / regex search, making it far easier to find a specific event in a busy
  stream.
- **Resizable, taller dashboard widgets** — dashboard widgets now support a stepped per-widget height (with
  an edit-mode height selector) and corner drag-to-resize on a snap-aligned, gap-free grid; edits can be
  discarded with Cancel, and a widget's content fills its resized cell.

### Improvements
- **Faster node list and topology on large fleets** — the node inventory and topology views now derive the
  fallback status of not-yet-observed nodes with a single time-series query instead of one query per node.
  This is most noticeable on large inventories and immediately after a core restart, when the alert engine
  has not yet formed an opinion on every node.
- **Tunable database connection pool** — the core's PostgreSQL connection pool size is now configurable via
  the `YAGRA_PG_MAX_CONNECTIONS` environment variable and defaults higher, lifting a concurrency ceiling
  that could throttle the scheduler, result ingest, and API under tens-of-thousands-of-nodes load.
- **Faster node-detail open** — a node's SNMP scalar readings now load concurrently instead of one after
  another, so the Overview tab fills in more quickly on devices with many scalar metrics.

### Bug Fixes
- **Dashboard chart flicker** — fixed a ResizeObserver-driven flicker on fill-mode (height-filling)
  dashboard charts.
- **UI text-size consistency** — the remaining hardcoded WebUI text sizes (including one that referenced a
  previously-undefined style token and silently rendered at the wrong size) now use shared size tokens, so
  text renders at consistent, themeable sizes.

### Security
- **URL-monitor SSRF hardening** — the HTTP(S) monitoring probe now resolves and connects only through an
  SSRF-filtered resolver, applied to the initial target **and every redirect hop**. This closes two ways
  the loopback / link-local / cloud-metadata blocklist could be bypassed: a monitored endpoint could
  redirect the probe to a hostname that resolved to a blocked address, and a DNS-rebinding target could
  pass the pre-flight check yet be dialed at a blocked address. Private/internal ranges remain allowed (an
  NMS legitimately monitors them); only the loopback/link-local/metadata escalation surface is refused.

## v0.1.7

**Host-resource trends, fuller localization, and a smoother large-fleet + upgrade experience** — System
Health now charts CPU/load/memory/disk over time for the core and every poller, more of the WebUI is
available in Japanese, and both the polling scheduler and shutdown behavior were hardened for scale and
clean restarts.

### New Features
- **Host-resource trends in System Health** — the System Health page now charts **CPU, load, memory, and
  disk** over time for the **core and each poller**, so you can watch resource pressure build up rather
  than only seeing the current snapshot.

### Improvements
- **Fuller English / 日本語 localization** — the remaining WebUI areas — the application shell (top bar,
  sidebar, breadcrumbs), alerts triage, the shared node picker and time-range controls, and the
  remaining screens — are now localized, so switching to Japanese covers far more of the interface. Any
  still-untranslated text falls back to English.
- **Reorganized navigation** — the sidebar is grouped into **Monitor** and **Configure** sections with
  clearer labels, and third-party **Integrations** are gathered into a catalog.
- **Graceful shutdown** — the core and pollers now stop cleanly on `SIGTERM` / Ctrl-C (for example during
  a `docker compose` restart or a rolling upgrade), draining in-flight work and in-flight API requests
  instead of being terminated abruptly.
- **Faster scheduling and ingest for large fleets** — the poll scheduler builds each pool's working set
  concurrently, and notification delivery now runs off the result-ingest path, so a slow notification
  endpoint can no longer stall metric ingestion — both help throughput at tens of thousands of nodes.

### Bug Fixes
- **UI sizing/style consistency** — corrected several WebUI text sizes and modal styles that referenced a
  non-existent style token and rendered slightly larger than intended.

## v0.1.6

**Multi-language WebUI + per-interface metrics on SNMPv3 nodes** — the interface can now be switched
between English and Japanese instantly from Settings ▸ Preferences, and SNMPv3-monitored devices now
collect the same per-interface metrics that v2c devices already did.

### New Features
- **Interface language switching (English / 日本語)** — a new **Settings ▸ Preferences ▸ Language**
  control switches the whole UI language on the fly, with no reload. English is the default and the
  choice is remembered per browser. The application framework — top navigation, sidebar, breadcrumbs,
  sign-in, and the Preferences and About screens — and all shared value formatting (dates and times,
  relative times like "5m ago", node-status and HTTP-status labels, certificate-expiry text) are
  localized, with the Japanese resources loaded on demand only when you switch (zero cost on the
  default English path). Remaining screens are being localized progressively; any not-yet-translated
  text falls back to English, so nothing is ever blank.
- **Per-interface metrics on SNMPv3 nodes** — SNMPv3 (USM) nodes now walk interface tables with
  GETBULK the same way v2c nodes do, so per-interface counters are collected on devices that only
  permit v3. Previously v3 nodes were limited to scalar metrics.

## v0.1.5

**Distributed tracing (OpenTelemetry)** — Yagra can now export OpenTelemetry traces so a single
poll is traceable end to end across the central core and its pollers. It is opt-in and off by
default (structured logs and Prometheus metrics are unchanged), so there is zero overhead until you
point it at a collector.

### New Features
- **OpenTelemetry distributed tracing (self-observability)** — set `YAGRA_OTEL_ENDPOINT` (or the
  standard `OTEL_EXPORTER_OTLP_ENDPOINT`) to an OTLP/HTTP collector and both core and poller export
  spans that stitch one poll into a single trace — core's dispatch → the poller's poll → core's
  result ingest — plus a span per northbound API request. The trace context rides with jobs and
  results over the bus, so a trace spans distributed pollers and stays compatible with older pollers
  during a rolling upgrade. For large fleets, sample with `OTEL_TRACES_SAMPLER=parentbased_traceidratio`
  (+ `OTEL_TRACES_SAMPLER_ARG`) instead of tracing every poll. `docker compose --profile tracing up`
  starts a bundled Jaeger to view traces locally; leave the endpoint unset and Yagra logs exactly as
  before with no tracing overhead. See **DEPLOYMENT.md ▸ Distributed tracing (OpenTelemetry)**.

### Security
- **Patched a transitive advisory** — updated `crossbeam-epoch` to 0.9.20 to clear RUSTSEC-2026-0204
  (an invalid pointer dereference reachable only by debug-formatting a null pointer inside a metrics
  dependency; not exercised by Yagra, patched proactively).

## v0.1.4

**Dependency management** — the dependency graph that drives alert suppression is now editable, not
just viewable. Set a node's upstream from the WebUI, and dependency suppression now reacts to
parent-down events so a child that failed first is rolled up under its parent instead of paging on
its own.

### New Features
- **Manage node dependencies from the WebUI** — a node's upstream (the edge that drives parent-down
  alert suppression and root-cause roll-up) can now be set, changed, or cleared after the node is
  created. The node-detail header gains a **Dependency…** action, and a new **Topology ▸ Dependency
  view** page lists every node with its upstream, live status, and current root-cause attribution,
  and lets you edit each edge inline. Self-dependencies and cycles are rejected. The Network map
  already visualized these edges; now you can define them.

### Bug Fixes
- **Dependency suppression no longer misses out-of-order outages** — root-cause attribution is now
  event-driven. Previously a child's alert was attributed to its parent only at the moment the child
  first went down, so a child that failed *before* its parent was never rolled up and kept paging on
  its own. Now, when a parent goes down, already-active downstream alerts are re-evaluated and rolled
  up under the parent's incident (their standalone page is closed); symmetrically, a child left
  suppressed after its parent recovers while still down re-pages on its own.

## v0.1.3

**Distributed poller pools** — Yagra can now spread polling across pollers placed close to the
monitored devices. Each node carries a **pool** attribute (a site or region); the central server
tracks poller liveness, assigns each pool's nodes across its live pollers with consistent hashing,
and pushes each poller its working set over the bus. A remote poller dials out to the central NATS
bus (NAT/firewall-friendly), so branch-site segments can be monitored without inbound access. This
release also brings the passive event monitoring, topology map, and per-node event features.

### New Features
- **Distributed poller pools (location-affinity assignment + failover)** — deploy pollers at remote
  sites and assign nodes to them by a **pool** attribute (defaults to one pool, `default`). The
  central coordinator watches poller heartbeats, distributes each pool's work across its live
  pollers using a consistent-hash ring (so adding or losing a poller reshuffles the minimum), and
  fails a departed poller's nodes over to the survivors in the same pool automatically. Pollers
  receive their assignment as a working-set snapshot and then incremental deltas, and reconnect with
  a full resync — no polling gaps across restarts. A new **Settings ▸ Pollers** page lists every
  poller with its pool, status, version, working-set size, and last heartbeat, warns when a pool has
  nodes but no live poller, and includes a **Register poller** dialog that generates the remote
  poller's configuration. A pool with no live poller falls back to the existing central polling, so
  upgrades are seamless. Ships with a `docker-compose.poller.yml` for remote sites and a NATS
  TLS + authentication configuration for exposing the bus across trust boundaries.
- **Passive event monitoring (syslog / SNMP traps / webhooks)** — besides active polling, Yagra now
  receives syslog (RFC 5424/3164) and SNMP v1/v2c traps and accepts inbound webhooks, matches them
  against operator-defined rules (substring / regex) to raise alerts, and can forward the
  fire/resolve lifecycle to PagerDuty (Events API v2) and Jira Service Management (Alerts API).
- **Topology Network map** — a new visualization of the dependency graph, so you can see how nodes
  relate and how a parent outage cascades to its children.
- **Per-node event view** — the node-detail page gains an **Events** tab, and the Events page can be
  filtered to a single node (with a node picker and a `?node_id=` deep link). The event log fetching,
  paging, and columns are shared between the two views.
- **Free-text search on Alerts ▸ Events** — filter the event log by an arbitrary search string.

## v0.1.2

Cisco Meraki monitoring over the **read-only** Dashboard API. Meraki devices appear as ordinary
nodes in the same HostTree as your SNMP/ICMP hosts, but are collected per **organization** (one
paged, org-wide API call covers many devices) so a large Meraki estate never trips the org's API
rate limit — and the integration can only ever *read* from Meraki.

### New Features
- **Cisco Meraki (Dashboard API) monitoring** — add a Meraki organization under **Settings ▸
  Integrations ▸ Cisco Meraki** with a read-only API key (one key can onboard several organizations
  at once). An import wizard enumerates the org's networks and devices and lets you choose which to
  monitor; imported devices become normal nodes, auto-placed under an **Organization → Network**
  group tree, and carry a **Meraki** badge in the inventory tree. Collected metrics — device
  availability, WAN uplink loss / latency / status, client count, and traffic usage — surface on a
  new Cisco Meraki card on the node-detail page. Per-organization controls let you pause/resume
  collection, tune per-tier polling cadence and the request-rate budget, and edit which networks are
  in scope.

### Security
- **Read-only by design, with layered safeguards** — the integration issues HTTP **GET only** to
  Meraki (no configuration is ever written), and every request is restricted to allow-listed Meraki
  API hosts so the API key cannot be sent elsewhere. The key is **encrypted at rest** (never
  returned by the API or written to logs), polling is paced well under the per-organization API cap
  to leave headroom for your own tooling, and a global **Meraki polling kill switch** on the
  Integrations page can halt all Meraki collection instantly.

## v0.1.1

A small follow-up to the first release: a dedicated About page, a self-health page split out of
Pollers, and a genuinely rootless WebUI container.

### New Features
- **Settings ▸ About** — a new page that gathers product identity and running versions in one place:
  the live Core / API version (via a new public `GET /api/v1/version` endpoint), the WebUI build
  version, the repository link, and the license. Showing both versions side by side makes a
  core/web skew during a rolling upgrade obvious at a glance.

### Improvements
- **System Health is now its own page** — Yagra's self-health (poll-loop counters, backing-service
  reachability, data coverage) moved out of Settings ▸ Pollers into a dedicated Settings ▸ System
  Health page. The Pollers entry is reserved as a placeholder for future distributed-poller
  configuration.

### Security
- **The WebUI container now runs fully rootless** — the web image is built on `nginx-unprivileged`
  and serves as a non-root user, so it listens on container port **8080** instead of 80. The
  bundled Docker Compose files already map this, so standard deployments are unaffected (the WebUI
  stays on host port 3000 by default); update any custom reverse proxy or orchestration that
  targeted the web container's port 80.

## v0.1.0

First release of Yagra — a network monitoring system (NMS) that watches network devices and
servers via ICMP / SNMP / API calls, built from the start for tens of thousands of nodes and
distributed polling. Ships as Docker containers with a Rust backend and a React WebUI.

### New Features
- **Monitoring & polling** — ICMP liveness, SNMP v2c and v3 (USM auth/priv) scalar and table
  collection (including multi-index tables), and URL / HTTP(S) endpoint monitoring with TLS
  certificate-expiry tracking. Raw counters are stored and rates derived at query time (wrap/reset
  safe). Configurable global and per-Device-Profile poll intervals, with interval jitter and
  per-device rate limiting / backpressure.
- **Discovery & classification** — network discovery over IP ranges and lists with a
  stored-credential picker; automatic device classification by sysObjectID / sysDescr that applies
  the matching Device Profile; a Credential Finder that tries stored credentials by reference
  (rate-limited per device, attempted values never logged).
- **Device profiles & collection** — a role × network-OS profile taxonomy with editable Collection
  Templates, Classification Rules, and a curated MIB/OID catalog, all searchable. Built-in coverage
  for common vendors (Cisco, Huawei — including USG firewall sessions and RAM, Meraki MX/MS, A10)
  plus standard host and interface MIBs.
- **Alerting** — an explicit state machine with dwell-time hysteresis, flapping detection,
  dependency suppression with root-cause roll-up (parent down ⇒ children suppressed), maintenance
  windows, mutes, and dedup / grouping. Append-only alert history shows human-readable node/check
  names and a "What" (metric + condition) column, with read-only acknowledgement reflected from
  external tools such as PagerDuty / Jira Service Management (ADR-015). Email and webhook
  notification channels with retry.
- **Dashboards & visualization** — an admin-customizable Shared Dashboard and a per-user,
  multi-board My Dashboard built from a widget library: fleet health timeline, Top-N CPU / memory /
  interfaces, traffic deltas, aggregate throughput, utilization heatmap, geo map, dependency /
  root-cause topology, data-coverage gauge, alert-history aggregations, and poller / collection
  health. A node tree with split-view node detail, per-interface sparklines, and time-series charts
  with a shared range control (1h–7d + custom) and configured-bandwidth reference lines.
- **Reports** — customizable report sections rendered to HTML / CSV / PDF, with saved definitions
  and scheduled runs (Dashboard ▸ Reports).
- **Troubleshooting** — an analysis-tools catalog running asynchronous analysis jobs over
  VictoriaMetrics (e.g. anomaly detection), scoped to a single node or a group (recursively).
- **Administration** — role-based access control (viewer / operator / admin) with group-scoped
  visibility, user management, an immutable audit log of every configuration change and login, and
  Yagra self-health monitoring (Settings ▸ Pollers and `GET /api/v1/system-health`).
- **WebUI** — a React + TypeScript single-page app over one typed REST client, with live updates
  via SSE (bearer-authenticated), light / dark theming, and virtualized, server-paged lists built
  for tens of thousands of nodes.
- **Deployment** — a single-node Docker Compose stack (Yagra-core, Yagra-poller, Yagra-web,
  PostgreSQL, Redis, NATS, VictoriaMetrics) with non-root images and `CAP_NET_RAW` granted only to
  the poller for raw-socket ICMP. Expand-contract database migrations keep upgrades data-preserving.

### Security
- Monitoring credentials (SNMP communities, SNMPv3 USM credentials, API tokens) are encrypted at
  rest with envelope encryption — AES-256-GCM data keys wrapped by a key-encryption key loaded from
  a mounted secret file. Secrets are never logged, returned in API responses, or used as metric /
  trace labels.
- Every state-changing API endpoint enforces authentication and RBAC and is recorded in the audit
  log.
- Outbound HTTP from URL monitors and notification webhooks is guarded against SSRF: loopback,
  link-local, and cloud-metadata targets are refused — including IPv4-mapped IPv6 forms and across
  HTTP redirects — while legitimate private / internal ranges stay monitorable.
- TLS certificate verification is on by default for URL monitors; disabling it is an explicit,
  per-monitor opt-in.
