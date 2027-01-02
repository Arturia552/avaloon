export type NativeDiffSide='old'|'new';

export type NativeDiffFileStat={
  path:string;
  added:number;
  removed:number;
  binary?:boolean|null;
};

export type NativeDiffHunk={
  file:number;
  oldStart:number;
  oldLines:number;
  newStart:number;
  newLines:number;
};

export type NativeDiffLineRange={
  side:NativeDiffSide;
  start:number;
  end:number;
};

export type NativeDiffAnnotationTarget={
  side:NativeDiffSide;
  line:number;
};

export type NativeDiffSourceLineSpan={
  startLine:number;
  endLine:number;
};

export type NativeCodeReference={
  id:string;
  path:string;
  label:string;
  text:string;
};

export type NativeSkillWorkflowInput={
  name:string;
  description:string;
  deprecated:boolean;
};

export type NativeSkillInput={
  name:string;
  description:string;
  workflows?:NativeSkillWorkflowInput[]|null;
};

export type NativeSkillWorkflow={
  name:string;
  description?:string;
  deprecated?:boolean;
};

export type NativeSkill={
  name:string;
  description?:string;
  workflows?:NativeSkillWorkflow[]|null;
};

export type NativeSkillMention={
  name:string;
  start:number;
  end:number;
};

export type NativeSkillCaretMatch={
  start:number;
  end:number;
  query:string;
};

export type NativeLeadingSkills={
  skills:NativeSkill[];
  prefix:string;
  body:string;
};

export type NativeOutgoingSkillHit={
  token:string;
  skill:NativeSkill;
  start:number;
};

export type NativeMarkdownExtension={
  name:string;
  pattern:string;
};

export type NativePreparedOutgoingSkills={
  markdown:string;
  tokens:NativeOutgoingSkillHit[];
  extensions:NativeMarkdownExtension[];
};

export type NativeSkillCatalogEntryInput={
  name:string;
  description:string;
};

export type NativeLeadingSkillIndices={
  indices:number[];
  prefix:string;
  body:string;
};

export type NativeOutgoingSkillIndexHit={
  token:string;
  skillIndex:number;
  start:number;
};

export type NativePreparedOutgoingSkillIndices={
  markdown:string;
  tokens:NativeOutgoingSkillIndexHit[];
  extensions:NativeMarkdownExtension[];
};

export type NativeSnapshotCandidateReviewInput={
  status:string;
};

export type NativeSnapshotRequirementInput={
  id:string;
  goal:string;
  state:string;
  candidateReview?:NativeSnapshotCandidateReviewInput|null;
};

export type NativeSnapshotMessageInput={
  requirement:string;
  content:string;
};

export type NativeSnapshotSessionRepoInput={
  root:string;
  branch:string;
  requirements:NativeSnapshotRequirementInput[];
  messages:NativeSnapshotMessageInput[];
};

export type NativeSessionSearchHit={
  root:string;
  id:string;
  state:string;
  title:string;
  subtitle:string;
  score:number;
  rank:number;
  order:number;
};

export type NativeTerminalStatus='running'|'exited';

export type NativeTerminalStreamEventKind='output'|'state'|'closed'|'resync';

export type NativeTerminalOutputAction='ignored'|'buffered'|'reattach'|'reattachReset';

export type NativeTerminalResyncAction='ignore'|'resume'|'resumeReset';

export type NativeTerminalKeyModifiers={
  ctrl?:boolean;
  alt?:boolean;
  shift?:boolean;
  meta?:boolean;
  applicationCursor?:boolean;
};

export type NativeTrimmedUtf8Tail={
  text:string;
  bytes:number;
};

export type NativeTerminalRepoCacheEntry={
  generation:number;
  cursor:number;
  replayBuffer:string;
  replayBytes:number;
  replayComplete:boolean;
  interacted?:boolean|null;
  title?:string|null;
};

export type NativeTerminalAttachCursor={
  generation:number;
  cursor:number;
};

export type NativeTerminalAttachInput={
  root:string;
  inputStream?:string|null;
  generation:number;
  status:NativeTerminalStatus;
  interacted?:boolean|null;
  reset:boolean;
  startOffset:number;
  cursor:number;
  data?:string;
  isRestart?:boolean;
  useCachedCursor?:boolean;
};

