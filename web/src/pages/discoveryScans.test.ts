// SPDX-License-Identifier: AGPL-3.0-only
// The Discovery screen's judgement (ADR-068 Increment 1).
//
// ⚠️ What these tests can and cannot reach is worth stating, because the gap is the feature's
// riskiest part: they cover *which* scan the page opens and *whether* it keeps polling. They do not
// cover the effect that reattaches on mount — Vitest runs in `environment: 'node'` and executes no
// `.tsx`, so "navigate away and come back" is verified by hand on a real deployment or not at all.

import { describe, expect, it } from 'vitest';
import type {
  CredentialSummary,
  DiscoveryScan,
  DiscoveryScanSummary,
  PoolOption,
} from '../types/api';
import { DISCOVERY_SCAN_STATES } from '../types/api';
import {
  canRequestStop,
  DEFAULT_TARGET_SPEC,
  initialCredentialIds,
  withRememberedCredentials,
  initialPool,
  initialTargetSpec,
  isScanInFlight,
  MAX_POLL_FAILURES,
  mergeScanIntoList,
  pickDefaultPool,
  type DiscoveryScanMemory,
  poolIsUnrouted,
  SCAN_STATE_SPECS,
  scanState,
  selectInitialScan,
  shouldPollScan,
  statusFor,
} from './discoveryScans';

function summary(over: Partial<DiscoveryScanSummary> = {}): DiscoveryScanSummary {
  return {
    scan_id: '00000000-0000-0000-0000-000000000001',
    state: 'running',
    probed: 0,
    total: 254,
    candidate_count: 0,
    started_at: '2026-08-17T00:00:00Z',
    updated_at: '2026-08-17T00:00:00Z',
    pool: null,
    ...over,
  };
}

function status(over: Partial<DiscoveryScan> = {}): DiscoveryScan {
  return {
    scan_id: '00000000-0000-0000-0000-000000000001',
    done: false,
    state: 'running',
    probed: 0,
    total: 254,
    scanning: '192.168.1.1',
    started_at: '2026-08-17T00:00:00Z',
    updated_at: '2026-08-17T00:00:00Z',
    pool: null,
    candidates: [],
    existing: [],
    same_device: [],
    ...over,
  };
}

const pool = (name: string, live: boolean): PoolOption => ({ name, live });

describe('scan state', () => {
  it('gives every wire state a spec', () => {
    // The `Record` makes this a compile error too; asserting it keeps the guarantee if the type
    // ever loosens.
    for (const s of DISCOVERY_SCAN_STATES) {
      expect(SCAN_STATE_SPECS[s]).toBeDefined();
    }
  });

  it('renders an unrecognised state neutrally, never as a failure', () => {
    // The report-run bug this exists to prevent: a `default:` arm painted unknown states red, so a
    // word this build had not been taught read as bad news.
    expect(scanState('teleported')).toBe('unknown');
    expect(SCAN_STATE_SPECS.unknown.tone).toBe('neutral');
    expect(SCAN_STATE_SPECS.unknown.tone).not.toBe('critical');
    for (const raw of [null, undefined, '']) {
      expect(scanState(raw)).toBe('unknown');
    }
  });

  it('treats a sweep nobody has picked up as still in flight, and says so neutrally', () => {
    // `queued` is core's own word: the job is on the bus and no poller has answered. In flight,
    // because something is expected to happen — but not `info` like `running`, because the
    // operator's question at that moment is "will anything take this?" and the colour of
    // work-in-progress answers it wrongly.
    expect(isScanInFlight('queued')).toBe(true);
    expect(SCAN_STATE_SPECS.queued.tone).toBe('neutral');
    expect(SCAN_STATE_SPECS.queued.tone).not.toBe('critical');
  });

  it('treats a stop that has not been confirmed as still in flight', () => {
    // `cancelling` means "we asked"; only the poller reporting turns it into `cancelled`. Stopping
    // the poll at the request would freeze the page on the one transition worth watching.
    expect(isScanInFlight('running')).toBe(true);
    expect(isScanInFlight('cancelling')).toBe(true);
    expect(isScanInFlight('cancelled')).toBe(false);
    expect(isScanInFlight('done')).toBe(false);
  });
});

