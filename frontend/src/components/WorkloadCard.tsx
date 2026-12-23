import React, { useState } from 'react';
import { PollOverride, PollOverrides, Workload } from '../types';
import { api } from '../api';
import { PollOverrideControl } from './PollOverrideControl';

interface WorkloadCardProps {
  workload: Workload;
  onUpdate?: () => void;
  /** Polling state for this card; without it no polling control is shown. */
  polling?: {
    override: PollOverride | null;
    limits: Omit<PollOverrides, 'overrides'>;
    onChange: () => void;
  };
}

export const WorkloadCard: React.FC<WorkloadCardProps> = ({ workload, onUpdate, polling }) => {
  const [isLoading, setIsLoading] = useState(false);

  const handleRefresh = async () => {
    setIsLoading(true);
    try {
      await api.updateWorkload(workload);
      if (onUpdate) onUpdate();
    } catch (error) {
      console.error('Error updating workload:', error);
    } finally {
      setIsLoading(false);
    }
  };

  const handleUpgrade = async () => {
    setIsLoading(true);
    try {
      await api.upgradeWorkload(workload);
      if (onUpdate) onUpdate();
    } catch (error) {
      console.error('Error upgrading workload:', error);
    } finally {
      setIsLoading(false);
    }
  };

return (
     <div className={`${workload.update_available === 'Available' ? 'workload-card-update-available' : 'workload-card'} ${workload.scan_exhausted === 'true' ? 'workload-card-scan-exhausted' : ''}`}>
      <div className="workload-name">{workload.name}</div>
      <button
        onClick={handleRefresh}
        className="workload-update-single"
        disabled={isLoading}
      >
        Refresh
      </button>
      <div className="workload-namespace">Namespace: {workload.namespace}</div>
      <div className="workload-version">Current Tag {workload.current_version}</div>
      <div className="workload-image">Image: {workload.image}</div>
      <div className="workload-last-scanned">Last Scanned: {workload.last_scanned}</div>
      {workload.registry_digest && (
        <div className="workload-digest" title={workload.registry_digest}>
          Digest: {workload.registry_digest.replace(/^sha256:/, '').slice(0, 12)}
        </div>
      )}
      {workload.digest_status === 'Changed' && (
        <div className="digest-changed">
          {workload.digest_changed_at
            ? `Rebuilt upstream · detected ${workload.digest_changed_at.slice(0, 10)}`
            : 'Rebuilt upstream'}
        </div>
      )}
      {workload.auto_upgrade && (
        <div className="auto-upgrade-policy">Auto-upgrade: {workload.auto_upgrade}</div>
      )}
      {workload.digest_policy?.trim().toLowerCase() === 'upgrade' && (
        <div className="auto-upgrade-policy">Auto-upgrade: on rebuild</div>
      )}
      {polling && (
        <PollOverrideControl
          namespace={workload.namespace}
          name={workload.name}
          override={polling.override}
          limits={polling.limits}
          onChange={polling.onChange}
        />
      )}
       {workload.scan_exhausted === 'true' && (
         <div className="scan-exhausted">Scan Exhausted</div>
       )}

       {workload.error && (
         <div className="regex-error">
           <strong>Error:</strong> {workload.error}
         </div>
       )}

      {workload.update_available === 'Available' && (
        <>
          <div className="workload-latest-version">Latest Version Available: {workload.latest_version}</div>
          <br />
          <button
            onClick={handleUpgrade}
            className="upgrade-button"
            disabled={isLoading}
          >
            Upgrade
          </button>
        </>
      )}
    </div>
  );
};
