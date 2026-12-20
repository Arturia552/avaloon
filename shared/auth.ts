export const AUTH_TOPIC = 'auth';

export const AUTH_ROUTES = {
  status: '/auth/status',
  loginStart: '/auth/login/start',
  loginSubmitCode: '/auth/login/submit-code',
  loginCancel: '/auth/login/cancel',
  logout: '/auth/logout'
} as const;

export type AuthProviderId = 'codex' | 'antigravity';

export type AuthState =
  | 'authenticated'
  | 'unauthenticated'
  | 'not_installed'
  | 'error';

export type AuthMode =
  | 'chatgpt'
  | 'api_key'
  | 'oauth'
  | 'google'
  | 'external'
  | 'unknown';

export type AuthLoginMethod =
  | 'browser'
  | 'device_code'
  | 'code'
  | 'api_key';

export type AuthLoginState =
  | 'starting'
  | 'pending'
  | 'awaiting_code'
  | 'completing'
  | 'completed'
  | 'cancelled'
  | 'failed';

export type AuthAccount = {
  email?: string;
  name?: string;
  plan?: string;
  accountId?: string;
  label?: string;
};

export type AuthLoginSession = {
  loginId: string;
  provider: AuthProviderId;
  method: AuthLoginMethod;
  state: AuthLoginState;
  authUrl?: string;
  verificationUrl?: string;
  userCode?: string;
  requiresCode?: boolean;
  startedAt: number;
  expiresAt?: number | null;
  message?: string;
  error?: string;
};

export type ProviderAuthStatus = {
  provider: AuthProviderId;
  status: AuthState;
  installed: boolean;
  authenticated: boolean;
  version?: string;
  authMode?: AuthMode;
  account?: AuthAccount | null;
  canLogin: boolean;
  canLogout: boolean;
  supportedMethods: AuthLoginMethod[];
  login?: AuthLoginSession | null;
  checkedAt: number;
  message?: string;
};

export type AuthStatusSnapshot = {
  updatedAt: number;
  providers: ProviderAuthStatus[];
};

export type StartAuthLoginRequest = {
  provider: AuthProviderId;
  method?: AuthLoginMethod;
  apiKey?: string;
  openBrowser?: boolean;
};

export type SubmitAuthCodeRequest = {
  provider: AuthProviderId;
  code: string;
  loginId?: string;
};

export type CancelAuthLoginRequest = {
  provider: AuthProviderId;
  loginId?: string;
};

export type LogoutAuthRequest = {
  provider: AuthProviderId;
};

export type AuthMutationResponse = {
  ok?: boolean;
  session?: AuthLoginSession | null;
  snapshot?: AuthStatusSnapshot | null;
  message?: string;
  error?: string;
};

const ACTIVE_LOGIN_STATES = new Set<AuthLoginState>([
  'starting',
  'pending',
  'awaiting_code',
  'completing'
]);

const KNOWN_PLANS: Record<string, string> = {
  free: 'Free',
  go: 'Go',
  plus: 'Plus',
  pro: 'Pro',
  team: 'Team',
  enterprise: 'Enterprise',
  edu: 'Edu',
  business: 'Business'
};

function isRecord(value: unknown): value is Record<string, unknown> {
  return !!value && typeof value === 'object' && !Array.isArray(value);
}

function nonEmptyString(value: unknown): string | undefined {
  if (typeof value !== 'string') return undefined;
  const trimmed = value.trim();
  return trimmed || undefined;
}

function finitePositiveNumber(value: unknown): number | undefined {
  return typeof value === 'number' && Number.isFinite(value) && value > 0 ? value : undefined;
}

export function isAuthProviderId(value: unknown): value is AuthProviderId {
  return value === 'codex' || value === 'antigravity';
}

export function defaultAuthLoginMethods(provider: AuthProviderId): AuthLoginMethod[] {
  return provider === 'codex'
    ? ['browser', 'device_code', 'api_key']
    : ['browser', 'code'];
}

export {
  quotaProviderFullLabel as authProviderFullLabel,
  quotaProviderLabel as authProviderLabel
} from './quota';

export function authStatusLabel(status: AuthState): string {
  switch (status) {
    case 'authenticated': return '已登录';
    case 'unauthenticated': return '未登录';
    case 'not_installed': return '未安装';
    case 'error': return '状态异常';
    default: return String(status || '未知状态');
  }
}

export function authModeLabel(mode?: AuthMode | null): string {
  switch (mode) {
    case 'chatgpt': return 'ChatGPT';
    case 'api_key': return 'API Key';
    case 'oauth': return 'OAuth';
    case 'google': return 'Google';
    case 'external': return '外部提供商';
    case 'unknown': return 'CLI 登录';
    default: return '';
  }
}

