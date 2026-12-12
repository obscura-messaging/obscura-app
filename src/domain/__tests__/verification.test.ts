import { UNVERIFIED_IDENTITY, type FriendIdentity } from '../friends';
import {
  identityChangeNotice,
  parseSafetyNumber,
  safetyNumberRows,
  verificationView,
} from '../verification';

const DIGITS = '123456789012345678901234567890123456789012345678901234567890';
const bob = (identity: FriendIdentity) => ({ username: 'bob', identity });

describe('parseSafetyNumber', () => {
  it('splits 60 digits into twelve groups of five', () => {
    const number = parseSafetyNumber(DIGITS);
    expect(number?.groups).toHaveLength(12);
    expect(number?.groups[0]).toBe('12345');
    expect(number?.groups[11]).toBe('67890');
    expect(number?.groups.join('')).toBe(DIGITS);
  });

  it('rejects anything but exactly 60 digits', () => {
    expect(parseSafetyNumber('')).toBeNull();
    expect(parseSafetyNumber(DIGITS.slice(1))).toBeNull();
    expect(parseSafetyNumber(`${DIGITS}0`)).toBeNull();
    expect(parseSafetyNumber(`${DIGITS.slice(1)}x`)).toBeNull();
    expect(parseSafetyNumber(`${DIGITS.slice(1)} `)).toBeNull();
  });
});

describe('safetyNumberRows', () => {
  it('lays the groups out in three rows of four', () => {
    expect(safetyNumberRows(parseSafetyNumber(DIGITS)!)).toEqual([
      '12345 67890 12345 67890',
      '12345 67890 12345 67890',
      '12345 67890 12345 67890',
    ]);
  });
});

describe('verificationView', () => {
  it('offers to verify an unverified friend', () => {
    const view = verificationView(bob(UNVERIFIED_IDENTITY));
    expect(view.kind).toBe('unverified');
    expect(view.action).toEqual({ kind: 'markVerified', label: 'Mark as verified' });
  });

  it('offers to clear a verification', () => {
    const view = verificationView(bob({ verification: 'verified', unacknowledgedChange: false }));
    expect(view.kind).toBe('verified');
    expect(view.action).toEqual({ kind: 'clearVerified', label: 'Clear verification' });
  });

  it('asks to verify again after the key changed', () => {
    const view = verificationView(
      bob({ verification: 'changedSinceVerified', unacknowledgedChange: true }),
    );
    expect(view.kind).toBe('changedSinceVerified');
    expect(view.title).toBe('Changed since you verified');
    expect(view.body).toContain("bob's safety number changed");
    expect(view.action.kind).toBe('markVerified');
  });
});

describe('identityChangeNotice', () => {
  it('names the friend only while the change is unacknowledged', () => {
    expect(identityChangeNotice(bob(UNVERIFIED_IDENTITY))).toBeNull();
    expect(
      identityChangeNotice(bob({ verification: 'unverified', unacknowledgedChange: true })),
    ).toBe("bob's safety number changed");
    expect(
      identityChangeNotice(
        bob({ verification: 'changedSinceVerified', unacknowledgedChange: false }),
      ),
    ).toBeNull();
  });
});
