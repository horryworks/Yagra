// SPDX-License-Identifier: AGPL-3.0-only
// The shared chrome behind every Troubleshoot report (ADR-022). Written once so all 15 tools get the
// same lifecycle behaviour and one place fixes a bug: SSE wiring, `?job=` resolution (incl. the
// fallback for a job older than the store's seed window), the wrong-tool guard, the findings load,
// the five lifecycle states, the launch bar, the summary strip, and CSV export.
//
// Everything tool-specific — what the rows say, which viz, which filters, what the strip counts —
// comes from the tool's `ReportDescriptor` (see types.ts). The shell renders `descriptor.Body`.

import { useEffect, useMemo, useState } from 'react';
import { Navigate, useSearchParams } from 'react-router-dom';
import { Trans, useTranslation } from 'react-i18next';
import { PageHeader } from '../../components/ui/PageHeader';
import { Card } from '../../components/ui/Card';
import { Button } from '../../components/ui/Button';
import { Field, Select } from '../../components/ui/Field';
import { Inline, Page, Stack } from '../../components/ui/Page';
import { api, errMsg } from '../../services/api';
import { ScopePicker } from '../../components/ScopePicker/ScopePicker';
import { allScope, type ScopeValue } from '../../components/ScopePicker/scope';
import { relativeTimeMs } from '../../lib/format';
import { saveBlob } from '../../lib/download';
import { TERMINAL_JOB_STATES, reportPathFor, toolById } from '../data';
import { runningCount, useTroubleshootStore } from '../store';
import { useCan } from '../../store';
import { PermissionHint } from '../../components/ui/PermissionHint';
import { ScreenLink } from '../../components/ui/ScreenLink';
import { NoticeRow } from './kit';
import { sigmaFor, splitNotices, toCsv } from './format';
import { buildJobInput, initialControlState } from './jobInput';
import type { ControlState, ReportDescriptor } from './types';
import type { AnalysisFinding, AnalysisJob } from '../../types/api';
import { StepMark } from '../../components/ui/StepMark';
import '../troubleshoot.css';
import './report.css';


function Processing({
  pct,
  phase,
  phaseKeys,
  onCancel,
}: {
  pct: number;
  phase: string;
  phaseKeys: string[];
  /** Absent when the caller may not cancel a run — the button is then not drawn. */
  onCancel?: () => void;
}) {
  const { t } = useTranslation('troubleshoot');
  const phases = useMemo(() => phaseKeys.map((k) => t(k)), [t, phaseKeys]);
  const step = Math.min(phases.length - 1, Math.floor((pct / 100) * phases.length));
  return (
    <Card>
      <div className="ts-processing">
        <div className="ts-processing-ring" />
        <div className="ts-processing-title">{t('report.common.processing')}</div>
        <div className="ts-processing-phase">{phase || phases[step]}</div>
        <div className="ts-pbar">
          <div className="ts-pbar-fill" style={{ width: `${pct}%` }} />
        </div>
        <div className="ts-processing-steps">
          {phases.map((p, i) => (
            <div key={p} className={`ts-pstep ${i < step ? 'done' : i === step ? 'active' : ''}`}>
              <span className="ts-pstep-mark"><StepMark is={i < step ? 'done' : i === step ? 'now' : 'waiting'} /></span>
              {p}
            </div>
          ))}
        </div>
        {onCancel && (
          <Button style={{ marginTop: 'var(--space-2)' }} onClick={onCancel}>
            {t('common:actions.cancel')}
          </Button>
        )}
      </div>
    </Card>
  );
}

