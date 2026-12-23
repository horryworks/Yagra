// SPDX-License-Identifier: AGPL-3.0-only
// Login (§3.6): split card — brand panel (the seal mark) on the left, sign-in on the right. SSO is
// the intended primary path and sits above the local form; the OIDC backend exists (ADR-010), so
// the button is live whenever `config.sso_enabled` says a provider is configured and inert with a
// reason when it is not. The accent colour appears only on focus. Errors are color-split: danger =
// hard failure (bad credentials / unavailable), warning = recoverable. MFA is a backend gap, so no
// MFA step here yet.

import { useEffect, useState } from 'react';
import type { ChangeEvent, FormEvent } from 'react';
import { useLocation, useNavigate } from 'react-router-dom';
import { useTranslation } from 'react-i18next';
import { api, ApiError, errMsg } from '../services/api';
import { useAutoReload } from '../hooks/useNewBuild';
import { POLL_INTERVAL_MS } from '../lib/sharedPoll';
import { useAuthStore, useConfigStore } from '../store';
import { Logo } from '../components/shell/Logo';
import { Button } from '../components/ui/Button';
import { TextInput } from '../components/ui/Field';
import { PUBLIC_PATH, postLoginTarget } from '../appGate';
import { InitialPasswordForm } from './InitialPasswordForm';
import './LoginPage.css';

type ErrTone = 'danger' | 'warning';

export function LoginPage({ embedded = false }: { embedded?: boolean }) {
  const { t } = useTranslation('auth');
  const setAuthed = useAuthStore((s) => s.setAuthed);
  const setRole = useAuthStore((s) => s.setRole);
  const navigate = useNavigate();
  const { pathname } = useLocation();
  const [username, setUsername] = useState('');
  const [password, setPassword] = useState('');
  const [error, setError] = useState<{ tone: ErrTone; message: string } | null>(null);
  const [busy, setBusy] = useState(false);
  const [ssoEnabled, setSsoEnabled] = useState(false);
  // Set when the password was right but has to be replaced before a session is issued (ADR-288).
  const [mustChange, setMustChange] = useState(false);
  // An upgrade signs everybody out into this form, still running the old build (ADR-290). Move to
  // the new one while nothing is typed; somebody mid-password gets it as they sign in
  // (`useShellReload`). Asked often: the web server is replaced after core, so the new build
  // appears some seconds after this form does.
  useAutoReload(() => !busy && !mustChange && username === '' && password === '', POLL_INTERVAL_MS);
  // Read from the store, not fetched: `App` has already settled the config by the time this screen
  // renders, and a second request for the same document would be a second answer to one question.
  const publicBoard = useConfigStore((s) => s.config?.public_dashboard) === true;

  // Whether an OIDC provider is configured — surfaces the "Continue with SSO" button.
  useEffect(() => {
    let cancelled = false;
    api
      .getConfig()
      .then((c) => !cancelled && setSsoEnabled(c.sso_enabled))
      .catch(() => !cancelled && setSsoEnabled(false));
    return () => {
      cancelled = true;
    };
  }, []);

  const startSso = () => {
    setError(null);
    setBusy(true);
    api
      .oidcAuthorize()
      .then((res) => {
        window.location.assign(res.authorize_url);
      })
      .catch((x: unknown) => {
        setBusy(false);
        setError({ tone: 'danger', message: errMsg(x, t('ssoFailed')) });
      });
  };

  const text = (set: (v: string) => void) => (e: ChangeEvent<HTMLInputElement>) =>
    set(e.target.value);

  const signedIn = (role: string) => {
    setPassword('');
    setRole(role);
    setAuthed(true);
    // A deep link stays a deep link — see `postLoginTarget`.
    const target = postLoginTarget(pathname);
    if (!embedded && target) navigate(target);
  };

  const submit = (e: FormEvent) => {
    e.preventDefault();
    setError(null);
    setBusy(true);
    api
      .login(username, password)
      .then((res) => signedIn(res.role))
      .catch((x: unknown) => {
        if (x instanceof ApiError && x.code === 'password_change_required') {
          setMustChange(true);
          return;
        }
        // Lockout/expiry are recoverable (warning); everything else is a hard danger.
        const recoverable =
          x instanceof ApiError && (x.code === 'locked_out' || x.code === 'expired');
        setError({
          tone: recoverable ? 'warning' : 'danger',
          message: errMsg(x, t('signInFailed')),
        });
      })
      .finally(() => setBusy(false));
  };

  const backToSignIn = () => {
    setPassword('');
    setMustChange(false);
  };

  return (
    <div className={embedded ? 'login login-embedded' : 'login'}>
      <div className="login-card">
        <aside className="login-brand">
          <Logo size={56} variant="mark" />
          <div className="login-brand-name">{t('nav:shell.wordmark')}</div>
          <div className="login-brand-tag">{t('brandTag')}</div>
        </aside>
        <div className="login-form-side">
          {mustChange ? (
            <InitialPasswordForm
              username={username}
              current={password}
              onSignedIn={signedIn}
              onBack={backToSignIn}
            />
          ) : (
            <>
              <h1 className="login-title">{t('signIn')}</h1>

              {ssoEnabled ? (
                <button className="login-sso" type="button" onClick={startSso} disabled={busy}>
                  {t('continueWithSso')}
                </button>
              ) : (
                <button className="login-sso" type="button" disabled title={t('ssoDisabledTitle')}>
                  {t('continueWithSso')}
                  <span className="login-sso-note">{t('ssoNotConfigured')}</span>
                </button>
              )}

              <div className="login-divider">
                <span>{t('orSignInLocally')}</span>
              </div>

              <form className="login-form" onSubmit={submit}>
                <label className="login-label">
                  {t('username')}
                  <TextInput value={username} onChange={text(setUsername)} autoComplete="username" />
                </label>
                <label className="login-label">
                  {t('password')}
                  <TextInput
                    type="password"
                    value={password}
                    onChange={text(setPassword)}
                    autoComplete="current-password"
                  />
                </label>
                <Button variant="primary" type="submit" disabled={busy}>
                  {busy ? t('signingIn') : t('signIn')}
                </Button>
              </form>

              {error && <p className={`login-error login-error-${error.tone}`}>{error.message}</p>}

              {/* The way to the public board, on the screen every anonymous visitor now lands on
                  (ADR-123 Inc.1). A plain link rather than `navigate()` deliberately: the choice
                  between the board and the app is made once per page load, above the router
                  (`App.tsx` reads the path outside it), so a client-side navigation would change the
                  address without changing what is rendered. Drawn only when the deployment actually
                  publishes a board — on a private one it would lead back to this same screen, which is
                  an affordance that lies. */}
              {!embedded && publicBoard && (
                <a className="login-public" href={PUBLIC_PATH}>
                  {t('showPublicDashboard')}
                </a>
              )}
            </>
          )}
        </div>
      </div>
    </div>
  );
}
