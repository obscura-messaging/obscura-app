import { describeError } from '../errors';
import type { DeviceInfo } from '../../domain/devices';
import { deviceLabel, linkProblem, orderDevices } from '../devices';

const device = (deviceId: string, name: string | null, isPrimary = false): DeviceInfo => ({
  deviceId,
  name,
  isPrimary,
  isThisDevice: false,
});

describe('orderDevices', () => {
  it('puts the primary first, then sorts by name and breaks ties by deviceId', () => {
    const ordered = orderDevices([
      device('c', 'Tablet'),
      device('d', null),
      device('b', null),
      device('a', 'Phone', true),
    ]);
    expect(ordered.map(d => d.deviceId)).toEqual(['a', 'c', 'b', 'd']);
  });

  it('labels a nameless device', () => {
    expect(deviceLabel({ name: null })).toBe('Unnamed device');
    expect(deviceLabel({ name: 'Pixel' })).toBe('Pixel');
  });
});

describe('linkProblem', () => {
  const rejection = (code: string) => Object.assign(new Error('boom'), { code });

  it('treats a cancelled link as no problem', () => {
    expect(linkProblem(rejection('CANCELLED'))).toBeNull();
  });

  it('reports a failed link session as expired', () => {
    expect(linkProblem(rejection('LINK_FAILED'))).toEqual({ kind: 'expired' });
  });

  it('describes anything else', () => {
    expect(linkProblem(rejection('HTTP_ERROR'))).toEqual({
      kind: 'failed',
      message: describeError(rejection('HTTP_ERROR')),
    });
  });
});
