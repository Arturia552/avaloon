import type {DiffSide} from 'nsh/base';
import type {AgentConfig,SessionAgents} from '../../shared/agents';
import type {
  BridgeDispatchAction,BridgeDispatchPlan,BridgeMessageEvalInput,
  CanvasActionKind,CanvasAuthorKind,CanvasAutoPresentAction,CanvasAutoPresentCanvas,
  CanvasAutoPresentDecision,CanvasAutoPresentInput,CanvasBridgeAck,CanvasBridgeAckStatus,
  CanvasBridgeActionInput,CanvasBridgeContext,CanvasBridgePromptInput,CanvasBridgePromptMode,
  CanvasBridgeStateSetInput,CanvasBridgeToastTone,CanvasDetail,CanvasKind,CanvasMainView,
  CanvasStageEngineHandle,CanvasStageStatusInput,CanvasStageStatusKind,CanvasStageStatusModel,
  CanvasStageStatusTone,CanvasStageViewState,CanvasStateRequest,CanvasStateResponse,
  CanvasSummary,CanvasTheme,CanvasVersionMeta,CanvasViewSurface,MergedCanvasUiState
} from '../../shared/canvas';
import type {ChoiceQuestion} from '../../shared/chat';
import type {GitInspectorSection} from '../../shared/git';
import type {ChatStreamEvent,RequirementLiveStream} from '../../shared/stream';
import type {TaskActivity,TaskSpec,TaskWorkspace} from '../../shared/tasks';
import type {
  PeerRole,
  RemotePeerSummary
} from '../../shared/remote-protocol';
import type {CodeReference} from './diffReference';

export type MainViewMode=CanvasMainView;

export type {
  BridgeDispatchAction,BridgeDispatchPlan,BridgeMessageEvalInput,
  CanvasActionKind,CanvasAuthorKind,CanvasAutoPresentAction,CanvasAutoPresentCanvas,
  CanvasAutoPresentDecision,CanvasAutoPresentInput,CanvasBridgeAck,CanvasBridgeAckStatus,
  CanvasBridgeActionInput,CanvasBridgeContext,CanvasBridgePromptInput,CanvasBridgePromptMode,
  CanvasBridgeStateSetInput,CanvasBridgeToastTone,CanvasDetail,CanvasKind,CanvasMainView,
  CanvasStageEngineHandle,CanvasStageStatusInput,CanvasStageStatusKind,CanvasStageStatusModel,
  CanvasStageStatusTone,CanvasStageViewState,CanvasStateRequest,CanvasStateResponse,
  CanvasSummary,CanvasTheme,CanvasVersionMeta,CanvasViewSurface,MergedCanvasUiState,
  ChatStreamEvent,CodeReference,DiffSide,GitInspectorSection,PeerRole,RemotePeerSummary,RequirementLiveStream,
  TaskSpec,TaskWorkspace
};
export type FederationBindings={
  isActiveMachine?:()=>boolean;
  optimisticLock?:()=>boolean;
  resolvePeerName?:(pcId:string)=>string;
  canHandoff?:()=>boolean;
  onRequestHandoff?:(mode:'transfer'|'patch',root:string,requirementId:string,candidate?:string|null)=>void;
  onJumpToPeer?:(pcId:string,root:string,requirementId?:string)=>void;
  onSessionTransferred?:()=>void;
};

export type WorkspaceChangeStatus='M'|'A'|'D'|'R'|'C'|'U'|'?';
export type WorkspaceChangeEntry={
  status:WorkspaceChangeStatus;
  staged?:boolean;
  unstaged?:boolean;
  path:string;
  origPath?:string|null;
};
export type CommitWorkspaceDialogState={
  root:string;
  requirement?:string;
  initialPaths?:string[];
  task?:{id:string;attempt:string|null};
  initialMessage?:string;
  allowMergeCandidate?:boolean;
};
export type OpenCommitWorkspaceOptions={
  root?:string;
  requirement?:string;
  initialPaths?:string[];
  task?:{id:string;attempt:string|null};
  initialMessage?:string;
  allowMergeCandidate?:boolean;
};
export type CommitWorkspaceInput={
  root?:string;
  requirement?:string;
  message:string;
  paths?:string[];
  mergeAfterCommit?:boolean;
};
export type RepoInfo={
  root:string;
  branch:string;
  head:string;
  changes:string[];
  changeEntries?:Array<Omit<WorkspaceChangeEntry,'status'> & {status:string}>;
};
export type Space={
  id:string;dir:string;status:string;requirement?:string;goal?:string;task?:string|null;
  active?:number|boolean;idle?:number|boolean;info?:string;
};

