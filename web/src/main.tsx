// SPDX-License-Identifier: AGPL-3.0-only
import './lib/buildWatch'; // first: reads this tab's build before a lazy chunk touches <head>
import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import { App } from './App';
import './i18n'; // initialize i18next before anything renders
import './index.css';

const root = document.getElementById('root');
if (root) {
  createRoot(root).render(
    <StrictMode>
      <App />
    </StrictMode>,
  );
}
