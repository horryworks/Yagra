// SPDX-License-Identifier: AGPL-3.0-only
//! Where a device keeps its OS version, and reading it out of what came back (ADR-138).
//!
//! Pure: the poller holds the SNMP session, this module decides. Three questions, one function each:
//!
//!  - [`oids_to_read`] — having read `sysDescr` and `sysObjectID`, which further instance OIDs (and,
//!    for Huawei's patch table, whole columns) this device's version may be in (often none: many
//!    vendors put it in `sysDescr`);
//!  - [`resolve`] — given those values, the version string, or `None`;
//!  - [`sanitize`] — the one cap every version passes, applied on **both** sides of the bus.
//!
//! And one more, for the few rows whose LibreNMS file also says where the device keeps its own model
//! name and serial number: [`resolve_chassis`] (ADR-147 Increment 6). Those OIDs ride in the same
//! [`oids_to_read`], so the probe asks nothing extra of a device whose row names none.
//!
//! ## 🚨 The table is copied from LibreNMS, not written from memory
//!
//! LibreNMS keeps, per OS, where its version is (`resources/definitions/os_discovery/*.yaml` and
//! `LibreNMS/OS/*.php`) — and, better, a recorded device answer for each (`tests/snmpsim/*.snmprec`)
//! with the version LibreNMS derived from it (`tests/data/*.json`). Every row below names the file it
//! was copied from, and `every_librenms_fixture_resolves_to_the_version_librenms_derived` holds the
//! table to those answers — 179 recordings taken at LibreNMS `5b81b470` (2026-09-13), its two
//! YunShan OS recordings from `master`, and one real Huawei USG read by hand (ADR-138 Inc.2). What
//! is copied is OIDs, short patterns and version strings, which are facts about devices, never code.
//!
//! ## Row order is the precedence, and it is load-bearing
//!
//! The first row whose [`Match`]es fit is the only one consulted. A row that recognises a device by
//! `sysDescr` text (NX-OS, ASA, IOS XR) therefore sits **above** the broader row that would also
//! claim it. Inside a row the sources are tried in order and the first non-empty answer wins, which
//! is LibreNMS's order written the other way round: its YAML engine sets the version from `sysDescr`
//! and then lets a non-empty OID overwrite it (`LibreNMS/OS/Traits/YamlOSDiscovery.php`), so here the
//! OID comes first.
//!
//! ## What "empty" means
//!
//! PHP's `empty()`, because that is what decided the answers the fixtures record: `""` and `"0"`
//! are both absent. And `sysDescr` is compared the way LibreNMS stores it — surrounding `"` and a
//! trailing CR/LF removed — which matters in practice: the lab's simulated devices replay those
//! recordings byte for byte, quote included.
//!
//! ## What was left out, deliberately
//!
//! Anything that walks *past* the object it names. LibreNMS appends a Huawei patch version with a
//! GETNEXT on `hwPatchVersion`, and on a device with no patch table that returns whatever object comes
//! next — its own recordings show `… [unlocked]`. The patch is read here instead by walking
//! `hwPatchTable` whole and keeping only a row whose own state says it is running
//! (`Source::PlusRunningPatch`, ADR-138 Inc.2). Also left out: an index spelled from a serial
//! number (Ruckus SmartZone), Windows build-number naming, and APC's composed display. ADR-138
//! decision 5 has the list.
//!
//! ⚠️ **An ENTITY-MIB row index means something different per vendor** (a Catalyst stack keeps its
//! version at 1001, IOS-XE at 1000, NX-OS at 22). A source here names the exact instance LibreNMS
//! reads, and nothing guesses one (ADR-138 decision 4).

use regex::Regex;
use std::collections::HashMap;
use std::sync::LazyLock;

/// `sysDescr.0`. Read, with [`OID_SYS_OBJECT_ID`], by every identity probe before anything else.
pub const OID_SYS_DESCR: &str = "1.3.6.1.2.1.1.1.0";
/// `sysObjectID.0` — the enterprise OID a device names itself with.
pub const OID_SYS_OBJECT_ID: &str = "1.3.6.1.2.1.1.2.0";
/// `sysName.0` — the name the device gives itself. Read beside the two above so a node's name can
/// follow it (ADR-208); nothing here derives a version from it.
pub const OID_SYS_NAME: &str = "1.3.6.1.2.1.1.5.0";
/// The longest version this product keeps. A longer one is cut, never refused: a device that
/// reports a paragraph still has a version worth showing, and refusing would read as "unknown".
pub const OS_VERSION_MAX_CHARS: usize = 128;

/// The further OIDs one device's version may be in, split by how the poller has to read them: the
/// SNMP string readers drop integers, and the numeric GET drops strings.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Reads {
    pub strings: Vec<&'static str>,
    pub integers: Vec<&'static str>,
    /// Table columns read whole — every row, whatever its type. For a table whose row index is the
    /// device's own and whose wanted row is chosen by another column's value (Huawei's
    /// `hwPatchTable`, ADR-138 Inc.2), so no instance can be named in advance.
    pub columns: Vec<&'static str>,
}

impl Reads {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.strings.is_empty() && self.integers.is_empty() && self.columns.is_empty()
    }
}

/// What came back for a [`Reads`], keyed by instance OID. A value the device did not return is
/// simply absent. The rows of a walked column land here too, as `column.instance` with the
/// instance unfolded, in whichever map their type belongs to.
#[derive(Debug, Default, Clone)]
pub struct Answers {
    pub strings: HashMap<String, String>,
    pub integers: HashMap<String, i64>,
    /// A column in [`Reads::columns`] did not answer to its end — it errored, timed out, or the walk
    /// stopped before reaching it. `false`, the default, is every walked column heard out (or none
    /// asked). A row that walks a column then resolves to **nothing** rather than to what the
    /// half-table suggests: rows paired across columns cannot tell a missing state row from a patch
    /// that is not running, and a bare version would overwrite the patched one stored from the last
    /// read (ADR-138 Increment 3).
    pub unanswered_columns: bool,
}