export type TaskContextUsage={used:number;size:number};
export type TaskSleepView={reason:string;waitFor:string[];sincePostId:number};
export type TaskDirectSafety={
  canRollback:boolean;
  canPromote:boolean;
  rolledBack:boolean;
  promoted:boolean;
  changedCount:number;
  paths?:string[];
};
export type TaskAutoReview={status?:string;escalated?:boolean;trigger?:string;reason?:string};
export type TaskChangedFile={path:string;repoPath:string;kind:string};
export type TaskFileChanges={current?:number;inherited:number};
export type CommandOutcome='success'|'no_match'|'cancelled'|'declined'|'failed';
export type TaskCommand={
  key:string;label:string;raw:string;running:boolean;failed:boolean;duration?:number;error?:string;
  outcome?:CommandOutcome;rawStatus?:string;rawExitCode?:number;output?:string;autoReview?:TaskAutoReview;
};
export type TaskView={
  durationSum:number;startedAt:number;endedAt:number;stages:string[];summary:string;latestReasoning:string;
  activity?:TaskActivity[];
  changedFiles:TaskChangedFile[];commands:TaskCommand[];failedCommandCount:number;liveChangeSeq:number;
  fileChanges?:TaskFileChanges;
  contextUsage?:TaskContextUsage;
  sleep?:TaskSleepView|null;
  unreadMentions?:number;
  directSafety?:TaskDirectSafety|null;
};
export type BoardAuthorKind='coordinator'|'worker'|'user'|'system';
export type BoardPostKind='contract'|'decision'|'question'|'answer'|'request'|'handoff'|'blocker'|'status'|'notice';
export type BoardPostAttachment={
  path:string;
  name:string;
  mime:string;
  bytes:number;
};
export type BoardPost={
  id:number;
  requirement:string;
  rev:number;
  authorKind:BoardAuthorKind;
  authorTaskId?:string|null;
  authorKey:string;
  authorAttempt?:string|null;
  kind:BoardPostKind;
  body:string;
  mentions:string[];
  replyTo?:number|null;
  supersedes?:number|null;
  pinned:boolean;
  createdAt:number;
  attachments?:BoardPostAttachment[];
};
export type BoardOverview={
  blockers:{id:number;authorKey:string;authorTaskId:string;excerpt:string|null}[];
  waiting:{taskId:string;taskKey:string;sleep:TaskSleepView|null}[];
  contracts:{id:number;kind:BoardPostKind;supersedes:number|null;excerpt:string}[];
  reworks:{taskId:string;taskKey:string;count:number}[];
  pinnedIds:number[];
};
export type AnalysisStep={kind:string;label:string;command?:string;running:boolean;error?:string};
export type AnalysisDetail=AnalysisStep & {key:string;index:number;summary:string};
export type AnalysisGroup={
  key:string;index:number;kind:string;summary:string;running:boolean;error?:string;details:AnalysisDetail[];
};
export type BuildLastEvent={at:number;kind:string;text?:string;command?:string;exit?:number|null};
export type BuildProgress={
  phase?:string;targetBranch?:string;source?:string;paths?:string[];round?:number;
  current?:number;total?:number;reason?:string;next?:string;
};
export type BuildStep=BuildProgress & {
  id:number;text:string;kind:'stage'|'note';duration?:number;
  at?:number;eventKind?:string;status?:string;command?:string;exit?:number|null;
};
export type BuildView=BuildProgress & {
  startedAt:number;duration?:number;stage:string|null;lastEvent:BuildLastEvent|null;steps:BuildStep[];
};
export type CanvasBuildItemStatus='waiting'|'writing'|'ready'|'error';
export type CanvasBuildFileItem={
  path:string;
  taskId:string;
  taskKey:string;
  taskTitle:string;
  status:CanvasBuildItemStatus;
  stage:string|null;
  error:string|null;
};
export type CanvasBuildView={
  canvasSlug:string;
  canvasId:string|null;
  totalModules:number;
  doneModules:number;
  activeLabel:string|null;
  pendingPaths:string[];
  items:CanvasBuildFileItem[];
};
export type AutoResolvedConflicts={source:'synthesis'|'delivery'|'rebase';paths:string[]};

