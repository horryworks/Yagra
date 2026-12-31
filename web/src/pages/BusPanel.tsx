// SPDX-License-Identifier: AGPL-3.0-only
// Settings ▸ Pollers ▸ Remote pollers (ADR-065). The certificate a remote site pins, and the switch
// that lets one connect at all.
//
// This panel exists because the previous answer to "how do I add a site?" was an `openssl`
// invocation, a hand edit of two blocks of docker-compose.deploy.yml, and one shared password —
// and the hand edits are erased by the next upgrade, after which the central stack keeps working
// and every remote poller silently stops connecting. The screen is the fix, not a convenience.
//
// All judgement lives in `lib/busCert.ts` so it can be tested (Vitest never executes a `.tsx`).
// What is left here is layout and the three dialogs.

import { useEffect, useState } from 'react';
import { useCopy } from '../lib/useCopy';
import { Trans, useTranslation } from 'react-i18next';
import { api } from '../services/api';
import { useCan } from '../store';
import type { BusRemoteAccepted, BusStatus } from '../types/api';
import { Badge } from '../components/ui/Badge';
import { Button } from '../components/ui/Button';
import { Card } from '../components/ui/Card';
import { Modal } from '../components/ui/Modal';
import { Field, TextInput, FieldError } from '../components/ui/Field';
import { FieldGroup, Fields } from '../components/ui/FormLayout';
import { Stack } from '../components/ui/Page';
import { Callout } from '../components/ui/Section';
import { StepFrame } from '../components/ui/StepFrame';
import {
  busCertState,
  busChangeSettled,
  externalBusNames,
  hasHandoff,
  offersBusRestart,
  parseBusNames,
  type BusChange,
} from '../lib/busCert';
import { formatExactTime } from '../lib/format';
import { done } from '../lib/submitState';
import { useSubmit } from '../lib/useSubmit';
import { FormError, FormFooter } from '../components/ui/FormFooter';

/** The confirmation stays up a little longer than elsewhere: this is a secret shown once, and the
 *  operator needs to *see* that the copy happened before they close the dialog. */
const SECRET_COPY_FLASH_MS = 1400;

/** How often, and for how long, the panel re-reads the bus after asking for a change. */
const CHANGE_POLL_MS = 5_000;
const CHANGE_WAIT_MS = 5 * 60_000;

/** Reissue the certificate with names an operator supplies. No restart: the stored certificate
 *  changes immediately and the bus serves it when it is next recreated, which the dialog says. */
function ReissueModal({
  currentSans,
  onClose,
  onDone,
}: {
  currentSans: string[];
  onClose: () => void;
  onDone: (s: BusStatus) => void;
}) {
  const { t } = useTranslation('system');
  // Seeded with what the certificate already covers, minus the internal defaults the server adds
  // back on its own. Starting empty would make "reissue to add one site" read as "replace the list",
  // which is how a working site loses its name.
  const [text, setText] = useState(externalBusNames(currentSans).join(', '));
  const form = useSubmit({ errorFallback: t('pollers.bus.reissue.failed'), onDone });

  const save = () =>
    form.submit(() => api.regenerateBusCert(parseBusNames(text)).then((s) => done(s)));

  return (
    <Modal
      title={t('pollers.bus.reissue.title')}
      onClose={onClose}
      footer={
        <FormFooter
          form={form}
          onClose={onClose}
          onSubmit={save}
          submitLabel={t('pollers.bus.reissue.submit')}
        />
      }
    >
      <Fields>
        <Field label={t('pollers.bus.names.label')}>
          <TextInput
            value={text}
            onChange={(e) => setText(e.target.value)}
            placeholder="yagra.example.net, 203.0.113.10"
            autoFocus
          />
        </Field>
        {/* The dialog's one sentence (ADR-200): what the sites lose until they are handed the
            new file. That the bus serves it only after a restart shows on the panel as a badge. */}
        <p className="modal-confirm-text">{t('pollers.bus.reissue.afterward')}</p>
        <FormError form={form} />
      </Fields>
    </Modal>
  );
}

