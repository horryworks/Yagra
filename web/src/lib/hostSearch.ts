// SPDX-License-Identifier: AGPL-3.0-only
// Finding a host from the inventory search box (ADR-303): when a term is an address worth asking
// about, and what the one line above the tree says about the answer.
//
// Only a WHOLE address asks. Half of one matches most of a network, and the box is typed into one
// character at a time. Core parses the address again and is the authority on it.

import type { HostLocation, HostPort, LocatedHost } from '../types/api';

const MAC =
  /^(?:[0-9a-f]{2}(?::[0-9a-f]{2}){5}|[0-9a-f]{2}(?:-[0-9a-f]{2}){5}|[0-9a-f]{4}\.[0-9a-f]{4}\.[0-9a-f]{4}|[0-9a-f]{12})$/i;
const V4 = /^(?:(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)(?:\.(?!$)|$)){4}$/;

/** What a whole address is, or `null` for anything else. */
export function hostAddressKind(term: string): 'ip' | 'mac' | null {
  const s = term.trim();
  if (MAC.test(s)) return 'mac';
  if (V4.test(s)) return 'ip';
  // The URL parser is the one IPv6 reader every browser has.
  if (s.includes(':') && /^[0-9a-f:.]+$/i.test(s) && URL.canParse(`http://[${s}]/`)) return 'ip';
  return null;
}

export type HostLine =
  /** Each host that is behind a port: a router can hold one address for two MAC addresses. */
  | { kind: 'found'; hosts: { host: LocatedHost; port: HostPort }[] }
  /** A router knows its MAC address and no switch table has it. */
  | { kind: 'noPort'; host: LocatedHost }
  /** The table the search needs has never been read here. */
  | { kind: 'notRead' }
  /** Not found, and some tables were cut short, so that is not an answer. */
  | { kind: 'partial' }
  | { kind: 'notFound' };

/** The line to draw, or `null` for none.
 *
 *  A miss is said only when the tree has no match either: the address of a monitored node is
 *  answered by the tree, and a second line saying "not found" under it would contradict it. */
export function hostLine(
  answer: HostLocation,
  asked: 'ip' | 'mac',
  treeHasMatches: boolean,
): HostLine | null {
  const hosts = answer.hosts.flatMap((host) => (host.port ? [{ host, port: host.port }] : []));
  if (hosts.length > 0) return { kind: 'found', hosts };
  if (treeHasMatches) return null;
  const host = answer.hosts[0];
  const c = answer.coverage;
  if (c.fdb_nodes === 0 || (asked === 'ip' && !host && c.arp_nodes === 0)) return { kind: 'notRead' };
  if (c.fdb_partial > 0 || (asked === 'ip' && !host && c.arp_partial > 0)) return { kind: 'partial' };
  return host ? { kind: 'noPort', host } : { kind: 'notFound' };
}