export type NativeTerminalAttachPlan={
  reset:boolean;
  write:string;
  title?:string|null;
  interacted:boolean;
  resetInput:boolean;
};

export type NativeTerminalOutputBatch={
  root:string;
  generation:number;
  cursor:number;
  data:string;
};

export type NativeTerminalOutputIngestResult={
  action:NativeTerminalOutputAction;
  flushed?:NativeTerminalOutputBatch|null;
};

export type NativeTerminalStreamEvent={
  kind:NativeTerminalStreamEventKind;
  root:string;
  generation:number;
  startOffset?:number|null;
  cursor?:number|null;
  data?:string|null;
  status?:NativeTerminalStatus|null;
  exitCode?:number|null;
  shell?:string|null;
  cols?:number|null;
  rows?:number|null;
  activeClientId?:string|null;
  interacted?:boolean|null;
  peerId?:string|null;
};

export type NativeTerminalInputChunk={
  ticket:number;
  data:string;
  stream?:string|null;
  seq?:number|null;
};

export type NativeKeepAliveAttachUpdate={
  root:string;
  generation?:number|null;
  status?:NativeTerminalStatus|null;
  interacted?:boolean|null;
  restart?:boolean;
  inputStream?:string|null;
};

export type NativeKeepAliveInputAck={
  root:string;
  ok?:boolean;
  buffered?:boolean;
  orderStream?:string|null;
};

export interface NativeDiffIndex{
  stats():NativeDiffFileStat[];
  readonly fileCount:number;
  fileDiff(targetPath:string):string|null;
  hunkCodeReference(hunk:NativeDiffHunk):NativeCodeReference|null;
  lineCodeReference(range:NativeDiffLineRange):NativeCodeReference|null;
  annotationTarget(
    startLine:number,
    endLine?:number|null,
    side?:NativeDiffSide|null
  ):NativeDiffAnnotationTarget|null;
  sourceRange(side:NativeDiffSide,start:number,end:number):NativeDiffSourceLineSpan|null;
  dispose():void;
}

export type NativeDiffIndexConstructor=new(
  patch:string,
  paths?:string[]|null
)=>NativeDiffIndex;

export interface NativeSkillCatalog{
  readonly size:number;
  splitLeadingSkills(text:string):NativeLeadingSkillIndices;
  filterSkills(query:string):number[];
  prepareOutgoingSkills(body:string):NativePreparedOutgoingSkillIndices|null;
  dispose():void;
}

export type NativeSkillCatalogConstructor=new(
  skills:NativeSkillCatalogEntryInput[]
)=>NativeSkillCatalog;

export interface NativeTextEngine{
  parsePatchStats(patch:string):NativeDiffFileStat[];
  extractFileDiff(patch:string,targetPath:string):string|null;
  skillMentions(text:string):NativeSkillMention[];
  skillAtCaret(text:string,start:number,end:number):NativeSkillCaretMatch|null;
  splitLeadingSkills(text:string,catalog:NativeSkillInput[]):NativeLeadingSkills;
  filterSkills(catalog:NativeSkillInput[],query:string):NativeSkill[];
  prepareOutgoingSkills(body:string,skills:NativeSkillInput[]):NativePreparedOutgoingSkills|null;
  searchSnapshotSessions(
    repos:NativeSnapshotSessionRepoInput[],
    pcName:string,
    tokens:string[],
    limit:number
  ):NativeSessionSearchHit[];
  compareVersions(a:string,b:string):number|null;
}

