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
});