describe('selectInitialScan', () => {
  it('honours the id in the URL even when the list has never heard of it', () => {
    // A reload or a shared link is an explicit request. Returning it lets the caller fetch it and
    // report "this core does not know that scan"; silently opening a different one would answer a
    // question nobody asked.
    const forgotten = 'ffffffff-0000-0000-0000-00000000000f';
    expect(selectInitialScan([summary()], forgotten)).toBe(forgotten);
    expect(selectInitialScan([], forgotten)).toBe(forgotten);
  });

  it('prefers a sweep still running over a newer finished one', () => {
    const rows = [
      summary({ scan_id: 'newest-done', state: 'done' }),
      summary({ scan_id: 'older-running', state: 'running' }),
    ];
    expect(selectInitialScan(rows, null)).toBe('older-running');
  });

  it('falls back to the newest finished scan so returning shows the candidates', () => {
    const rows = [
      summary({ scan_id: 'newest-done', state: 'done' }),
      summary({ scan_id: 'older-done', state: 'done' }),
    ];
    expect(selectInitialScan(rows, null)).toBe('newest-done');
  });

  it('is null only when there is genuinely nothing', () => {
    expect(selectInitialScan([], null)).toBeNull();
  });
});

describe('shouldPollScan', () => {
  it('polls from the act of starting, before the server can describe the scan', () => {
    // The inversion `upgradeStatus.ts` documents: deriving this from what the server currently says
    // means concluding there is nothing to watch during the window in which it cannot answer yet.
    expect(shouldPollScan({ status: null, justStarted: true, failures: 0 })).toBe(true);
  });

  it('polls a scan picked up on arrival, which has no status yet and was not started here', () => {
    // 🚨 The regression this file exists for, found on a real deployment rather than here. The
    // reattach path selects a scan id from the list and has never fetched it, so it arrives with
    // `justStarted: false` and `status: null`. Reading that as "nothing to watch" meant a running
    // sweep was never polled: Recent sweeps showed it as `Running` while the progress line, the
    // Stop button and the disabled Scan button — all derived from `status` — never appeared.
    //
    // Both of the original tests passed throughout. Neither covered this combination, because the
    // start path always sets `justStarted` and every other case supplies a status.
    expect(shouldPollScan({ status: null, justStarted: false, failures: 0 })).toBe(true);
  });

  it('keeps polling a scan that has not been declared over', () => {
    expect(shouldPollScan({ status: status(), justStarted: false, failures: 0 })).toBe(true);
    expect(
      shouldPollScan({
        status: status({ state: 'cancelling' }),
        justStarted: false,
        failures: 0,
      }),
    ).toBe(true);
  });

  it('stops once the scan is terminal', () => {
    for (const state of ['done', 'cancelled'] as const) {
      expect(
        shouldPollScan({ status: status({ state, done: true }), justStarted: false, failures: 0 }),
      ).toBe(false);
    }
  });

  it('stops on a state it cannot read, rather than waiting forever', () => {
    // The trade both ways: against a newer core this stops following a sweep that is still going,
    // which the operator can see and fix by reloading. The alternative — treating unknown as "still
    // going" — polls until the tab closes, because a build that cannot read a state today will
    // never learn it. The backend picks the same side (`AnalysisJobState::Unknown` is terminal).
    const unknown = { ...status(), state: 'teleported' } as unknown as DiscoveryScan;
    expect(shouldPollScan({ status: unknown, justStarted: false, failures: 0 })).toBe(false);
    // …but pressing Scan still starts a poll: that is the operator's own action, not a reading of
    // a state.
    expect(shouldPollScan({ status: unknown, justStarted: true, failures: 0 })).toBe(true);
  });

  it('gives up after repeated failures instead of hammering a 404 forever', () => {
    // The pre-ADR-068 behaviour: a scan the core had forgotten left the page polling every two
    // seconds for the life of the tab, with the progress note frozen mid-sentence.
    expect(
      shouldPollScan({ status: status(), justStarted: true, failures: MAX_POLL_FAILURES }),
    ).toBe(false);
    expect(
      shouldPollScan({ status: status(), justStarted: false, failures: MAX_POLL_FAILURES - 1 }),
    ).toBe(true);
  });
});

describe('statusFor', () => {
  it('ignores a reply about a scan the page is not showing', () => {
    // 🚨 The second real deployment bug. Pressing Scan while a finished sweep is on screen fires
    // one more read of the *previous* scan — the new id does not exist until the server answers —
    // and that reply used to count as the page's status. It cleared `justStarted` and installed a
    // `done` state, so by the time the new id arrived the page had already decided there was
    // nothing to watch. The sweep ran to completion with its row frozen at `0/254`, and only a
    // reload revealed it had finished.
    //
    // Reattach is what made this the normal path rather than a race: arriving at the page selects
    // the newest sweep, so there is almost always a finished one on screen when Scan is pressed.
    expect(statusFor('the-new-scan', status({ scan_id: 'the-previous-scan' }))).toBeNull();
  });

  it('passes through the reply about the scan on screen', () => {
    // The other side, and it is not decoration: a `statusFor` that answered `null` for everything
    // would satisfy the test above and silently stop the page from ever seeing progress
    // (rejection-only tests pass when everything rejects).
    const s = status({ scan_id: 'the-scan', probed: 96 });
    expect(statusFor('the-scan', s)).toBe(s);
  });

  it('is null when there is no scan or no reply', () => {
    expect(statusFor(null, status())).toBeNull();
    expect(statusFor('the-scan', null)).toBeNull();
  });
});