export interface NativeTerminalClientEngine{
  prepareAttach(root:string,resetCursor?:boolean|null):NativeTerminalAttachCursor|null;
  applyAttachResponse(input:NativeTerminalAttachInput):NativeTerminalAttachPlan;
  ingestOutput(
    root:string,
    generation:number,
    startOffset:number,
    cursor:number,
    data:string
  ):NativeTerminalOutputIngestResult;
  flushOutputBatch():NativeTerminalOutputBatch|null;
  evaluateResync(
    activeRoot:string,
    eventRoot:string,
    eventGeneration:number
  ):NativeTerminalResyncAction;
  noteStateGeneration(generation:number):void;
  resetActiveSession():void;
  detachView():void;
  removeRepo(root:string):void;
  setTitle(root:string,title:string):void;
  setInteracted(root:string,interacted:boolean):void;
  isInteracted(root:string):boolean;
  cachedState(root:string):NativeTerminalRepoCacheEntry|null;
  pushPendingEvent(activeRoot:string,event:NativeTerminalStreamEvent):void;
  takePendingEvents():NativeTerminalStreamEvent[];
  clearPendingEvents():void;
  enqueueInput(data:string):boolean;
  drainInputChunks():NativeTerminalInputChunk[];
  ackInputChunk(ticket:number):boolean;
  clearPendingInput():void;
  readonly inputStream:string|null;
  readonly pendingInputBytes:number;
  readonly inFlightInputCount:number;
  readonly keepAliveActive:boolean;
  keepAliveInputSession(root:string,orderStream?:string|null):number|null;
  keepAliveOnEvent(event:NativeTerminalStreamEvent):boolean;
  keepAliveOnInputSuccess(ack:NativeKeepAliveInputAck):boolean;
  keepAliveOnCloseSuccess(root:string):boolean;
  keepAliveOnAttachSuccess(update:NativeKeepAliveAttachUpdate):boolean;
  keepAliveClear():boolean;
  dispose():void;
}

export type NativeTerminalClientEngineConstructor=new()=>NativeTerminalClientEngine;

export interface NativeTerminalKeyEncoder{
  encodeCtrlKey(ch:string):string|null;
  encodeTerminalKey(key:string,modifiers?:NativeTerminalKeyModifiers|null):string|null;
  encodeBracketedPaste(text:string,bracketed?:boolean|null):string;
  utf8ByteLength(text:string):number;
  sliceUtf8FromByteOffset(text:string,skipBytes:number):string|null;
  trimUtf8Tail(text:string,maxBytes:number):NativeTrimmedUtf8Tail;
}

export type NativeSnapshotApplyKind='ignored'|'unchanged'|'updated';

export type NativeSnapshotApplyResult={
  kind:NativeSnapshotApplyKind;
  snapshot?:unknown;
  messagesChanged:boolean;
  canTrackDelta:boolean;
  updated:number[];
  attachmentsChanged:number[];
  cursor?:number|null;
  timelineChanged:boolean;
  afterTimeline:number;
  boardPostsChanged:boolean;
  afterBoardPost:number;
};

export type NativeSnapshotIngestResult={
  kind:NativeSnapshotApplyKind;
  seq?:number|null;
  stateHash?:string|null;
  messagesChanged:boolean;
  canTrackDelta:boolean;
  updated:number[];
  attachmentsChanged:number[];
  cursor?:number|null;
  timelineChanged:boolean;
  afterTimeline:number;
  boardPostsChanged:boolean;
  afterBoardPost:number;
  updatedMessages:unknown[];
  appendedMessages:unknown[];
};

export type NativeSnapshotCursor={
  seq:number;
  stateHash?:string|null;
  afterMessage?:number|null;
  afterTimeline:number;
  afterBoardPost:number;
};

export type NativeFederationMachineScope={
  pcId:string;
  pcName?:string;
  isLocal?:boolean;
  roots:string[];
};

export type NativeFederationSearchRoot={
  root:string;
  branch?:string;
};

export type NativeFederationSearchMachine={
  pcId:string;
  pcName?:string;
  roots:NativeFederationSearchRoot[];
};

export type NativeCrossPcAttentionItem={
  key:string;
  pcId:string;
  pcName:string;
  isLocal:boolean;
  root:string;
  repoName:string;
  requirementId:string;
  title:string;
  badge:string;
  tone:string;
  detail?:string|null;
  updatedAt?:number;
};

export type NativeFederatedSessionSearchHit=NativeSessionSearchHit & {
  pcId:string;
  pcName:string;
};

export type NativeRequirementSummary={
  id:string;
  goal:string;
  state:string;
  executionState?:string|null;
  handedOff:boolean;
  hasQuestion:boolean;
  candidate?:string|null;
  reviewStatus?:string|null;
};

export type NativeRepoSnapshotSummary={
  pcId:string;
  root:string;
  repoName:string;
  branch:string;
  seq:number;
  stateHash?:string|null;
  requirementCount:number;
  activeCount:number;
  runningCount:number;
  latestRequirementId?:string|null;
  requirements:NativeRequirementSummary[];
};

