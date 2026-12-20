import {getNativeTerminalKeyEncoder} from './nativeEngines';

export const TERMINAL_ROUTES = {
  attach: '/terminal/attach',
  resume: '/terminal/resume',
  detach: '/terminal/detach',
  input: '/terminal/input',
  resize: '/terminal/resize',
  restart: '/terminal/restart',
  close: '/terminal/close',
} as const;

export type TerminalRoute = (typeof TERMINAL_ROUTES)[keyof typeof TERMINAL_ROUTES];

export type TerminalStatus = 'running' | 'exited';

export type TerminalAttachRequest = {
  root: string;
  clientId: string;
  cols?: number;
  rows?: number;
  generation?: number;
  cursor?: number;
  focus?: boolean;
  forceFit?: boolean;
  inputStream?: string;
};

export type TerminalAttachResponse = {
  root: string;
  inputStream?: string;
  generation: number;
  status: TerminalStatus;
  exitCode: number | null;
  shell: string;
  cols: number;
  rows: number;
  activeClientId: string | null;
  interacted?: boolean;
  reset: boolean;
  startOffset: number;
  cursor: number;
  data: string;
};

export type TerminalDetachRequest = {
  root: string;
  clientId: string;
};

export type TerminalDetachResponse = {
  ok: true;
};

export type TerminalInputRequest = {
  root: string;
  clientId: string;
  data: string;
  order?: {stream: string; seq: number};
};

export type TerminalInputResponse = {
  ok: true;
  buffered?: boolean;
};

export type TerminalResizeRequest = {
  root: string;
  clientId: string;
  cols: number;
  rows: number;
  focus?: boolean;
  force?: boolean;
};

export type TerminalResizeResponse = {
  cols: number;
  rows: number;
  activeClientId: string | null;
};

export type TerminalRestartRequest = {
  root: string;
  clientId: string;
  cols?: number;
  rows?: number;
};

export type TerminalRestartResponse = TerminalAttachResponse;

export type TerminalCloseRequest = {
  root: string;
};

export type TerminalCloseResponse = {
  closed: boolean;
};

export type TerminalOutputEvent = {
  kind: 'output';
  root: string;
  generation: number;
  startOffset: number;
  cursor: number;
  data: string;
  peerId?: string;
};

export type TerminalStateEvent = {
  kind: 'state';
  root: string;
  generation: number;
  status: TerminalStatus;
  exitCode: number | null;
  shell: string;
  cols: number;
  rows: number;
  activeClientId: string | null;
  interacted?: boolean;
  peerId?: string;
};

export type TerminalClosedEvent = {
  kind: 'closed';
  root: string;
  generation: number;
  peerId?: string;
};

export type TerminalResyncEvent = {
  kind: 'resync';
  root: string;
  generation: number;
  peerId?: string;
};

export type TerminalStreamEvent =
  | TerminalOutputEvent
  | TerminalStateEvent
  | TerminalClosedEvent
  | TerminalResyncEvent;

export const TERMINAL_KEYS = {
  ESC: '\x1b',
  TAB: '\t',
  SHIFT_TAB: '\x1b[Z',
  ENTER: '\r',
  BACKSPACE: '\x7f',
  DELETE: '\x1b[3~',
  UP: '\x1b[A',
  DOWN: '\x1b[B',
  RIGHT: '\x1b[C',
  LEFT: '\x1b[D',
  HOME: '\x1b[H',
  END: '\x1b[F',
  PAGE_UP: '\x1b[5~',
  PAGE_DOWN: '\x1b[6~',
  CTRL_C: '\x03',
  CTRL_D: '\x04',
  CTRL_L: '\x0c',
  CTRL_Z: '\x1a',
} as const;

export type TerminalKeyModifiers = {
  ctrl?: boolean;
  alt?: boolean;
  shift?: boolean;
  meta?: boolean;
  applicationCursor?: boolean;
};

export type TerminalKeyInput = {
  key: string;
  ctrlKey?: boolean;
  altKey?: boolean;
  shiftKey?: boolean;
  metaKey?: boolean;
};

const IGNORED_KEYS = new Set([
  'Shift',
  'Control',
  'Alt',
  'Meta',
  'AltGraph',
  'CapsLock',
  'NumLock',
  'ScrollLock',
  'Dead',
  'Process',
  'Unidentified',
]);

const CURSOR_KEYS = new Map<string, string>([
  ['ArrowUp', 'A'],
  ['ArrowDown', 'B'],
  ['ArrowRight', 'C'],
  ['ArrowLeft', 'D'],
  ['Home', 'H'],
  ['End', 'F'],
]);

const SS3_FUNCTION_KEYS = new Map<string, string>([
  ['F1', 'P'],
  ['F2', 'Q'],
  ['F3', 'R'],
  ['F4', 'S'],
]);

const TILDE_KEYS = new Map<string, number>([
  ['Insert', 2],
  ['Delete', 3],
  ['PageUp', 5],
  ['PageDown', 6],
  ['F5', 15],
  ['F6', 17],
  ['F7', 18],
  ['F8', 19],
  ['F9', 20],
  ['F10', 21],
  ['F11', 23],
  ['F12', 24],
]);

function modifierParam(shift: boolean, alt: boolean, ctrl: boolean): number {
  return 1 + (shift ? 1 : 0) + (alt ? 2 : 0) + (ctrl ? 4 : 0);
}