describe('statusFor + shouldPollScan — what the page actually evaluates', () => {
  // ⚠️ The two are tested apart above; this is the composition, and it is the composition that
  // shipped broken. Three separate guards used to keep `scanId` and `status` in step, and each was
  // added after the same defect was found again on a real deployment. Only these cases show that
  // collapsing them into one derivation kept every answer.
  const poll = (scanId: string | null, st: DiscoveryScan | null, justStarted = false) =>
    shouldPollScan({ status: statusFor(scanId, st), justStarted, failures: 0 });

  it('keeps polling when the only reply so far is about the previous scan', () => {
    expect(poll('the-new-scan', status({ scan_id: 'old', state: 'done', done: true }))).toBe(true);
  });

  it('stops on a terminal reply about the scan on screen', () => {
    // The guard must not turn every terminal state into "keep asking" — that would poll every
    // finished sweep for the life of the tab.
    expect(poll('the-scan', status({ scan_id: 'the-scan', state: 'done', done: true }))).toBe(false);
  });

  it('keeps polling a queued sweep, which is the one that reports nothing at all', () => {
    // A sweep waiting for a poller sends no progress and no candidates. Polling has to survive
    // that, or the page would go quiet exactly when the operator is asking "is anything going to
    // pick this up?".
    expect(poll('the-scan', status({ scan_id: 'the-scan', state: 'queued', probed: 0 }))).toBe(true);
  });
});

describe('mergeScanIntoList', () => {
  it('brings the watched row up to what the poll just returned', () => {
    // 🚨 The defect this exists for, seen on a real deployment: the list is fetched once and only
    // the selected scan is polled, so the row read `Running · 0/254 probed · 0 devices` while the
    // table right below it listed the two devices that sweep had already found.
    const stale = summary({ scan_id: 'a', state: 'running', probed: 0, candidate_count: 0 });
    const fresh = status({
      scan_id: 'a',
      state: 'running',
      probed: 96,
      candidates: [{}, {}] as never,
    });
    const [row] = mergeScanIntoList([stale], fresh);
    expect(row.probed).toBe(96);
    expect(row.candidate_count).toBe(2);
  });

  it('leaves the other rows alone and does not reorder them', () => {
    // The list is newest-first from the server. Moving a row because it reported progress would
    // shuffle the list under the operator while they are reaching for it.
    const rows = [
      summary({ scan_id: 'newest' }),
      summary({ scan_id: 'middle' }),
      summary({ scan_id: 'oldest' }),
    ];
    const merged = mergeScanIntoList(rows, status({ scan_id: 'middle', probed: 7 }));
    expect(merged.map((s) => s.scan_id)).toEqual(['newest', 'middle', 'oldest']);
    expect(merged[1].probed).toBe(7);
    expect(merged[0]).toBe(rows[0]);
    expect(merged[2]).toBe(rows[2]);
  });

  it('prepends a scan the list has never mentioned', () => {
    // The window between pressing Scan and the list fetch landing: the only way to be polling a
    // scan that is not in the list is to have just started it, and the list is newest-first.
    const merged = mergeScanIntoList([summary({ scan_id: 'older' })], status({ scan_id: 'brand-new' }));
    expect(merged.map((s) => s.scan_id)).toEqual(['brand-new', 'older']);
  });

  it('carries a terminal state across, so a finished sweep stops saying Running', () => {
    const merged = mergeScanIntoList(
      [summary({ scan_id: 'a', state: 'running' })],
      status({ scan_id: 'a', state: 'done', done: true, probed: 254 }),
    );
    expect(merged[0].state).toBe('done');
    expect(merged[0].probed).toBe(254);
  });
});

