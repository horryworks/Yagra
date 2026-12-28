// SPDX-License-Identifier: AGPL-3.0-only
// About (Settings ▸ About). Product identity + versions in one place. The running core/API
// version comes from the backend (`GET /api/v1/version`, public); the WebUI build version is
// baked in at compile time (Vite `define`, from package.json). Showing both makes a core/web
// skew during a rolling upgrade visible. Read-only, no auth needed to render.
//
// The band is the brand seal at panel scale, like the login page's: the same mark, on the same
// fixed orange in both themes.

import { useEffect, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { PageHeader } from '../components/ui/PageHeader';
import { Page } from '../components/ui/Page';
import { Facts } from '../components/ui/Facts';
import { BookIcon, GitHubIcon, GlobeIcon } from '../components/ui/icons';
import { Logo } from '../components/shell/Logo';
import { api } from '../services/api';
import { REPOSITORY, shownUrl, siteUrl } from './aboutLinks';
import './AboutPage.css';

/** The network behind the band's name. Decoration: it says nothing the page does not. */
function BandNetwork() {
  return (
    <svg className="about-net" viewBox="0 0 320 160" aria-hidden="true">
      <path
        fill="none"
        stroke="currentColor"
        strokeWidth="2"
        d="M160 160V112L112 64V16M160 112L208 64L176 16M208 64L256 32V0M256 32L304 56L320 96M208 64L248 112L232 160M248 112L304 136M112 64L64 88L40 40M64 88L48 144"
      />
      <g fill="currentColor">
        {NET_NODES.map(([cx, cy, r]) => (
          <circle key={`${cx},${cy}`} cx={cx} cy={cy} r={r} />
        ))}
      </g>
    </svg>
  );
}

const NET_NODES = [
  [160, 112, 6],
  [112, 64, 7],
  [208, 64, 7],
  [112, 16, 4],
  [176, 16, 4],
  [256, 32, 5],
  [304, 56, 4],
  [248, 112, 5],
  [304, 136, 4],
  [64, 88, 5],
  [40, 40, 4],
  [48, 144, 4],
] as const;

export function AboutPage() {
  const { t, i18n } = useTranslation('settings');
  const [coreVersion, setCoreVersion] = useState<string | null>(null);
  const [coreError, setCoreError] = useState(false);

  useEffect(() => {
    let cancelled = false;
    api
      .getVersion()
      .then((v) => {
        if (!cancelled) setCoreVersion(v.core);
      })
      .catch(() => {
        if (!cancelled) setCoreError(true);
      });
    return () => {
      cancelled = true;
    };
  }, []);

  const core = coreError ? t('about.unavailable') : (coreVersion ?? '…');
  const website = siteUrl(i18n.language, '/');
  const docs = siteUrl(i18n.language, '/docs/');
  const links = [
    { href: website, icon: <GlobeIcon />, label: t('about.website'), shown: shownUrl(website) },
    { href: docs, icon: <BookIcon />, label: t('about.docs'), shown: shownUrl(docs) },
    { href: REPOSITORY, icon: <GitHubIcon />, label: 'GitHub', shown: 'horryworks/Yagra' },
  ];

  return (
    <Page layout="sections">
      <PageHeader
        title={t('about.title')}
        trail={[{ label: t('nav:sections.settings') }, { label: t('about.title') }]}
      />
      <section className="about">
        <div className="about-band">
          <BandNetwork />
          <Logo size={88} variant="mark" />
          <div className="about-id">
            <h2 className="about-name">{t('nav:shell.wordmark')}</h2>
            <p className="about-tagline">{t('about.tagline')}</p>
          </div>
        </div>
        <Facts
          layout="grid"
          className="about-facts"
          items={[
            {
              label: t('about.coreVersion'),
              value: <span className="about-value mono">{core}</span>,
            },
            {
              label: t('about.webuiVersion'),
              value: <span className="about-value mono">{__APP_VERSION__}</span>,
            },
            {
              label: t('about.license'),
              value: (
                <a
                  className="about-value"
                  href={`${REPOSITORY}/blob/main/LICENSE`}
                  target="_blank"
                  rel="noreferrer"
                >
                  AGPL-3.0-only
                </a>
              ),
            },
          ]}
        />
        <nav className="about-links" aria-label={t('about.title')}>
          {links.map((l) => (
            <a key={l.href} className="about-link" href={l.href} target="_blank" rel="noreferrer">
              {l.icon}
              <span>
                <span className="about-link-name">{l.label}</span>
                <span className="about-link-url">{l.shown}</span>
              </span>
            </a>
          ))}
        </nav>
      </section>
    </Page>
  );
}
