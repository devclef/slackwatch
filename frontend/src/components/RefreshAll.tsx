import React, { useState, useEffect } from 'react';
import { api } from '../api';
import { Link } from 'react-router-dom';
import { RefreshStatus } from '../types';

/** How often the page asks the server for scan progress, in milliseconds. */
export const REFRESH_POLL_INTERVAL_MS = 3000;

/** Failed polls in a row before the page shows the lost-contact note. */
export const MAX_POLL_FAILURES_BEFORE_NOTE = 3;

const errorText = (err: unknown): string =>
  err instanceof Error ? err.message : String(err);

export const RefreshAll: React.FC = () => {
  const [status, setStatus] = useState<RefreshStatus | null>(null);
  const [startError, setStartError] = useState<string | null>(null);
  const [failures, setFailures] = useState(0);

  useEffect(() => {
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    let failuresInRow = 0;

    const show = (next: RefreshStatus) => {
      if (cancelled) return;
      setStatus(next);
      if (next.running) schedulePoll();
    };

    const schedulePoll = () => {
      if (cancelled) return;
      timer = setTimeout(poll, REFRESH_POLL_INTERVAL_MS);
    };

    const poll = async () => {
      try {
        const next = await api.getRefreshStatus();
        if (cancelled) return;
        failuresInRow = 0;
        setFailures(0);
        show(next);
      } catch (err) {
        if (cancelled) return;
        failuresInRow += 1;
        setFailures(failuresInRow);
        console.error(err);
        schedulePoll();
      }
    };

    const start = async () => {
      try {
        const current = await api.getRefreshStatus();
        if (cancelled) return;
        if (current.running) {
          show(current);
          return;
        }
      } catch (err) {
        // The status check is only a guard; starting the scan still works.
        console.error(err);
      }
      if (cancelled) return;
      try {
        const started = await api.refreshAll();
        show(started);
      } catch (err) {
        if (cancelled) return;
        console.error(err);
        setStartError(errorText(err));
      }
    };

    start();

    return () => {
      cancelled = true;
      if (timer !== undefined) clearTimeout(timer);
    };
  }, []);

  if (startError) return <div>Error: {startError}</div>;

  if (!status) return <div>Refreshing all workloads...</div>;

  if (status.running) {
    return (
      <div>
        <div>
          Scanned {status.scanned} of {status.total}
        </div>
        {failures >= MAX_POLL_FAILURES_BEFORE_NOTE && (
          <div>Lost contact with the server, still retrying...</div>
        )}
      </div>
    );
  }

  if (status.error !== null) return <div>Error: {status.error}</div>;

  return (
    <div>
      <div>Refreshed</div>
      <br />
      <br />
      <Link to="/">Go back to Home</Link>
    </div>
  );
};