describe('canRequestStop', () => {
  it('offers a stop while the sweep is running, and while it is only queued', () => {
    expect(canRequestStop('running')).toBe(true);
    // The cheapest stop there is: the poller checks for cancellations as it takes a job off the
    // bus, precisely so a sweep stopped while it waited never probes an address. Leaving `queued`
    // out would put that layer beyond the screen's reach in the one case where stopping costs the
    // network nothing at all.
    expect(canRequestStop('queued')).toBe(true);
    // Already asked — the screen shows "stopping…" instead of a second button.
    expect(canRequestStop('cancelling')).toBe(false);
    for (const s of ['cancelled', 'done'] as const) {
      expect(canRequestStop(s)).toBe(false);
    }
  });

  it('does not offer to stop a state it cannot read', () => {
    // Acting on behalf of a sweep this build cannot reason about is guessing.
    expect(canRequestStop('teleported')).toBe(false);
    expect(canRequestStop(null)).toBe(false);
  });
});

describe('pool selection', () => {
  it('preselects the only live pool so a single-site deployment is not asked', () => {
    expect(pickDefaultPool([pool('default', true)])).toBe('default');
    expect(pickDefaultPool([pool('tokyo', true), pool('osaka', false)])).toBe('tokyo');
  });

  it('preselects default when several sites are live, and nothing when it is not', () => {
    expect(pickDefaultPool([pool('default', true), pool('tokyo', true)])).toBe('default');
    // Several live sites and no `default` among them: guessing which site to sweep from is the
    // guess this control exists to stop.
    expect(pickDefaultPool([pool('tokyo', true), pool('osaka', true)])).toBeNull();
  });

  it('never preselects a pool with no live poller', () => {
    // Choosing one sends the sweep to a route with no listener, which the server redirects to the
    // global subject — the silent behaviour this control was added to make visible.
    expect(pickDefaultPool([pool('default', false)])).toBeNull();
    expect(pickDefaultPool([])).toBeNull();
  });

  it('flags both ways a sweep ends up with an undecided site', () => {
    const pools = [pool('default', true), pool('tokyo', false)];
    expect(poolIsUnrouted(pools, null)).toBe(true);
    expect(poolIsUnrouted(pools, 'tokyo')).toBe(true);
    expect(poolIsUnrouted(pools, 'nonexistent')).toBe(true);
    expect(poolIsUnrouted(pools, 'default')).toBe(false);
  });
});

