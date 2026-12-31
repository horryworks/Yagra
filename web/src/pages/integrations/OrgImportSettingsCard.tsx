// SPDX-License-Identifier: AGPL-3.0-only
// How a cloud-managed organization's devices become nodes: the card on the Cisco Meraki
// organization's page and on another service's (ADR-299), which keep the same three settings.

import { useEffect, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { errMsg } from '../../services/api';
import { Button } from '../../components/ui/Button';
import { Card } from '../../components/ui/Card';
import { Field, TextInput } from '../../components/ui/Field';
import { CheckField, SaveNote } from '../../components/ui/FormLayout';
import {
  MAX_DEVICES_MIN,
  maxDevicesRange,
  parseMaxDevices,
} from './merakiDevices';
import './MerakiOrgPage.css';

export interface OrgImportSettings {
  import_devices: boolean;
  file_by_prefix: boolean;
  max_devices: number;
}

/** How the organization's devices become nodes: by themselves or not, filed by IP range or not,
 *  and how many at most.
 *
 *  ⚠️ The form follows the server until the operator touches it (the shape `ApSettings` uses): a
 *  reload after "Sync now" would otherwise put the stored cap back under a half-typed one.
 *
 *  ⚠️ And it starts following again only once the reload a save asked for **has arrived**
 *  (`onSaved` resolves then). Lowering `edited` at the moment of the save handed the form back to
 *  an `org` that was still the old one, so what had just been saved flicked back to its previous
 *  value until the list came in — two round trips and the whole device list later. */
export function OrgImportSettingsCard({
  org,
  importLabel,
  canConfig,
  maxDevices,
  save: send,
  onSaved,
}: {
  org: OrgImportSettings & { name: string };
  importLabel: string;
  canConfig: boolean;
  /** The highest limit the server takes for this service. */
  maxDevices: number;
  save: (settings: OrgImportSettings) => Promise<unknown>;
  /** Reload the page's data; resolves when the new values are in. */
  onSaved: () => Promise<void>;
}) {
  const { t } = useTranslation('system');
  const [edited, setEdited] = useState(false);
  const [importDevices, setImportDevices] = useState(org.import_devices);
  const [fileByPrefix, setFileByPrefix] = useState(org.file_by_prefix);
  const [maxText, setMaxText] = useState(String(org.max_devices));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  /** What was just saved, until the page has read it: when that read fails, `org` is still the old
   *  one, and following it would look as if the save had been undone. */
  const [saved, setSaved] = useState<OrgImportSettings | null>(null);
  useEffect(() => setSaved(null), [org]);
  const stored = saved ?? org;

  useEffect(() => {
    if (edited) return;
    setImportDevices(stored.import_devices);
    setFileByPrefix(stored.file_by_prefix);
    setMaxText(String(stored.max_devices));
  }, [edited, stored.import_devices, stored.file_by_prefix, stored.max_devices]);

  const max = parseMaxDevices(maxText, maxDevices);

  const save = () => {
    if (max === null) return;
    setBusy(true);
    setError(null);
    const next = { import_devices: importDevices, file_by_prefix: fileByPrefix, max_devices: max };
    send(next)
      .then(() => setSaved(next))
      // Still `busy` while the reload runs, so nothing can be typed into a form about to follow it.
      .then(() => onSaved())
      .then(() => setEdited(false))
      .catch((e: unknown) => setError(errMsg(e, t('meraki.err.saveImportSettings'))))
      .finally(() => setBusy(false));
  };

  // A reader sees the values and cannot change them; only the Save button is withheld (ADR-056).
  const locked = !canConfig || busy;

  return (
    <Card
      className="meraki-orgpage-settings"
      title={t('meraki.settings.title')}
      footer={
        canConfig && (
          <>
            {error && <SaveNote tone="error">{error}</SaveNote>}
            <Button variant="primary" disabled={busy || !edited || max === null} onClick={save}>
              {t('common:actions.save')}
            </Button>
          </>
        )
      }
    >
      <CheckField
        checked={importDevices}
        disabled={locked}
        onChange={(next) => {
          setEdited(true);
          setImportDevices(next);
        }}
        label={importLabel}
      />

      {/* The label names the folder everything else goes under: the organization's own. */}
      <CheckField
        checked={fileByPrefix}
        disabled={locked}
        onChange={(next) => {
          setEdited(true);
          setFileByPrefix(next);
        }}
        label={t('meraki.settings.fileByPrefix', { folder: org.name })}
      />

      <div className="meraki-orgpage-max">
        <Field
          label={t('meraki.settings.maxDevices')}
          error={
            edited && max === null
              ? t('meraki.settings.maxDevicesInvalid', { min: MAX_DEVICES_MIN, max: maxDevices })
              : null
          }
        >
          <TextInput
            id="meraki-max-devices"
            type="number"
            min={MAX_DEVICES_MIN}
            max={maxDevices}
            value={maxText}
            disabled={locked}
            onChange={(e) => {
              setEdited(true);
              setMaxText(e.target.value);
            }}
            suffix={maxDevicesRange(maxDevices)}
          />
        </Field>
      </div>
    </Card>
  );
}
