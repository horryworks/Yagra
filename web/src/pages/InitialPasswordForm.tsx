// SPDX-License-Identifier: AGPL-3.0-only
// The second step of a first sign-in: the password somebody else chose is replaced before the
// account gets a session (ADR-288). `LoginPage` shows this in place of its form when the server
// answers `password_change_required`; the server is what enforces it, this only asks.
//
// What the fields may hold is decided in `lib/password.ts`, where a test can reach it.

import { useState } from 'react';
import type { FormEvent } from 'react';
import { useTranslation } from 'react-i18next';
import { api, errMsg } from '../services/api';
import { MIN_PW, inlinePasswordProblem, validateOwnPasswordChange } from '../lib/password';
import { Button } from '../components/ui/Button';
import { TextInput } from '../components/ui/Field';

interface Props {
  username: string;
  /** The password that was just accepted, still held so the operator does not type it twice. */
  current: string;
  onSignedIn: (role: string) => void;
  onBack: () => void;
}

export function InitialPasswordForm({ username, current, onSignedIn, onBack }: Props) {
  const { t } = useTranslation('auth');
  const [next, setNext] = useState('');
  const [confirm, setConfirm] = useState('');
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const form = { current, next, confirm };
  const ready = validateOwnPasswordChange(form) === null;
  const inline = inlinePasswordProblem(form);
  const message =
    inline === 'mismatch'
      ? t('settings:password.err.mismatch')
      : inline === 'unchanged'
        ? t('settings:password.err.unchanged')
        : error;

  const submit = (e: FormEvent) => {
    e.preventDefault();
    if (!ready || busy) return;
    setError(null);
    setBusy(true);
    api
      .setInitialPassword(username, current, next)
      .then((res) => onSignedIn(res.role))
      .catch((x: unknown) => setError(errMsg(x, t('settings:password.err.failed'))))
      .finally(() => setBusy(false));
  };

  return (
    <>
      <h1 className="login-title">{t('newPasswordTitle')}</h1>
      <form className="login-form" onSubmit={submit}>
        {/* Not editable, and present so a password manager files the new password under it. */}
        <label className="login-label">
          {t('username')}
          <TextInput value={username} readOnly autoComplete="username" />
        </label>
        <label className="login-label">
          {t('settings:password.next', { min: MIN_PW })}
          <TextInput
            type="password"
            value={next}
            onChange={(e) => setNext(e.target.value)}
            autoComplete="new-password"
            autoFocus
          />
        </label>
        <label className="login-label">
          {t('settings:password.confirm')}
          <TextInput
            type="password"
            value={confirm}
            onChange={(e) => setConfirm(e.target.value)}
            autoComplete="new-password"
          />
        </label>
        <Button variant="primary" type="submit" disabled={!ready || busy}>
          {busy ? t('signingIn') : t('saveAndSignIn')}
        </Button>
        <Button type="button" onClick={onBack} disabled={busy}>
          {t('backToSignIn')}
        </Button>
      </form>
      {message && <p className="login-error login-error-danger">{message}</p>}
    </>
  );
}
