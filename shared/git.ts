export const GIT_ROUTES={
  status:'/git/status',
  diff:'/git/diff',
  file:'/git/file',
  stage:'/git/stage',
  unstage:'/git/unstage',
  discard:'/git/discard',
  commit:'/git/commit',
  branches:'/git/branches',
  checkout:'/git/checkout',
  branchDelete:'/git/branch-delete',
  fetch:'/git/fetch',
  pull:'/git/pull',
  push:'/git/push',
  log:'/git/log',
  commitDiff:'/git/commit-diff'
} as const;

export const GITHUB_ROUTES={
  authStatus:'/github/auth/status',
  authConfig:'/github/auth/config',
  repo:'/github/repo',
  pulls:'/github/pulls',
  pullDetail:'/github/pull-detail',
  issues:'/github/issues',
  issueDetail:'/github/issue-detail',
  branchStatus:'/github/branch-status'
} as const;

export type GitInspectorSection='changes'|'branches'|'history'|'github';

export type GitChangeStatus='M'|'A'|'D'|'R'|'C'|'U'|'?';

export type GitHubRemoteRef={
  owner:string;
  repo:string;
  htmlUrl:string;
};

export type GitRemoteInfo={
  name:string;
  url:string;
  github?:GitHubRemoteRef;
};

export type GitStatusEntry={
  path:string;
  origPath:string|null;
  status:GitChangeStatus;
  staged:boolean;
  unstaged:boolean;
};

export type GitStatusRequest={
  root:string;
};

export type GitStatusResponse={
  root:string;
  branch:string;
  head:string;
  detached:boolean;
  upstream:string|null;
  ahead:number;
  behind:number;
  merging:boolean;
  rebasing:boolean;
  remotes:GitRemoteInfo[];
  entries:GitStatusEntry[];
  defaultRemote:string|null;
  stagedCount:number;
  unstagedCount:number;
  untrackedCount:number;
  conflictCount:number;
  hasChanges:boolean;
  hasConflicts:boolean;
  writeBlockedReason:string|null;
  canCommit:boolean;
  canPush:boolean;
  needsUpstream:boolean;
  canPull:boolean;
};

export type GitStatusResult={
  status:GitStatusResponse;
};

export type GitDiffFileStat={
  path:string;
  added:number;
  removed:number;
  binary?:boolean;
};

export type GitDiffRequest={
  root:string;
  path?:string;
  staged?:boolean;
  untracked?:boolean;
};

export type GitDiffResponse={
  diff:string;
  files:GitDiffFileStat[];
  totalAdded:number;
  totalRemoved:number;
  truncated:boolean;
};

export type GitFileTarget='workspace'|'candidate';

export type GitFileReadRequest={
  root:string;
  path:string;
  requirement?:string;
};

export type GitFileReadResponse={
  content:string;
  target:GitFileTarget;
};

export type GitStageRequest={
  root:string;
  paths?:string[];
  all?:boolean;
};

export type GitUnstageRequest={
  root:string;
  paths?:string[];
  all?:boolean;
};

export type GitDiscardRequest={
  root:string;
  paths:string[];
};

export type GitCommitRequest={
  root:string;
  message:string;
  stageAll?:boolean;
};

export type GitCommitResponse={
  commit:string;
  shortCommit:string;
  branch:string;
  status:GitStatusResponse;
};

export type GitBranchesRequest={
  root:string;
};

export type GitLocalBranch={
  name:string;
  head:string;
  upstream:string|null;
  ahead:number;
  behind:number;
  isCurrent:boolean;
  worktreePath?:string;
  canDelete:boolean;
  deleteBlockedReason?:string;
};

export type GitRemoteBranch={
  name:string;
  remote:string;
  shortName:string;
  head:string;
};

export type GitBranchesResponse={
  current:string;
  detached:boolean;
  local:GitLocalBranch[];
  remote:GitRemoteBranch[];
  writeBlockedReason:string|null;
};

export type GitCheckoutRequest={
  root:string;
  branch:string;
  create?:boolean;
  startPoint?:string;
};

export type GitBranchDeleteRequest={
  root:string;
  branch:string;
  force?:boolean;
};

export type GitFetchRequest={
  root:string;
  remote?:string;
};

export type GitPullRequest={
  root:string;
  remote?:string;
};

export type GitPushRequest={
  root:string;
  remote?:string;
  setUpstream?:boolean;
};

export type GitLogRequest={
  root:string;
  limit?:number;
  skip?:number;
  branch?:string;
};

export type GitCommitItem={
  sha:string;
  shortSha:string;
  subject:string;
  body:string;
  authorName:string;
  authorEmail:string;
  authoredAt:string;
  refs:string[];
};

export type GitLogResponse={
  commits:GitCommitItem[];
  hasMore:boolean;
};

export type GitCommitDiffRequest={
  root:string;
  sha:string;
  file?:string;
};

export type GitCommitDiffResponse={
  sha:string;
  shortSha:string;
  subject:string;
  body:string;
  authorName:string;
  authoredAt:string;
  diff:string;
  files:GitDiffFileStat[];
  totalAdded:number;
  totalRemoved:number;
  truncated:boolean;
};

export type GitHubAuthSource='pat'|'gh_cli'|'anonymous';

export type GitHubActor={
  login:string;
  avatarUrl?:string;
  htmlUrl?:string;
};

export type GitHubUser=GitHubActor & {
  name?:string;
};

export type GitHubRateLimit={
  limit:number;
  remaining:number;
  resetAt:number;
};

