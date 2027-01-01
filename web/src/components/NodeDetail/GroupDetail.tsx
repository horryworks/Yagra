// SPDX-License-Identifier: AGPL-3.0-only
// Group detail pane (shown in the split when a group row is selected, instead of a node detail).
// No tabs: a header (type eyebrow · breadcrumb name · counts · Edit/Add actions) over a Health
// rollup (full-width bar + per-state legend), the folder's network map (ADR-191 Inc.2) and the
// group's direct members — its subfolders, then
// its nodes. Reuses the parent page's modals for edit and add-node. The breadcrumb's ancestors and
// every member row open what they name (ADR-142).

import { useMemo } from 'react';
import { Trans, useTranslation } from 'react-i18next';
import { Link } from 'react-router-dom';
import { Callout } from '../ui/Section';
import { api } from '../../services/api';
import { useLoad } from '../../lib/useLoad';
import { thresholdRulesHref } from '../../pages/thresholdQuery';
import { addressText } from '../../lib/nodeAddress';
import { nodeProfileOf } from '../../lib/nodeProfile';
import { StatusDot } from '../ui/StatusDot';
import { Badge } from '../ui/Badge';
import { Button } from '../ui/Button';
import { HealthBar } from '../HealthBar/HealthBar';
import { GroupIcon } from '../NodeTree/GroupIcon';
import {
  asGroupType,
  buildNodeTree,
  findTreeGroup,
  groupTrail,
  STATE_ORDER,
  subtreeTallyMap,
  tallyStates,
  type StateCounts,
} from '../../lib/nodeTree';
import { stateLabel } from '../../lib/format';
import { nodeBadges } from '../../lib/nodeKind';
import { NodeBadgeTag } from '../ui/NodeBadgeTag';
import { brandBadgeClass } from '../../lib/brandBadge';
import { GROUP_ORIGIN_BADGE_BRANDS, GROUP_ORIGIN_BADGES, groupOriginOf } from '../../lib/groupOrigin';
import type { NodeGroup, NodeSummary } from '../../types/api';
import { GroupCrumbs } from './GroupCrumbs';
import { PinButton } from './PinButton';
import { ActionMenu } from '../ui/ActionMenu';
import { canRunDiscovery } from '../NodeTree/nodeTreeMenu';
import { PrefixGaps } from './PrefixGapsSection';
import { GroupMapSection } from './GroupMapSection';
import { InlineNotes } from '../ui/InlineNotes';
import { SectionHead } from '../ui/Section';
import { Stack } from '../ui/Page';
import { membersTrailer, type MemberFetch } from './groupMembers';
import { LocalTimeParts } from './LocalTimeParts';
import { ChevronDownIcon } from '../ui/icons';
import './NodeDetail.css';
import './GroupDetail.css';

interface Props {
  group: NodeGroup;
  groups: NodeGroup[];
  nodes: NodeSummary[];
  /** The server's per-group DIRECT member counts (`/fleet/group-summary`) — the same input the tree
   *  row's rollup uses. Required, and that is the point: see the rollup note below. */
  groupCounts: Record<string, StateCounts>;
  /** Where this folder's direct-member fetch stands (`groupMembers.ts::memberFetchState`). Required:
   *  without it an unanswered fetch reads exactly like an empty folder. */
  membersFetch: MemberFetch;
  /** Fetch this folder's members again after a failure. Absent ⇒ no retry control. */
  onRetryMembers?: () => void;
  canEdit: boolean;
  onEditGroup: (group: NodeGroup) => void;
  onAddNode: () => void;
  /** Open an ancestor folder from the title's breadcrumb (ADR-142). Absent ⇒ plain text. */
  onOpenGroup?: (groupId: string) => void;
  /** Open a member node from its row (ADR-142). Absent ⇒ the rows are not pressable. */
  onOpenNode?: (nodeId: string) => void;
  /** Where a refused pin is reported (ADR-146). Absent ⇒ no pin button. */
  onPinError?: (e: unknown) => void;
  /** The folder actions that were only in the tree's right-click menu (ADR-209 decision 9).
   *  Each absent ⇒ its button is not drawn. */
  onAddSubgroup?: () => void;
  /** Open the maintenance dialog with this folder as its scope (ADR-209 decision 11). Gated by the
   *  caller on `manage_maintenance` alone, not on `canEdit` (ADR-056). */
  onSetMaintenance?: () => void;
  onRunDiscovery?: () => void;
  onSortChildren?: (direction: 'asc' | 'desc') => void;
  /** After the folder's note was saved in place (ADR-239): re-read the folder list. */
  onNotesSaved?: () => void;
  /** Re-read the folder list: its delivery answer has run past its own boundary (ADR-252). */
  onReload?: () => void;
}