export type NativeActiveSessionSlice={
  seq:number;
  stateHash?:string|null;
  repo:unknown;
  project:unknown;
  spaces:unknown;
  requirement?:unknown;
  tasks:unknown[];
  messages:unknown[];
  timeline:unknown[];
  boardPosts:unknown[];
  cursor?:number|null;
  afterTimeline:number;
  afterBoardPost:number;
};

export interface NativeSnapshotEngine{
  applyRepoSnapshotResponse(prev:unknown|null,response:unknown):NativeSnapshotApplyResult;
  messageCursor(messages:unknown[]):number|null;
  timelineCursor(timeline:unknown[]):number;
  boardPostCursor(boardPosts:unknown[]):number;
}

export type NativeCanvasTheme='light'|'dark';
export type NativeCanvasKind='markdown'|'code'|'svg'|'chart'|'mermaid'|'html'|'react'|'vue';
export type NativeCanvasAuthorKind='coordinator'|'native'|'worker'|'user';
export type NativeCanvasMainView='chat'|'canvas';
export type NativeCanvasViewSurface='stage'|'inspector'|'standalone';
export type NativeCanvasBridgePromptMode='queue'|'interrupt';
export type NativeCanvasBridgeToastTone='default'|'success'|'warning'|'danger';
export type NativeCanvasBridgeAckStatus='sent'|'queued'|'saved'|'copied'|'rejected';
export type NativeCanvasAutoPresentAction='none'|'enterStage'|'openInspector';
export type NativeBridgeDispatchAction=
  |'ignore'
  |'ready'
  |'resize'
  |'runtimeError'
  |'linkClick'
  |'mermaidSvg'
  |'sendPrompt'
  |'fillDraft'
  |'toast'
  |'copyText'
  |'persistState'
  |'reject';
export type NativeCanvasStageStatusKind=
  |'hidden'
  |'running'
  |'reply'
  |'error'
  |'question'
  |'discussion'
  |'candidate';
export type NativeCanvasStageStatusTone='muted'|'default'|'primary'|'success'|'warning'|'danger';

export type NativeMergedCanvasUiState={
  ok:boolean;
  error?:string|null;
  state:Record<string,unknown>|null;
};

export type NativeCanvasBridgeContext={
  canvasId:string;
  slug:string;
  title:string;
  kind:NativeCanvasKind;
  version:number;
  theme:NativeCanvasTheme;
  viewMode:NativeCanvasViewSurface;
  sessionBusy:boolean;
  sessionState:string;
  readOnly:boolean;
  lastReplyExcerpt?:string|null;
};

export type NativeCanvasStageViewState={
  mainView:NativeCanvasMainView;
  stageCanvasId?:string|null;
  shouldCloseCanvasInspector:boolean;
  changed:boolean;
};

export type NativeCanvasAutoPresentCanvas={
  id:string;
  kind:NativeCanvasKind;
  currentVersion:number;
  archived?:boolean;
  createdByKind?:NativeCanvasAuthorKind;
  updatedAt?:number;
};

export type NativeCanvasAutoPresentInput={
  root:string;
  requirement:string;
  snapshotReady?:boolean;
  isMobile?:boolean;
  hasPendingQuestion?:boolean;
  hasPendingDiscussion?:boolean;
  hasPendingPlan?:boolean;
  inspectorOpen?:boolean;
  inspectorIsCanvas?:boolean;
  inspectorCanvasId?:string|null;
  canvases?:NativeCanvasAutoPresentCanvas[];
};

export type NativeCanvasAutoPresentDecision={
  action:NativeCanvasAutoPresentAction;
  canvasId?:string|null;
  mainView:NativeCanvasMainView;
  stageCanvasId?:string|null;
  shouldCloseCanvasInspector:boolean;
};

export type NativeBridgeMessageEvalInput={
  raw:string;
  root?:string;
  requirement?:string;
  canvasId:string;
  slug:string;
  kind:NativeCanvasKind;
  version?:number;
  nowMs?:number|null;
  readOnly?:boolean;
  offline?:boolean;
  allowPromptDispatch?:boolean|null;
  allowFillDraft?:boolean|null;
  allowStatePersist?:boolean|null;
};