export type GitHubAuthStatusRequest={
  forceRefresh?:boolean;
};

export type GitHubAuthStatus={
  source:GitHubAuthSource;
  hasPat:boolean;
  ghAvailable:boolean;
  ghLoggedIn:boolean;
  authenticated:boolean;
  user?:GitHubUser;
  rateLimit?:GitHubRateLimit;
  error?:string;
};

export type GitHubAuthConfigRequest={
  pat?:string|null;
};

export type GitHubRemoteSummary={
  name:string;
  owner:string;
  repo:string;
  htmlUrl:string;
};

export type GitHubRepoSummary={
  remoteName:string;
  owner:string;
  repo:string;
  htmlUrl:string;
  defaultBranch?:string;
};

export type GitHubRepoRequest={
  root:string;
  remote?:string;
};

export type GitHubRepoResponse={
  connected:boolean;
  remoteName?:string;
  owner?:string;
  repo?:string;
  htmlUrl?:string;
  remotes:GitHubRemoteSummary[];
  defaultBranch?:string;
  authSource:GitHubAuthSource;
};

export type GitHubItemStateFilter='open'|'closed'|'all';

export type GitHubLabel={
  name:string;
  color?:string;
};

export type GitHubPullsRequest={
  root:string;
  remote?:string;
  state?:GitHubItemStateFilter;
  page?:number;
  perPage?:number;
  forceRefresh?:boolean;
};

export type GitHubPullSummary={
  number:number;
  title:string;
  state:string;
  draft:boolean;
  merged:boolean;
  author:GitHubActor;
  headRef:string;
  baseRef:string;
  headSha:string;
  commentsCount:number;
  createdAt:string;
  updatedAt:string;
  htmlUrl:string;
  labels:GitHubLabel[];
  quoteText:string;
};

export type GitHubPullsResponse={
  repo:GitHubRepoSummary;
  items:GitHubPullSummary[];
  hasMore:boolean;
  rateLimit?:GitHubRateLimit;
};

export type GitHubCheckOverall='success'|'failure'|'pending'|'neutral'|'none';

export type GitHubCheckItem={
  name:string;
  status:string;
  conclusion?:string;
  htmlUrl?:string;
  appName?:string;
  startedAt?:string;
  completedAt?:string;
};

export type GitHubChecksSummary={
  overall:GitHubCheckOverall;
  total:number;
  passed:number;
  failed:number;
  pending:number;
  items:GitHubCheckItem[];
};

export type GitHubPullDetail=Omit<GitHubPullSummary,'quoteText'> & {
  quoteText?:string;
  body:string;
  mergedAt?:string;
  reviewCommentsCount:number;
  commitsCount:number;
  additions:number;
  deletions:number;
  changedFiles:number;
  mergeable?:boolean|null;
  mergeableState?:string;
};

export type GitHubPullCommentKind='comment'|'review'|'review_comment';

export type GitHubPullComment={
  id:number;
  kind:GitHubPullCommentKind;
  author:GitHubActor;
  body:string;
  state?:string;
  path?:string;
  line?:number;
  createdAt:string;
  updatedAt?:string;
  htmlUrl?:string;
};

export type GitHubPullFile={
  filename:string;
  previousFilename?:string;
  status:string;
  additions:number;
  deletions:number;
  changes:number;
  patch?:string;
};

export type GitHubPullDetailRequest={
  root:string;
  remote?:string;
  number:number;
  forceRefresh?:boolean;
};

export type GitHubPullDetailResponse={
  pull:GitHubPullDetail;
  checks:GitHubChecksSummary;
  comments:GitHubPullComment[];
  files:GitHubPullFile[];
  quoteText:string;
  rateLimit?:GitHubRateLimit;
};

export type GitHubIssuesRequest={
  root:string;
  remote?:string;
  state?:GitHubItemStateFilter;
  page?:number;
  perPage?:number;
  forceRefresh?:boolean;
};

export type GitHubIssueSummary={
  number:number;
  title:string;
  state:string;
  author:GitHubActor;
  commentsCount:number;
  createdAt:string;
  updatedAt:string;
  htmlUrl:string;
  labels:GitHubLabel[];
  assignees:GitHubActor[];
  quoteText:string;
};

export type GitHubIssuesResponse={
  repo:GitHubRepoSummary;
  items:GitHubIssueSummary[];
  hasMore:boolean;
  rateLimit?:GitHubRateLimit;
};

export type GitHubIssueDetail=Omit<GitHubIssueSummary,'quoteText'> & {
  quoteText?:string;
  body:string;
  stateReason?:string;
  closedAt?:string;
};

export type GitHubIssueComment={
  id:number;
  author:GitHubActor;
  body:string;
  createdAt:string;
  updatedAt?:string;
  htmlUrl?:string;
};

export type GitHubIssueDetailRequest={
  root:string;
  remote?:string;
  number:number;
  forceRefresh?:boolean;
};

export type GitHubIssueDetailResponse={
  issue:GitHubIssueDetail;
  comments:GitHubIssueComment[];
  quoteText:string;
  rateLimit?:GitHubRateLimit;
};

export type GitHubBranchStatusRequest={
  root:string;
  remote?:string;
  branch?:string;
  sha?:string;
  forceRefresh?:boolean;
};

export type GitHubBranchStatusResponse={
  openPull?:GitHubPullSummary;
  checks:GitHubChecksSummary;
  newPrUrl:string;
  rateLimit?:GitHubRateLimit;
};
