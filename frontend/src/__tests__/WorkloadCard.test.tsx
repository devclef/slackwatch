import React from 'react';
import { render } from '@testing-library/react';
import { describe, it, expect, vi } from 'vitest';
import { WorkloadCard } from '../components/WorkloadCard';
import { Workload } from '../types';

vi.mock('../api', () => ({
  api: { updateWorkload: vi.fn(), upgradeWorkload: vi.fn() },
}));

const FULL = 'sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef';

const makeWorkload = (extra: Partial<Workload> = {}): Workload =>
  ({
    name: 'demo',
    namespace: 'default',
    image: 'example.invalid/demo',
    current_version: '1.0.0',
    latest_version: '1.0.0',
    update_available: 'NotAvailable',
    last_scanned: '2026-01-01',
    ...extra,
  }) as Workload;

describe('WorkloadCard digest', () => {
  it('shows the short registry digest with the full digest as title', () => {
    const { container } = render(<WorkloadCard workload={makeWorkload({ registry_digest: FULL })} />);
    const el = container.querySelector('.workload-digest');
    expect(el).not.toBeNull();
    expect(el!.textContent).toBe('Digest: 0123456789ab');
    expect(el!.getAttribute('title')).toBe(FULL);
  });

  it('shows the rebuilt badge with the detection date when Changed', () => {
    const { container } = render(
      <WorkloadCard
        workload={makeWorkload({
          registry_digest: FULL,
          digest_status: 'Changed',
          digest_changed_at: '2026-03-04T10:00:00Z',
        })}
      />,
    );
    const badge = container.querySelector('.digest-changed');
    expect(badge).not.toBeNull();
    expect(badge!.textContent).toBe('Rebuilt upstream · detected 2026-03-04');
  });

  it('shows the rebuilt badge without a date when digest_changed_at is missing', () => {
    const { container } = render(
      <WorkloadCard workload={makeWorkload({ registry_digest: FULL, digest_status: 'Changed' })} />,
    );
    const badge = container.querySelector('.digest-changed');
    expect(badge).not.toBeNull();
    expect(badge!.textContent).toBe('Rebuilt upstream');
  });

  it('shows no badge when Unchanged', () => {
    const { container } = render(
      <WorkloadCard workload={makeWorkload({ registry_digest: FULL, digest_status: 'Unchanged' })} />,
    );
    expect(container.querySelector('.digest-changed')).toBeNull();
  });

  it('renders without digest fields', () => {
    const { container } = render(<WorkloadCard workload={makeWorkload()} />);
    expect(container.querySelector('.workload-digest')).toBeNull();
    expect(container.querySelector('.digest-changed')).toBeNull();
    expect(container.querySelector('.workload-name')!.textContent).toBe('demo');
  });

  it('shows the rebuild badge when digest_policy is upgrade', () => {
    const { container } = render(
      <WorkloadCard workload={makeWorkload({ auto_upgrade: 'minor', digest_policy: ' Upgrade ' })} />,
    );
    const badges = [...container.querySelectorAll('.auto-upgrade-policy')].map((b) => b.textContent);
    expect(badges).toEqual(['Auto-upgrade: minor', 'Auto-upgrade: on rebuild']);
  });

  it('shows no rebuild badge for other digest policies', () => {
    for (const digest_policy of [undefined, null, '', 'notify', 'off']) {
      const { container } = render(<WorkloadCard workload={makeWorkload({ digest_policy })} />);
      expect(container.querySelector('.auto-upgrade-policy')).toBeNull();
    }
  });

  it('renders the polling control only when polling is given', () => {
    const limits = {
      enabled: true,
      min_minutes: 5,
      max_minutes: 1440,
      default_expiry_hours: 24,
      min_expiry_hours: 1,
      max_expiry_hours: 720,
    };
    const workload = makeWorkload({ auto_upgrade: 'minor', scan_exhausted: 'true' });
    const without = render(<WorkloadCard workload={workload} />);
    expect(without.container.querySelector('.poll-override')).toBeNull();
    without.unmount();

    const { container } = render(
      <WorkloadCard workload={workload} polling={{ override: null, limits, onChange: vi.fn() }} />,
    );
    const control = container.querySelector('.poll-override');
    expect(control).not.toBeNull();
    const badge = container.querySelector('.auto-upgrade-policy')!;
    const exhausted = container.querySelector('.scan-exhausted')!;
    expect(badge.compareDocumentPosition(control!) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(control!.compareDocumentPosition(exhausted) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  });
});