export function authLoginMethodLabel(method: AuthLoginMethod): string {
  switch (method) {
    case 'browser': return '浏览器登录';
    case 'device_code': return '设备码登录';
    case 'code': return '授权码登录';
    case 'api_key': return 'API Key';
    default: return String(method);
  }
}

export function authPlanLabel(plan?: string | null): string {
  const trimmed = typeof plan === 'string' ? plan.trim() : '';
  if (!trimmed) return '';
  const mapped = KNOWN_PLANS[trimmed.toLowerCase()];
  if (mapped) return mapped;
  if (/^[a-z][a-z0-9_-]*$/.test(trimmed)) {
    return trimmed[0].toUpperCase() + trimmed.slice(1);
  }
  return trimmed;
}

export function formatAuthAccount(account?: AuthAccount | null, authMode?: AuthMode | null): string {
  const primary =
    nonEmptyString(account?.email)
    ?? nonEmptyString(account?.name)
    ?? nonEmptyString(account?.label)
    ?? nonEmptyString(account?.accountId);
  if (primary) return primary;
  return authModeLabel(authMode);
}

export function formatAuthModeDetail(item: Pick<ProviderAuthStatus, 'authMode' | 'account'>): string {
  const parts: string[] = [];
  const mode = authModeLabel(item.authMode);
  const plan = authPlanLabel(item.account?.plan);
  if (mode) parts.push(mode);
  if (plan && plan.toLowerCase() !== mode.toLowerCase()) parts.push(plan);
  return parts.join(' · ');
}

export function formatAuthAccountSummary(
  item: Pick<ProviderAuthStatus, 'status' | 'authMode' | 'account' | 'message'>
): string {
  if (item.status === 'not_installed') return authStatusLabel('not_installed');
  if (item.status === 'unauthenticated') return authStatusLabel('unauthenticated');
  if (item.status === 'error') return nonEmptyString(item.message) ?? authStatusLabel('error');
  const primary = formatAuthAccount(item.account, item.authMode);
  const plan = authPlanLabel(item.account?.plan);
  if (primary && plan && !primary.toLowerCase().includes(plan.toLowerCase())) {
    return `${primary} · ${plan}`;
  }
  return primary || authStatusLabel('authenticated');
}

export function authAccountFingerprint(status?: ProviderAuthStatus | null): string {
  if (!status) return '';
  const acct = status.account;
  return `${status.status}\0${status.authMode ?? ''}\0${acct?.email ?? ''}\0${acct?.name ?? ''}\0${acct?.plan ?? ''}\0${acct?.accountId ?? ''}\0${acct?.label ?? ''}`;
}

export function isAuthLoginActive(login?: AuthLoginSession | null): boolean {
  return !!login && ACTIVE_LOGIN_STATES.has(login.state);
}

export function hasActiveAuthLogin(snapshot?: AuthStatusSnapshot | null): boolean {
  return !!snapshot && snapshot.providers.some(item => isAuthLoginActive(item.login));
}

function normalizeAuthMode(raw: unknown): AuthMode | undefined {
  const value = nonEmptyString(raw);
  if (!value) return undefined;
  switch (value.toLowerCase()) {
    case 'chatgpt':
      return 'chatgpt';
    case 'api_key':
    case 'apikey':
    case 'api-key':
      return 'api_key';
    case 'oauth':
      return 'oauth';
    case 'google':
      return 'google';
    case 'external':
    case 'amazonbedrock':
    case 'amazon_bedrock':
    case 'bedrock':
      return 'external';
    case 'unknown':
    case 'cli':
      return 'unknown';
    default:
      return undefined;
  }
}

function normalizeAuthLoginMethod(raw: unknown): AuthLoginMethod | undefined {
  const value = nonEmptyString(raw);
  if (!value) return undefined;
  switch (value.toLowerCase()) {
    case 'browser':
    case 'chatgpt':
    case 'oauth':
    case 'web':
      return 'browser';
    case 'device_code':
    case 'devicecode':
    case 'device-code':
    case 'device_auth':
    case 'deviceauth':
    case 'device-auth':
    case 'device':
      return 'device_code';
    case 'code':
    case 'no_browser':
    case 'nobrowser':
    case 'no-browser':
    case 'manual_code':
    case 'manualcode':
    case 'auth_code':
    case 'authcode':
      return 'code';
    case 'api_key':
    case 'apikey':
    case 'api-key':
      return 'api_key';
    default:
      return undefined;
  }
}