export type NativeBridgeDispatchPlan={
  action:NativeBridgeDispatchAction;
  requestId?:string|null;
  ackJson?:string|null;
  reason?:string|null;
  text?:string|null;
  mode?:NativeCanvasBridgePromptMode|null;
  tone?:NativeCanvasBridgeToastTone|null;
  state?:Record<string,unknown>|null;
  replace?:boolean|null;
  height?:number|null;
  line?:number|null;
  col?:number|null;
  href?:string|null;
  svg?:string|null;
  bridgeAction?:string|null;
};

export type NativeCanvasStageStatusInput={
  sessionState?:string;
  executionState?:string|null;
  sessionBusy?:boolean;
  streaming?:boolean;
  stopping?:boolean;
  canStop?:boolean;
  activeTaskCount?:number;
  liveExcerpt?:string|null;
  errorMessage?:string|null;
  hasQuestion?:boolean;
  questionPrompt?:string|null;
  discussionStatus?:string|null;
  discussionSummary?:string|null;
  hasPendingPlan?:boolean;
  hasCandidate?:boolean;
  candidateSummary?:string|null;
  lastReplyId?:number|null;
  lastReplyExcerpt?:string|null;
  dismissedReplyId?:number|null;
  dismissedError?:boolean;
  canvasBuildTotal?:number|null;
  canvasBuildDone?:number|null;
  canvasBuildActiveLabel?:string|null;
};

export type NativeCanvasStageStatusModel={
  kind:NativeCanvasStageStatusKind;
  tone:NativeCanvasStageStatusTone;
  label:string;
  excerpt?:string|null;
  canStop:boolean;
  dismissible:boolean;
  actionLabel?:string|null;
};

export type NativeSanitizedSvg={
  svg:string;
  warnings:string[];
};

export type NativeWrappedHtmlSandbox={
  html:string;
  warnings:string[];
};

export type NativeWrappedMermaidSandbox={
  html:string;
};

export type NativeWrappedAppSandbox={
  ok:boolean;
  html:string;
  error?:string|null;
  warnings:string[];
};

export type NativeUtf16Range={
  start:number;
  end:number;
};

export type NativePreparedChartSpec={
  ok:boolean;
  error?:string|null;
  spec?:unknown;
};

export type NativeInlineDiffDecision='pending'|'accepted'|'rejected';

export type NativeCanvasDiffHunk={
  id:string;
  baseStartLine:number;
  baseEndLine:number;
  proposedStartLine:number;
  proposedEndLine:number;
  removedLines:string[];
  addedLines:string[];
};

export type NativeInlineDiffBlockLayout={
  hunkId:string;
  hunkIndex:number;
  totalHunks:number;
  line:number;
  placement:string;
  height:number;
  baseStartLine:number;
  baseEndLine:number;
  previewRemovedLines:string[];
  hiddenRemovedCount:number;
};

export type NativeInlineDiffDecorationRange={
  kind:string;
  startLine:number;
  endLine:number;
  endColumn:number;
};

export type NativeComposedInlineDiffReview={
  displayText:string;
  hasChanges:boolean;
  pendingCount:number;
  acceptedCount:number;
  rejectedCount:number;
  blocks:NativeInlineDiffBlockLayout[];
  decorations:NativeInlineDiffDecorationRange[];
};

export type NativeCanvasVirtualFile={
  path:string;
  content:string;
  isStub?:boolean;
};

export type NativeCanvasFileTreeInput={
  path:string;
  bytes?:number;
  isStub?:boolean;
  language?:string|null;
};

export type NativeCanvasFileTreeNode={
  path:string;
  name:string;
  parentDir?:string|null;
  depth:number;
  isDir:boolean;
  isEntry:boolean;
  isStub:boolean;
  language?:string|null;
  bytes:number;
  fileCount:number;
};

export type NativeCanvasFileDiffStatus='added'|'modified'|'deleted'|'unchanged';

export type NativeCanvasMultiFileDiffEntry={
  path:string;
  status:NativeCanvasFileDiffStatus;
  language:string;
  addedLines:number;
  removedLines:number;
  baseLines:number;
  targetLines:number;
  hunkCount:number;
};

export type NativeCanvasMultiFileDiffSummary={
  changed:boolean;
  changedFiles:number;
  addedFiles:number;
  modifiedFiles:number;
  deletedFiles:number;
  unchangedFiles:number;
  totalAddedLines:number;
  totalRemovedLines:number;
  entries:NativeCanvasMultiFileDiffEntry[];
};