/** Turn acceptance on or off. The confirmation is the point: this recreates the bus, so monitoring
 *  stops and this session's core restarts underneath the operator. */
function SwitchModal({
  enabling,
  currentSans,
  onClose,
  onAccepted,
}: {
  enabling: boolean;
  currentSans: string[];
  onClose: () => void;
  onAccepted: (a: BusRemoteAccepted) => void;
}) {
  const { t } = useTranslation('system');
  const [text, setText] = useState(externalBusNames(currentSans).join(', '));
  const form = useSubmit({ errorFallback: t('pollers.bus.switchFailed'), onDone: onAccepted });
  const names = parseBusNames(text);
  const ready = !enabling || names.length > 0;

  const go = () => form.submit(() => api.setBusRemote(enabling, names).then((a) => done(a)));

  return (
    <Modal
      title={enabling ? t('pollers.bus.enable.title') : t('pollers.bus.disable.title')}
      onClose={onClose}
      footer={
        <FormFooter
          form={form}
          onClose={onClose}
          onSubmit={go}
          submitLabel={enabling ? t('pollers.bus.enable.submit') : t('pollers.bus.disable.submit')}
          canSubmit={ready}
          variant={enabling ? 'primary' : 'danger'}
        />
      }
    >
      <Fields>
        <p className="modal-confirm-text">
          {enabling ? t('pollers.bus.enable.intro') : t('pollers.bus.disable.intro')}
        </p>
        {enabling && (
          <Field
            label={t('pollers.bus.names.label')}
            error={ready ? null : t('pollers.bus.names.required')}
          >
            <TextInput
              value={text}
              onChange={(e) => setText(e.target.value)}
              placeholder="yagra.example.net, 203.0.113.10"
              autoFocus
            />
          </Field>
        )}
        {/* The cost, stated before the click rather than discovered after it. */}
        <Callout tone="warning">{t('pollers.bus.outage')}</Callout>
        <FormError form={form} />
      </Fields>
    </Modal>
  );
}

/** Restart the bus so it serves the stored certificate. The certificate and the shared secret stay as
 *  they are, so there is nothing to type and nothing to hand out. */
function RestartModal({ onClose, onAccepted }: { onClose: () => void; onAccepted: () => void }) {
  const { t } = useTranslation('system');
  const form = useSubmit({ errorFallback: t('pollers.bus.restart.failed'), onDone: onAccepted });
  const go = () => form.submit(() => api.restartBus().then(() => done(undefined)));
  return (
    <Modal
      title={t('pollers.bus.restart.title')}
      onClose={onClose}
      footer={
        <FormFooter
          form={form}
          onClose={onClose}
          onSubmit={go}
          submitLabel={t('pollers.bus.restart.submit')}
        />
      }
    >
      <Fields>
        <Callout tone="warning">{t('pollers.bus.outage')}</Callout>
        <FormError form={form} />
      </Fields>
    </Modal>
  );
}