/// One condition a row recognises a device by.
#[derive(Debug, Clone, Copy)]
enum Match {
    /// `sysObjectID` starts with this — LibreNMS's prefix verbatim, without its leading dot. Some end
    /// in `.` and some do not; that is LibreNMS's choice and it is kept, because the fixtures were
    /// detected with it.
    ObjectId(&'static str),
    /// `sysDescr` contains this text (case-sensitive, as LibreNMS's detection strings are).
    Descr(&'static str),
    /// `sysDescr` starts with this text (LibreNMS's `^…` detection patterns that are plain text).
    DescrStarts(&'static str),
    /// `sysDescr` matches this pattern — for the detection patterns that are not plain text.
    DescrPattern(&'static str),
    /// Both at once: `sysObjectID` starts with the prefix **and** `sysDescr` matches the pattern
    /// (LibreNMS's discovery groups that list the two together).
    ObjectIdAndDescrPattern(&'static str, &'static str),
}

/// One value inside a [`Source::Joined`].
#[derive(Debug, Clone, Copy)]
enum Part {
    Str(&'static str),
    Int(&'static str),
}

/// One place a row's version may be.
#[derive(Debug, Clone, Copy)]
enum Source {
    /// The string at an instance OID, as it is.
    Str(&'static str),
    /// The string at an instance OID, cut by `pattern` and rebuilt from `template` (`${version}`).
    StrCut(&'static str, &'static str, &'static str),
    /// The string at `oid`, but only when the integer at `gate` equals `equals` — Cisco IOS takes
    /// `entPhysicalSoftwareRev.1` only when row 1 is the chassis (`entPhysicalContainedIn.1 == 0`).
    StrGated {
        oid: &'static str,
        gate: &'static str,
        equals: i64,
    },
    /// A pattern over `sysDescr`, rebuilt from `template`.
    Descr(&'static str, &'static str),
    /// As [`Source::Descr`], keeping only the first line of what it built (Cisco IOS pattern 4).
    DescrFirstLine(&'static str, &'static str),
    /// Several instance OIDs put into `template` by position (`{0}.{1}.{2}`) — used when at least
    /// one of them is non-empty, exactly as LibreNMS's `{{ … }}` templates are.
    Joined(&'static [Part], &'static str),
    /// Huawei VRP: `Version x` from `sysDescr`, followed by ` (Vnnn…)` when `sysDescr` names a
    /// release (`LibreNMS/OS/Vrp.php`). Its own variant because it composes two patterns and is
    /// **nothing** when the first misses, even if the second hits.
    HuaweiVrp,
    /// The inner source's version followed by ` [<patch>]`, when HUAWEI-SYS-MAN-MIB's
    /// `hwPatchTable` has a row whose `hwPatchOperateState` is `patchRunning(1)`. A patch that is
    /// loaded but not running is not shown, and nothing from the inner source means nothing at
    /// all, patch or not (ADR-138 Inc.2).
    PlusRunningPatch(&'static Source),
}

const VRP_VERSION: &str = r"Version (\S+)";
const VRP_RELEASE: &str = r"\((?<hardware>[^)]+) (?<version>V[0-9]{3}R[0-9]{3}[0-9A-Z]+)";

/// One OS family: how it is recognised, where its version is, and which LibreNMS file said so.
// `os` and `origin` are read by the tests only — which row a fixture must land on, and provenance
// kept as data so the test demanding every row name its source cannot be satisfied by a comment
// someone forgot to write. Neither is ever a runtime decision.
#[cfg_attr(not(test), allow(dead_code))]
struct Row {
    /// LibreNMS's names for the OS families this row covers, which is how the fixtures are named.
    os: &'static [&'static str],
    /// The LibreNMS file(s) this row was copied from.
    origin: &'static str,
    /// The row applies when any of these match…
    when: &'static [Match],
    /// …and none of these do (LibreNMS's `_except`).
    unless: &'static [Match],
    sources: &'static [Source],
    /// Where the device keeps its own model name and serial number, when the LibreNMS file this
    /// row was copied from names them (`hardware:` / `serial:`). `None` on most rows, and written
    /// out on every one so a new row has to answer the question (ADR-147 Increment 6).
    chassis: Option<Chassis>,
}

/// Two string instance OIDs: the device's model name and its serial number (ADR-147 Increment 6).
///
/// For a device whose ENTITY-MIB cannot say which row is the chassis — Cisco AireOS lists its access
/// points beside itself and has no `entPhysicalClass` column — so the vendor's own recipe names the
/// row instead. The serial is a fallback only: the poller uses it when the chassis rule found
/// nothing ([`resolve_chassis`]).
#[derive(Debug, Clone, Copy)]
struct Chassis {
    model: &'static str,
    serial: &'static str,
}

/// `entPhysicalModelName.1` — the part number of ENTITY-MIB row 1.
const ENT_PHYSICAL_MODEL_NAME_1: &str = "1.3.6.1.2.1.47.1.1.1.1.13.1";
/// `entPhysicalSerialNum.1` — the serial number of ENTITY-MIB row 1.
const ENT_PHYSICAL_SERIAL_NUM_1: &str = "1.3.6.1.2.1.47.1.1.1.1.11.1";

/// Enterprise-prefix shorthand, so a row reads as the part that differs.
macro_rules! ent {
    ($suffix:literal) => {
        concat!("1.3.6.1.4.1.", $suffix)
    };
}

/// `entPhysicalSoftwareRev.<index>` — see the module doc before adding one.
macro_rules! ent_software_rev {
    ($index:literal) => {
        concat!("1.3.6.1.2.1.47.1.1.1.1.10.", $index)
    };
}

/// `hwPatchVersion` — column 4 of HUAWEI-SYS-MAN-MIB's `hwPatchTable`, indexed by slot and patch.
const HW_PATCH_VERSION: &str = ent!("2011.5.25.19.1.8.5.1.1.4");
/// `hwPatchOperateState` — column 14 of the same table.
const HW_PATCH_OPERATE_STATE: &str = ent!("2011.5.25.19.1.8.5.1.1.14");
/// `hwPatchOperateState`'s `patchRunning(1)`.
const HW_PATCH_RUNNING: i64 = 1;

/// Cisco's four `sysDescr` patterns (`LibreNMS/OS/Shared/Cisco.php:112-121`), tried in order.
const CISCO_IOS_1: &str =
    r"^Cisco IOS Software, .+? Software \([^\-]+-([^\-]+)-\w\),.+?Version ([^, ]+)";
const CISCO_IOS_2: &str = r"Cisco Internetwork Operating System Software\s+IOS \(tm\) [^ ]+ Software \([^\-]+-([^\-]+)-\w\),.+?Version ([^, ]+)";
const CISCO_IOS_3: &str =
    r"^Cisco IOS Software \[([^\]]+)\],.+Software \(([^\)]+)\), Version ([^, ]+)";
// PHP writes `(\, )?`; the escaped comma is a plain comma in PCRE and is spelled plainly here.
const CISCO_IOS_4: &str = r"^Cisco IOS Software.*?, .+? Software(, )?([\s\w\d]+)? \([^\-]+-([\w\d]+)-\w\), Version ([^,]+)";

static ROWS: &[Row] = &[
    Row {
        os: &["nxos"],
        origin: "resources/definitions/os_discovery/nxos.yaml",
        when: &[Match::Descr("NX-OS(tm)"), Match::Descr("Cisco NX-OS")],
        unless: &[Match::Descr("Cisco NX-OS(tm) ucs")],
        // No `sysDescr` fallback: LibreNMS never parses "Version x" for NX-OS, and four of its six
        // NX-OS recordings have no version at all.
        sources: &[
            Source::Str(ent_software_rev!("22")),
            Source::Str(ent_software_rev!("24")),
        ],
        chassis: None,
    },
    Row {
        os: &["asa"],
        origin: "resources/definitions/os_discovery/asa.yaml",
        when: &[
            Match::DescrStarts("Cisco Adaptive Security Appliance"),
            Match::DescrStarts("Cisco Industrial Security Appliance"),
        ],
        unless: &[],
        sources: &[
            Source::Str(ent_software_rev!("1")),
            Source::Str(ent_software_rev!("4")),
            Source::Descr(r"Version (?<version>.*)", "${version}"),
        ],
        chassis: None,
    },
    Row {
        os: &["ftd"],
        origin: "resources/definitions/os_discovery/ftd.yaml",
        when: &[
            Match::ObjectId(ent!("9.1.1902")),
            Match::ObjectId(ent!("9.1.2313")),
            Match::ObjectId(ent!("9.1.2315")),
            Match::ObjectId(ent!("9.1.2319")),
            Match::ObjectId(ent!("9.1.2404")),
            Match::ObjectId(ent!("9.1.2405")),
            Match::ObjectId(ent!("9.1.2406")),
            Match::ObjectId(ent!("9.1.2407")),
            Match::ObjectId(ent!("9.1.2409")),
            Match::ObjectId(ent!("9.1.2483")),
            Match::ObjectId(ent!("9.1.2662")),
            Match::ObjectId(ent!("9.1.2663")),
            Match::ObjectId(ent!("9.1.2991")),
            Match::ObjectId(ent!("9.1.2774")),
            Match::ObjectId(ent!("9.1.2775")),
            Match::ObjectId(ent!("9.1.2295")),
            Match::ObjectId(ent!("9.1.2294")),
            Match::ObjectId(ent!("9.1.2778")),
            Match::ObjectId(ent!("9.1.2870")),
            Match::ObjectId(ent!("9.1.3041")),
            Match::ObjectId(ent!("9.1.3053")),
            Match::ObjectId(ent!("9.1.3054")),
            Match::ObjectId(ent!("9.1.3055")),
            Match::ObjectId(ent!("9.1.3056")),
            Match::ObjectId(ent!("9.1.3057")),
            Match::ObjectId(ent!("9.1.3166")),
            Match::ObjectId(ent!("9.1.3257")),
            Match::ObjectId(ent!("9.1.3305")),
            Match::ObjectId(ent!("9.1.3043")),
        ],
        unless: &[],
        sources: &[
            Source::Str(ent_software_rev!("1")),
            Source::Str(ent_software_rev!("4")),
            Source::Str(ent_software_rev!("10")),
            Source::Descr(r"Version (?<version>[^,]+)", "${version}"),
        ],
        chassis: None,
    },
    Row {
        os: &["iosxr"],
        origin: "LibreNMS/OS/Iosxr.php",
        when: &[Match::Descr("IOS XR")],
        unless: &[],
        sources: &[
            Source::Str(ent_software_rev!("1")),
            Source::Descr(
                r"^Cisco IOS XR Software \(Cisco ([^\)]+)\),\s+Version ([^\[]+)\[([^\]]+)\]",
                "${2}",
            ),
            Source::Descr(
                r"^Cisco IOS XR Software \(([^\)]+)\),\s+Version\s+([^\s]+)",
                "${2}",
            ),
        ],
        chassis: None,
    },
    Row {
        os: &["ciscowlc"],
        origin: "resources/definitions/os_discovery/ciscowlc.yaml",
        when: &[
            Match::Descr("Cisco Controller"),
            Match::Descr("Cisco Business Wireless"),
        ],
        unless: &[],
        sources: &[Source::Str(ent_software_rev!("1"))],
        // The same file's `hardware` and `serial`. Not its `entPhysicalName.1` fallback for the
        // model: on AireOS that row is named `Chassis`, which is not a model (ADR-147 decision 25).
        chassis: Some(Chassis {
            model: ENT_PHYSICAL_MODEL_NAME_1,
            serial: ENT_PHYSICAL_SERIAL_NUM_1,
        }),
    },
    Row {
        os: &["ios", "iosxe"],
        origin: "LibreNMS/OS/Shared/Cisco.php (discoverOS) + os_detection/ios.yaml, iosxe.yaml",
        when: &[
            Match::Descr("Cisco Internetwork Operating System Software"),
            Match::Descr("IOS (tm)"),
            Match::Descr("Cisco IOS Software"),
            Match::Descr("Global Site Selector"),
            Match::Descr("IOS-XE"),
            Match::Descr("IOSXE"),
            Match::Descr("LINUX_IOSD"),
            Match::Descr("CAT3K_CAA"),
            Match::ObjectId(ent!("9.1.2330")),
            Match::ObjectId(ent!("9.1.2331")),
            Match::ObjectId(ent!("9.1.2332")),
            Match::ObjectId(ent!("9.1.2333")),
            Match::ObjectId(ent!("9.1.2683")),
            Match::ObjectId(ent!("9.1.2684")),
            Match::ObjectId(ent!("9.1.2685")),
            Match::ObjectId(ent!("9.1.2686")),
            Match::ObjectId(ent!("9.1.2687")),
        ],
        unless: &[],
        sources: &[
            Source::StrGated {
                oid: ent_software_rev!("1"),
                gate: "1.3.6.1.2.1.47.1.1.1.1.4.1",
                equals: 0,
            },
            Source::Descr(CISCO_IOS_1, "${2}"),
            Source::Descr(CISCO_IOS_2, "${2}"),
            // The image name and the version, e.g. `X86_64_LINUX_IOSD-UNIVERSALK9-M 17.12.3`.
            Source::Descr(CISCO_IOS_3, "${2} ${3}"),
            Source::DescrFirstLine(CISCO_IOS_4, "${4}"),
        ],
        chassis: None,
    },
    Row {
        os: &["junos"],
        origin: "LibreNMS/OS/Junos.php",
        when: &[
            Match::ObjectId(ent!("2636")),
            Match::Descr("kernel JUNOS"),
            Match::Descr("kernel Junos"),
        ],
        unless: &[],
        sources: &[
            // jnxVirtualChassisMemberSWVersion.0 — member 0 of a virtual chassis.
            Source::Str(ent!("2636.3.40.1.4.1.1.1.5.0")),
            // hrSWInstalledName.1 on Junos Evolved, .2 on Junos.
            Source::StrCut("1.3.6.1.2.1.25.6.3.1.2.1", r"^junos-evo.*?(\d+\.\d+.*)$", "${1}"),
            Source::StrCut("1.3.6.1.2.1.25.6.3.1.2.2", r"^JUNOS.*\[([^\]]+)\]", "${1}"),
            Source::Descr(
                r"Juniper Networks, Inc. (?<hardware>\S+) .* kernel JUNOS (?<version>[^, ]+)[, ]",
                "${version}",
            ),
        ],
        chassis: None,
    },
    Row {
        os: &["vrp"],
        origin: "resources/definitions/os_discovery/vrp.yaml + LibreNMS/OS/Vrp.php (the patch from the running hwPatchTable row, not its GETNEXT)",
        when: &[
            Match::Descr("VRP (R) Software"),
            Match::Descr("VRP Software Version"),
            Match::Descr("Software Version VRP"),
            Match::Descr("Versatile Routing Platform Software"),
        ],
        unless: &[],
        sources: &[Source::PlusRunningPatch(&Source::HuaweiVrp)],
        chassis: None,
    },
    Row {
        os: &["yunshan"],
        origin: "resources/definitions/os_detection/yunshan.yaml + os_discovery/yunshan.yaml (sysDescr_regex); the patch as for vrp",
        // Below VRP on purpose: `2011.2.23` is also where VRP switches name themselves (`vrp_5720`
        // is `2011.2.23.291`), and that row claims them by `sysDescr`. The `sysDescr` match is
        // Yagra's own — a USG firewall on YunShan OS is `2011.2.321…`, outside LibreNMS's prefix,
        // so LibreNMS would not recognise it at all (ADR-138 Inc.2).
        when: &[
            Match::ObjectId(ent!("2011.2.23")),
            Match::Descr("Huawei YunShan OS"),
        ],
        unless: &[],
        sources: &[Source::PlusRunningPatch(&Source::Descr(
            VRP_RELEASE,
            "${version}",
        ))],
        chassis: None,
    },
    Row {
        os: &["fortigate"],
        origin: "resources/definitions/os_discovery/fortigate.yaml (FORTINET-FORTIGATE-MIB::fgSysVersion.0)",
        when: &[
            Match::ObjectId(ent!("12356.15")),
            Match::ObjectId(ent!("12356.101.1")),
        ],
        unless: &[],
        sources: &[Source::Str(ent!("12356.101.4.1.1.0"))],
        chassis: None,
    },
    Row {
        os: &["arista_eos"],
        origin: "resources/definitions/os_discovery/arista_eos.yaml",
        when: &[Match::ObjectId(ent!("30065.1"))],
        unless: &[],
        sources: &[Source::Descr(
            r" version (?<version>.+) running on .+ (?<hardware>\S+)$",
            "${version}",
        )],
        chassis: None,
    },
    Row {
        os: &["routeros"],
        origin: "resources/definitions/os_discovery/routeros.yaml (MIKROTIK-MIB::mtxrLicVersion.0)",
        when: &[Match::ObjectId(ent!("14988.1"))],
        unless: &[],
        sources: &[Source::Str(ent!("14988.1.1.4.4.0"))],
        chassis: None,
    },
    Row {
        os: &["panos"],
        origin: "resources/definitions/os_discovery/panos.yaml (PAN-COMMON-MIB::panSysSwVersion.0)",
        when: &[Match::Descr("Palo Alto Networks")],
        unless: &[],
        sources: &[Source::Str(ent!("25461.2.1.2.1.1.0"))],
        chassis: None,
    },
    Row {
        os: &["gaia"],
        origin: "resources/definitions/os_discovery/gaia.yaml (CHECKPOINT-MIB::svnVersion.0)",
        // LibreNMS also detects Gaia on net-snmp's `8072.3.2.10` behind an extra GET; that form
        // is not copied (a generic Linux host is out of scope, ADR-138 decision 6).
        when: &[
            Match::ObjectId(ent!("2620.1.6.123.1")),
            Match::ObjectId(ent!("2620.1.1")),
        ],
        unless: &[],
        sources: &[Source::Str(ent!("2620.1.6.4.1.0"))],
        chassis: None,
    },
    Row {
        os: &["f5"],
        origin: "resources/definitions/os_discovery/f5.yaml (F5-BIGIP-SYSTEM-MIB::sysProductVersion.0)",
        when: &[Match::ObjectId(ent!("3375.2.1"))],
        unless: &[],
        sources: &[Source::Str(ent!("3375.2.1.4.2.0"))],
        chassis: None,
    },
    Row {
        os: &["netscaler"],
        origin: "resources/definitions/os_discovery/netscaler.yaml (NS-ROOT-MIB::sysBuildVersion.0)",
        when: &[
            Match::ObjectId(ent!("5951.1")),
            Match::ObjectId(ent!("5951.6")),
        ],
        unless: &[],
        sources: &[Source::StrCut(
            ent!("5951.4.1.1.1.0"),
            r"NetScaler (?<version>[^:]+): (?<features>[^,]+),",
            "${version}",
        )],
        chassis: None,
    },
    Row {
        os: &["acos"],
        origin: "resources/definitions/os_discovery/acos.yaml (A10-AX-MIB::axSysPrimaryVersionOnDisk.0)",
        when: &[Match::ObjectId(ent!("22610.1.3"))],
        unless: &[],
        // ⚠️ "Primary version on disk" — what the device will boot, not necessarily what it runs.
        sources: &[
            Source::Str(ent!("22610.2.4.1.1.1.0")),
            Source::Descr(r"(?<hardware>\S+( TPS)?), ACOS (?<version>[^,]+)", "${version}"),
        ],
        chassis: None,
    },
    Row {
        os: &["arubaos-cx"],
        origin: "resources/definitions/os_discovery/arubaos-cx.yaml",
        when: &[Match::ObjectId(ent!("47196.4.1.1.1"))],
        unless: &[],
        // LibreNMS applies all three patterns and the last match wins; here the same answer is
        // spelled first-match-wins by listing them in reverse.
        sources: &[
            Source::Str(ent_software_rev!("1")),
            Source::Str(ent_software_rev!("101001")),
            Source::Descr(r"(?<version>\D{2}\.\d{2}\.\d{2}\.\d{4})", "${version}"),
            Source::Descr(
                r" (?<hardware>\d{4,}) (?<version>\D{2}\.\d{2}\.\d{2}\.\d{4})",
                "${version}",
            ),
            Source::Descr(
                r" (?<hardware>\d{4,}.*) Swch (?<version>\D{2}\.\d{2}\.\d{2}\.\d{4})",
                "${version}",
            ),
        ],
        chassis: None,
    },
    Row {
        os: &["arubaos"],
        origin: "resources/definitions/os_discovery/arubaos.yaml",
        // Above PowerConnect and DNOS on purpose: Dell's W-series controllers run ArubaOS under
        // Dell's `674.10895.` enterprise number, and LibreNMS recognises them by `sysDescr`.
        when: &[
            Match::ObjectId(ent!("14823.")),
            Match::ObjectId(ent!("6486.800.1.1.2.2.2.")),
            Match::Descr("ArubaOS"),
        ],
        unless: &[
            Match::ObjectId(ent!("14823.1.2")),
            Match::ObjectId(ent!("14823.1.6")),
        ],
        sources: &[Source::Descr(
            r"(\(MODEL: (?<hardware>.+)\),)? Version (?<version>\S+)",
            "${version}",
        )],
        chassis: None,
    },
    Row {
        os: &["comware"],
        origin: "resources/definitions/os_discovery/comware.yaml",
        when: &[Match::ObjectId(ent!("25506."))],
        unless: &[],
        sources: &[Source::Descr(
            r"Version (?<version>[0-9.]+).*(Release|ESS) (?<features>[R0-9P]+).*[\n ](HPE |HPE FF |HP |H3C )(?<hardware>.*)[\r ][\n ]",
            "${version}",
        )],
        chassis: None,
    },
    // ADR-273. Not copied from LibreNMS: measured on a 2530-24G, whose sysDescr is
    // `HP J9776A 2530-24G Switch, revision YA.16.02.0012, ROM YA.15.19 (...)`. The version is the
    // four-part number after `revision`, and the ROM version after it is the boot loader's.
    Row {
        os: &["procurve"],
        origin: "measured on a lab deployment's HP 2530 (ADR-273)",
        // ADR-273 Inc.2: a stack (a 2920 pair) answers from the stacking branch, `.8.5.3`.
        when: &[
            Match::ObjectId(ent!("11.2.3.7.11.")),
            Match::ObjectId(ent!("11.2.3.7.8.5.")),
        ],
        unless: &[],
        sources: &[Source::Descr(
            r"revision (?<version>[A-Z]{2}\.\d{2}\.\d{2}\.\d{4})",
            "${version}",
        )],
        chassis: None,
    },
    Row {
        os: &["dnos"],
        origin: "resources/definitions/os_discovery/dnos.yaml",
        when: &[Match::ObjectId(ent!("6027.1."))],
        unless: &[
            Match::Descr("Force10 Operating System"),
            Match::Descr("Force10 Networks Real Time Operating System Softw"),
        ],
        sources: &[
            Source::Str(ent!("674.10895.3000.1.2.100.4.0")),
            Source::Str(ent!("6027.3.26.1.3.4.1.10.1")),
            Source::Descr(r"Software Version: (?<version>\S+)", "${version}"),
        ],
        chassis: None,
    },
    Row {
        os: &["powerconnect"],
        origin: "resources/definitions/os_discovery/powerconnect.yaml",
        when: &[Match::ObjectId(ent!("674.10895"))],
        unless: &[],
        sources: &[
            Source::Str(ent!("674.10895.3000.1.2.100.4.0")),
            Source::Descr(
                r"(?<hardware>(Power[Cc]onnect |Dell Networking |Dell EMC Networking )?[A-Z]?\d{2,}[A-Z\-]*)(, (?<version>\d+\.[\d.]+))?",
                "${version}",
            ),
        ],
        chassis: None,
    },
    Row {
        os: &["xos"],
        origin: "resources/definitions/os_discovery/xos.yaml",
        when: &[Match::ObjectId(ent!("1916.2."))],
        unless: &[],
        sources: &[Source::Descr(
            r"(\((?<hardware>[^)]+)\))? version (?<version>[\d.]+) (?<features>\S+)",
            "${version}",
        )],
        chassis: None,
    },
    Row {
        os: &["ironware"],
        origin: "resources/definitions/os_discovery/ironware.yaml",
        when: &[Match::Descr("IronWare")],
        unless: &[],
        sources: &[
            Source::Str(ent!("1991.1.1.2.1.11.0")),
            Source::Descr(r"IronWare Version V(?<version>.*) Compiled on", "${version}"),
        ],
        chassis: None,
    },
    Row {
        os: &["ruckuswireless", "ruckuswireless-unleashed"],
        origin: "resources/definitions/os_discovery/ruckuswireless.yaml + ruckuswireless-unleashed.yaml",
        // One row for two families, because they cannot be told apart by what an identity probe
        // reads first: both use `25053.3.1.5.15`, and LibreNMS separates them with an extra GET
        // (`…1.2.1.1.1.1.9.0` starts with "ZD"). Each answers only its own MIB, so trying the
        // ZoneDirector objects and then the Unleashed ones lands on the same answer.
        when: &[
            Match::ObjectId(ent!("25053.3.1.5")),
            Match::DescrPattern(r"^Ruckus Wireless R\d{3}"),
        ],
        unless: &[],
        sources: &[
            Source::Joined(
                &[
                    Part::Str(ent!("25053.1.2.1.1.1.1.18.0")),
                    Part::Str(ent!("25053.1.2.1.1.1.1.20.0")),
                ],
                "{0} ({1})",
            ),
            Source::Joined(
                &[
                    Part::Str(ent!("25053.1.15.1.1.1.1.18.0")),
                    Part::Str(ent!("25053.1.15.1.1.1.1.20.0")),
                ],
                "{0} ({1})",
            ),
        ],
        chassis: None,
    },
    Row {
        os: &["timos"],
        origin: "resources/definitions/os_discovery/timos.yaml (TIMETRA-SYSTEM-MIB sgiSw*)",
        when: &[Match::ObjectId(ent!("6527."))],
        unless: &[],
        // Major and minor are Gauge32, which is why this row needs the numeric reader.
        sources: &[Source::Joined(
            &[
                Part::Int(ent!("6527.3.1.2.1.1.5.0")),
                Part::Int(ent!("6527.3.1.2.1.1.6.0")),
                Part::Str(ent!("6527.3.1.2.1.1.7.0")),
            ],
            "{0}.{1}.{2}",
        )],
        chassis: None,
    },
    Row {
        os: &["aos6"],
        origin: "resources/definitions/os_discovery/aos6.yaml",
        when: &[Match::ObjectId(ent!("6486.800.1.1.2.1."))],
        unless: &[],
        sources: &[Source::Descr(
            r"(?<hardware>OS\S*)? ?(?<version>\d+\.\d+\.\S*)",
            "${version}",
        )],
        chassis: None,
    },
    Row {
        os: &["aos7"],
        origin: "resources/definitions/os_discovery/aos7.yaml",
        when: &[Match::ObjectId(ent!("6486.801."))],
        unless: &[],
        sources: &[Source::Descr(
            r"(?<hardware>OS\S+)? ?(?<version>\d+\.\d+\.\S+)",
            "${version}",
        )],
        chassis: None,
    },
    Row {
        os: &["edgeos"],
        origin: "resources/definitions/os_discovery/edgeos.yaml",
        when: &[Match::ObjectId(ent!("41112.1.5"))],
        unless: &[],
        sources: &[
            Source::Str(ent!("41112.1.5.1.3.0")),
            Source::Descr(r"v(?<version>\d+\.\d+\.\d+)", "${version}"),
        ],
        chassis: None,
    },
    Row {
        os: &["zynos"],
        origin: "LibreNMS/OS/Shared/Zyxel.php (sysSwVersionString.0, before \" | \")",
        when: &[Match::ObjectId(ent!("890"))],
        unless: &[],
        sources: &[Source::StrCut(
            ent!("890.1.15.3.1.6.0"),
            r"^(?<version>.*?)(?: \| |$)",
            "${version}",
        )],
        chassis: None,
    },
    Row {
        os: &["netgear"],
        origin: "resources/definitions/os_discovery/netgear.yaml",
        when: &[
            Match::ObjectId(ent!("4526")),
            Match::ObjectId(ent!("89.1.1.1.3.6.1.4.1.4526.100.4")),
            Match::Descr("ProSafe"),
        ],
        unless: &[],
        sources: &[
            Source::Str(ent_software_rev!("1")),
            Source::Descr(r"^(?<hardware>\S+) .*, (?<version>[\d.]+),", "${version}"),
        ],
        chassis: None,
    },
    Row {
        os: &["dlink"],
        origin: "resources/definitions/os_discovery/dlink.yaml",
        when: &[Match::ObjectId(ent!("171.10."))],
        unless: &[Match::ObjectId(ent!("171.10.37."))],
        sources: &[
            Source::Str(ent!("171.14.5.1.8.1.3.1")),
            Source::Str("1.3.6.1.2.1.16.19.2.0"),
            Source::Str(ent!("171.12.11.1.9.4.1.11.1")),
            Source::Descr(r"(D-Link )?(?<hardware>\S+) (?<version>[0-9.]+)?", "${version}"),
        ],
        chassis: None,
    },
    Row {
        os: &["jetstream"],
        origin: "resources/definitions/os_discovery/jetstream.yaml (TPLINK-SYSINFO-MIB::tpSysInfoSwVersion.0)",
        // Above the generic TP-Link row: `11863.` is a prefix of this one.
        when: &[Match::ObjectId(ent!("11863.5.")), Match::Descr("JetStream")],
        unless: &[],
        sources: &[Source::Str(ent!("11863.6.1.1.6.0"))],
        chassis: None,
    },
    Row {
        os: &["tplink"],
        origin: "resources/definitions/os_discovery/tplink.yaml (RMON-MIB::rmon.19.2.0)",
        when: &[
            Match::ObjectId(ent!("11863.")),
            Match::ObjectIdAndDescrPattern(ent!("16972"), r"Build \d+ Rel"),
        ],
        unless: &[],
        sources: &[Source::Str("1.3.6.1.2.1.16.19.2.0")],
        chassis: None,
    },
    Row {
        os: &["vmware-esxi"],
        origin: "resources/definitions/os_discovery/vmware-esxi.yaml (VMWARE-SYSTEM-MIB::vmwProdVersion.0)",
        when: &[Match::ObjectId(ent!("6876.4.1"))],
        unless: &[],
        sources: &[Source::Str(ent!("6876.1.2.0"))],
        chassis: None,
    },
    Row {
        os: &["netapp"],
        origin: "resources/definitions/os_discovery/netapp.yaml (NETAPP-MIB::productVersion.0)",
        when: &[Match::Descr("NetApp"), Match::Descr("NETAPP")],
        unless: &[],
        sources: &[Source::StrCut(
            ent!("789.1.1.2.0"),
            r"NetApp Release (?<version>.*?):",
            "${version}",
        )],
        chassis: None,
    },
    Row {
        os: &["gaia", "dsm"],
        origin: "resources/definitions/os_discovery/gaia.yaml (CHECKPOINT-MIB::svnVersion.0) + dsm.yaml (SYNOLOGY-SYSTEM-MIB::version.0)",
        // Last, because it is the broadest: an appliance built on Linux and net-snmp. LibreNMS tells
        // a Check Point (`8072.3.2.10` whose `osName.0` says Gaia) and a Synology (`Linux ` whose
        // `systemStatus.0` answers) apart with an extra GET each. Here the version objects are that
        // test — each answers only on its own vendor — so a plain Linux host costs two reads an
        // hour and resolves to nothing (ADR-138 decision 6: a kernel version is not shown).
        when: &[
            Match::ObjectId(ent!("8072.3.2.10")),
            Match::DescrStarts("Linux "),
        ],
        unless: &[],
        sources: &[
            Source::Str(ent!("2620.1.6.4.1.0")),
            Source::StrCut(
                ent!("6574.1.5.3.0"),
                r"(DSM )?(?<version>\S+)",
                "${version}",
            ),
        ],
        chassis: None,
    },
];

/// Every pattern in the table, compiled once. A pattern that does not compile is left out and its
/// source never answers — `every_pattern_compiles` is what stops one shipping.
static PATTERNS: LazyLock<HashMap<&'static str, Regex>> = LazyLock::new(|| {
    all_patterns()
        .filter_map(|pattern| Regex::new(pattern).ok().map(|re| (pattern, re)))
        .collect()
});

fn all_patterns() -> impl Iterator<Item = &'static str> {
    let detection = ROWS
        .iter()
        .flat_map(|row| row.when.iter().chain(row.unless))
        .filter_map(|m| match *m {
            Match::DescrPattern(pattern) | Match::ObjectIdAndDescrPattern(_, pattern) => {
                Some(pattern)
            }
            Match::ObjectId(_) | Match::Descr(_) | Match::DescrStarts(_) => None,
        });
    let sources = ROWS
        .iter()
        .flat_map(|row| row.sources.iter())
        .flat_map(|source| source_patterns(*source));
    detection.chain(sources)
}

fn source_patterns(source: Source) -> Vec<&'static str> {
    match source {
        Source::StrCut(_, pattern, _)
        | Source::Descr(pattern, _)
        | Source::DescrFirstLine(pattern, _) => vec![pattern],
        Source::HuaweiVrp => vec![VRP_VERSION, VRP_RELEASE],
        Source::PlusRunningPatch(inner) => source_patterns(*inner),
        Source::Str(_) | Source::StrGated { .. } | Source::Joined(..) => Vec::new(),
    }
}

/// `sysDescr` as LibreNMS stores it: a trailing CR/LF and the surrounding quotes removed.
fn as_librenms_reads(sys_descr: &str) -> &str {
    sys_descr
        .trim_end_matches(['\r', '\n'])
        .trim_matches('"')
        .trim_end_matches(['\r', '\n'])
}

/// PHP's `empty()` on a string, which is what the recorded answers were decided with.
fn php_empty(value: &str) -> bool {
    value.is_empty() || value == "0"
}

fn matches(m: Match, sys_object_id: &str, sys_descr: &str) -> bool {
    let oid_starts = |prefix: &str| !sys_object_id.is_empty() && sys_object_id.starts_with(prefix);
    let descr_fits = |pattern: &str| {
        PATTERNS
            .get(pattern)
            .is_some_and(|re| re.is_match(sys_descr))
    };
    match m {
        Match::ObjectId(prefix) => oid_starts(prefix),
        Match::Descr(needle) => sys_descr.contains(needle),
        Match::DescrStarts(prefix) => sys_descr.starts_with(prefix),
        Match::DescrPattern(pattern) => descr_fits(pattern),
        Match::ObjectIdAndDescrPattern(prefix, pattern) => {
            oid_starts(prefix) && descr_fits(pattern)
        }
    }
}

fn row_for(sys_object_id: Option<&str>, sys_descr: Option<&str>) -> Option<&'static Row> {
    let oid = sys_object_id.unwrap_or_default().trim_start_matches('.');
    let descr = as_librenms_reads(sys_descr.unwrap_or_default());
    ROWS.iter().find(|row| {
        row.when.iter().any(|m| matches(*m, oid, descr))
            && !row.unless.iter().any(|m| matches(*m, oid, descr))
    })
}

/// The instance OIDs and whole columns, beyond `sysDescr` and `sysObjectID`, that this device's
/// version may be in — empty when the table does not know the device or keeps its version in
/// `sysDescr`.
#[must_use]
pub fn oids_to_read(sys_object_id: Option<&str>, sys_descr: Option<&str>) -> Reads {
    let mut reads = Reads::default();
    let Some(row) = row_for(sys_object_id, sys_descr) else {
        return reads;
    };
    for source in row.sources {
        add_reads(*source, &mut reads);
    }
    if let Some(chassis) = row.chassis {
        for oid in [chassis.model, chassis.serial] {
            add_reads(Source::Str(oid), &mut reads);
        }
    }
    reads
}

/// What the device says about itself at the OIDs its row's [`Chassis`] names: its model name and its
/// serial number (ADR-147 Increment 6). Both `None` for a row without one, which is most of them.
///
/// Each value is cleaned the way its own kind is — the model by [`sanitize`], the serial by
/// [`crate::serial::sanitize`] — and PHP-empty values (`""`, `"0"`) are absent, as everywhere in this
/// table. The serial is not the node's serial by itself: the poller takes it only when ENTITY-MIB's
/// chassis rule, heard out, found none.
#[must_use]
pub fn resolve_chassis(
    sys_object_id: Option<&str>,
    sys_descr: Option<&str>,
    answers: &Answers,
) -> ChassisIdentity {
    let Some(chassis) = row_for(sys_object_id, sys_descr).and_then(|row| row.chassis) else {
        return ChassisIdentity::default();
    };
    let string = |oid: &str| {
        answers
            .strings
            .get(oid)
            .map(String::as_str)
            .filter(|v| !php_empty(v))
    };
    ChassisIdentity {
        model: string(chassis.model).and_then(sanitize),
        serial: string(chassis.serial).and_then(crate::serial::sanitize),
    }
}

/// What [`resolve_chassis`] found.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ChassisIdentity {
    pub model: Option<String>,
    pub serial: Option<String>,
}

/// What one source needs read, added to `reads` without naming anything twice.
fn add_reads(source: Source, reads: &mut Reads) {
    fn add(list: &mut Vec<&'static str>, oid: &'static str) {
        if !list.contains(&oid) {
            list.push(oid);
        }
    }
    match source {
        Source::Str(oid) | Source::StrCut(oid, ..) => add(&mut reads.strings, oid),
        Source::StrGated { oid, gate, .. } => {
            add(&mut reads.strings, oid);
            add(&mut reads.integers, gate);
        }
        Source::Joined(parts, _) => {
            for part in parts {
                match *part {
                    Part::Str(oid) => add(&mut reads.strings, oid),
                    Part::Int(oid) => add(&mut reads.integers, oid),
                }
            }
        }
        Source::PlusRunningPatch(inner) => {
            add_reads(*inner, reads);
            add(&mut reads.columns, HW_PATCH_VERSION);
            add(&mut reads.columns, HW_PATCH_OPERATE_STATE);
        }
        Source::Descr(..) | Source::DescrFirstLine(..) | Source::HuaweiVrp => {}
    }
}

/// The device's OS version, from its `sysDescr`, `sysObjectID` and the [`Answers`] to
/// [`oids_to_read`]. `None` when the table does not know the device, or knows it and finds no
/// version — the two are deliberately not told apart, because to the node page they are the same
/// dash.
///
/// Also `None` when the row walks a table column and [`Answers::unanswered_columns`] says that walk
/// did not finish. `None` is what makes core keep the version it already has (ADR-138 decision 10);
/// anything built from a half-read table would replace it.
#[must_use]
pub fn resolve(
    sys_object_id: Option<&str>,
    sys_descr: Option<&str>,
    answers: &Answers,
) -> Option<String> {
    let row = row_for(sys_object_id, sys_descr)?;
    if answers.unanswered_columns && walks_a_column(row) {
        return None;
    }
    let descr = as_librenms_reads(sys_descr.unwrap_or_default());
    row.sources
        .iter()
        .find_map(|source| from_source(*source, descr, answers))
}

/// The version this device's row finds with the running-patch suffix left off — the answer
/// [`resolve`] withholds when the patch table's walk did not finish (ADR-138 Increment 4). `None`
/// for a row that walks no column: its answer never depended on a table, so [`resolve`] is already
/// the whole answer for it.
///
/// Safe to build from a half-read walk because the patch suffix is the only source that walks a
/// column, and what it wraps reads none — `only_the_patch_suffix_walks_a_column` pins that. The
/// caller must not present this as the version [`resolve`] would give: core writes it only where it
/// cannot strip a patch already stored.
#[must_use]
pub fn resolve_without_patch(
    sys_object_id: Option<&str>,
    sys_descr: Option<&str>,
    answers: &Answers,
) -> Option<String> {
    let row = row_for(sys_object_id, sys_descr)?;
    if !walks_a_column(row) {
        return None;
    }
    let descr = as_librenms_reads(sys_descr.unwrap_or_default());
    row.sources.iter().find_map(|source| match *source {
        Source::PlusRunningPatch(inner) => from_source(*inner, descr, answers),
        other => from_source(other, descr, answers),
    })
}

/// Whether any of a row's sources reads a table column whole — the reads
/// [`Answers::unanswered_columns`] speaks for. Derived from [`add_reads`] so the two cannot disagree.
fn walks_a_column(row: &Row) -> bool {
    let mut reads = Reads::default();
    for source in row.sources {
        add_reads(*source, &mut reads);
    }
    !reads.columns.is_empty()
}

fn from_source(source: Source, descr: &str, answers: &Answers) -> Option<String> {
    let string = |oid: &str| {
        answers
            .strings
            .get(oid)
            .map(String::as_str)
            .filter(|v| !php_empty(v))
    };
    match source {
        Source::Str(oid) => string(oid).and_then(sanitize),
        Source::StrCut(oid, pattern, template) => {
            string(oid).and_then(|v| expand(pattern, template, v, false))
        }
        Source::StrGated { oid, gate, equals } => {
            if answers.integers.get(gate) == Some(&equals) {
                string(oid).and_then(sanitize)
            } else {
                None
            }
        }
        Source::Descr(pattern, template) => expand(pattern, template, descr, false),
        Source::DescrFirstLine(pattern, template) => expand(pattern, template, descr, true),
        Source::Joined(parts, template) => {
            let values: Vec<String> = parts
                .iter()
                .map(|part| match *part {
                    Part::Str(oid) => answers.strings.get(oid).cloned().unwrap_or_default(),
                    Part::Int(oid) => answers
                        .integers
                        .get(oid)
                        .map(i64::to_string)
                        .unwrap_or_default(),
                })
                .collect();
            if values.iter().all(|v| php_empty(v)) {
                return None;
            }
            let mut out = template.to_owned();
            for (i, value) in values.iter().enumerate() {
                out = out.replace(&format!("{{{i}}}"), value);
            }
            sanitize(&out)
        }
        Source::HuaweiVrp => {
            let version = PATTERNS.get(VRP_VERSION)?.captures(descr)?.get(1)?.as_str();
            let release = PATTERNS
                .get(VRP_RELEASE)
                .and_then(|re| re.captures(descr))
                .and_then(|caps| caps.name("version"))
                .map(|m| m.as_str())
                .filter(|r| !php_empty(r));
            match release {
                Some(release) => sanitize(&format!("{version} ({release})")),
                None => sanitize(version),
            }
        }
        Source::PlusRunningPatch(inner) => {
            let version = from_source(*inner, descr, answers)?;
            match running_patch(answers) {
                Some(patch) => sanitize(&format!("{version} [{patch}]")),
                None => Some(version),
            }
        }
    }
}

/// The version of every `hwPatchTable` row whose state is running — in row order, each version
/// once, joined by `, `. `None` when no row is running, including a table that answered with no rows.
/// A row whose state did not come back is not running: nothing else says so. A walk that did not
/// finish never reaches here — [`resolve`] refuses the row first (ADR-138 Increment 3).
fn running_patch(answers: &Answers) -> Option<String> {
    let version_prefix = format!("{HW_PATCH_VERSION}.");
    let mut rows: Vec<(Vec<u32>, &str)> = answers
        .strings
        .iter()
        .filter_map(|(oid, value)| {
            let index = oid.strip_prefix(&version_prefix)?;
            let state = answers
                .integers
                .get(&format!("{HW_PATCH_OPERATE_STATE}.{index}"));
            if state != Some(&HW_PATCH_RUNNING) || php_empty(value) {
                return None;
            }
            // Ordered by the numbers, not the text: slot 128's patch 10 comes after its patch 2.
            let key = index
                .split('.')
                .map(str::parse)
                .collect::<Result<Vec<u32>, _>>()
                .ok()?;
            Some((key, value.as_str()))
        })
        .collect();
    rows.sort_unstable();
    let mut patches: Vec<&str> = Vec::new();
    for (_, value) in rows {
        if !patches.contains(&value) {
            patches.push(value);
        }
    }
    (!patches.is_empty()).then(|| patches.join(", "))
}

fn expand(pattern: &str, template: &str, text: &str, first_line: bool) -> Option<String> {
    let caps = PATTERNS.get(pattern)?.captures(text)?;
    let mut out = String::new();
    caps.expand(template, &mut out);
    if first_line {
        // `Cisco.php`: keep the first line, unless it is empty.
        if let Some(line) = out.lines().next().filter(|l| !php_empty(l)) {
            out = line.to_owned();
        }
    }
    sanitize(&out)
}

/// Make a device-supplied version safe to store and show: control characters and runs of
/// whitespace become one space, the ends are trimmed, and the result is cut at
/// [`OS_VERSION_MAX_CHARS`]. `None` when nothing is left.
///
/// Applied where the version is resolved **and again at ingest**, because core cannot assume the
/// poller that sent it is this one.
#[must_use]
pub fn sanitize(raw: &str) -> Option<String> {
    crate::text::fold_and_cap(raw, OS_VERSION_MAX_CHARS)
}

/// Split an instance OID into the column a v2c walk reads it from and its trailing index:
/// `1.3.6.1.4.1.12356.101.4.1.1.0` → (`1.3.6.1.4.1.12356.101.4.1.1`, `0`). The v2c transport's
/// scalar GET returns numbers only, so a string scalar is reached by walking its column.
#[must_use]
pub fn walk_column(instance: &str) -> Option<(&str, u32)> {
    let (column, index) = instance.rsplit_once('.')?;
    Some((column, index.parse().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn sanitize_folds_whitespace_and_control_characters() {
        assert_eq!(
            sanitize("  Version 15.0(2a)EX5,\r\n RELEASE\tSOFTWARE  ").as_deref(),
            Some("Version 15.0(2a)EX5, RELEASE SOFTWARE")
        );
        assert_eq!(sanitize(" \n\t "), None);
        assert_eq!(sanitize(""), None);
        assert_eq!(sanitize("a\u{0}b").as_deref(), Some("a b"));
    }

    #[test]
    fn sanitize_cuts_at_the_cap_on_a_character_boundary() {
        let long = "版".repeat(OS_VERSION_MAX_CHARS + 20);
        let cut = sanitize(&long).expect("a version");
        assert_eq!(cut.chars().count(), OS_VERSION_MAX_CHARS);
        // A gap exactly at the cap must not leave a trailing space behind.
        let spaced = format!("{} tail", "x".repeat(OS_VERSION_MAX_CHARS));
        assert_eq!(
            sanitize(&spaced).expect("a version"),
            "x".repeat(OS_VERSION_MAX_CHARS)
        );
        let one_short = format!("{} tail", "x".repeat(OS_VERSION_MAX_CHARS - 1));
        assert_eq!(
            sanitize(&one_short).expect("a version"),
            "x".repeat(OS_VERSION_MAX_CHARS - 1)
        );
    }

    #[test]
    fn walk_column_splits_off_the_trailing_index() {
        assert_eq!(
            walk_column("1.3.6.1.4.1.12356.101.4.1.1.0"),
            Some(("1.3.6.1.4.1.12356.101.4.1.1", 0))
        );
        assert_eq!(
            walk_column("1.3.6.1.2.1.47.1.1.1.1.10.22"),
            Some(("1.3.6.1.2.1.47.1.1.1.1.10", 22))
        );
        assert_eq!(walk_column("1"), None);
        assert_eq!(walk_column("1.3.x"), None);
    }

    #[test]
    fn an_unknown_device_asks_for_nothing_and_resolves_to_nothing() {
        let unknown = Some("1.3.6.1.4.1.99999.1.7");
        let descr = Some("Acme Widget Controller rev B");
        assert!(oids_to_read(unknown, descr).is_empty());
        assert_eq!(resolve(unknown, descr, &Answers::default()), None);
        assert_eq!(resolve(None, None, &Answers::default()), None);
    }

    /// A plain Linux host lands on the appliance row, asks for the two vendor objects, and — since
    /// neither answers — shows no version. What it must not do is show its kernel version, which
    /// `sysDescr` carries and which is not the OS version the row is named for (ADR-138 decision 6).
    #[test]
    fn a_plain_linux_host_asks_for_the_appliance_objects_and_resolves_to_nothing() {
        let net_snmp = Some("1.3.6.1.4.1.8072.3.2.10");
        let descr = Some("Linux web-01 5.15.0-91-generic #101-Ubuntu SMP x86_64");
        let reads = oids_to_read(net_snmp, descr);
        assert_eq!(
            reads.strings,
            vec!["1.3.6.1.4.1.2620.1.6.4.1.0", "1.3.6.1.4.1.6574.1.5.3.0"]
        );
        assert_eq!(resolve(net_snmp, descr, &Answers::default()), None);

        // …and a Synology, which answers its own object, does get one.
        let mut answers = Answers::default();
        answers.strings.insert(
            "1.3.6.1.4.1.6574.1.5.3.0".to_owned(),
            "DSM 7.2-64570".to_owned(),
        );
        assert_eq!(
            resolve(net_snmp, descr, &answers).as_deref(),
            Some("7.2-64570")
        );
    }

    #[test]
    fn every_pattern_compiles() {
        let broken: Vec<(&str, String)> = all_patterns()
            .filter_map(|p| Regex::new(p).err().map(|e| (p, e.to_string())))
            .collect();
        assert!(broken.is_empty(), "{broken:#?}");
        assert_eq!(
            PATTERNS.len(),
            all_patterns().collect::<BTreeSet<_>>().len()
        );
    }

    #[test]
    fn every_row_says_where_it_came_from_and_where_to_look() {
        for row in ROWS {
            assert!(!row.os.is_empty(), "a row with no OS name");
            assert!(
                !row.origin.is_empty(),
                "{:?} names no LibreNMS source",
                row.os
            );
            assert!(!row.when.is_empty(), "{:?} recognises nothing", row.os);
            assert!(!row.sources.is_empty(), "{:?} has nowhere to look", row.os);
            for m in row.when.iter().chain(row.unless) {
                if let Match::ObjectId(prefix) = m {
                    assert!(!prefix.starts_with('.'), "{:?}: {prefix}", row.os);
                }
            }
        }
        // Every instance OID a source names can be reached by the v2c walk.
        for row in ROWS {
            let mut reads = Reads::default();
            for source in row.sources {
                add_reads(*source, &mut reads);
            }
            for oid in reads.strings.iter().chain(&reads.integers) {
                assert!(walk_column(oid).is_some(), "{:?}: {oid}", row.os);
            }
        }
    }

    /// The patch suffix comes only from a row that says it is running. A loaded-but-idle patch, a
    /// row whose state did not come back, and a table that answered empty all leave the version bare
    /// — and a patch never stands in for a version the inner source did not find (ADR-138 Inc.2).
    #[test]
    fn a_huawei_patch_is_appended_only_from_a_running_row() {
        let oid = Some("1.3.6.1.4.1.2011.2.321.1.406");
        let descr = Some(
            "Huawei YunShan OS \r\nVersion 1.24.0.1 (USG V600R024C00SPC100) \r\nHUAWEI USG6530F-D \r\n",
        );
        assert_eq!(
            oids_to_read(oid, descr).columns,
            vec![HW_PATCH_VERSION, HW_PATCH_OPERATE_STATE]
        );
        fn row(answers: &mut Answers, index: &str, version: &str, state: Option<i64>) {
            answers
                .strings
                .insert(format!("{HW_PATCH_VERSION}.{index}"), version.to_owned());
            if let Some(state) = state {
                answers
                    .integers
                    .insert(format!("{HW_PATCH_OPERATE_STATE}.{index}"), state);
            }
        }
        let bare = Some("V600R024C00SPC100");
        assert_eq!(resolve(oid, descr, &Answers::default()).as_deref(), bare);

        let mut idle = Answers::default();
        row(&mut idle, "128.1", "V600R024SPH110", Some(3)); // patchDeactive
        row(&mut idle, "128.3", "V600R024SPH130", None);
        assert_eq!(resolve(oid, descr, &idle).as_deref(), bare);

        let mut running = idle.clone();
        row(&mut running, "129.2", "V600R024SPH120", Some(1));
        row(&mut running, "128.10", "V600R024SPH121", Some(1));
        row(&mut running, "128.2", "V600R024SPH120", Some(1));
        assert_eq!(
            resolve(oid, descr, &running).as_deref(),
            Some("V600R024C00SPC100 [V600R024SPH120, V600R024SPH121]")
        );

        let no_release = Some("Huawei YunShan OS \r\nHUAWEI USG6530F-D");
        assert_eq!(resolve(oid, no_release, &running), None);
    }

    /// A patch table whose walk did not finish leaves **no** version, not a bare one. A bare one
    /// would overwrite the patched value stored from the last read — ADR-138 decision 10 broken,
    /// and what both lab deployments showed (Increment 3). Only rows that walk a column are held
    /// back; a row reading named instances is not the flag's business.
    #[test]
    fn a_patch_table_that_did_not_answer_leaves_no_version() {
        let usg = Some("1.3.6.1.4.1.2011.2.321.1.406");
        let usg_descr = Some(
            "Huawei YunShan OS \r\nVersion 1.24.0.1 (USG V600R024C00SPC100) \r\nHUAWEI USG6530F-D \r\n",
        );
        let mut whole = Answers::default();
        whole.strings.insert(
            format!("{HW_PATCH_VERSION}.128.2"),
            "V600R024SPH120".to_owned(),
        );
        whole
            .integers
            .insert(format!("{HW_PATCH_OPERATE_STATE}.128.2"), 1);
        // The accepting side first: a flag that refused every Huawei would pass the rest.
        assert_eq!(
            resolve(usg, usg_descr, &whole).as_deref(),
            Some("V600R024C00SPC100 [V600R024SPH120]")
        );
        let cut = Answers {
            unanswered_columns: true,
            ..whole.clone()
        };
        assert_eq!(
            resolve(usg, usg_descr, &cut),
            None,
            "even with the running row in hand, a walk that did not finish is not trusted"
        );

        let vrp = Some("1.3.6.1.4.1.2011.2.23.291");
        let vrp_descr = Some(
            "Huawei Versatile Routing Platform Software\r\nVRP (R) software, Version 5.170 (S5720 V200R010C00SPC600)",
        );
        assert_eq!(
            resolve(vrp, vrp_descr, &Answers::default()).as_deref(),
            Some("5.170 (V200R010C00SPC600)")
        );
        let unanswered = Answers {
            unanswered_columns: true,
            ..Answers::default()
        };
        assert_eq!(resolve(vrp, vrp_descr, &unanswered), None);

        let fortigate = Some("1.3.6.1.4.1.12356.101.1.15000");
        let mut forti = Answers {
            unanswered_columns: true,
            ..Answers::default()
        };
        forti.strings.insert(
            "1.3.6.1.4.1.12356.101.4.1.1.0".to_owned(),
            "v7.2.6,build1575,230926 (GA.F)".to_owned(),
        );
        assert_eq!(
            resolve(fortigate, Some("FGT_1500D"), &forti).as_deref(),
            Some("v7.2.6,build1575,230926 (GA.F)"),
            "a row that walks no column ignores the flag"
        );
    }

    /// The PoC's AireOS controller (ADR-147 Increment 6): the shape walked from it on 2026-09-21,
    /// with made-up serials of the same form. Its ENTITY-MIB row 1 is the chassis — named `Chassis`, which is why the model does
    /// not fall back to `entPhysicalName.1` — and rows 8..56 are its seven access points, which is why
    /// the chassis rule alone cannot pick a serial.
    #[test]
    fn an_aireos_controller_names_its_model_and_serial_on_entity_row_1() {
        let wlc = Some("1.3.6.1.4.1.9.1.2427");
        let descr = Some("Cisco Controller");
        let reads = oids_to_read(wlc, descr);
        assert_eq!(
            reads.strings,
            vec![
                "1.3.6.1.2.1.47.1.1.1.1.10.1",
                ENT_PHYSICAL_MODEL_NAME_1,
                ENT_PHYSICAL_SERIAL_NUM_1,
            ],
            "the version, then the model and the serial, all from row 1"
        );
        let mut answers = Answers::default();
        for (oid, value) in [
            ("1.3.6.1.2.1.47.1.1.1.1.10.1", "8.5.140.0"),
            ("1.3.6.1.2.1.47.1.1.1.1.7.1", "Chassis"),
            (ENT_PHYSICAL_MODEL_NAME_1, "AIR-CT3504-K9"),
            (ENT_PHYSICAL_SERIAL_NUM_1, "FCW0000A0AA"),
            ("1.3.6.1.2.1.47.1.1.1.1.13.8", "AIR-AP2802I-Q-K9"),
            ("1.3.6.1.2.1.47.1.1.1.1.11.8", "FGL0000A0AB"),
        ] {
            answers.strings.insert(oid.to_owned(), value.to_owned());
        }
        assert_eq!(resolve(wlc, descr, &answers).as_deref(), Some("8.5.140.0"));
        assert_eq!(
            resolve_chassis(wlc, descr, &answers),
            ChassisIdentity {
                model: Some("AIR-CT3504-K9".to_owned()),
                serial: Some("FCW0000A0AA".to_owned()),
            }
        );
        // The same device spelled with the Airespace enterprise lands on the same row.
        assert_eq!(
            resolve_chassis(Some("1.3.6.1.4.1.14179.1.1.4.3"), descr, &answers).model,
            Some("AIR-CT3504-K9".to_owned())
        );
        // What the device did not answer, or answered PHP-empty, is absent — never a placeholder.
        let mut blank = answers.clone();
        blank
            .strings
            .insert(ENT_PHYSICAL_MODEL_NAME_1.to_owned(), "0".to_owned());
        blank.strings.remove(ENT_PHYSICAL_SERIAL_NUM_1);
        assert_eq!(
            resolve_chassis(wlc, descr, &blank),
            ChassisIdentity::default()
        );
        // Device strings are cleaned the way their own kind is.
        let mut padded = answers.clone();
        padded.strings.insert(
            ENT_PHYSICAL_SERIAL_NUM_1.to_owned(),
            " FCW0000A0AA\r\n".to_owned(),
        );
        assert_eq!(
            resolve_chassis(wlc, descr, &padded).serial.as_deref(),
            Some("FCW0000A0AA")
        );
    }

    /// A row with no [`Chassis`] asks for nothing more and resolves to nothing, whatever the device
    /// happens to answer at row 1 — the 9800, which is not an AireOS controller, among them.
    #[test]
    fn a_row_without_a_chassis_reads_and_resolves_nothing_more() {
        let c9800 = Some("1.3.6.1.4.1.9.1.2861");
        let descr = Some(
            "Cisco IOS Software [Cupertino], C9800 Software (C9800_IOSXE-K9), Version 17.9.4, RELEASE SOFTWARE (fc5)",
        );
        let reads = oids_to_read(c9800, descr);
        assert!(!reads.strings.contains(&ENT_PHYSICAL_MODEL_NAME_1));
        assert!(!reads.strings.contains(&ENT_PHYSICAL_SERIAL_NUM_1));
        let mut answers = Answers::default();
        answers.strings.insert(
            ENT_PHYSICAL_MODEL_NAME_1.to_owned(),
            "C9800-L-C-K9".to_owned(),
        );
        answers.strings.insert(
            ENT_PHYSICAL_SERIAL_NUM_1.to_owned(),
            "FOC1234X0YZ".to_owned(),
        );
        assert_eq!(
            resolve_chassis(c9800, descr, &answers),
            ChassisIdentity::default()
        );
        assert_eq!(
            resolve_chassis(None, None, &answers),
            ChassisIdentity::default()
        );
        // Only the rows that name one carry a chassis — today the one AireOS row.
        assert_eq!(
            ROWS.iter().filter(|row| row.chassis.is_some()).count(),
            1,
            "a new row naming a chassis is a decision; update this count with it"
        );
    }

    /// What [`resolve`] withholds is still there to be sent on its own (ADR-138 Increment 4): the
    /// version without the patch suffix, from exactly the walk that did not finish. The VRP 5.170
    /// `sysDescr` is the one the PoC box's S5731 returned; with `2 s` to answer, its empty patch
    /// table timed out every hour and the node never showed a version.
    #[test]
    fn a_version_without_its_patch_is_resolved_from_a_walk_that_did_not_finish() {
        let s5731 = Some("1.3.6.1.4.1.2011.2.23.693");
        let s5731_descr = Some(
            "S5731-S48T4X \r\nHuawei Versatile Routing Platform Software \r\n VRP (R) software,Version 5.170 (S5731 V200R021C00SPC100) \r\n Copyright (C) 2007 Huawei Technologies Co., Ltd.",
        );
        let unanswered = Answers {
            unanswered_columns: true,
            ..Answers::default()
        };
        assert_eq!(resolve(s5731, s5731_descr, &unanswered), None);
        assert_eq!(
            resolve_without_patch(s5731, s5731_descr, &unanswered).as_deref(),
            Some("5.170 (V200R021C00SPC100)")
        );

        // A running row in hand does not turn this into the patched answer: the walk that brought
        // it did not finish, so the suffix is left off whatever the rows say.
        let usg = Some("1.3.6.1.4.1.2011.2.321.1.406");
        let usg_descr = Some(
            "Huawei YunShan OS \r\nVersion 1.24.0.1 (USG V600R024C00SPC100) \r\nHUAWEI USG6530F-D \r\n",
        );
        let mut cut = unanswered.clone();
        cut.strings.insert(
            format!("{HW_PATCH_VERSION}.128.2"),
            "V600R024SPH120".to_owned(),
        );
        cut.integers
            .insert(format!("{HW_PATCH_OPERATE_STATE}.128.2"), HW_PATCH_RUNNING);
        assert_eq!(
            resolve_without_patch(usg, usg_descr, &cut).as_deref(),
            Some("V600R024C00SPC100")
        );

        // A row that walks no column has nothing withheld, so nothing to send on the side.
        let mut forti = Answers::default();
        forti.strings.insert(
            "1.3.6.1.4.1.12356.101.4.1.1.0".to_owned(),
            "v7.2.6,build1575,230926 (GA.F)".to_owned(),
        );
        assert_eq!(
            resolve_without_patch(
                Some("1.3.6.1.4.1.12356.101.1.15000"),
                Some("FGT_1500D"),
                &forti
            ),
            None
        );
        assert_eq!(resolve_without_patch(None, None, &unanswered), None);
    }

    /// 🚨 What makes [`resolve_without_patch`] safe to build from a walk that did not finish: the
    /// patch suffix is the only source that walks a table column, and what it wraps walks none. A
    /// future source that read its *version* from a whole column would be answered here out of
    /// half a table — this fails first.
    #[test]
    fn only_the_patch_suffix_walks_a_column() {
        let mut walking_rows = 0;
        for row in ROWS {
            if walks_a_column(row) {
                walking_rows += 1;
            }
            for source in row.sources {
                let mut reads = Reads::default();
                match *source {
                    Source::PlusRunningPatch(inner) => add_reads(*inner, &mut reads),
                    other => add_reads(other, &mut reads),
                }
                assert!(
                    reads.columns.is_empty(),
                    "{:?}: {source:?} walks {:?} for the version itself",
                    row.os,
                    reads.columns
                );
            }
        }
        // Floor: the rows this is about still exist, or the loop above proved nothing.
        assert!(walking_rows >= 2, "{walking_rows} rows walk a column");
    }

    #[test]
    fn a_cisco_ios_row_1_is_used_only_when_it_is_the_chassis() {
        let descr = Some(
            "Cisco IOS Software, C2960X Software (C2960X-UNIVERSALK9-M), Version 15.0(2a)EX5, RELEASE SOFTWARE (fc3)",
        );
        let oid = Some("1.3.6.1.4.1.9.1.1208");
        let mut answers = Answers::default();
        answers.strings.insert(
            "1.3.6.1.2.1.47.1.1.1.1.10.1".to_owned(),
            "15.2(7)E9".to_owned(),
        );
        // No gate answer ⇒ sysDescr.
        assert_eq!(
            resolve(oid, descr, &answers).as_deref(),
            Some("15.0(2a)EX5")
        );
        // Row 1 is contained in something ⇒ not the chassis ⇒ sysDescr.
        answers
            .integers
            .insert("1.3.6.1.2.1.47.1.1.1.1.4.1".to_owned(), 1001);
        assert_eq!(
            resolve(oid, descr, &answers).as_deref(),
            Some("15.0(2a)EX5")
        );
        // Row 1 is the chassis ⇒ its software revision.
        answers
            .integers
            .insert("1.3.6.1.2.1.47.1.1.1.1.4.1".to_owned(), 0);
        assert_eq!(resolve(oid, descr, &answers).as_deref(), Some("15.2(7)E9"));
    }

    /// One LibreNMS recording, trimmed by the script that wrote `testdata/os_version_fixtures.json`
    /// to the values an identity probe could read: strings (types 4/4x/6) and integers
    /// (2/65/66/67/70), and of ENTITY-MIB's software-revision column only the rows a source names.
    struct Fixture {
        name: String,
        os: String,
        lab: bool,
        sys_object_id: Option<String>,
        sys_descr: Option<String>,
        strings: HashMap<String, String>,
        integers: HashMap<String, i64>,
        checked: bool,
        expected: Option<String>,
    }

    fn fixtures() -> Vec<Fixture> {
        let raw: serde_json::Value =
            serde_json::from_str(include_str!("../testdata/os_version_fixtures.json"))
                .expect("fixture JSON");
        raw.as_array()
            .expect("an array")
            .iter()
            .map(|f| {
                let text = |k: &str| f[k].as_str().map(str::to_owned);
                Fixture {
                    name: text("name").expect("name"),
                    os: text("os").expect("os"),
                    lab: f["lab"].as_bool().unwrap_or(false),
                    sys_object_id: text("sys_object_id"),
                    sys_descr: text("sys_descr"),
                    strings: f["strings"]
                        .as_object()
                        .expect("strings")
                        .iter()
                        .map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_owned()))
                        .collect(),
                    integers: f["integers"]
                        .as_object()
                        .expect("integers")
                        .iter()
                        .map(|(k, v)| (k.clone(), v.as_i64().expect("an integer")))
                        .collect(),
                    checked: f["checked"].as_bool().expect("checked"),
                    expected: text("expected"),
                }
            })
            .collect()
    }

    /// Recordings of devices the table deliberately does not cover (ADR-138 decision 6): they must
    /// resolve to nothing, not to something a broad row happened to find.
    const UNCOVERED: &[&str] = &["linux", "eaton-mgeups", "ricoh"];

    /// Where this table knowingly answers differently from LibreNMS, and why.
    fn deviation(f: &Fixture) -> Option<(Option<String>, &'static str)> {
        match f.os.as_str() {
            // `Vrp.php` appends `[<patch>]` from a GETNEXT on `hwPatchVersion`, which on a device
            // with no patch table returns the next object instead (`[unlocked]`). Here the patch
            // comes only from a `hwPatchTable` row whose state says it is running, and none of
            // these recordings carries the state column, so each is expected bare (ADR-138 Inc.2).
            "vrp" => f
                .expected
                .as_deref()
                .and_then(|e| e.split(" [").next())
                .map(|e| (Some(e.to_owned()), "the GETNEXT patch suffix is not copied")),
            // `dnos.yaml` lists `dellNetStackUnitCodeVersion.1` as a version source and these
            // recordings carry it, yet LibreNMS's expected output is the sysDescr version. Its
            // definition, not its unexplained output, is what was copied.
            "dnos" if matches!(f.name.as_str(), "dnos" | "dnos_s4048") => Some((
                f.strings.get("1.3.6.1.4.1.6027.3.26.1.3.4.1.10.1").cloned(),
                "the YAML's OID source is honoured over LibreNMS's recorded sysDescr answer",
            )),
            _ => None,
        }
    }

    #[test]
    fn every_librenms_fixture_resolves_to_the_version_librenms_derived() {
        let fixtures = fixtures();
        let mut failures = Vec::new();
        let mut checked = 0;
        for f in &fixtures {
            let oid = f.sys_object_id.as_deref();
            let descr = f.sys_descr.as_deref();

            // Detection: the fixture lands on the row for its own OS, or on none when uncovered.
            let row = row_for(oid, descr);
            let uncovered = UNCOVERED.contains(&f.os.as_str());
            let landed = row.map(|r| r.os);
            if !uncovered && !landed.is_some_and(|os| os.contains(&f.os.as_str())) {
                failures.push(format!("{} ({}): detected as {landed:?}", f.name, f.os));
                continue;
            }

            // The device answers only what it is asked, and only what it holds.
            let reads = oids_to_read(oid, descr);
            let in_a_walked_column = |key: &str| {
                reads.columns.iter().any(|column| {
                    key.strip_prefix(column)
                        .is_some_and(|rest| rest.starts_with('.'))
                })
            };
            let answers = Answers {
                strings: f
                    .strings
                    .iter()
                    .filter(|(k, _)| reads.strings.contains(&k.as_str()) || in_a_walked_column(k))
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect(),
                integers: f
                    .integers
                    .iter()
                    .filter(|(k, _)| reads.integers.contains(&k.as_str()) || in_a_walked_column(k))
                    .map(|(k, v)| (k.clone(), *v))
                    .collect(),
                unanswered_columns: false,
            };
            let got = resolve(oid, descr, &answers);

            if uncovered {
                if got.is_some() {
                    failures.push(format!(
                        "{} ({}): uncovered but resolved {got:?}",
                        f.name, f.os
                    ));
                }
                continue;
            }
            if !f.checked {
                continue;
            }
            checked += 1;
            let want = match deviation(f) {
                Some((want, _why)) => want,
                None => f.expected.clone(),
            };
            let want = want.as_deref().and_then(sanitize);
            if got != want {
                failures.push(format!(
                    "{} ({}{}): got {got:?}, LibreNMS {:?}, want {want:?}",
                    f.name,
                    f.os,
                    if f.lab { ", LAB" } else { "" },
                    f.expected
                ));
            }
        }
        assert!(
            failures.is_empty(),
            "{} failures:\n{}",
            failures.len(),
            failures.join("\n")
        );
        // Floors, so a fixture file that stopped loading cannot pass by checking nothing.
        assert!(fixtures.len() >= 170, "{} fixtures", fixtures.len());
        assert!(checked >= 140, "{checked} checked");
    }

    /// Every row is exercised by at least one recording, and every lab device the verification box
    /// replays is in the file — those are the versions the deployment will be checked against.
    #[test]
    fn every_row_has_a_recording_and_the_lab_devices_are_all_there() {
        let fixtures = fixtures();
        let oses: BTreeSet<&str> = fixtures.iter().map(|f| f.os.as_str()).collect();
        for row in ROWS {
            assert!(
                row.os.iter().any(|os| oses.contains(os)),
                "{:?} has no recording",
                row.os
            );
        }
        assert!(
            fixtures.iter().filter(|f| f.lab).count() >= 21,
            "the lab's replayed recordings are missing from the fixture file"
        );
    }
}