export type NativeCanvasDiagnostic={
  filePath?:string|null;
  line?:number|null;
  column?:number|null;
  message:string;
};

export type NativeCanvasValidationResult={
  ok:boolean;
  error?:string|null;
  diagnostics:NativeCanvasDiagnostic[];
  warnings:string[];
};

export interface NativeCanvasEngine{
  sanitizeSvg(raw:string):NativeSanitizedSvg;
  wrapHtmlSandbox(raw:string,theme:NativeCanvasTheme,mobileStage?:boolean|null):NativeWrappedHtmlSandbox;
  wrapMermaidSandbox(source:string,theme:NativeCanvasTheme):NativeWrappedMermaidSandbox;
  wrapReactSandbox?(source:string,theme:NativeCanvasTheme):NativeWrappedAppSandbox;
  wrapVueSandbox?(source:string,theme:NativeCanvasTheme):NativeWrappedAppSandbox;
  wrapReactSandboxFiles?(
    files:NativeCanvasVirtualFile[],
    entryFile:string|null|undefined,
    theme:NativeCanvasTheme,
    pendingPaths?:string[]|null
  ):NativeWrappedAppSandbox;
  wrapVueSandboxFiles?(
    files:NativeCanvasVirtualFile[],
    entryFile:string|null|undefined,
    theme:NativeCanvasTheme,
    pendingPaths?:string[]|null
  ):NativeWrappedAppSandbox;
  wrapHtmlSandboxFiles?(
    files:NativeCanvasVirtualFile[],
    entryFile:string|null|undefined,
    theme:NativeCanvasTheme,
    mobileStage?:boolean|null,
    pendingPaths?:string[]|null
  ):NativeWrappedAppSandbox;
  validateCanvasSingleFile?(
    kind:NativeCanvasKind,
    path:string,
    content:string,
    entryFile?:string|null
  ):NativeCanvasValidationResult;
  validateCanvasBundle?(
    kind:NativeCanvasKind,
    files:NativeCanvasVirtualFile[],
    entryFile?:string|null,
    pendingPaths?:string[]|null
  ):NativeCanvasValidationResult;
  inferCanvasFileLanguage?(path:string):string;
  buildCanvasFileTree?(
    files:NativeCanvasFileTreeInput[],
    entryFile?:string|null
  ):NativeCanvasFileTreeNode[];
  computeMultifileDiffSummary?(
    baseFiles:NativeCanvasVirtualFile[],
    targetFiles:NativeCanvasVirtualFile[],
    entryFile?:string|null
  ):NativeCanvasMultiFileDiffSummary;
  prepareChartSpec(rawJson:string):NativePreparedChartSpec;
  findUtf16Matches(content:string,query:string):NativeUtf16Range[];
  sha256Hex?(content:string):string;
  computeLineDiffHunks?(base:string,proposed:string):NativeCanvasDiffHunk[];
  composeInlineDiffReview?(
    baseContent:string,
    hunks:NativeCanvasDiffHunk[],
    decisions:NativeInlineDiffDecision[],
    maxPreviewLines?:number|null
  ):NativeComposedInlineDiffReview;
  mergeCanvasUiState?(
    current:unknown,
    patch:unknown,
    replace?:boolean|null
  ):NativeMergedCanvasUiState;
  parseSandboxPostMessage?(raw:string):unknown|null;
  formatBridgePromptText?(slug:string,version:number,text:string):string;
  formatBridgeActionText?(slug:string,version:number,action:string,payload?:unknown):string;
  formatBridgeThemeMessage?(theme:NativeCanvasTheme):string;
  formatBridgeContextMessage?(context:NativeCanvasBridgeContext):string;
  formatBridgeStateSyncMessage?(state:unknown):string;
  formatBridgeAckMessage?(requestId:string,ack:unknown):string;
  deriveStageStatus?(input:NativeCanvasStageStatusInput):NativeCanvasStageStatusModel;
}