function normalizeAuthLoginState(raw: unknown): AuthLoginState | undefined {
  const value = nonEmptyString(raw);
  if (!value) return undefined;
  switch (value.toLowerCase()) {
    case 'starting':
    case 'init':
      return 'starting';
    case 'pending':
    case 'running':
    case 'in_progress':
    case 'in-progress':
    case 'waiting':
    case 'active':
      return 'pending';
    case 'awaiting_code':
    case 'awaitingcode':
    case 'awaiting-code':
    case 'needs_code':
    case 'needscode':
      return 'awaiting_code';
    case 'completing':
    case 'submitting':
    case 'verifying':
      return 'completing';
    case 'completed':
    case 'succeeded':
    case 'success':
    case 'done':
      return 'completed';
    case 'cancelled':
    case 'canceled':
      return 'cancelled';
    case 'failed':
    case 'error':
      return 'failed';
    default:
      return undefined;
  }
}

export function normalizeAuthAccount(raw: unknown): AuthAccount | null {
  if (!isRecord(raw)) return null;
  const email = nonEmptyString(raw.email);
  const name = nonEmptyString(raw.name) ?? nonEmptyString(raw.displayName);
  const plan = nonEmptyString(raw.plan) ?? nonEmptyString(raw.planType);
  const accountId = nonEmptyString(raw.accountId) ?? nonEmptyString(raw.id);
  const label = nonEmptyString(raw.label);
  if (!email && !name && !plan && !accountId && !label) return null;
  return {
    ...(email ? { email } : {}),
    ...(name ? { name } : {}),
    ...(plan ? { plan } : {}),
    ...(accountId ? { accountId } : {}),
    ...(label ? { label } : {})
  };
}

export function normalizeAuthLoginSession(
  raw: unknown,
  fallbackProvider?: AuthProviderId
): AuthLoginSession | null {
  if (!isRecord(raw)) return null;
  const provider = isAuthProviderId(raw.provider) ? raw.provider : fallbackProvider;
  if (!provider) return null;

  const loginId = nonEmptyString(raw.loginId) ?? nonEmptyString(raw.id);
  const method = normalizeAuthLoginMethod(raw.method);
  const state = normalizeAuthLoginState(raw.state) ?? normalizeAuthLoginState(raw.status);
  if (!loginId && (!method || !state)) return null;

  const authUrl = nonEmptyString(raw.authUrl) ?? nonEmptyString(raw.url);
  const verificationUrl = nonEmptyString(raw.verificationUrl) ?? nonEmptyString(raw.verificationUri);
  const userCode = nonEmptyString(raw.userCode) ?? nonEmptyString(raw.user_code);
  const resolvedMethod: AuthLoginMethod = method ?? (raw.requiresCode === true ? 'code' : userCode ? 'device_code' : 'browser');
  const resolvedState: AuthLoginState = state ?? (resolvedMethod === 'code' ? 'awaiting_code' : 'pending');
  const requiresCode = typeof raw.requiresCode === 'boolean'
    ? raw.requiresCode
    : (resolvedMethod === 'code' || resolvedState === 'awaiting_code');
  const startedAt = finitePositiveNumber(raw.startedAt) ?? 0;
  const expiresAt = finitePositiveNumber(raw.expiresAt) ?? null;
  const message = nonEmptyString(raw.message);
  const error = nonEmptyString(raw.error);

  return {
    loginId: loginId ?? '',
    provider,
    method: resolvedMethod,
    state: resolvedState,
    ...(authUrl ? { authUrl } : {}),
    ...(verificationUrl ? { verificationUrl } : {}),
    ...(userCode ? { userCode } : {}),
    requiresCode,
    startedAt,
    expiresAt,
    ...(message ? { message } : {}),
    ...(error ? { error } : {})
  };
}