export type NativeDiscussMode='queue'|'interrupt';
export type QueuedNativeMessage={
  id:number;
  clientId?:string;
  content:string;
  attachments:string;
  parsedAttachments?:RepoMessageAttachment[];
  targetTaskId?:string|null;
  createdAt:number;
};
export type RecalledNativeMessage={
  id:number;
  content:string;
  attachments?:RepoMessageAttachment[];
  targetTaskId?:string|null;
};

export type ConflictDeliveryPolicy='manual'|'auto';
export type Requirement={
  agents?:SessionAgents;
  nativeLive?:boolean;
  id:string;rev:number;goal:string;state:string;analysis?:string|null;analysisStartedAt?:number|null;plan:string|null;error:string|null;question:(ChoiceQuestion & {mergeCandidate?:string;rev?:number;targetTaskId?:string|null;sourceMessages?:number[]})|null;
  planTasks?:TaskSpec[];discussionPlan?:boolean;analysisSteps?:AnalysisStep[];analysisGroups?:AnalysisGroup[];buildView?:BuildView|null;
  canvasBuildViews?:CanvasBuildView[];
  executionState?:string;candidateRun?:string|null;stopping?:boolean;canResume?:boolean;
  queuedMessages?:QueuedNativeMessage[];interrupting?:boolean;
  liveStream?:RequirementLiveStream|null;
  sleepingCount?:number;restartSleepingRecovery?:boolean;
  boardOverview?:BoardOverview;
  skipVerification?:boolean;skipModuleVerification?:boolean;skipFullVerification?:boolean;
  conflictDeliveryPolicy?:ConflictDeliveryPolicy;
  reviewerEnabled?:boolean;reviewerConfig?:AgentConfig|null;
  handoffToPc?:string|null;handoffFromPc?:string|null;
  candidateReview?:{version:string;rev:number;base:string;candidate:string;status:'running'|'succeeded'|'failed';
    step?:string|null;startedAt?:number|null;finishedAt?:number|null;
    submission?:{sourceMessage:number;findingIds:string[];status:'pending'|'submitted'|'failed'}|null;
    error:string|null;summary:string|null;findings:{id:string;title:string;body:string;path:string;startLine:number;endLine:number}[]}|null;
  autoResolvedConflicts?:AutoResolvedConflicts|null;
  base:string;branch:string;candidate:string|null;dir:string|null
};
export type TaskRow={id:string;requirement:string;plan_key:string;definition:string;enabled:number;ordinal:number;
  state:string;stage:string;current_attempt:string|null;artifact?:string|null;dir:string|null;error:string|null;
  spec?:TaskSpec;view?:TaskView};
export type RepoMessageAttachment={name:string;path:string;mime?:string;bytes?:number};
export type DiscussionRound={
  status:'awaitingAnswer'|'awaitingConfirmation'|'confirmed';
  confirmedItems:string[];summary:string;question?:string;started?:boolean;
};
export type TaskCorrection={
  retryCount:number;missedAttempts:string[];sourceMessages?:number[];
  result?:{status:string;summary?:string}|null;
};
export type RepoMessage={id?:number;clientId?:string;requirement:string;role:string;content:string;attachments:string;parsedAttachments?:RepoMessageAttachment[];discussion?:DiscussionRound|null;authorName?:string|null;authorDevice?:string|null;
  createdAt?:number|null;analysisState?:'queued'|'running'|null;analysisDurationMs?:number|null;analysisSteps?:AnalysisStep[];analysisGroups?:AnalysisGroup[];
  interrupted?:boolean;
  targetTaskId?:string|null;deliveryStatus?:'coordinatorReceived'|'agentReceived'|'queuedForNextRun'|null;correction?:TaskCorrection|null};