export interface NativeCanvasStageEngine{
  readonly mainView:NativeCanvasMainView;
  readonly stageCanvasId:string|null;
  activateSession(
    root:string,
    requirement:string,
    activeCanvasIds?:string[]|null
  ):NativeCanvasStageViewState;
  syncCanvases(activeCanvasIds:string[]):NativeCanvasStageViewState;
  enterStage(canvasId?:string|null):NativeCanvasStageViewState;
  exitStage(manual?:boolean|null):NativeCanvasStageViewState;
  toggleStage(canvasId?:string|null):NativeCanvasStageViewState;
  setStageCanvas(canvasId:string):NativeCanvasStageViewState;
  onOpenCanvasInspector(canvasId?:string|null):NativeCanvasStageViewState;
  onOpenWideDiff():NativeCanvasStageViewState;
  isCanvasStageDismissed():boolean;
  evaluateAutoPresent(input:NativeCanvasAutoPresentInput):NativeCanvasAutoPresentDecision;
  evaluateBridgeMessage(input:NativeBridgeMessageEvalInput):NativeBridgeDispatchPlan;
  deriveStageStatus(input:NativeCanvasStageStatusInput):NativeCanvasStageStatusModel;
  dispose():void;
}

export type NativeCanvasStageEngineConstructor=new()=>NativeCanvasStageEngine;

export interface NativeFederationSnapshotStore{
  readonly machineCount:number;
  readonly repoCount:number;
  ingestResponse(pcId:string,root:string,response:unknown):NativeSnapshotIngestResult;
  removeMachine(pcId:string):boolean;
  removeRepo(pcId:string,root:string):boolean;
  clear():void;
  snapshot(pcId:string,root:string):unknown|null;
  lightweightSnapshot(pcId:string,root:string):unknown|null;
  activeSessionSlice(pcId:string,root:string,requirementId:string):NativeActiveSessionSlice|null;
  cursor(pcId:string,root:string):NativeSnapshotCursor|null;
  repoSummary(pcId:string,root:string):NativeRepoSnapshotSummary|null;
  repoSummaries(machines:NativeFederationMachineScope[]):NativeRepoSnapshotSummary[];
  machineRunningCount(pcId:string,roots:string[]):number;
  attentionInbox(machines:NativeFederationMachineScope[]):NativeCrossPcAttentionItem[];
  searchMachine(
    pcId:string,
    roots:NativeFederationSearchRoot[],
    pcName:string,
    tokens:string[],
    limit:number
  ):NativeSessionSearchHit[];
  searchSessions(
    machines:NativeFederationSearchMachine[],
    tokens:string[],
    limit:number
  ):NativeFederatedSessionSearchHit[];
  dispose():void;
}

export type NativeFederationSnapshotStoreConstructor=new()=>NativeFederationSnapshotStore;

export type NativeEngines={
  DiffIndex?:NativeDiffIndexConstructor|null;
  SkillCatalog?:NativeSkillCatalogConstructor|null;
  TextEngine?:NativeTextEngine|null;
  SnapshotEngine?:NativeSnapshotEngine|null;
  FederationSnapshotStore?:NativeFederationSnapshotStoreConstructor|null;
  TerminalClientEngine?:NativeTerminalClientEngineConstructor|null;
  TerminalKeyEncoder?:NativeTerminalKeyEncoder|null;
  CanvasEngine?:NativeCanvasEngine|null;
  CanvasStageEngine?:NativeCanvasStageEngineConstructor|null;
};

let registered:{
  DiffIndex:NativeDiffIndexConstructor|null;
  SkillCatalog:NativeSkillCatalogConstructor|null;
  TextEngine:NativeTextEngine|null;
  SnapshotEngine:NativeSnapshotEngine|null;
  FederationSnapshotStore:NativeFederationSnapshotStoreConstructor|null;
  TerminalClientEngine:NativeTerminalClientEngineConstructor|null;
  TerminalKeyEncoder:NativeTerminalKeyEncoder|null;
  CanvasEngine:NativeCanvasEngine|null;
  CanvasStageEngine:NativeCanvasStageEngineConstructor|null;
}={
  DiffIndex:null,
  SkillCatalog:null,
  TextEngine:null,
  SnapshotEngine:null,
  FederationSnapshotStore:null,
  TerminalClientEngine:null,
  TerminalKeyEncoder:null,
  CanvasEngine:null,
  CanvasStageEngine:null
};

