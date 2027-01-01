// SPDX-License-Identifier: AGPL-3.0-only
// Deleting a cloud-managed organization, Meraki or another service (ADR-174 Inc.1). Its own nodes
// go wherever they are filed; what else sits in its folders stays. Which is which is counted by the
// server, by the rule that deletes, and shown before the button can be pressed.

import { Trans, useTranslation } from 'react-i18next';
import { ConfirmDeleteModal } from '../../components/ui/ConfirmDeleteModal';
import { useLoad } from '../../lib/useLoad';
import type { OrgRemovalPreview } from '../../types/api';

export function DeleteOrgModal({
  name,
  preview,
  onConfirm,
  onClose,
  onDone,
}: {
  name: string;
  preview: () => Promise<OrgRemovalPreview>;
  onConfirm: () => Promise<unknown>;
  onClose: () => void;
  onDone: () => void;
}) {
  const { t } = useTranslation('system');
  const counts = useLoad(preview, [], { initial: null as OrgRemovalPreview | null });
  const c = counts.data;
  return (
    <ConfirmDeleteModal
      title={t('orgDelete.title')}
      onConfirm={onConfirm}
      errorFallback={t('meraki.err.delete')}
      onClose={onClose}
      onDone={onDone}
      // A count that could not be read does not block the delete: the sentence still says the rule.
      ready={!counts.loading}
    >
      <Trans
        t={t}
        i18nKey={c ? 'orgDelete.counted' : 'orgDelete.body'}
        values={{ name, nodes: c?.nodes }}
        components={{ b: <strong /> }}
      />
      {c !== null && (c.nodes_kept > 0 || c.folders_kept > 0) && (
        <> {t('orgDelete.kept', { nodes: c.nodes_kept, folders: c.folders_kept })}</>
      )}{' '}
      {t('orgDelete.final')}
    </ConfirmDeleteModal>
  );
}
