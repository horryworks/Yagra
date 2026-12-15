// SPDX-License-Identifier: AGPL-3.0-only
// What "Change address" offers and what it says about the device at the address picked (ADR-281).
//
// Pure, so the node-environment Vitest reaches it: `ChangeAddressModal.tsx` is the wiring. The
// candidates are the addresses the device itself reports on its ports (`node_l3`, ADR-157), so the
// usual move is one click; another address can still be typed. Before the save the dialog reads
// the device at the new address with the node's own credential (Rediscover), and this module says
// whether what answered is the same device.

import type { InterfaceAddress, RediscoverComparison } from '../../types/api';
import type { Phase } from '../NodeTree/rediscoverState';

/** A port, as the dialog names it: its name, and its description (ifAlias) when it has one. */
export interface PortName {
  port: string;
  alias: string | null;
}

/** One address the device reports, and the port it is on. */
export interface AddressCandidate extends PortName {
  ip: string;
}

/** The fields read from an interfaces row — structural, so a test needs no full row. */
export interface CandidatePort {
  ifindex: number;
  if_name?: string | null;
  if_alias?: string | null;
  /** IF-MIB ifOperStatus: `1` is up. Absent while the port's state has not been read. */
  oper_status?: number | null;
  addresses?: InterfaceAddress[] | null;
}

function portName(p: CandidatePort): PortName {
  const alias = p.if_alias?.trim();
  return { port: p.if_name ?? `if${p.ifindex}`, alias: alias ? alias : null };
}

/** `Fa0 · Uplink to r1`, or `Fa0` alone when the port has no description. */
export function portLabel(p: PortName): string {
  return p.alias ? `${p.port} · ${p.alias}` : p.port;
}

/**
 * The port that carries the address the node is monitored at now, or `null` when none reports it —
 * a node monitored through NAT, or one whose port addresses have not been read yet.
 */
export function portOfAddress(ports: readonly CandidatePort[], address: string): PortName | null {
  const key = canonical(address);
  const p = ports.find((r) => (r.addresses ?? []).some((a) => canonical(a.ip) === key));
  return p ? portName(p) : null;
}

/** Spelled the way the server stores it, so `2001:DB8::1` and `2001:db8::1` are one address. */
function canonical(ip: string): string {
  return ip.trim().toLowerCase();
}

/**
 * Every address the device reports, in port order, once each, without the one the node is
 * monitored at now — choosing it would change nothing — and without the ones that do not name the
 * device from a poller (see {@link monitorable}). A port known to be down offers none of its
 * addresses: nothing answers there, and opening the dialog would read the first candidate at once.
 * A port whose state has not been read yet is offered — nothing says it is down.
 */
export function addressCandidates(
  ports: readonly CandidatePort[],
  current: string,
): AddressCandidate[] {
  const seen = new Set([canonical(current)]);
  const out: AddressCandidate[] = [];
  for (const p of ports) {
    if (p.oper_status != null && p.oper_status !== 1) continue;
    for (const a of p.addresses ?? []) {
      const key = canonical(a.ip);
      if (seen.has(key) || typedAddress(a.ip) === null) continue;
      seen.add(key);
      out.push({ ip: a.ip, ...portName(p) });
    }
  }
  return out;
}

function isIpv4(s: string): boolean {
  const parts = s.split('.');
  return (
    parts.length === 4 &&
    parts.every((p) => /^\d{1,3}$/.test(p) && Number(p) <= 255)
  );
}

function isIpv6(s: string): boolean {
  if (!s.includes(':') || !/^[0-9a-fA-F:.]+$/.test(s)) return false;
  try {
    // The WHATWG parser is the one IPv6 grammar the browser already has.
    return new URL(`http://[${s}]/`).hostname.length > 2;
  } catch {
    return false;
  }
}

/** The four octets of a dotted IPv4 address already checked by `isIpv4`. */
function octets(s: string): number[] {
  return s.split('.').map(Number);
}

/**
 * Whether an address names one device from a poller — the rule `api/nodes.rs::monitorable` holds
 * on the server (ADR-281). Not the unspecified address (how "no address" is stored, ADR-175), not
 * a loopback (the poller would ask itself; a device reports `127.0.0.1` on its `InLoopBack0`), not
 * link-local, not multicast. An IPv4 address written IPv6-mapped is judged as IPv4.
 */
function monitorable(s: string): boolean {
  if (isIpv4(s)) {
    const [a, b] = octets(s);
    return !(a === 0 || a === 127 || (a === 169 && b === 254) || (a >= 224 && a <= 239));
  }
  // The WHATWG parser writes the address in its shortest lower-case form, IPv4-mapped included.
  const host = new URL(`http://[${s}]/`).hostname.slice(1, -1);
  const mapped = /^::ffff:([0-9a-f]{1,4}):([0-9a-f]{1,4})$/.exec(host);
  if (mapped) {
    const hi = parseInt(mapped[1], 16);
    const lo = parseInt(mapped[2], 16);
    return monitorable(`${hi >> 8}.${hi & 255}.${lo >> 8}.${lo & 255}`);
  }
  return !(host === '::' || host === '::1' || /^fe[89ab]/.test(host) || host.startsWith('ff'));
}

/**
 * The typed text as an address a node may be monitored at, or `null`. The server decides as well;
 * this keeps the check and Save from starting on a typo or on an address no poller can reach the
 * device at.
 */
export function typedAddress(text: string): string | null {
  const s = text.trim();
  if (!isIpv4(s) && !isIpv6(s)) return null;
  return monitorable(s) ? s : null;
}

/** What the dialog says about the device at the address picked. */
export type IdentityVerdict =
  /** The read has not answered yet. */
  | 'checking'
  /** It answered as the device the node is now. */
  | 'same'
  /** Something answered, and it is another model or another name. */
  | 'different'
  /** Nothing answered SNMP at that address. */
  | 'silent'
  /** The read stopped or was lost; no verdict. */
  | 'unknown';

/**
 * Whether what answered at the new address is this device. "Same" needs the same model
 * (`sysObjectID`) and, where both have one, the same `sysName` — case aside, as devices differ in
 * how they print it. A guide, never a guarantee: an HA pair's two chassis share both (ADR-208).
 */
export function identityVerdict(
  phase: Phase,
  comparison: RediscoverComparison | null,
  nodeSysName: string | null | undefined,
): IdentityVerdict {
  switch (phase) {
    case 'starting':
    case 'waiting':
    case 'waitingLong':
    case 'reading':
      return 'checking';
    case 'noSnmpAnswer':
    case 'noAnswer':
      return 'silent';
    case 'stopped':
    case 'lost':
      return 'unknown';
    case 'answered': {
      if (!comparison || comparison.device_changed) return comparison ? 'different' : 'checking';
      const found = comparison.sys_name?.trim().toLowerCase();
      const held = nodeSysName?.trim().toLowerCase();
      return found && held && found !== held ? 'different' : 'same';
    }
  }
}

/**
 * Whether Save may be pressed (ADR-281 decision 3, revised). Only once the check has answered, and
 * only when something answered SNMP there: a node moved to an address nothing answers at goes dark.
 * A different device may still be taken — a replaced chassis changes its name and model — but
 * Save then says "Change anyway".
 */
export function saveAllowed(verdict: IdentityVerdict): boolean {
  switch (verdict) {
    case 'same':
    case 'different':
      return true;
    case 'checking':
    case 'silent':
    case 'unknown':
      return false;
  }
}

/** Save is the "Change anyway" press: something answered, and it is not this device. */
export function saveNeedsConfirm(verdict: IdentityVerdict): boolean {
  return verdict === 'different';
}