function isTextEngine(value:NativeTextEngine|null|undefined):value is NativeTextEngine{
  return !!value
    && typeof value.parsePatchStats==='function'
    && typeof value.extractFileDiff==='function'
    && typeof value.skillMentions==='function'
    && typeof value.skillAtCaret==='function'
    && typeof value.splitLeadingSkills==='function'
    && typeof value.filterSkills==='function'
    && typeof value.prepareOutgoingSkills==='function'
    && typeof value.searchSnapshotSessions==='function'
    && typeof value.compareVersions==='function';
}

function isTerminalKeyEncoder(value:NativeTerminalKeyEncoder|null|undefined):value is NativeTerminalKeyEncoder{
  return !!value
    && typeof value.encodeCtrlKey==='function'
    && typeof value.encodeTerminalKey==='function'
    && typeof value.encodeBracketedPaste==='function'
    && typeof value.utf8ByteLength==='function'
    && typeof value.sliceUtf8FromByteOffset==='function'
    && typeof value.trimUtf8Tail==='function';
}

function isSnapshotEngine(value:NativeSnapshotEngine|null|undefined):value is NativeSnapshotEngine{
  return !!value
    && typeof value.applyRepoSnapshotResponse==='function'
    && typeof value.messageCursor==='function'
    && typeof value.timelineCursor==='function'
    && typeof value.boardPostCursor==='function';
}

function isCanvasEngine(value:NativeCanvasEngine|null|undefined):value is NativeCanvasEngine{
  return !!value
    && typeof value.sanitizeSvg==='function'
    && typeof value.wrapHtmlSandbox==='function'
    && typeof value.wrapMermaidSandbox==='function'
    && typeof value.prepareChartSpec==='function'
    && typeof value.findUtf16Matches==='function';
}

export function registerNativeEngines(engines:NativeEngines|null):void{
  if(!engines){
    registered={
      DiffIndex:null,
      SkillCatalog:null,
      TextEngine:null,
      SnapshotEngine:null,
      FederationSnapshotStore:null,
      TerminalClientEngine:null,
      TerminalKeyEncoder:null,
      CanvasEngine:null,
      CanvasStageEngine:null
    };
    return;
  }
  registered={
    DiffIndex:typeof engines.DiffIndex==='function'?engines.DiffIndex:null,
    SkillCatalog:typeof engines.SkillCatalog==='function'?engines.SkillCatalog:null,
    TextEngine:isTextEngine(engines.TextEngine)?engines.TextEngine:null,
    SnapshotEngine:isSnapshotEngine(engines.SnapshotEngine)?engines.SnapshotEngine:null,
    FederationSnapshotStore:typeof engines.FederationSnapshotStore==='function'?engines.FederationSnapshotStore:null,
    TerminalClientEngine:typeof engines.TerminalClientEngine==='function'?engines.TerminalClientEngine:null,
    TerminalKeyEncoder:isTerminalKeyEncoder(engines.TerminalKeyEncoder)?engines.TerminalKeyEncoder:null,
    CanvasEngine:isCanvasEngine(engines.CanvasEngine)?engines.CanvasEngine:null,
    CanvasStageEngine:typeof engines.CanvasStageEngine==='function'?engines.CanvasStageEngine:null
  };
}

export function getNativeDiffIndex():NativeDiffIndexConstructor|null{
  return registered.DiffIndex;
}

export function getNativeSkillCatalog():NativeSkillCatalogConstructor|null{
  return registered.SkillCatalog;
}

export function getNativeTextEngine():NativeTextEngine|null{
  return registered.TextEngine;
}

export function getNativeSnapshotEngine():NativeSnapshotEngine|null{
  return registered.SnapshotEngine;
}

export function getNativeFederationSnapshotStore():NativeFederationSnapshotStoreConstructor|null{
  return registered.FederationSnapshotStore;
}

export function getNativeTerminalClientEngine():NativeTerminalClientEngineConstructor|null{
  return registered.TerminalClientEngine;
}

export function getNativeTerminalKeyEncoder():NativeTerminalKeyEncoder|null{
  return registered.TerminalKeyEncoder;
}

export function getNativeCanvasEngine():NativeCanvasEngine|null{
  return registered.CanvasEngine;
}

export function getNativeCanvasStageEngine():NativeCanvasStageEngineConstructor|null{
  return registered.CanvasStageEngine;
}
