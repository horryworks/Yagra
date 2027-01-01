// SPDX-License-Identifier: AGPL-3.0-only
// Left sidebar (§2.1, decision 4): the selected section's sub-features, split into labeled groups
// so read/monitor screens sit apart from configuration screens. Collapsible to a narrow rail.
// Active item = accent (orange) left border + tertiary background. Items whose backend isn't built yet are
// gathered into a trailing "Coming soon" group (dimmed, each marked with a small dot) so the IA
// stays complete without cluttering the working items.
//
// COLLAPSED STILL READS (ADR-055 R4). The rail used to be 52px of two-letter monograms — `Ms`,
// `Mb`, `Cl`, `Pr` — which are legible only to someone who already knows the menu, i.e. exactly the
// person who does not need it. It is 120px now and shows the real label, wrapping to two lines;
// `NavItem.mono` is gone rather than left unused. What collapsing buys drops from 168px to 100px,
// and that is the trade: a rail nobody can read is not saving anything, it is just narrower.
//
// The group headers do go away when collapsed — a rule between groups says "these cluster" without
// spending a line on a word that will not fit — but no *item* is ever reduced to a code.

import { NavLink, useLocation } from 'react-router-dom';
import { useTranslation } from 'react-i18next';
import { itemLandingPath, sectionForPath, sidebarGroups } from '../../nav';
import { usePrefsStore } from '../../prefs';
import { useLacking, useSectionRouteStore } from '../../store';
import { runningCount, useTroubleshootStore } from '../../troubleshoot/store';
import { ChevronsLeftIcon, ChevronsRightIcon } from '../ui/icons';
import './SideBar.css';

export function SideBar() {
  const { t } = useTranslation('nav');
  const { pathname } = useLocation();
  const section = sectionForPath(pathname);
  const collapsed = usePrefsStore((s) => s.sidebarCollapsed);
  const toggle = usePrefsStore((s) => s.toggleSidebar);
  const byItem = useSectionRouteStore((s) => s.byItem);
  // Live "Analysis runs" badge — the number of running troubleshoot jobs (like the TopBar bell
  // badge reads the alert store). Resolved from the item's `liveBadge` discriminator below.
  const runningRuns = useTroubleshootStore((s) => runningCount(s.jobs));
  // Only what this account can open (ADR-304).
  const lacking = useLacking();
  const groups = sidebarGroups(section, lacking);

  return (
    <aside className={collapsed ? 'sidebar collapsed' : 'sidebar'}>
      <div className="sidebar-head">
        {!collapsed && <span className="sidebar-title">{t(section.labelKey)}</span>}
        <button
          className="sidebar-toggle"
          onClick={toggle}
          title={collapsed ? t('shell.expand') : t('shell.collapse')}
          aria-label={collapsed ? t('shell.expandSidebar') : t('shell.collapseSidebar')}
        >
          {collapsed ? <ChevronsRightIcon width={14} height={14} /> : <ChevronsLeftIcon width={14} height={14} />}
        </button>
      </div>
      <nav className="sidebar-nav">
        {groups.map((group, gi) => (
          <div
            className={group.comingSoon ? 'sidebar-group soon' : 'sidebar-group'}
            key={group.labelKey ?? `group-${gi}`}
          >
            {!collapsed && group.labelKey && (
              <div className="sidebar-group-head">{t(group.labelKey)}</div>
            )}
            {group.items.map((item) => (
              <NavLink
                key={item.path}
                // The item's own last route, search term and filters included (ADR-134 Inc.3).
                // `NavLink` lights by pathname alone, so the query does not change which is active.
                to={itemLandingPath(item, byItem, lacking)}
                // `end` so the section-root item (e.g. /nodes) isn't kept active on children.
                end={item.path === section.path || item.path.split('/').length <= 2}
                className={({ isActive }) => (isActive ? 'sidebar-item active' : 'sidebar-item')}
                title={`${t(item.labelKey)} — ${t(item.descKey)}`}
              >
                <span className="sidebar-label">{t(item.labelKey)}</span>
                {item.liveBadge === 'troubleshoot-runs' && runningRuns > 0 && (
                  <span className="sidebar-count">{runningRuns}</span>
                )}
                {!item.implemented && (
                  <span className="sidebar-soon" title={t('shell.notImplemented')} />
                )}
              </NavLink>
            ))}
          </div>
        ))}
      </nav>
    </aside>
  );
}