/** What the site needs, shown once. Closing this dialog is the last time the secret exists. */
function HandoffModal({
  accepted,
  onClose,
}: {
  accepted: BusRemoteAccepted;
  onClose: () => void;
}) {
  const { t } = useTranslation('system');
  const { copied, copy } = useCopy(SECRET_COPY_FLASH_MS);
  return (
    <Modal
      title={t('pollers.bus.handoff.title')}
      resizeId="busHandoff"
      onClose={onClose}
      footer={
        <Button variant="primary" onClick={onClose}>
          {t('pollers.bus.handoff.done')}
        </Button>
      }
    >
      <Fields>
        {/* Groups rather than `Field`s: each is a value and its Copy button, with no input for a
            label to name. */}
        {accepted.poller_secret && (
          <FieldGroup label={t('pollers.bus.handoff.secret')}>
            <div className="poller-copyrow">
              <code className="poller-snippet mono">{accepted.poller_secret}</code>
              <Button variant="outline" onClick={() => copy(accepted.poller_secret ?? '', 'secret')}>
                {copied === 'secret' ? t('common:copy.copied') : t('pollers.register.copy')}
              </Button>
            </div>
            <FieldError>{t('pollers.bus.handoff.onceOnly')}</FieldError>
          </FieldGroup>
        )}
        {accepted.ca_certificate && (
          <FieldGroup label={t('pollers.bus.handoff.ca')}>
            <div className="poller-copyrow">
              <pre className="poller-snippet mono">{accepted.ca_certificate}</pre>
              <Button
                variant="outline"
                onClick={() => copy(accepted.ca_certificate ?? '', 'ca')}
              >
                {copied === 'ca' ? t('common:copy.copied') : t('pollers.register.copy')}
              </Button>
            </div>
          </FieldGroup>
        )}
        <p className="form-status" role="status">
          {t('pollers.bus.handoff.restarting')}
        </p>
      </Fields>
    </Modal>
  );
}