/** Encodes a Ctrl+character combination to its ASCII control byte. */
export function encodeCtrlKey(ch: string): string | null {
  if (!ch || ch.length !== 1) return null;
  const native = getNativeTerminalKeyEncoder();
  if (native) return native.encodeCtrlKey(ch);
  const code = ch.charCodeAt(0);
  if (code >= 0x61 && code <= 0x7a) {
    return String.fromCharCode(code - 0x60);
  }
  if (code >= 0x41 && code <= 0x5a) {
    return String.fromCharCode(code - 0x40);
  }
  switch (ch) {
    case '@':
    case ' ':
    case '2':
      return '\x00';
    case '[':
    case '3':
      return '\x1b';
    case '\\':
    case '4':
      return '\x1c';
    case ']':
    case '5':
      return '\x1d';
    case '^':
    case '6':
      return '\x1e';
    case '_':
    case '/':
    case '7':
      return '\x1f';
    case '?':
    case '8':
      return '\x7f';
    default:
      return null;
  }
}

/** Encodes a keyboard key and modifiers into a VT100/xterm escape sequence or UTF-8 string. */
export function encodeTerminalKey(
  input: TerminalKeyInput | string,
  modifiers?: TerminalKeyModifiers
): string | null {
  const key = typeof input === 'string' ? input : input.key;
  if (!key || IGNORED_KEYS.has(key)) return null;

  const ctrl = modifiers?.ctrl ?? (typeof input === 'string' ? false : !!input.ctrlKey);
  const alt = modifiers?.alt ?? (typeof input === 'string' ? false : !!input.altKey);
  const shift = modifiers?.shift ?? (typeof input === 'string' ? false : !!input.shiftKey);
  const meta = modifiers?.meta ?? (typeof input === 'string' ? false : !!input.metaKey);
  const appCursor = !!modifiers?.applicationCursor;

  if (meta) return null;

  const native = getNativeTerminalKeyEncoder();
  if (native) {
    return native.encodeTerminalKey(key, {
      ctrl,
      alt,
      shift,
      meta,
      applicationCursor: appCursor,
    });
  }

  const mod = modifierParam(shift, alt, ctrl);

  switch (key) {
    case 'Enter':
      return alt ? '\x1b\r' : '\r';
    case 'Tab':
      if (shift) return '\x1b[Z';
      return alt ? '\x1b\t' : '\t';
    case 'Escape':
      return '\x1b';
    case 'Backspace':
      if (ctrl && alt) return '\x1b\x08';
      if (ctrl) return '\x08';
      return alt ? '\x1b\x7f' : '\x7f';
  }

  const cursorFinal = CURSOR_KEYS.get(key);
  if (cursorFinal) {
    if (mod > 1) return `\x1b[1;${mod}${cursorFinal}`;
    return appCursor ? `\x1bO${cursorFinal}` : `\x1b[${cursorFinal}`;
  }

  const ss3Final = SS3_FUNCTION_KEYS.get(key);
  if (ss3Final) {
    return mod > 1 ? `\x1b[1;${mod}${ss3Final}` : `\x1bO${ss3Final}`;
  }

  const tildeCode = TILDE_KEYS.get(key);
  if (tildeCode !== undefined) {
    return mod > 1 ? `\x1b[${tildeCode};${mod}~` : `\x1b[${tildeCode}~`;
  }

  if (ctrl) {
    const seq = encodeCtrlKey(key);
    if (seq === null) return null;
    return alt ? `\x1b${seq}` : seq;
  }

  if (Array.from(key).length === 1) {
    return alt ? `\x1b${key}` : key;
  }

  return null;
}

/** Normalizes newlines and optionally wraps pasted text in xterm bracketed paste delimiters. */
export function encodeBracketedPaste(text: string, bracketed = false): string {
  const native = getNativeTerminalKeyEncoder();
  if (native) return native.encodeBracketedPaste(text, Boolean(bracketed));
  const normalized = text.replace(/\r\n/g, '\r').replace(/\n/g, '\r');
  if (!bracketed) return normalized;
  const sanitized = normalized.replace(/\x1b\[20[01]~/g, '');
  return `\x1b[200~${sanitized}\x1b[201~`;
}

/** Runtime type guard for inbound terminal stream events. */
export function isTerminalStreamEvent(value: unknown): value is TerminalStreamEvent {
  if (!value || typeof value !== 'object') return false;
  const record = value as Record<string, unknown>;
  if (
    typeof record.root !== 'string' ||
    record.root.length === 0 ||
    typeof record.generation !== 'number' ||
    !Number.isFinite(record.generation) ||
    record.generation < 0
  ) {
    return false;
  }
  if (record.peerId !== undefined && typeof record.peerId !== 'string') {
    return false;
  }
  switch (record.kind) {
    case 'output':
      return (
        typeof record.startOffset === 'number' &&
        typeof record.cursor === 'number' &&
        typeof record.data === 'string'
      );
    case 'state':
      return (
        (record.status === 'running' || record.status === 'exited') &&
        (record.exitCode === null || typeof record.exitCode === 'number') &&
        typeof record.shell === 'string' &&
        typeof record.cols === 'number' &&
        typeof record.rows === 'number' &&
        (record.activeClientId === null || typeof record.activeClientId === 'string') &&
        (record.interacted === undefined || typeof record.interacted === 'boolean')
      );
    case 'closed':
    case 'resync':
      return true;
    default:
      return false;
  }
}
