// SPDX-License-Identifier: AGPL-3.0-only
// Lazy route group: Flows (ADR-282) — one screen, the fleet's flow list. Lazy so the screen and its
// chart code stay out of the initial chunk; a group of one, like `events.tsx`. See `topology.tsx`
// for why the trailing `*` on the parent route is required.

import { Navigate, Route, Routes } from 'react-router-dom';
import { FlowsPage } from '../pages/FlowsPage';

export default function FlowsRoutes() {
  return (
    <Routes>
      <Route index element={<FlowsPage />} />
      <Route path="*" element={<Navigate to="/flows" replace />} />
    </Routes>
  );
}