export function GroupDetail({
  group,
  groups,
  nodes,
  groupCounts,
  membersFetch,
  onRetryMembers,
  canEdit,
  onEditGroup,
  onAddNode,
  onOpenGroup,
  onOpenNode,
  onPinError,
  onAddSubgroup,
  onSetMaintenance,
  onRunDiscovery,
  onSortChildren,
  onNotesSaved,
  onReload,
}: Props) {
  const { t } = useTranslation('nodes');
  // How many rules name this folder. Asked only of a caller who may read the ruleset; the link is
  // drawn for them alone (ADR-056).
  const folderRules = useLoad(
    () =>
      canEdit
        ? api
            .listThresholds({ scope_level: 'group_id', scope_id: group.id, limit: 1 })
            .then((p): number | null => p.total)
        : Promise.resolve<number | null>(null),
    [canEdit, group.id],
    { initial: null as number | null, onConfigChange: true },
  );
  // The profiles, to name each node's and mark the generic one (ADR-231). Reading them needs the
  // same permission as editing; a caller without it sees no profile on the rows.
  const profiles = useLoad(
    () => (canEdit ? api.listProfiles() : Promise.resolve([])),
    [canEdit],
    { initial: [] as Awaited<ReturnType<typeof api.listProfiles>>, onConfigChange: true },
  );
  // 🚨 **The rollup comes from the server counts, exactly as the tree row's does** (ADR-125). It
  // used to be `tallyStates(descendantNodes(...))` over the members that happened to be LOADED,
  // while the row beside it read `subtreeTallyMap(groupCounts)` — so the same folder could show two
  // different numbers, and which one you got depended on what had been fetched
  // (`extensibility.md` §3). It also cost the whole subtree load: the member cache fetched every
  // descendant folder purely so this arithmetic would come out right, which on the deployment this
  // was measured on meant selecting a root folder fired ~500 requests.
  //
  // The tree is built from the groups alone — `buildNodeTree(groups, [])` — because only the shape
  // is needed here; the nodes are not walked at all. Memoized because this component re-renders on
  // every SSE frame.
  const { tally, subgroups, subtreeTally } = useMemo(() => {
    const roots = buildNodeTree(groups, []).roots;
    const byGroup = subtreeTallyMap(roots, groupCounts);
    return {
      tally: byGroup.get(group.id) ?? tallyStates([]),
      // The tree's own `children`, so Members lists the subfolders in the order the tree beside it
      // does (`sort_order`, then name) without a second sort that could disagree (ADR-142 decision 7).
      subgroups: findTreeGroup(roots, group.id)?.children ?? [],
      subtreeTally: byGroup,
    };
  }, [groups, groupCounts, group.id]);
  const directMembers = useMemo(
    () => nodes.filter((n) => n.group_id === group.id),
    [nodes, group.id],
  );
  const trail = groupTrail(groups, group.id);
  // Null for a folder a person made — and for an origin this build does not know (see the lib).
  const origin = groupOriginOf(group);
  const memberRows = subgroups.length + directMembers.length;
  const trailer = membersTrailer(membersFetch, memberRows);

  return (
    <div className="nd">
      <div className="nd-head">
        <div className="nd-eyebrow">
          <GroupIcon type={asGroupType(group.group_type)} />{' '}
          {group.group_type === 'generic'
            ? t('groupType.genericFolder')
            : t(`groupType.${group.group_type}`)}
        </div>
        <div className="nd-namerow">
          <div className="nd-namewrap">
            <span className="nd-name">
              {trail.length ? (
                // The last segment is this pane, so it is never a link (ADR-142 decision 3).
                <GroupCrumbs trail={trail} onOpenGroup={onOpenGroup} linkLast={false} />
              ) : (
                group.name
              )}
            </span>
            {/* Who keeps this folder, in words. The tree says it with one letter and a tooltip
                (`BRAND_MONOGRAMS`), which a touch screen cannot hover — so opening the folder is
                where the word is always readable (ADR-055 R4), as a node's header does for its
                kind. */}
            {origin && (
              <span
                className={`nd-kind${brandBadgeClass(GROUP_ORIGIN_BADGE_BRANDS[origin])}`}
                title={t(`tree.origin.${origin}`)}
              >
                {GROUP_ORIGIN_BADGES[origin]}
              </span>
            )}
          </div>
          {(canEdit || onPinError || onSetMaintenance) && (
            <div className="nd-actions">
              {/* Not gated on `canEdit`: any signed-in account may pin a folder (ADR-146). */}
              {onPinError && <PinButton kind="group" id={group.id} onError={onPinError} />}
              {canEdit && (
                <Button variant="outline" onClick={() => onEditGroup(group)}>
                  {t('group.edit')}
                </Button>
              )}
              {/* Beside Edit, as on a node's header. Its own permission, not `canEdit`: an account
                  may open a maintenance window without being allowed to reshape the inventory. */}
              {onSetMaintenance && (
                <Button variant="outline" onClick={onSetMaintenance}>
                  {t('detail.maintenance')}
                </Button>
              )}
              {canEdit && (
                <>
                  {onAddSubgroup && (
                    <Button variant="outline" onClick={onAddSubgroup}>
                      {t('group.addSubgroup')}
                    </Button>
                  )}
                  {/* Only a folder with IP ranges has anything to scan — the tree's own rule. */}
                  {onRunDiscovery && canRunDiscovery(group, { canEdit }) && (
                    <Button variant="outline" onClick={onRunDiscovery}>
                      {t('tree.runDiscovery')}
                    </Button>
                  )}
                  {onSortChildren && (
                    <ActionMenu
                      label={t('group.sort')}
                      align="end"
                      items={[
                        {
                          key: 'asc',
                          label: t('tree.sortAsc'),
                          onSelect: () => onSortChildren('asc'),
                        },
                        {
                          key: 'desc',
                          label: t('tree.sortDesc'),
                          onSelect: () => onSortChildren('desc'),
                        },
                      ]}
                      trigger={(p) => (
                        <Button {...p} variant="outline">
                          {t('group.sort')}
                          <ChevronDownIcon />
                        </Button>
                      )}
                    />
                  )}
                  {/* The rules written on this folder live on Alerts ▸ Threshold rules (ADR-230
                      decision 5); the count is the server's, so it is not a capped prefix. */}
                  <Link
                    className="btn btn-outline"
                    to={thresholdRulesHref({ target: group.id })}
                  >
                    {folderRules.data == null
                      ? t('nav:alerts.rules')
                      : t('groupDetail.thresholdRules', { count: folderRules.data })}
                  </Link>
                  <Button variant="primary" onClick={onAddNode}>
                    {t('add.node')}
                  </Button>
                </>
              )}
            </div>
          )}
        </div>
        <div className="nd-sub">
          <span>
            {tally.total} {t('common:noun.node', { count: tally.total })}
          </span>
          <span className="nd-sep">·</span>
          <span>{t('count.subgroup', { count: subgroups.length })}</span>
          <span className="nd-sep">·</span>
          <span className={tally.needAttention ? 'nd-attention' : undefined}>
            {t('inventory.needAttention', { count: tally.needAttention })}
          </span>
          <LocalTimeParts
            zone={group.effective_time_zone}
            delivery={group.delivery}
            onStale={onReload}
          />
        </div>
      </div>

      <div className="nd-grpbody">
        {/* NetBox made this folder and no longer lists it (ADR-100 decision 12). A state of the
            folder, so a status band; deleting it stays a person's call (decision 5). */}
        {group.netbox_missing && (
          <Callout tone="warning" status className="nd-netbox-missing">
            {/* The same mark for a Yagra Census folder (ADR-286); the origin says whose. */}
            {origin === 'census' ? (
              <Trans
                t={t}
                i18nKey="groupDetail.censusMissing"
                components={{ lnk: <Link to="/settings/integrations/census" /> }}
              />
            ) : (
              <Trans
                t={t}
                i18nKey="groupDetail.netboxMissing"
                components={{ lnk: <Link to="/settings/integrations/netbox" /> }}
              />
            )}
          </Callout>
        )}
        {/* First in the body (ADR-239): how to get in and who holds the key is what a person opens
            a site to find, and it is written right here rather than in the Edit folder dialog. */}
        <InlineNotes
          value={group.notes}
          canEdit={canEdit}
          errorFallback={t('err.saveGroup')}
          placeholder={t('field.groupNotesPlaceholder')}
          onSave={(notes) => api.setNodeGroupNotes(group.id, notes)}
          onSaved={onNotesSaved}
        />
        <Stack as="section" gap={8}>
          <SectionHead title={t('groupDetail.health')} />
          <HealthBar tally={tally} className="nd-grp-healthbar" />
          <div className="nd-grp-legend">
            {STATE_ORDER.filter((s) => tally.counts[s] > 0).map((s) => (
              <span className="nd-grp-legend-item" key={s}>
                <StatusDot state={s} withLabel={false} />
                {tally.counts[s]} {stateLabel(s)}
              </span>
            ))}
            {tally.total === 0 && <span className="nd-muted">{t('groupDetail.noNodes')}</span>}
          </div>
        </Stack>

        {/* The folder's network map (ADR-191 Inc.2), right under Health: what the folder is next to
            how it is wired. Pressing a box selects it in the tree. */}
        <GroupMapSection groupId={group.id} onOpenNode={onOpenNode} onOpenGroup={onOpenGroup} />

        {/* The folder's labels (ADR-135 inc. 2). Two marked groups, same as a node's overview: its
            own and the ones it inherits from above. Hidden entirely when it carries neither — an
            empty section would claim the operator had decided something they have not. The
            inherited half is `effective_tags` minus `tags`, both resolved on the row by the
            server, so nothing here walks the folder tree. */}
        {group.effective_tags.length > 0 && (
          <Stack as="section" gap={8}>
            <SectionHead title={t('groupDetail.tags')} />
            {/* One block, so the inherited heading keeps its own top margin and sits on its chips. */}
            <div>
              {group.tags.length > 0 && (
                <div className="nd-tag-chips">
                  {[...group.tags]
                    .sort((a, b) => a.localeCompare(b))
                    .map((label) => (
                      <Badge tone="tag" key={label}>
                        {label}
                      </Badge>
                    ))}
                </div>
              )}
              {group.effective_tags.some((l) => !group.tags.includes(l)) && (
                <>
                  <div className="nd-tag-inherited-t">{t('field.tagsInheritedFrom')}</div>
                  <div className="nd-tag-chips">
                    {group.effective_tags
                      .filter((l) => !group.tags.includes(l))
                      .sort((a, b) => a.localeCompare(b))
                      .map((label) => (
                        <Badge tone="tag" key={label}>
                          {label}
                        </Badge>
                      ))}
                  </div>
                </>
              )}
            </div>
          </Stack>
        )}

        {/* The site's IP prefixes (ADR-100 decision 10). Drawn only when the folder has some,
            which for a Region — and for every folder on a deployment with no NetBox — is never.
            An empty section here would read as "this site has no subnets", a claim nothing has
            made. */}
        {group.prefixes.length > 0 && (
          <Stack as="section" gap={8}>
            <SectionHead title={t('groupDetail.prefixes')} />
            <div className="nd-prefixes">
              {group.prefixes.map((p) => (
                <div className="nd-prefix" key={p.prefix}>
                  <span className="nd-prefix-cidr mono">{p.prefix}</span>
                  {p.description && <span className="nd-prefix-desc">{p.description}</span>}
                  {/* Where the range came from (ADR-131). Worth saying here for the same reason
                      the editor disables a sync row: an operator looking at a range they cannot
                      change should be able to see why without opening the dialog. */}
                  <span className="nd-prefix-src">{t(`group.prefixSource.${p.source}`)}</span>
                </div>
              ))}
            </div>
          </Stack>
        )}

        {/* The subnets this folder's devices carry that its prefixes do not cover (ADR-170).
            Always drawn, unlike the list above: a folder with no prefixes at all is exactly the
            one whose every subnet is missing. */}
        <PrefixGaps groupId={group.id} />

        <Stack as="section" gap={8}>
          <SectionHead title={t('groupDetail.members')} />
          {/* One block: the trailing lines are paragraphs whose margins the list sets, as before. */}
          <div>
            {memberRows > 0 && (
              <div className="nd-members">
                {/* Subfolders first, then nodes (ADR-142 Inc.2). The count is the subtree's, from
                  the same server rollup as the header — never the members that happen to be loaded. */}
                {subgroups.map((g) => {
                  const total = subtreeTally.get(g.id)?.total ?? 0;
                  const body = (
                    <>
                      <GroupIcon type={asGroupType(g.group_type)} />
                      <span className="nd-member-name">{g.name}</span>
                      <span className="nd-member-count">
                        {total} {t('common:noun.node', { count: total })}
                      </span>
                    </>
                  );
                  return onOpenGroup ? (
                    <button
                      type="button"
                      className="nd-member nd-member-link nd-member-group"
                      key={`g:${g.id}`}
                      onClick={() => onOpenGroup(g.id)}
                    >
                      {body}
                    </button>
                  ) : (
                    <div className="nd-member nd-member-group" key={`g:${g.id}`}>
                      {body}
                    </div>
                  );
                })}
                {directMembers.map((n) => {
                  const body = (
                    <>
                      <StatusDot state={n.state} withLabel={false} />
                      <span className="nd-member-name">{n.name}</span>
                      {nodeBadges({
                        kind: n.kind,
                        merakiProductType: n.meraki_product_type,
                        merakiRepeater: n.meraki_repeater,
                        cloudDevice: n.cloud_device,
                      }).map((badge) => (
                        <NodeBadgeTag
                          key={badge.text}
                          badge={badge}
                          className="nd-kind"
                          label={t(badge.labelKey)}
                        />
                      ))}
                      <span className="nd-member-addr mono">
                        {addressText(n.address, t, { meshRepeater: n.meraki_repeater })}
                      </span>
                      {(() => {
                        const prof = nodeProfileOf(profiles.data, n.profile_id);
                        return prof ? (
                          <span className="nd-member-profile">
                            {prof.name}
                            {prof.fallback && <Badge tone="warning">{t('profile.generic')}</Badge>}
                          </span>
                        ) : null;
                      })()}
                    </>
                  );
                  // A real button, so the row is reachable by keyboard like every other drill-in
                  // (ui-conventions.md "Accessibility / operability"), not a div with a click handler.
                  return onOpenNode ? (
                    <button
                      type="button"
                      className="nd-member nd-member-link"
                      key={n.id}
                      onClick={() => onOpenNode(n.id)}
                    >
                      {body}
                    </button>
                  ) : (
                    <div className="nd-member" key={n.id}>
                      {body}
                    </div>
                  );
                })}
              </div>
            )}
            {/* "Nothing here" only after the fetch has answered (`groupMembers.ts`). The subfolder
              rows above never wait on it, so they stay drawn over a loading or failed line. */}
            {trailer === 'empty' && <p className="nd-muted">{t('groupDetail.noMembers')}</p>}
            {trailer === 'loading' && <p className="nd-muted">{t('tree.loadingNodes')}</p>}
            {trailer === 'failed' && (
              <p className="nd-muted">
                {t('tree.loadFailed')}{' '}
                {onRetryMembers && (
                  <Button variant="ghost" onClick={onRetryMembers}>
                    {t('tree.retry')}
                  </Button>
                )}
              </p>
            )}
          </div>
        </Stack>
      </div>
    </div>
  );
}