export function ReportShell({ descriptor }: { descriptor: ReportDescriptor }) {
  const { t } = useTranslation('troubleshoot');
  const [params, setParams] = useSearchParams();
  const jobId = params.get('job');
  const jobs = useTroubleshootStore((s) => s.jobs);
  const createJob = useTroubleshootStore((s) => s.createJob);
  const cancelJob = useTroubleshootStore((s) => s.cancelJob);
  const showToast = useTroubleshootStore((s) => s.showToast);
  // `POST /analysis/jobs` and `…/cancel` take `RequireAckAlerts`; reading runs stays View. A control
  // the caller may not use is not drawn (ADR-056) — a Viewer used to see every Run button here and
  // get "could not start" with no reason.
  const canRun = useCan('ack_alerts');

  const tool = toolById(descriptor.tool);
  const toolName = tool ? t(tool.name) : descriptor.tool;
  const { controls } = descriptor;

  // ── Config bar state (the bar is also this tool's launcher) ──
  const [scope, setScope] = useState<ScopeValue>(() => allScope(t));
  const [windowSecs, setWindowSecs] = useState(controls.defaults.windowSecs);
  const [baselineSecs, setBaselineSecs] = useState(controls.defaults.baselineSecs);
  const [sensitivity, setSensitivity] = useState(controls.defaults.sensitivity);

  const shows = (k: string) => controls.controls.includes(k as never);
  const windowLabel =
    controls.windows.find((w) => w.secs === windowSecs)?.labelKey ?? String(windowSecs);

  // ── Job resolution: the store first, then the API for a job older than its seed window ──
  const storeJob = jobId ? jobs.find((j) => j.id === jobId) : undefined;
  const [fetched, setFetched] = useState<AnalysisJob | null>(null);
  const [missing, setMissing] = useState(false);
  useEffect(() => {
    // The store seeds only the most recent jobs, so a bookmarked/older `?job=` isn't there. Without
    // this the page silently rendered its *idle* note, as if nothing had been requested.
    if (!jobId || storeJob || fetched?.id === jobId) return;
    let live = true;
    setMissing(false);
    api
      .getAnalysisJob(jobId)
      .then((j) => {
        if (live) setFetched(j);
      })
      .catch(() => {
        if (live) setMissing(true);
      });
    return () => {
      live = false;
    };
  }, [jobId, storeJob, fetched]);
  // The SSE-backed store row wins once it arrives (it keeps progressing).
  const job = storeJob ?? (fetched?.id === jobId ? fetched : undefined);

  // ── Findings ──
  const [loaded, setLoaded] = useState<{ jobId: string; rows: AnalysisFinding[] } | null>(null);
  const [findingsError, setFindingsError] = useState<string | null>(null);
  const [findingsNonce, setFindingsNonce] = useState(0);
  const doneJobId = job && job.state === 'done' ? job.id : null;
  useEffect(() => {
    if (!doneJobId) return undefined;
    let cancelled = false;
    setFindingsError(null);
    api
      .getAnalysisFindings(doneJobId)
      .then((f) => !cancelled && setLoaded({ jobId: doneJobId, rows: f }))
      // 🚨 Surfaced, not swallowed. The comment here used to say "transient — SSE will
      // re-trigger", which is false for exactly the state this runs in: a `done` job receives no
      // further frames, so nothing ever asked again. The page then drew a finished report over
      // an empty list — "0 critical · 0 warning · nothing found" — for a read that had failed.
      .catch(
        (e: unknown) =>
          !cancelled && setFindingsError(errMsg(e, t('report.common.findingsFailed'))),
      );
    return () => {
      cancelled = true;
    };
  }, [doneJobId, findingsNonce, t]);
  // Only the rows that answer THIS job. Holding the job id beside them is what stops a switch
  // from `?job=A` to `?job=B` drawing A's findings under B's heading until B's arrive.
  const rows = useMemo(
    () => (loaded && loaded.jobId === doneJobId ? loaded.rows : []),
    [loaded, doneJobId],
  );
  const findingsReady = loaded !== null && loaded.jobId === doneJobId;
  const { findings, notices } = useMemo(() => splitNotices(rows), [rows]);

  // A `?job=` belonging to another tool would render this body over foreign findings — send it to
  // the report that can actually read it, so every link is self-correcting. `job.tool` is a bare
  // string on the wire; the catalog lookup narrows it, and a tool this build has no report for
  // goes back to the catalog.
  if (job && job.tool !== descriptor.tool) {
    const jobTool = toolById(job.tool);
    const to = jobTool
      ? `${reportPathFor(jobTool.id)}?job=${encodeURIComponent(job.id)}`
      : '/troubleshoot';
    return <Navigate to={to} replace />;
  }

  const run = async () => {
    // Seed from the descriptor's declared defaults, then overlay what the operator actually set.
    // A control this tool's bar does not render (today: `depth`) therefore still ships its real
    // value without being named here — and it comes from the same function the `buildJobInput`
    // tests seed from, so there is one source rather than two that can drift.
    const state: ControlState = {
      ...initialControlState(descriptor, scope),
      windowSecs,
      baselineSecs,
      sensitivity,
    };
    try {
      const j = await createJob(buildJobInput(descriptor, state, t(windowLabel)));
      // The rows are keyed by job id, so the new run starts empty without being told to.
      setFetched(null);
      // Only `job` changes: the body's chips, sort and filter row are the operator's view of this
      // tool's findings (ADR-153), and a new run of the same tool is still the same view.
      const next = new URLSearchParams(params);
      next.set('job', j.id);
      setParams(next);
    } catch {
      showToast(t('toast.startFailed'));
    }
  };

  const exportCsv = () => {
    if (!findings.length) {
      showToast(t('report.common.toast.runFirst'));
      return;
    }
    const csv = toCsv(descriptor.csv, findings);
    saveBlob(new Blob([csv], { type: 'text/csv;charset=utf-8' }), `${descriptor.tool}-findings.csv`);
  };

  const running = runningCount(jobs);

  return (
    <Page layout="sections">
      <PageHeader
        title={toolName}
        trail={[
          { label: t('nav:sections.troubleshoot'), to: '/troubleshoot' },
          { label: toolName },
        ]}
        // The catalog card's one line, so a tool is described once (ADR-200 Inc.22). How to read
        // the report is the report's own legends and axis names, not a paragraph here.
        note={tool ? t(tool.desc) : undefined}
        actions={
          <>
            {canRun && <Button onClick={() => void run()}>{t('actions.rerun')}</Button>}
            <Button onClick={exportCsv}>{t('actions.export')}</Button>
          </>
        }
      />

      {/* The bar only parameterizes a run, so it goes with the button (ADR-056). */}
      {canRun && (
        <Card>
          <Inline gap={16} align="end" className="ts-cfgbar">
            {shows('scope') && (
              <Field label={t('fields.scope')} htmlFor="tsr-scope">
                <ScopePicker id="tsr-scope" value={scope} onChange={setScope} />
              </Field>
            )}
            {shows('window') && (
              <Field label={t('fields.window')} htmlFor="tsr-window">
                <Select
                  id="tsr-window"
                  value={String(windowSecs)}
                  onChange={(e) => setWindowSecs(Number(e.target.value))}
                >
                  {controls.windows.map((w) => (
                    <option key={w.secs} value={w.secs}>
                      {t(w.labelKey)}
                    </option>
                  ))}
                </Select>
              </Field>
            )}
            {shows('baseline') && controls.baselines && (
              <Field label={t('fields.baseline')} htmlFor="tsr-baseline">
                <Select
                  id="tsr-baseline"
                  value={String(baselineSecs)}
                  onChange={(e) => setBaselineSecs(Number(e.target.value))}
                >
                  {controls.baselines.map((b) => (
                    <option key={b.secs} value={b.secs}>
                      {t(b.labelKey)}
                    </option>
                  ))}
                </Select>
              </Field>
            )}
            {shows('sensitivity') && (
              <Field label={t('fields.sensitivity')} htmlFor="tsr-sens">
                <div className="ts-slider-row">
                  <input
                    id="tsr-sens"
                    className="ts-slider"
                    type="range"
                    min={1}
                    max={5}
                    value={sensitivity}
                    onChange={(e) => setSensitivity(Number(e.target.value))}
                  />
                  <span className="ts-slider-val">σ {sigmaFor(sensitivity).toFixed(1)}</span>
                </div>
              </Field>
            )}
            <div className="ts-cfgbar-spacer" />
            <Button variant="primary" onClick={() => void run()}>
              {t('actions.runAnalysis')}
            </Button>
          </Inline>
        </Card>
      )}

      {!job && (
        <Card>
          <div className="ts-empty-note">
            {!canRun ? (
              <PermissionHint permission="ack_alerts" />
            ) : missing
              ? t('report.common.jobMissing')
              : running > 0
                ? (
                    <Trans
                      t={t}
                      i18nKey="report.common.idle.running"
                      components={{ lnk: <ScreenLink to="/troubleshoot/runs" /> }}
                    />
                  )
                : t('report.common.idle.ready')}
          </div>
        </Card>
      )}

      {job && job.state === 'running' && (
        <Processing
          pct={job.pct}
          phase={job.phase ?? ''}
          phaseKeys={descriptor.phaseKeys}
          onCancel={canRun ? () => void cancelJob(job.id) : undefined}
        />
      )}

      {job && (TERMINAL_JOB_STATES as readonly string[]).includes(job.state) && (
        <Card>
          <div className="ts-empty-note">
            {t('report.common.terminal', {
              state: t(`runs.state.${job.state}`),
              detail: job.error ? ` · ${job.error}` : '',
            })}
          </div>
        </Card>
      )}

      {job && job.state === 'done' && !findingsReady && (
        <Card>
          <div className="ts-empty-note">
            {findingsError ?? t('common:loading')}
            {findingsError && (
              <>
                {' '}
                <Button onClick={() => setFindingsNonce((n) => n + 1)}>
                  {t('common:actions.retry')}
                </Button>
              </>
            )}
          </div>
        </Card>
      )}

      {job && job.state === 'done' && findingsReady && (
        <>
          <Card>
            <div className="ts-res-summary">
              {descriptor.summary.map((s) => (
                <span key={s.labelKey} className="tsr-stat-wrap">
                  {s.separatorBefore && <span className="ts-res-sep" />}
                  <span className="ts-res-stat">
                    <span className={s.tone ? `ts-res-num ${s.tone}` : 'ts-res-num'}>
                      {s.value(findings)}
                    </span>
                    <span className="ts-res-cap">{t(s.labelKey)}</span>
                  </span>
                </span>
              ))}
              <div className="ts-res-meta">
                {t('report.common.finished', { time: relativeTimeMs(job.finished_ms) })}
                <br />
                {job.summary ?? ''}
              </div>
            </div>
          </Card>

          <NoticeRow notices={notices} />

          <Stack gap={12}>
            <descriptor.Body job={job} findings={findings} />
          </Stack>
        </>
      )}
    </Page>
  );
}
