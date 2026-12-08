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

/** One address the device reports, and the port it is on. */
export interface AddressCandidate {
  ip: string;
  port: string;
}

/** The fields read from an interfaces row — structural, so a test needs no full row. */
export interface CandidatePort {
  ifindex: number;
  if_name?: string | null;
  addresses?: InterfaceAddress[] | null;
}

/** Spelled the way the server stores it, so `2001:DB8::1` and `2001:db8::1` are one address. */
function canonical(ip: string): string {
  return ip.trim().toLowerCase();
}

/**
 * Every address the device reports, in port order, once each, without the one the node is
 * monitored at now — choosing it would change nothing.
 */
export function addressCandidates(
  ports: readonly CandidatePort[],
  current: string,
): AddressCandidate[] {
  const seen = new Set([canonical(current)]);
  const out: AddressCandidate[] = [];
  for (const p of ports) {
    for (const a of p.addresses ?? []) {
      const key = canonical(a.ip);
      if (seen.has(key)) continue;
      seen.add(key);
      out.push({ ip: a.ip, port: p.if_name ?? `if${p.ifindex}` });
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

/**
 * The typed text as an address a node may be monitored at, or `null`. The unspecified addresses
 * are refused: `0.0.0.0` is how "this node has no address" is stored (ADR-175). The server
 * decides as well; this only keeps the check and Save from starting on a typo.
 */
export function typedAddress(text: string): string | null {
  const s = text.trim();
  if (isIpv4(s)) return s === '0.0.0.0' ? null : s;
  if (isIpv6(s)) {
    const host = new URL(`http://[${s}]/`).hostname;
    return host === '[::]' ? null : s;
  }
  return null;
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

/** Save asks for a second press only when the check did not say "same" (ADR-281 decision 3). */
export function saveNeedsConfirm(verdict: IdentityVerdict): boolean {
  return verdict !== 'same';
}
