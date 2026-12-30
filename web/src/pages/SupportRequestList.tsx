// SPDX-License-Identifier: AGPL-3.0-only
// The requests sent to the developers from here, and what was said about each (ADR-300).
//
// Core asks the developers' server only when a row asks core, so a row does that when it appears
// and never again by itself. Rows beyond the first few appear when asked for, for the same reason.

import { useCallback, useEffect, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Card } from '../components/ui/Card';
import { Stack } from '../components/ui/Page';
import { Field, TextArea } from '../components/ui/Field';
import { Button } from '../components/ui/Button';
import { ClippedText } from '../components/ui/ClippedText';
import { Badge } from '../components/ui/Badge';
import { Facts } from '../components/ui/Facts';
import { Fields, SaveNote } from '../components/ui/FormLayout';
import '../components/ui/ScreenLink.css';
import { ChevronDownIcon } from '../components/ui/icons';
import { api } from '../services/api';
import { formatScheduleTime } from '../lib/format';
import type { SupportConversation, SupportRequestRow } from '../types/api';
import { answered, talkFailure, WHAT_MAX, type TalkFailure } from './supportFile';

const FIRST = 10;

export function SupportRequestList({ items }: { items: readonly SupportRequestRow[] }) {
  const { t } = useTranslation('system');
  const [all, setAll] = useState(false);
  const shown = all ? items : items.slice(0, FIRST);
  return (
    <Card
      title={t('support.requests.title')}
      footer={
        shown.length < items.length ? (
          <Button variant="outline" onClick={() => setAll(true)}>
            {t('support.requests.all', { n: items.length })}
          </Button>
        ) : undefined
      }
    >
      <div className="sup-list">
        {shown.map((r) => (
          <Request key={r.id} request={r} />
        ))}
      </div>
    </Card>
  );
}

function Request({ request }: { request: SupportRequestRow }) {
  const { t } = useTranslation('system');
  const [talk, setTalk] = useState<SupportConversation | null>(null);
  const [trouble, setTrouble] = useState<TalkFailure | null>(null);
  const [text, setText] = useState('');
  const [sending, setSending] = useState(false);

  const ask = useCallback(() => {
    setTrouble(null);
    api
      .getSupportConversation(request.id)
      .then(setTalk)
      .catch((e: unknown) => setTrouble(talkFailure(e)));
  }, [request.id]);
  useEffect(ask, [ask]);

  const say = () => {
    setSending(true);
    setTrouble(null);
    api
      .addSupportMessage(request.id, text.trim())
      .then((next) => {
        setTalk(next);
        setText('');
      })
      .catch((e: unknown) => setTrouble(talkFailure(e)))
      .finally(() => setSending(false));
  };

  // One its sender published is not known to the developers' server.
  const url = request.issue_url ?? talk?.public_url;
  return (
    <details className="sup-row">
      <summary>
        <ChevronDownIcon />
        <ClippedText className="sup-name sup-title" text={request.title} />
        {talk && (
          <Badge tone={answered(talk) ? 'info' : 'neutral'}>
            {t(answered(talk) ? 'support.requests.answered' : 'support.requests.waiting')}
          </Badge>
        )}
        {!talk && trouble && <Badge tone="warning">{t('support.requests.unknown')}</Badge>}
      </summary>
      <Stack gap={16} className="sup-talk">
        <Facts
          layout="inline"
          items={[
            { label: t('support.receipt'), value: request.receipt },
            { label: t('support.kind.label'), value: t(`support.kind.${request.kind}`) },
            { label: t('support.requests.at'), value: formatScheduleTime(request.created_at) },
            { label: t('support.requests.by'), value: request.created_by },
            ...(request.file_sent
              ? []
              : [{ label: t('support.requests.file'), value: t('support.requests.fileLost') }]),
            ...(url || (talk && talk.public !== 'no')
              ? [
                  {
                    label: t('support.requests.public'),
                    value: url ? (
                      <a className="screen-link" href={url} target="_blank" rel="noopener noreferrer">
                        {t('support.requests.publicOpen')}
                      </a>
                    ) : (
                      t('support.requests.publicWaiting')
                    ),
                  },
                ]
              : []),
          ]}
        />
        {talk && talk.messages.length > 0 && (
          <Facts
            items={talk.messages.map((m) => ({
              key: String(m.id),
              label: `${t(`support.requests.from.${m.sender}`)} · ${formatScheduleTime(m.at)}`,
              value: <p className="sup-said">{m.text}</p>,
            }))}
          />
        )}
        {trouble && <SaveNote tone="error">{t(`support.requests.failure.${trouble}`)}</SaveNote>}
        {talk ? (
          <>
            <Fields className="sup-fields">
              <Field label={t('support.requests.message')}>
                <TextArea
                  className="sup-what"
                  rows={3}
                  value={text}
                  maxLength={WHAT_MAX}
                  disabled={sending}
                  onChange={(e) => setText(e.target.value)}
                />
              </Field>
            </Fields>
            <div>
              <Button variant="outline" onClick={say} disabled={sending || text.trim() === ''}>
                {t('support.requests.say')}
              </Button>
            </div>
          </>
        ) : (
          trouble && (
            <div>
              <Button variant="outline" onClick={ask}>
                {t('support.requests.again')}
              </Button>
            </div>
          )
        )}
      </Stack>
    </details>
  );
}