function normalizeProviderAuth(
  raw: unknown,
  fallbackProvider?: AuthProviderId
): ProviderAuthStatus | null {
  if (!isRecord(raw)) return null;
  const provider = isAuthProviderId(raw.provider) ? raw.provider : fallbackProvider;
  if (!provider) return null;

  let inferredMode: AuthMode | undefined;
  let status: AuthState | undefined;
  const rawStatus = nonEmptyString(raw.status)?.toLowerCase();
  switch (rawStatus) {
    case 'authenticated':
    case 'ready':
    case 'logged_in':
    case 'signed_in':
      status = 'authenticated';
      break;
    case 'api_key':
    case 'apikey':
      status = 'authenticated';
      inferredMode = 'api_key';
      break;
    case 'unauthenticated':
    case 'logged_out':
    case 'signed_out':
      status = 'unauthenticated';
      break;
    case 'not_installed':
    case 'notinstalled':
      status = 'not_installed';
      break;
    case 'error':
      status = 'error';
      break;
    default:
      break;
  }

  if (!status) {
    if (raw.installed === false) status = 'not_installed';
    else if (raw.authenticated === true || raw.ready === true) status = 'authenticated';
    else if (raw.authenticated === false || raw.ready === false) status = 'unauthenticated';
    else status = 'error';
  }

  const installed = status === 'not_installed'
    ? false
    : (typeof raw.installed === 'boolean' ? raw.installed : true);
  const authenticated = status === 'authenticated'
    ? true
    : (status === 'error' && typeof raw.authenticated === 'boolean' ? raw.authenticated : false);

  const accountObj = isRecord(raw.account) ? raw.account : null;
  const authMode = status === 'not_installed'
    ? undefined
    : (normalizeAuthMode(raw.authMode)
      ?? normalizeAuthMode(raw.mode)
      ?? normalizeAuthMode(accountObj?.type)
      ?? inferredMode);

  const account = status === 'not_installed' || status === 'unauthenticated'
    ? null
    : (normalizeAuthAccount(raw.account) ?? normalizeAuthAccount({
      email: raw.email,
      name: raw.name,
      displayName: raw.displayName,
      plan: raw.plan,
      planType: raw.planType,
      accountId: raw.accountId,
      label: raw.label
    }));

  const rawMethods = Array.isArray(raw.supportedMethods)
    ? raw.supportedMethods
    : Array.isArray(raw.loginMethods)
      ? raw.loginMethods
      : Array.isArray(raw.methods)
        ? raw.methods
        : null;
  let supportedMethods: AuthLoginMethod[];
  if (!installed) {
    supportedMethods = [];
  } else if (rawMethods) {
    const deduped: AuthLoginMethod[] = [];
    for (const entry of rawMethods) {
      const parsed = normalizeAuthLoginMethod(entry);
      if (parsed && !deduped.includes(parsed)) deduped.push(parsed);
    }
    supportedMethods = deduped;
  } else {
    supportedMethods = defaultAuthLoginMethods(provider);
  }

  const canLogin = !installed
    ? false
    : (typeof raw.canLogin === 'boolean' ? raw.canLogin : true);
  const canLogout = !installed || !authenticated
    ? false
    : (typeof raw.canLogout === 'boolean' ? raw.canLogout : authMode !== 'external');

  const rawLogin = 'login' in raw
    ? raw.login
    : 'activeLogin' in raw
      ? raw.activeLogin
      : 'pendingLogin' in raw
        ? raw.pendingLogin
        : null;
  const login = normalizeAuthLoginSession(rawLogin, provider);
  const version = nonEmptyString(raw.version);
  const checkedAt = finitePositiveNumber(raw.checkedAt)
    ?? finitePositiveNumber(raw.fetchedAt)
    ?? finitePositiveNumber(raw.updatedAt)
    ?? 0;
  const message = nonEmptyString(raw.message);

  return {
    provider,
    status,
    installed,
    authenticated,
    ...(version ? { version } : {}),
    ...(authMode ? { authMode } : {}),
    account,
    canLogin,
    canLogout,
    supportedMethods,
    login,
    checkedAt,
    ...(message ? { message } : {})
  };
}

export function normalizeAuthStatus(raw: unknown): AuthStatusSnapshot | null {
  if (!isRecord(raw)) return null;

  const providers: ProviderAuthStatus[] = [];
  const seen = new Set<AuthProviderId>();
  const push = (item: ProviderAuthStatus | null) => {
    if (!item || seen.has(item.provider)) return;
    seen.add(item.provider);
    providers.push(item);
  };

  if ('providers' in raw) {
    if (Array.isArray(raw.providers)) {
      for (const item of raw.providers) push(normalizeProviderAuth(item));
    } else if (isRecord(raw.providers)) {
      for (const id of ['codex', 'antigravity'] as const) {
        if (id in raw.providers) push(normalizeProviderAuth(raw.providers[id], id));
      }
    } else {
      return null;
    }
  } else if ('codex' in raw || 'antigravity' in raw) {
    for (const id of ['codex', 'antigravity'] as const) {
      if (id in raw) push(normalizeProviderAuth(raw[id], id));
    }
  } else {
    return null;
  }

  const updatedAt = finitePositiveNumber(raw.updatedAt)
    ?? providers.reduce((max, item) => Math.max(max, item.checkedAt), 0);

  return { updatedAt, providers };
}
