export const PAIR_TTL_SECONDS = 300;
export const CHUNK_BYTES = 256 * 1024;
export const STREAM_BYTES = 56 * 1024 * 1024;
export const HEARTBEAT_MS = 30_000;
export const DISCONNECT_MS = 45_000;

export type PairLink = { pc: string; tk: string; invite: string; url: string };
export type AuthorizedRoutes = {
  directEndpoints?: string[];
  relayUrl?: string;
  clientTicket?: string;
};
export type NotificationLink = { kind: 'repo'; pc: string; root: string; req: string };
export type RemoteNotice = { id: string; pc: string; root: string; req: string; title: string; body: string };

export type PeerRole = 'owner';
export type PeerLinkMode = 'direct' | 'relay' | 'offline';
export type AuthorizedDeviceKind = 'mobile' | 'owner_pc';

export type LanDiscoveredPeer = {
  pcId: string;
  name: string;
  endpoint: string;
  pkFingerprint: string;
};

export type PeerIntroductionItem = {
  introducerPc: string;
  introducerName?: string;
  peerPc: string;
  peerName: string;
  peerPk: string;
  relayUrl?: string | null;
  clientTicket?: string;
  directEndpoints?: string[];
  issuedAt: number;
  signature: string;
};

export type RemotePeerSummary = {
  pcId: string;
  name: string;
  hostPublicKey?: string;
  relayUrl?: string;
  directEndpoints?: string[];
  role: PeerRole;
  linkMode: PeerLinkMode;
  linkDirection?: 'outbound' | 'inbound';
  online: boolean;
  revoked?: boolean;
  connectionId?: string | null;
  activeEndpoint?: string | null;
  rttMs?: number | null;
  activeJobs?: number;
  maxConcurrency?: number;
  createdAt?: number;
  lastSeenAt?: number;
  repoRoots?: string[];
  repoOverrides?: PeerRepoOverride[];
};

export type PeerRepoOverride = {
  localRoot: string;
  remoteRoot: string;
};

export type PeerOverviewItem = {
  pcId: string;
  name: string;
  hostPublicKey?: string;
  role: PeerRole;
  online: boolean;
  revoked?: boolean;
  linkMode: PeerLinkMode;
  linkDirection?: 'outbound' | 'inbound';
  rttMs?: number | null;
  directEndpoints?: string[];
  relayUrl?: string;
  lastSeenAt?: number;
  repoOverrides?: PeerRepoOverride[];
  matchedRoot?: string;
  repoMatched: boolean;
  activeJobs?: number;
};

export type PeersOverviewResponse = {
  peers: PeerOverviewItem[];
};

export type OutboundPendingState = {
  peerId?: string;
  peerName: string;
  code: string;
  sessionId?: string;
  hostPublicKey?: string;
  expiresInMs?: number;
};

export type ConnectPairResponse = OutboundPendingState & {
  status?: 'pending';
};

export type PeersListResponse = RemotePeerSummary[] | {
  peers?: RemotePeerSummary[];
  lanPeers?: LanDiscoveredPeer[];
  introductions?: PeerIntroductionItem[];
  outboundPending?: OutboundPendingState | null;
};

export type HandoffTransferResponse = {
  ok?: boolean;
  requirement?: string;
  targetPcId?: string;
  targetRoot?: string;
  state?: string;
};

export type AuthorizedDeviceItem = {
  id: string;
  name: string;
  kind?: AuthorizedDeviceKind;
  lastSeenAt?: number;
};

export type HandoffTargetOptions = {
  targetPcId: string;
  root: string;
  requirement: string;
  remoteRoot?: string;
  runVerify?: boolean;
};
