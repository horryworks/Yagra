// SPDX-License-Identifier: AGPL-3.0-only
// Change address (ADR-281): monitor a device node at another of its addresses. The candidates are
// the addresses the device reports on its ports, so the usual move is one click; another address
// can be typed. The moment one is picked, the device is read there with the node's own credential
// (Rediscover), and the dialog says whether the same device answered. The judgement is in
// `changeAddress.ts`, where a test runs; this file is the wiring.
import { useEffect, useMemo, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { ApiError, api, errMsg } from '../../services/api';
import type { AddressMoveBackup, InterfaceRow, RediscoverView } from '../../types/api';
import { pollWhileVisible } from '../../lib/sharedPoll';
import { done } from '../../lib/submitState';
import { useSubmit } from '../../lib/useSubmit';
import { Modal } from '../ui/Modal';
import { FormError, FormFooter } from '../ui/FormFooter';
import { Field, TextInput } from '../ui/Field';
import { ChoiceGroup, FieldGroup, FieldValue, Fields, type Choice } from '../ui/FormLayout';
import { Callout } from '../ui/Section';
import { ClippedText } from '../ui/ClippedText';
import { keepPolling, phaseOf, REDISCOVER_POLL_MS } from '../NodeTree/rediscoverState';
import {
  addressCandidates,
  identityVerdict,
  portLabel,
  portOfAddress,
  saveAllowed,
  saveNeedsConfirm,
  typedAddress,
  type IdentityVerdict,
} from './changeAddress';

/** The choice that opens the typed field. Not an address, so it cannot collide with one. */
const OTHER = 'other';

/** How long typing must pause before the typed address is read. */
const TYPE_SETTLE_MS = 600;

export function ChangeAddressModal({
  nodeId,
  name,
  address,
  sysName,
  interfaces,
  onClose,
  onSaved,
}: {
  nodeId: string;
  name: string;
  /** Where the node is monitored now. */
  address: string;
  sysName: string | null | undefined;
  interfaces: readonly InterfaceRow[];
  onClose: () => void;
  onSaved: (backup: AddressMoveBackup) => void;
}) {
  const { t } = useTranslation('nodes');
  const candidates = useMemo(() => addressCandidates(interfaces, address), [interfaces, address]);
  const currentPort = useMemo(() => portOfAddress(interfaces, address), [interfaces, address]);
  const [choice, setChoice] = useState<string | null>(candidates[0]?.ip ?? null);
  const [typed, setTyped] = useState('');
  const [settledTyped, setSettledTyped] = useState<string | null>(null);

  useEffect(() => {
    const id = window.setTimeout(() => setSettledTyped(typedAddress(typed)), TYPE_SETTLE_MS);
    return () => window.clearTimeout(id);
  }, [typed]);

  const other = choice === OTHER || candidates.length === 0;
  const target = other ? settledTyped : choice;

  // The identity check: one Rediscover per address picked. Each answer carries the address it is
  // about, so a slow reply about an address no longer picked is never shown against the new one.
  const [scan, setScan] = useState<{ ip: string; scanId: string } | null>(null);
  const [view, setView] = useState<{ ip: string; view: RediscoverView } | null>(null);
  const [lost, setLost] = useState<string | null>(null);
  const [startError, setStartError] = useState<{ ip: string; text: string } | null>(null);
  const startedAt = useRef(0);
  const [elapsed, setElapsed] = useState(0);

  useEffect(() => {
    if (!target) return;
    let alive = true;
    setScan(null);
    setView(null);
    setLost(null);
    setStartError(null);
    api.startRediscovery(nodeId, target).then(
      (r) => {
        if (!alive) return;
        startedAt.current = Date.now();
        setScan({ ip: target, scanId: r.scan_id });
      },
      (e: unknown) => {
        if (alive) setStartError({ ip: target, text: errMsg(e, t('changeAddress.err.check')) });
      },
    );
    return () => {
      alive = false;
    };
  }, [nodeId, target, t]);

  const current = view && view.ip === target ? view.view : null;
  const phase = phaseOf(current, lost === target, elapsed);
  const polling = scan !== null && scan.ip === target && keepPolling(phase);

  useEffect(() => {
    if (!scan || !polling) return;
    let alive = true;
    const read = () => {
      setElapsed(Date.now() - startedAt.current);
      api.getRediscovery(nodeId, scan.scanId).then(
        (v) => {
          if (alive) setView({ ip: scan.ip, view: v });
        },
        (e: unknown) => {
          if (alive && e instanceof ApiError && e.status === 404) setLost(scan.ip);
        },
      );
    };
    read();
    const stop = pollWhileVisible(read, REDISCOVER_POLL_MS);
    return () => {
      alive = false;
      stop();
    };
  }, [nodeId, scan, polling]);

  const verdict: IdentityVerdict | null = !target
    ? null
    : startError?.ip === target
      ? 'unknown'
      : identityVerdict(phase, current?.comparison ?? null, sysName);

  const form = useSubmit<AddressMoveBackup>({
    errorFallback: t('changeAddress.err.save'),
    onDone: onSaved,
  });
  const save = () => {
    if (!target) return;
    form.submit(() => api.setNodeAddress(nodeId, target).then((r) => done(r.backup)));
  };

  const options: Choice<string>[] = [
    ...candidates.map((c) => ({
      value: c.ip,
      label: <span className="mono">{c.ip}</span>,
      // Device-supplied text, drawn as a text child. One line, cut with its whole text as the title.
      detail: <ClippedText text={portLabel(c)} />,
    })),
    ...(candidates.length > 0 ? [{ value: OTHER, label: t('changeAddress.other') }] : []),
  ];

  const verdictLine = (() => {
    if (!target || verdict === null) return null;
    switch (verdict) {
      case 'checking':
        return (
          <p className="form-status">
            {t('changeAddress.check.checking', { address: target })}
          </p>
        );
      case 'same':
        // A good answer is a plain status line: a box with a bar reads as a caution.
        return <p className="form-status">{t('changeAddress.check.same', { address: target })}</p>;
      case 'different':
        return (
          <Callout tone="warning">
            {t('changeAddress.check.different', {
              address: target,
              name: current?.comparison?.sys_name ?? '—',
            })}
          </Callout>
        );
      case 'silent':
        return (
          <Callout tone="warning">{t('changeAddress.check.silent', { address: target })}</Callout>
        );
      case 'unknown':
        return (
          <Callout tone="warning">
            {startError?.ip === target ? startError.text : t('changeAddress.check.unknown')}
          </Callout>
        );
    }
  })();

  const confirm = verdict !== null && saveNeedsConfirm(verdict);

  return (
    <Modal
      title={t('changeAddress.title', { name })}
      onClose={onClose}
      footer={
        <FormFooter
          form={form}
          onClose={onClose}
          onSubmit={save}
          submitLabel={confirm ? t('changeAddress.saveAnyway') : t('changeAddress.save')}
          variant={confirm ? 'danger' : 'primary'}
          canSubmit={target !== null && verdict !== null && saveAllowed(verdict)}
        />
      }
    >
      <Fields>
        <Field
          label={t('changeAddress.now')}
          status={currentPort ? <ClippedText text={portLabel(currentPort)} /> : undefined}
        >
          <FieldValue>
            <span className="mono">{address}</span>
          </FieldValue>
        </Field>
        {candidates.length > 0 && (
          <FieldGroup label={t('changeAddress.choices')}>
            <ChoiceGroup
              name="change-address"
              label={t('changeAddress.choices')}
              value={choice}
              onChange={setChoice}
              options={options}
            />
          </FieldGroup>
        )}
        {other && (
          <Field label={t('changeAddress.typed')}>
            <TextInput
              className="mono"
              placeholder="192.0.2.10"
              value={typed}
              onChange={(e) => setTyped(e.target.value)}
            />
          </Field>
        )}
        {verdictLine}
        <FormError form={form} />
      </Fields>
    </Modal>
  );
}