export type RepoSnapshot={
  seq:number;stateHash?:string;cached?:boolean;repo:RepoInfo;project:{root:string};spaces:Space[];
  requirements:Requirement[];tasks:TaskRow[];messages:RepoMessage[];
  boardPosts?:BoardPost[];boardPostsTruncated?:boolean;
  canvases?:CanvasSummary[];
  pendingMemoryCount?:number;activeMemoryCount?:number;
  timeline:{id:number;requirement:string;task:string|null;attempt:string|null;at:number;event:BuildProgress & {
    state?:string;
    kind:string;text?:string;op?:string;command?:string;exit?:number|null;duration?:number|null;error?:string;
    failedCommand?:string;exitCode?:number|null;
    outcome?:CommandOutcome;rawStatus?:string;rawExitCode?:number;output?:number|string;
    thread?:string;turnId?:string;status?:string;input?:number;cached?:number;used?:number;size?:number;
    autoReview?:TaskAutoReview;files?:{path:string;kind:string}[];replace?:boolean;
    fileChanges?:TaskFileChanges|null;
  }}[];
};
export type RepoSnapshotUnchanged={
  seq:number;unchanged:true;stateHash?:string;requirement?:string;
};
export type RepoSnapshotDelta={
  delta:true;seq:number;stateHash?:string;cached?:boolean;
  repo?:RepoInfo;project?:{root:string};spaces?:Space[];
  requirements?:Requirement[];tasks?:TaskRow[];
  messages?:RepoMessage[];timeline?:RepoSnapshot['timeline'];
  boardPosts?:BoardPost[];boardPostsTruncated?:boolean;
  canvases?:CanvasSummary[];
  pendingMemoryCount?:number;activeMemoryCount?:number;
  requirement?:string;
};
export type RepoSnapshotResponse=RepoSnapshot|RepoSnapshotUnchanged|RepoSnapshotDelta;

export type SessionSearchMatchSource='metadata'|'message'|'board'|'timeline'|'memory';
export type SessionSearchQuery={roots:{root:string;branch:string}[];pcName:string;tokens:string[];limit:number};
export type SessionSearchHit={
  root:string;id:string;state:string;title:string;subtitle:string;score:number;rank:number;order:number;
  matchSource?:SessionSearchMatchSource;
};

export type RepoInspectorTab='tasks'|'board'|'diff'|'git'|'canvas';
export type RepoInspectorItem={kind:RepoInspectorTab;task?:string;buildLog?:boolean;file?:string;line?:number;side?:DiffSide;postId?:number;canvasId?:string;gitSection?:GitInspectorSection};
export type FilePreviewTarget={root:string;path:string;line?:number;workspaceOnly?:boolean};
export type DiffFileStat={path:string;added:number;removed:number;binary?:boolean};
export type DiffOptions={file?:string;indexOnly?:boolean};
export type DiffResponse={
  diff:string;
  files?:DiffFileStat[];
  totalAdded?:number;
  totalRemoved?:number;
  truncated?:boolean;
  file?:string;
  cachedAt?:number;
};

export type DeliveryError={requirement:string;action:string;raw:string;code?:string;conflicts?:string[];detail?:string};
export type ParsedDeliveryError={title:string;conflicts:string[];hint:string;detail:string};

/** Persistence adapter for shell and workbench layout preferences. */
export type LayoutStorage={
  read:(key:string)=>Promise<string|null>;
  write:(key:string,value:string)=>Promise<void>;
};

/** Semantic toast severity accepted by store notification callbacks. */
export type StoreNoticeTone='default'|'muted'|'primary'|'lead'|'success'|'warning'|'danger';

/** UI-injected toast notification callback so stores stay decoupled from UI primitives. */
export type StoreNotifyFn=(message:string,tone?:StoreNoticeTone,timeout?:number)=>void;

/** Action button descriptor for store confirmation prompts. */
export type StoreConfirmAction={id:string;label:string;role?:'default'|'cancel'|'destructive'};

/** Confirmation or rename prompt payload requested by a store. */
export type StoreConfirmRequest={
  title:string;
  description?:string;
  input?:{defaultValue?:string};
  actions:StoreConfirmAction[];
};

/** Resolution value returned by a UI confirmation callback. */
export type StoreConfirmResult={action?:string|null;value?:string|null};

/** UI-injected confirmation dialog callback decoupling stores from `nsh/base` `AlertDialog`. */
export type StoreConfirmFn=(options:StoreConfirmRequest)=>Promise<StoreConfirmResult>;