// What a fresh visit starts from, once the browser remembers the last sweep (ADR-134). Each of the
// three reconciles the memory against what the deployment still has, and that reconciliation — not
// the reading — is where the judgement is.
describe('seeding the form from the last sweep (ADR-134)', () => {
  const cred = (id: string, kind: string): CredentialSummary => ({
    id,
    kind,
    name: id,
    used_by: 0,
    used_by_meraki_orgs: 0,
    used_by_netbox_servers: 0,
    used_by_census_servers: 0,
    used_by_cloud_orgs: 0,
    used_by_config_backups: 0,
  });
  const mem = (over: Partial<DiscoveryScanMemory> = {}): DiscoveryScanMemory => ({
    targetSpec: '10.0.0.0/24',
    credentialIds: ['c1'],
    pool: 'tokyo',
    snmpWhenUnreachable: false,
    ...over,
  });

  describe('the target spec', () => {
    it('is the one last typed', () => {
      expect(initialTargetSpec(mem())).toBe('10.0.0.0/24');
    });

    it('is the long-standing default with no memory', () => {
      expect(initialTargetSpec(null)).toBe(DEFAULT_TARGET_SPEC);
    });

    // Site mode stores an empty spec (the folder's ticked ranges were the target), and an empty
    // field is not a target anyone can scan — so the default has to come back.
    it('is the default when the last sweep swept a folder instead', () => {
      expect(initialTargetSpec(mem({ targetSpec: '' }))).toBe(DEFAULT_TARGET_SPEC);
    });
  });

  describe('the credentials', () => {
    const creds = [cred('c1', 'snmp_v2c'), cred('c2', 'snmp_v3'), cred('c3', 'http_auth')];

    it('preselects every SNMP credential with no memory — and never an HTTP one', () => {
      // The original default, unchanged. `http_auth` is excluded because `resolve_snmp_auth` would
      // put its secret on the wire as a community string (`lib/credentialKinds.ts`).
      expect(initialCredentialIds(null, creds)).toEqual(['c1', 'c2']);
    });

    it('preselects the ones the last sweep tried', () => {
      expect(initialCredentialIds(mem({ credentialIds: ['c2'] }), creds)).toEqual(['c2']);
    });

    it('drops a remembered credential that has since been deleted', () => {
      expect(initialCredentialIds(mem({ credentialIds: ['c2', 'gone'] }), creds)).toEqual(['c2']);
    });

    // 🚨 The load-bearing case. An empty tick list is a *legal* sweep — it probes with ICMP and
    // identifies nothing — so a memory whose credentials have all been deleted would silently turn
    // the next sweep into a ping scan, presented as a remembered preference.
    it('falls back to every SNMP credential when nothing remembered survives', () => {
      expect(initialCredentialIds(mem({ credentialIds: ['gone', 'also-gone'] }), creds)).toEqual([
        'c1',
        'c2',
      ]);
    });

    // ADR-205 Inc.4: the memory says which, never in what order. A credential moved to the top on
    // Credentials & secrets used to open last here, because the remembered order won.
    it('arranges the remembered ones in the stored try order, not the remembered order', () => {
      expect(initialCredentialIds(mem({ credentialIds: ['c2', 'c1'] }), creds)).toEqual(['c1', 'c2']);
      const reordered = [cred('c2', 'snmp_v3'), cred('c3', 'http_auth'), cred('c1', 'snmp_v2c')];
      expect(initialCredentialIds(mem({ credentialIds: ['c1', 'c2'] }), reordered)).toEqual([
        'c2',
        'c1',
      ]);
    });

    it('never ticks a remembered credential that is not an SNMP one', () => {
      expect(initialCredentialIds(mem({ credentialIds: ['c3', 'c1'] }), creds)).toEqual(['c1']);
    });

    // The fallback is "the default", which on a deployment with no SNMP credentials is genuinely
    // empty. It must not invent one.
    it('is empty when the deployment has no SNMP credentials at all', () => {
      expect(initialCredentialIds(mem({ credentialIds: ['gone'] }), [cred('c3', 'http_auth')])).toEqual(
        [],
      );
    });
  });

  describe("what Detect writes (ADR-205 Inc.4)", () => {
    it('replaces the ticked credentials and leaves the rest of the memory alone', () => {
      const before = mem({ targetSpec: '198.51.100.0/24', credentialIds: ['c1'], pool: 'tokyo' });
      const after = withRememberedCredentials(before, ['c2', 'c1'])!;
      expect(after.credentialIds).toEqual(['c2', 'c1']);
      expect({ ...after, credentialIds: before.credentialIds }).toEqual(before);
    });

    it('with no memory yet, starts one that opens like a fresh visit', () => {
      const made = withRememberedCredentials(null, ['c2'])!;
      expect(made.credentialIds).toEqual(['c2']);
      expect(initialTargetSpec(made)).toBe(DEFAULT_TARGET_SPEC);
      expect(made.pool).toBeNull();
      expect(made.snmpWhenUnreachable).toBe(false);
    });

    // A Detect pressed on a neighbour before the credential list has loaded sends no ticks. Writing
    // that down would replace the operator's selection with the fallback (every SNMP credential).
    it('leaves the memory alone when nothing is ticked', () => {
      const before = mem({ credentialIds: ['c2'] });
      expect(withRememberedCredentials(before, [])).toBe(before);
      expect(withRememberedCredentials(null, [])).toBeNull();
      const creds = [cred('c1', 'snmp_v2c'), cred('c2', 'snmp_v3')];
      expect(initialCredentialIds(withRememberedCredentials(before, []), creds)).toEqual(['c2']);
    });
  });

  describe('the pool', () => {
    const pools = [pool('default', true), pool('tokyo', false)];

    it('is the one last swept from', () => {
      expect(initialPool(mem({ pool: 'default' }), pools)).toBe('default');
    });

    // ⚠️ Including a pool whose poller is down: a site that is momentarily unreachable is still the
    // site the operator means, and `poolIsUnrouted` is what says so on screen.
    it('keeps a remembered pool whose poller is currently offline', () => {
      expect(initialPool(mem({ pool: 'tokyo' }), pools)).toBe('tokyo');
    });

    // A removed pool is different: keeping it would send the sweep to the global subject while the
    // control claimed a site.
    it('falls back when the remembered pool no longer exists', () => {
      expect(initialPool(mem({ pool: 'decommissioned' }), pools)).toBe('default');
    });

    it('is `pickDefaultPool`s answer with no memory', () => {
      expect(initialPool(null, pools)).toBe(pickDefaultPool(pools));
      expect(initialPool(null, [pool('a', true), pool('b', true)])).toBeNull();
    });

    // "Any poller" is a real choice, not a missing one, so it must not be re-guessed.
    it('treats a remembered null as no memory of a pool', () => {
      expect(initialPool(mem({ pool: null }), pools)).toBe('default');
    });
  });
});
