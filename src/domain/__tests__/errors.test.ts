import { describeError, errorCode, errorMessage } from '../errors';

describe('errorMessage & errorCode', () => {
  it('extracts error messages and codes from errors, objects, primitives, and null', () => {
    expect(errorMessage(new Error('failed'))).toBe('failed');
    expect(errorMessage({ message: 42 })).toBe('[object Object]');
    expect(errorMessage(null)).toBe('null');
    expect(errorCode(Object.assign(new Error('boom'), { code: 'OFFLINE' }))).toBe('OFFLINE');
    expect(errorCode({ code: 123 })).toBeUndefined();
    expect(errorCode(null)).toBeUndefined();
  });
});

describe('describeError', () => {
  const rejection = (code: string) =>
    Object.assign(new Error('Unable to resolve host "example.test"'), { code });

  it('words a failure by its code, never showing the raw message', () => {
    expect(describeError(rejection('CONNECTION_FAILED'))).toBe(
      'Could not reach the server. Check your connection and try again.',
    );
    for (const unexpected of [rejection('SOME_METHOD'), rejection('toString'), new Error('x'), 1]) {
      expect(describeError(unexpected)).toBe('Something went wrong. Try again.');
    }
  });

  it('passes on what the core says to correct', () => {
    const taken = { code: 'INVALID_ARGUMENT', message: 'That username is taken' };
    expect(describeError(taken)).toBe('That username is taken');
  });
});
