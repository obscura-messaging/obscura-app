/** The `code` of a core rejection, mirroring `error_code` in `core/src/error.rs`. Other failures use a per-method code. */
export type ObscuraErrorCode =
  | 'NOT_AUTHENTICATED'
  | 'INVALID_ARGUMENT'
  | 'INVALID_FRIEND_CODE'
  | 'HTTP_ERROR'
  | 'CONNECTION_FAILED'
  | 'SEND_FAILED'
  | 'PROTOCOL_VIOLATION'
  | 'STORAGE_ERROR'
  | 'NOT_PRIMARY'
  | 'LINK_FAILED';

const UNEXPECTED = 'Something went wrong. Try again.';

/** `null` where the core's own message says what to correct. */
const DESCRIPTIONS: Record<ObscuraErrorCode, string | null> = {
  NOT_AUTHENTICATED: 'You are signed out. Log in again.',
  INVALID_ARGUMENT: null,
  INVALID_FRIEND_CODE: 'That is not a friend code',
  HTTP_ERROR: 'The server could not do that. Try again later.',
  CONNECTION_FAILED: 'Could not reach the server. Check your connection and try again.',
  SEND_FAILED: 'Could not send. Try again.',
  PROTOCOL_VIOLATION: UNEXPECTED,
  STORAGE_ERROR: 'This phone could not read or save its data. Try again.',
  NOT_PRIMARY: 'Only your primary device can do this',
  LINK_FAILED: 'The link code expired or could not be used',
};

function isObscuraErrorCode(code: string | undefined): code is ObscuraErrorCode {
  return code !== undefined && Object.hasOwn(DESCRIPTIONS, code);
}

/** The raw message of anything thrown, for logs. Show people `describeError`. */
export function errorMessage(e: unknown): string {
  const message = (e as { message?: unknown } | null)?.message;
  return typeof message === 'string' ? message : String(e);
}

/** The `code` of a bridge rejection, if any. */
export function errorCode(e: unknown): string | undefined {
  const code = (e as { code?: unknown } | null)?.code;
  return typeof code === 'string' ? code : undefined;
}

/** What to tell the user about anything thrown. */
export function describeError(e: unknown): string {
  const code = errorCode(e);
  return isObscuraErrorCode(code) ? (DESCRIPTIONS[code] ?? errorMessage(e)) : UNEXPECTED;
}
