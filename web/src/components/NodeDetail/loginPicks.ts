// SPDX-License-Identifier: AGPL-3.0-only
// Which protocols each CLI login is tried over (ADR-242 decision 11): what the picker's two columns
// of boxes hold, and the `input` and `login_protocols` they are sent as. Shared by the Config tab,
// the switch for many nodes and the Discovery import.

import type { BackupInput, LoginProtocol, Protocol } from '../../types/api';
import { PROTOCOLS } from '../../types/api';
import { arrangeRows } from '../ui/credentialSelection';

/** One login with at least one box ticked. A login with neither is not tried, and not in a list. */
export interface LoginPick {
  id: string;
  ssh: boolean;
  telnet: boolean;
}

/** The API's way of saying it: one input, and the logins held to one protocol. */
export interface LoginReach {
  input: BackupInput;
  only: LoginProtocol[];
}

export const BOTH: LoginReach = { input: 'ssh_then_telnet', only: [] };

/** Whether `id` is tried over `protocol`, among the logins that are tried at all. */
export function usedOver({ input, only }: LoginReach, id: string, protocol: Protocol): boolean {
  if (input !== 'ssh_then_telnet') return input === protocol;
  return (only.find((o) => o.credential_id === id)?.protocol ?? protocol) === protocol;
}

/** The boxes of the logins `ids`, in the same order. */
export function picksOf(ids: readonly string[], reach: LoginReach): LoginPick[] {
  return ids.map((id) => ({ id, ssh: usedOver(reach, id, 'ssh'), telnet: usedOver(reach, id, 'telnet') }));
}

/** The logins held to one protocol. */
export function heldToOne(picks: readonly LoginPick[]): LoginProtocol[] {
  return picks
    .filter((l) => l.ssh !== l.telnet)
    .map((l) => ({ credential_id: l.id, protocol: l.ssh ? 'ssh' : 'telnet' }));
}

/** How the picks are sent. One protocol for every login is that input, so a login added later is
 *  held to it too when the node follows the whole list. */
export function reachOf(picks: readonly LoginPick[]): LoginReach {
  if (picks.length === 0) return BOTH;
  for (const p of PROTOCOLS) {
    if (picks.every((l) => l[p] && PROTOCOLS.every((o) => o === p || !l[o]))) return { input: p, only: [] };
  }
  return { input: 'ssh_then_telnet', only: heldToOne(picks) };
}

/** Whether two ways of reaching the logins are the same, whatever order they are listed in. */
export function sameReach(a: LoginReach, b: LoginReach): boolean {
  const said = (r: LoginReach) => [r.input, ...r.only.map((o) => `${o.credential_id} ${o.protocol}`).sort()].join();
  return said(a) === said(b);
}

/** How many times a search may try: one per ticked box. It stops at the first that works. */
export function triesOf(picks: readonly LoginPick[]): number {
  return picks.reduce((n, l) => n + PROTOCOLS.filter((p) => l[p]).length, 0);
}

/** The rows the picker draws: every login offered, each in the place it was last drawn. */
export function pickRows(
  offered: readonly { id: string }[],
  picks: readonly LoginPick[],
  previous: readonly string[] | null,
): string[] {
  return arrangeRows(offered, picks.map((l) => l.id), previous);
}

/** The logins ticked over `protocol`. */
export function tickedOver(picks: readonly LoginPick[], protocol: Protocol): Set<string> {
  return new Set(picks.filter((l) => l[protocol]).map((l) => l.id));
}

/** The picks once `ticked` is what is ticked over `protocol`: the rows with a box left, read top to
 *  bottom, so a login gains its place in the order where it is drawn. */
export function withTicked(
  rows: readonly string[],
  picks: readonly LoginPick[],
  protocol: Protocol,
  ticked: ReadonlySet<string>,
): LoginPick[] {
  const by = new Map(picks.map((l) => [l.id, l]));
  return rows
    .map((id) => ({ ...(by.get(id) ?? { id, ssh: false, telnet: false }), [protocol]: ticked.has(id) }))
    .filter((l) => l.ssh || l.telnet);
}

/** The picks read in the order of `rows`, after a row was dragged. */
export function reordered(rows: readonly string[], picks: readonly LoginPick[]): LoginPick[] {
  const by = new Map(picks.map((l) => [l.id, l]));
  return rows.flatMap((id) => by.get(id) ?? []);
}
