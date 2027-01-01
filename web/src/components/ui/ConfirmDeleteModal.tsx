// SPDX-License-Identifier: AGPL-3.0-only
// Destructive-consent dialog (ui-conventions §Modals case 2). Fifteen pages had each grown their
// own DeleteXModal — same busy/error state, same Cancel + Danger footer, same `.catch` wiring, ~45
// lines apiece — so a change to the confirm chrome meant fifteen edits and the copies had already
// drifted (some disabled Cancel while busy, some did not). This owns that scaffold; a caller
// supplies only what is actually specific: the title, the sentence naming the target, and the call.

import { useState, type ReactNode } from 'react';
import { Trans, useTranslation } from 'react-i18next';
import { isImeComposing } from '../../lib/ime';
import { done } from '../../lib/submitState';
import { useSubmit } from '../../lib/useSubmit';
import { confirmPhraseMatches } from './confirmPhrase';
import { Field, TextInput } from './Field';
import { FormError, FormFooter } from './FormFooter';
import { Modal } from './Modal';

interface Props {
  title: ReactNode;
  /** The sentence naming what is about to be deleted — usually a `<Trans>` with the entity name. */
  children: ReactNode;
  /** Performs the deletion. A rejection keeps the dialog open and shows the message. */
  onConfirm: () => Promise<unknown>;
  /** Shown when the rejection is not an `ApiError` (network drop, unexpected throw). */
  errorFallback: string;
  onClose: () => void;
  /** Called after `onConfirm` resolves — close the dialog and reload the list. */
  onDone: () => void;
  /** Confirm-button label. Defaults to the shared "Delete"; pass e.g. "Revoke" where that reads
   *  better for the operator. */
  confirmLabel?: ReactNode;
  /** When set, the confirm button stays disabled until the operator types exactly this (ADR-174).
   *  For a deletion whose reach is larger than the row it was started from — a folder that takes
   *  every folder and node beneath it. Leave it unset for an ordinary one-row delete. */
  confirmPhrase?: string;
  /** False while the dialog is still reading what the deletion reaches: the button waits for it. */
  ready?: boolean;
}

export function ConfirmDeleteModal({
  title,
  children,
  onConfirm,
  errorFallback,
  onClose,
  onDone,
  confirmLabel,
  confirmPhrase,
  ready = true,
}: Props) {
  const { t } = useTranslation('common');
  const form = useSubmit({ errorFallback, onDone });
  const [typed, setTyped] = useState('');
  const confirmed =
    ready && (confirmPhrase === undefined || confirmPhraseMatches(typed, confirmPhrase));

  const submit = () => {
    if (!confirmed) return;
    form.submit(() => onConfirm().then(() => done()));
  };

  return (
    <Modal
      title={title}
      onClose={onClose}
      footer={
        <FormFooter
          form={form}
          onClose={onClose}
          onSubmit={submit}
          submitLabel={confirmLabel ?? t('actions.delete')}
          canSubmit={confirmed}
          variant="danger"
        />
      }
    >
      <p className="modal-confirm-text">{children}</p>
      {confirmPhrase !== undefined && (
        <Field
          label={
            <Trans
              t={t}
              i18nKey="confirmDelete.typeToConfirm"
              values={{ phrase: confirmPhrase }}
              components={{ b: <strong /> }}
            />
          }
        >
          <TextInput
            value={typed}
            onChange={(e) => setTyped(e.target.value)}
            onKeyDown={(e) => {
              // A folder name is often Japanese: Enter that commits an IME candidate must not delete.
              if (e.key === 'Enter' && !isImeComposing(e)) submit();
            }}
            disabled={form.busy}
            autoFocus
            autoComplete="off"
            spellCheck={false}
          />
        </Field>
      )}
      <FormError form={form} />
    </Modal>
  );
}