/** The panel: the first section of the Settings ▸ Pollers page, above the pools. */
export function BusPanel() {
  const { t } = useTranslation('system');
  // The bus is deployment topology, and the switch reaches the container holding the Docker socket.
  const canSystem = useCan('manage_system');
  const [status, setStatus] = useState<BusStatus | null>(null);
  // `null` while loading and `false` after a refused read, so the panel can stay silent on a
  // deployment that has no bus certificate store rather than showing an error beside a working list.
  const [available, setAvailable] = useState<boolean | null>(null);
  const [reissuing, setReissuing] = useState(false);
  const [switching, setSwitching] = useState<boolean | null>(null);
  const [accepted, setAccepted] = useState<BusRemoteAccepted | null>(null);
  const [restarting, setRestarting] = useState(false);
  // The change the bus is being recreated for, until its state says it took effect.
  const [change, setChange] = useState<BusChange | null>(null);

  useEffect(() => {
    if (!canSystem) {
      setAvailable(false);
      return;
    }
    let live = true;
    api
      .getBus()
      .then((s) => {
        if (!live) return;
        setStatus(s);
        setAvailable(true);
      })
      .catch(() => live && setAvailable(false));
    return () => {
      live = false;
    };
  }, [canSystem]);

  // Core restarts under this page, so a read that fails here is expected and says nothing. The wait
  // is bounded: a change that never takes effect leaves the panel showing the state it is really in.
  useEffect(() => {
    if (!change) return;
    const until = Date.now() + CHANGE_WAIT_MS;
    const timer = setInterval(() => {
      if (Date.now() > until) {
        setChange(null);
        return;
      }
      api
        .getBus()
        .then((s) => {
          setStatus(s);
          if (busChangeSettled(change, s)) setChange(null);
        })
        .catch(() => undefined);
    }, CHANGE_POLL_MS);
    return () => clearInterval(timer);
  }, [change]);

  if (!canSystem || available === false) return null;

  const cert = status?.certificate ?? null;
  const state = busCertState(cert);
  const enabled = status?.remote_enabled ?? false;
  const extraSans = externalBusNames(cert?.sans);
  // One line, worst first — see `busCertState`. "Pending restart" is the badge beside the state.
  const certWarn =
    state !== 'ok' && state !== 'not_materialized' ? t(`pollers.bus.cert.warn.${state}`) : null;
  // "Can a site at that address connect?" is answered in the kit dialog (`PollerTokenModal`),
  // where the address is typed. The panel has no list of site addresses to compare against —
  // none is stored — so the line it once drew here compared against an empty list and never fired.

  // The rows are boxes rather than paragraphs: inside the Pollers `Page` the card spaces what it
  // holds, and a paragraph's own margins would double that space (ADR-246).
  return (
    <Card
      title={t('pollers.bus.title')}
      actions={
        status && (
          <>
            {!change && offersBusRestart(status) && (
              <Button variant="primary" onClick={() => setRestarting(true)}>
                {t('pollers.bus.restart.action')}
              </Button>
            )}
            <Button variant="outline" onClick={() => setReissuing(true)}>
              {t('pollers.bus.reissue.action')}
            </Button>
            {status.can_switch && (
              <Button
                variant={enabled ? 'outline' : 'primary'}
                onClick={() => setSwitching(!enabled)}
              >
                {enabled ? t('pollers.bus.disable.action') : t('pollers.bus.enable.action')}
              </Button>
            )}
          </>
        )
      }
    >
      <div>
        <Badge tone={enabled ? 'up' : 'neutral'}>
          {enabled ? t('pollers.bus.state.encrypted') : t('pollers.bus.state.internal')}
        </Badge>{' '}
        <span className="muted">
          {enabled ? t('pollers.bus.state.encryptedNote') : t('pollers.bus.state.internalNote')}
        </span>
        {/* A reissued certificate is stored at once and served from the next bus restart. That
            is a state, so it is a badge beside the bus's other state rather than a sentence in
            the dialog that made it (ADR-200). */}
        {state === 'not_materialized' && (
          <>
            {' '}
            <Badge tone="warning">{t('pollers.bus.cert.pending')}</Badge>
          </>
        )}
      </div>

      {change && (
        <p className="form-status" role="status">
          {t('pollers.bus.handoff.restarting')}
        </p>
      )}

      {status && !change && !status.can_switch && (
        <p className="form-status">{t('pollers.bus.noSwitch')}</p>
      )}

      {cert ? (
        <Stack gap={12}>
          <div>
            <span className="muted">{t('pollers.bus.cert.sans')}: </span>
            {extraSans.length > 0 ? (
              <span className="mono">{extraSans.join(', ')}</span>
            ) : (
              <span className="muted">{t('pollers.bus.cert.internalOnly')}</span>
            )}
          </div>
          <div className="muted">
            {t('pollers.bus.cert.expires', {
              when: formatExactTime(cert.not_after),
              days: cert.expires_in_days,
            })}
          </div>
          <div className="muted mono" title={cert.fingerprint_sha256}>
            {t('pollers.bus.cert.fingerprint')}: {cert.fingerprint_sha256.slice(0, 32)}…
          </div>
          {certWarn &&
            (state === 'expiring' ? (
              <Callout tone="warning">{certWarn}</Callout>
            ) : (
              <p className="form-error">{certWarn}</p>
            ))}
        </Stack>
      ) : (
        <div className="muted">{t('pollers.bus.cert.absent')}</div>
      )}

      {/* The manual procedure at a site, closed until wanted (ADR-200 kind d). The kit from
          "Register poller" makes it unnecessary for most sites. */}
      <StepFrame
        summary={t('pollers.bus.steps.title')}
        steps={[
          t('pollers.bus.steps.s1'),
          <Trans
            key="s2"
            t={t}
            i18nKey="pollers.bus.steps.s2"
            components={{ c: <span className="mono" /> }}
          />,
          t('pollers.bus.steps.s3'),
        ]}
      />

      {reissuing && (
        <ReissueModal
          currentSans={cert?.sans ?? []}
          onClose={() => setReissuing(false)}
          onDone={(s) => {
            setStatus(s);
            setReissuing(false);
          }}
        />
      )}
      {switching !== null && (
        <SwitchModal
          enabling={switching}
          currentSans={cert?.sans ?? []}
          onClose={() => setSwitching(null)}
          onAccepted={(a) => {
            setChange(switching ? 'on' : 'off');
            setSwitching(null);
            // Turning acceptance off hands out nothing, so there is no dialog to open.
            setAccepted(hasHandoff(a) ? a : null);
          }}
        />
      )}
      {restarting && (
        <RestartModal
          onClose={() => setRestarting(false)}
          onAccepted={() => {
            setRestarting(false);
            setChange('restart');
          }}
        />
      )}
      {accepted && <HandoffModal accepted={accepted} onClose={() => setAccepted(null)} />}
    </Card>
  );
}
