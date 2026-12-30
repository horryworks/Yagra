// SPDX-License-Identifier: AGPL-3.0-only
// Lazy route group: Settings — eighteen administration screens (Yagra health, pollers,
// integrations, AI, users/roles/auth/TLS/tokens, audit, monitoring settings, config bundle,
// support bundle, relocation, upgrade, preferences, about). Mounted by `routes.tsx` at
// `settings/*` through `React.lazy`: this is the largest group by far and almost none of it is on
// an operator's daily path.
//
// Two screens left in ADR-055 Inc.2 and their old paths redirect from `routes.tsx`: Forwarding to
// the Events tab (it relays received passive data, and the rest of that pipeline was already
// there), and Credentials to Nodes (device keys are part of collection, not of who may sign in).
//
// One boundary for the whole group: the group component stays mounted across its screens, so only
// the first entry suspends and moving between settings tabs never flashes the fallback. See
// `topology.tsx` for the rest of the reasoning, including why the trailing `*` is required.
//
// `/settings` itself redirects from `routes.tsx` (statically) so a bare visit lands on System
// health without paying for this chunk first; the index route here covers the trailing-slash form.

import { Navigate, Route, Routes } from 'react-router-dom';
import { SystemHealthPage } from '../pages/SystemHealthPage';
import { PollersPage } from '../pages/PollersPage';
import { IntegrationsCatalogPage } from '../pages/integrations/IntegrationsCatalogPage';
import { MerakiIntegrationPage } from '../pages/integrations/MerakiIntegrationPage';
import { MerakiOrgPage } from '../pages/integrations/MerakiOrgPage';
import { NetboxIntegrationPage } from '../pages/integrations/NetboxIntegrationPage';
import { CensusIntegrationPage } from '../pages/integrations/CensusIntegrationPage';
import { CloudIntegrationPage } from '../pages/integrations/CloudIntegrationPage';
import { CloudOrgPage } from '../pages/integrations/CloudOrgPage';
import { GitRemotePage } from '../pages/integrations/GitRemotePage';
import { AiSettingsPage } from '../pages/AiSettingsPage';
import { UsersPage } from '../pages/UsersPage';
import { RolesPage } from '../pages/RolesPage';
import { AuthSettingsPage } from '../pages/AuthSettingsPage';
import { TlsSettingsPage } from '../pages/TlsSettingsPage';
import { ApiTokensPage } from '../pages/ApiTokensPage';
import { AuditPage } from '../pages/AuditPage';
import { SystemSettingsPage } from '../pages/SystemSettingsPage';
import { ConfigBundlePage } from '../pages/ConfigBundlePage';
import { RelocationPage } from '../pages/RelocationPage';
import { SupportBundlePage } from '../pages/SupportBundlePage';
import { UpgradePage } from '../pages/UpgradePage';
import { AboutPage } from '../pages/AboutPage';

export default function SettingsRoutes() {
  return (
    <Routes>
      {/* The tab lands on System health (the first sidebar item). */}
      <Route index element={<Navigate to="/settings/system-health" replace />} />
      <Route path="system-health" element={<SystemHealthPage />} />
      <Route path="pollers" element={<PollersPage />} />
      <Route path="integrations" element={<IntegrationsCatalogPage />} />
      <Route path="integrations/meraki" element={<MerakiIntegrationPage />} />
      {/* One organization's devices and import settings (ADR-164 Inc.4/5). `:orgId` is the
          organization's Yagra uuid — `merakiOrgPath` in `merakiOrgRow.ts` is the one place that
          spells this path for a link. */}
      <Route path="integrations/meraki/:orgId" element={<MerakiOrgPage />} />
      <Route path="integrations/netbox" element={<NetboxIntegrationPage />} />
      <Route path="integrations/census" element={<CensusIntegrationPage />} />
      {/* Cloud-managed devices (ADR-299); `cloudOrgs.ts` spells both paths for a link. */}
      <Route path="integrations/cloud/:provider" element={<CloudIntegrationPage />} />
      <Route path="integrations/cloud/:provider/:orgId" element={<CloudOrgPage />} />
      <Route path="integrations/git" element={<GitRemotePage />} />
      <Route path="ai" element={<AiSettingsPage />} />
      <Route path="users" element={<UsersPage />} />
      <Route path="roles" element={<RolesPage />} />
      <Route path="auth" element={<AuthSettingsPage />} />
      <Route path="tls" element={<TlsSettingsPage />} />
      <Route path="api-tokens" element={<ApiTokensPage />} />
      <Route path="audit" element={<AuditPage />} />
      <Route path="system" element={<SystemSettingsPage />} />
      <Route path="config-bundle" element={<ConfigBundlePage />} />
      <Route path="support-bundle" element={<SupportBundlePage />} />
      <Route path="relocation" element={<RelocationPage />} />
      <Route path="upgrade" element={<UpgradePage />} />
      <Route path="about" element={<AboutPage />} />
      <Route path="*" element={<Navigate to="/dashboard" replace />} />
    </Routes>
  );
}
