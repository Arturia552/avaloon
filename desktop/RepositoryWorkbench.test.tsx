import {signal} from 'nsh';
import {expect,test} from 'nsh/test';
import type {
  PeerRole,RepoInfo,RepoInspectorItem,RepoMessage,RepoSnapshot,Requirement,SessionBoardAttention,TaskRow
} from './store/repoStore';
import {
  createWorkbenchTopbarState,
  type MobileSessionActions,
  type WorkbenchTopbarRepo
} from './RepositoryWorkbench';
import {createMobileComposerSheetsState} from './WorkbenchApp';

function makeRepo(overrides:Partial<RepoInfo>={}):RepoInfo{
  return {
    root:'/repo/demo',
    branch:'main',
    head:'abc1234',
    changes:[],
    ...overrides
  };
}

function makeRequirement(overrides:Partial<Requirement>={}):Requirement{
  return {
    id:'req-1',
    rev:1,
    goal:'test requirement',
    state:'completed',
    executionState:'completed',
    plan:null,
    error:null,
    question:null,
    base:'abc1234',
    branch:'main',
    candidate:null,
    dir:null,
    ...overrides
  };
}

function makeTask(overrides:Partial<TaskRow>={}):TaskRow{
  return {
    id:'task-1',
    requirement:'req-1',
    plan_key:'k1',
    definition:'{}',
    enabled:1,
    ordinal:0,
    state:'completed',
    stage:'',
    current_attempt:null,
    dir:null,
    error:null,
    ...overrides
  };
}

function makeMessage(overrides:Partial<RepoMessage>={}):RepoMessage{
  return {
    id:1,
    requirement:'req-1',
    role:'user',
    content:'hello',
    attachments:'[]',
    ...overrides
  };
}

function makeSnapshot(overrides:Partial<RepoSnapshot>={}):RepoSnapshot{
  const repo=overrides.repo??makeRepo();
  return {
    seq:1,
    repo,
    project:{root:repo.root},
    spaces:[],
    requirements:[],
    tasks:[],
    messages:[],
    timeline:[],
    pendingMemoryCount:0,
    ...overrides
  };
}

function makeAttention(overrides:Partial<SessionBoardAttention>={}):SessionBoardAttention{
  return {
    watchdogPaused:false,
    watchdogMessage:'',
    watchdogPost:null,
    userMentions:[],
    latestUserMention:null,
    sleepingForUser:[],
    hasAttention:false,
    tone:null,
    badge:'',
    summary:'',
    ...overrides
  };
}

function createMockTopbarEnv(options:{mobile?:boolean}={}){
  const repo=signal<RepoInfo|null>(makeRepo());
  const requirement=signal('req-1');
  const selectedRequirement=signal<Requirement|undefined>(makeRequirement());
  const snapshot=signal<RepoSnapshot|null>(makeSnapshot({
    requirements:[makeRequirement()],
    messages:[makeMessage()]
  }));
  const peerRole=signal<PeerRole>('owner');
  const activeInspector=signal<RepoInspectorItem|null>(null);
  const canInspectTasks=signal(true);
  const sessionAttention=signal<SessionBoardAttention>(makeAttention());

  const compact=signal(false);
  const terminalOpen=signal(false);
  const terminalAllowed=signal(true);
  const hasOpenRetro=signal(true);
  const hasOpenRepoMemory=signal(true);
  const hasRemoteStatus=signal(true);
  const hasSessionToolbarAction=signal(false);
  const canHandoff=signal(true);
  const isHandedOff=signal(false);

  const mobileSessionActions:MobileSessionActions={
    canHandoff,
    openHandoff:()=>{},
    isHandedOff
  };

  const mockRepo:WorkbenchTopbarRepo={
    mobile:!!options.mobile,
    repo,
    selectedRequirement,
    requirement,
    snapshot,
    peerRole,
    activeInspector,
    canInspectTasks,
    sessionAttention
  };

  const state=createWorkbenchTopbarState({
    repo:mockRepo,
    compact,
    terminalOpen,
    canTerminal:()=>terminalAllowed() && !!repo() && peerRole()==='owner',
    hasOpenRetro,
    hasOpenRepoMemory,
    hasRemoteStatus,
    hasSessionToolbarAction,
    mobileSessionActions
  });

  return {
    state,
    repo,
    requirement,
    selectedRequirement,
    snapshot,
    peerRole,
    activeInspector,
    canInspectTasks,
    sessionAttention,
    compact,
    terminalOpen,
    terminalAllowed,
    hasOpenRetro,
    hasOpenRepoMemory,
    hasRemoteStatus,
    hasSessionToolbarAction,
    canHandoff,
    isHandedOff
  };
}

test('desktop wide and narrow topbar grouping folds source and retro into more menu while preserving empty-session source access',()=>{
  const env=createMockTopbarEnv({mobile:false});

  // Wide desktop with completed session: repo memory, terminal, remote status, more (source + retro), inspector.
  expect(env.state.desktopTopbarItems()).toEqual([
    'repoMemory',
    'terminal',
    'remoteStatus',
    'more',
    'inspector'
  ]);
  expect(env.state.desktopMoreItems()).toEqual(['source','retro']);
  expect(env.state.desktopMoreSelected()).toBe(false);

  // Opening terminal on wide desktop highlights the direct terminal button, not the more menu.
  env.terminalOpen.set(true);
  expect(env.state.desktopMoreSelected()).toBe(false);

  // Opening source highlights the more menu on wide desktop.
  env.activeInspector.set({kind:'source'});
  expect(env.state.desktopMoreSelected()).toBe(true);
  env.activeInspector.set(null);
  env.terminalOpen.set(false);

  // Active running session hides retro from more menu while keeping source.
  env.selectedRequirement.set(makeRequirement({state:'running',executionState:'running'}));
  expect(env.state.canRetro()).toBe(false);
  expect(env.state.desktopMoreItems()).toEqual(['source']);

  // New empty session (no active requirement) hides inspector but still exposes more -> source.
  env.requirement.set('');
  env.selectedRequirement.set(undefined);
  expect(env.state.showDesktopInspector()).toBe(false);
  expect(env.state.showDesktopMore()).toBe(true);
  expect(env.state.desktopTopbarItems()).toEqual(['repoMemory','terminal','remoteStatus','more']);
  expect(env.state.desktopMoreItems()).toEqual(['source']);
  env.canInspectTasks.set(false);
  env.activeInspector.set({kind:'source'});
  expect(env.state.visibleInspector()).toEqual({kind:'source'});
  env.activeInspector.set({kind:'tasks'});
  expect(env.state.visibleInspector()).toBeNull();
  env.activeInspector.set(null);
  env.canInspectTasks.set(true);

  // Narrow (compact) desktop keeps consistent structure: remoteStatus, repoMemory, more (source/terminal/retro), inspector.
  env.requirement.set('req-1');
  env.selectedRequirement.set(makeRequirement({state:'completed',executionState:'completed'}));
  env.snapshot.set(makeSnapshot({
    requirements:[makeRequirement()],
    tasks:[makeTask()],
    pendingMemoryCount:120
  }));
  env.compact.set(true);
  expect(env.state.desktopTopbarItems()).toEqual([
    'remoteStatus',
    'repoMemory',
    'more',
    'inspector'
  ]);
  expect(env.state.desktopMoreItems()).toEqual(['source','terminal','retro']);
  expect(env.state.pendingMemoryBadge()).toBe('99+');

  // On narrow desktop, open terminal marks the more menu trigger selected.
  env.terminalOpen.set(true);
  expect(env.state.desktopMoreSelected()).toBe(true);
  env.terminalOpen.set(false);
  expect(env.state.desktopMoreSelected()).toBe(false);

  // Without terminal permission (e.g. web or non-owner), terminal is omitted from both wide topbar and narrow more menu.
  env.terminalAllowed.set(false);
  expect(env.state.desktopMoreItems()).toEqual(['source','retro']);
  env.compact.set(false);
  expect(env.state.desktopTopbarItems()).toEqual(['repoMemory','remoteStatus','more','inspector']);

  // No loaded repo hides repoMemory, more, and inspector.
  env.repo.set(null);
  expect(env.state.showDesktopMore()).toBe(false);
  expect(env.state.showDesktopInspector()).toBe(false);
  expect(env.state.desktopTopbarItems()).toEqual(['remoteStatus']);
});

test('mobile topbar promotes inspector into actions island and restricts MobileMoreMenu to memory, terminal, and handoff',()=>{
  const env=createMockTopbarEnv({mobile:true});

  // Active session renders dual-button island [inspector, more], and more menu only has repoMemory/terminal/handoff.
  expect(env.state.showMobileInspector()).toBe(true);
  expect(env.state.showMobileMore()).toBe(true);
  expect(env.state.showMobileActionsIsland()).toBe(true);
  expect(env.state.mobileActionsIslandItems()).toEqual(['inspector','more']);
  expect(env.state.mobileMoreItems()).toEqual(['repoMemory','terminal','handoff']);

  // New empty session (no requirement) or read-only native dialog hides inspector and keeps only more.
  env.requirement.set('');
  expect(env.state.showMobileInspector()).toBe(false);
  expect(env.state.mobileActionsIslandItems()).toEqual(['more']);

  env.requirement.set('req-1');
  env.canInspectTasks.set(false);
  expect(env.state.showMobileInspector()).toBe(false);
  expect(env.state.mobileActionsIslandItems()).toEqual(['more']);
  env.canInspectTasks.set(true);

  // When memory/terminal/handoff are all unavailable, showMobileMore converges to false while inspector stays visible.
  env.hasOpenRepoMemory.set(false);
  env.terminalAllowed.set(false);
  env.canHandoff.set(false);
  expect(env.state.showMobileMore()).toBe(false);
  expect(env.state.mobileMoreItems()).toEqual([]);
  expect(env.state.showMobileInspector()).toBe(true);
  expect(env.state.showMobileActionsIsland()).toBe(true);
  expect(env.state.mobileActionsIslandItems()).toEqual(['inspector']);

  // Fullscreen mobile terminal hides both inspector and more controls.
  env.hasOpenRepoMemory.set(true);
  env.terminalAllowed.set(true);
  env.canHandoff.set(true);
  env.terminalOpen.set(true);
  expect(env.state.showMobileInspector()).toBe(false);
  expect(env.state.showMobileMore()).toBe(false);
  expect(env.state.showMobileActionsIsland()).toBe(false);
  expect(env.state.mobileActionsIslandItems()).toEqual([]);
  expect(env.state.mobileMoreItems()).toEqual([]);

  // Welcome state with no repo hides the island completely.
  env.terminalOpen.set(false);
  env.repo.set(null);
  env.canHandoff.set(false);
  expect(env.state.showMobileActionsIsland()).toBe(false);
});

test('mobileMoreDot excludes inspectorAttentionDot and only tracks pending memory and handed-off state',()=>{
  const env=createMockTopbarEnv({mobile:true});

  // Clean baseline: neither dot is lit.
  expect(env.state.inspectorAttentionDot()).toBeUndefined();
  expect(env.state.mobileMoreDot()).toBeUndefined();

  // Inspector danger attention lights only inspectorAttentionDot, never mobileMoreDot.
  env.sessionAttention.set(makeAttention({hasAttention:true,tone:'danger',badge:'阻塞'}));
  expect(env.state.inspectorAttentionDot()).toBe('danger');
  expect(env.state.mobileMoreDot()).toBeUndefined();

  // Inspector warning attention lights only inspectorAttentionDot, never mobileMoreDot.
  env.sessionAttention.set(makeAttention({hasAttention:true,tone:'warning',badge:'提及'}));
  expect(env.state.inspectorAttentionDot()).toBe('warning');
  expect(env.state.mobileMoreDot()).toBeUndefined();

  // Pending memory lights mobileMoreDot as warning even when inspector simultaneously has danger attention.
  env.sessionAttention.set(makeAttention({hasAttention:true,tone:'danger',badge:'阻塞'}));
  env.snapshot.set(makeSnapshot({pendingMemoryCount:2}));
  expect(env.state.inspectorAttentionDot()).toBe('danger');
  expect(env.state.mobileMoreDot()).toBe('warning');

  // Viewing the board tab clears inspectorAttentionDot without affecting mobileMoreDot.
  env.activeInspector.set({kind:'board'});
  expect(env.state.inspectorAttentionDot()).toBeUndefined();
  expect(env.state.mobileMoreDot()).toBe('warning');
  env.activeInspector.set(null);

  // If repo memory entry is unavailable, pendingMemoryCount does not light mobileMoreDot.
  env.hasOpenRepoMemory.set(false);
  expect(env.state.mobileMoreDot()).toBeUndefined();
  env.hasOpenRepoMemory.set(true);
  env.snapshot.set(makeSnapshot({pendingMemoryCount:0}));
  expect(env.state.mobileMoreDot()).toBeUndefined();

  // Handed-off warning lights mobileMoreDot only when handoff entry is active.
  env.isHandedOff.set(true);
  expect(env.state.mobileMoreDot()).toBe('warning');
  env.canHandoff.set(false);
  expect(env.state.mobileMoreDot()).toBeUndefined();
  env.canHandoff.set(true);
  env.terminalOpen.set(true);
  expect(env.state.mobileMoreDot()).toBeUndefined();
});

test('mobile composer sheets state integrates with back, notification reset, modal flag, and session transitions',()=>{
  const repo=signal<RepoInfo|null>(makeRepo());
  const activeRepo=signal('/repo/demo');
  const requirement=signal('req-1');
  const newRequirementSeq=signal(0);
  const selectedRequirement=signal<Requirement|undefined>(makeRequirement({state:'running',executionState:'running'}));
  const editAgentOptions=signal(true);
  const sessionReadOnly=signal(false);
  const terminalOpen=signal(false);

  const store={
    repo,
    activeRepo,
    requirement,
    newRequirementSeq,
    selectedRequirement,
    editAgentOptions,
    sessionReadOnly
  };

  const sheets=createMobileComposerSheetsState({
    mobile:true,
    activeStore:()=>store,
    terminalOpen
  });

  expect(sheets.anyOpen()).toBe(false);
  expect(sheets.closeTop()).toBe(false);

  // Opening options sheet updates anyOpen and closes on back (closeTop).
  sheets.optionsSheetOpen.set(true);
  expect(sheets.anyOpen()).toBe(true);
  expect(sheets.closeTop()).toBe(true);
  expect(sheets.optionsSheetOpen()).toBe(false);
  expect(sheets.anyOpen()).toBe(false);

  // Opening agent sheet updates anyOpen and closes on back (closeTop).
  sheets.agentSheetOpen.set(true);
  expect(sheets.anyOpen()).toBe(true);
  expect(sheets.closeTop()).toBe(true);
  expect(sheets.agentSheetOpen()).toBe(false);

  // Live requirement polling refresh in the same running state keeps options sheet open.
  sheets.optionsSheetOpen.set(true);
  selectedRequirement.set(makeRequirement({rev:2,state:'running',executionState:'running'}));
  expect(sheets.optionsSheetOpen()).toBe(true);

  // Switching to native dialog or delivered state automatically closes options sheet.
  sessionReadOnly.set(true);
  expect(sheets.optionsSheetOpen()).toBe(false);
  sessionReadOnly.set(false);

  sheets.optionsSheetOpen.set(true);
  selectedRequirement.set(makeRequirement({state:'merged',executionState:'merged'}));
  expect(sheets.optionsSheetOpen()).toBe(false);

  selectedRequirement.set(makeRequirement({state:'running',executionState:'running'}));
  sheets.optionsSheetOpen.set(true);
  selectedRequirement.set(makeRequirement({state:'applied',executionState:'applied'}));
  expect(sheets.optionsSheetOpen()).toBe(false);

  // Notification navigation (closeAll) closes both sheets at once.
  selectedRequirement.set(makeRequirement({state:'running',executionState:'running'}));
  sheets.agentSheetOpen.set(true);
  sheets.optionsSheetOpen.set(true);
  sheets.closeAll();
  expect(sheets.agentSheetOpen()).toBe(false);
  expect(sheets.optionsSheetOpen()).toBe(false);

  // Opening terminal or switching session resets open sheets.
  sheets.agentSheetOpen.set(true);
  terminalOpen.set(true);
  expect(sheets.agentSheetOpen()).toBe(false);
  terminalOpen.set(false);

  sheets.optionsSheetOpen.set(true);
  newRequirementSeq.set(1);
  expect(sheets.optionsSheetOpen()).toBe(false);

  // Desktop disables controlled mobile sheets.
  const desktopSheets=createMobileComposerSheetsState({
    mobile:false,
    activeStore:()=>store,
    terminalOpen
  });
  expect(desktopSheets.agentSheetOpen()).toBe(false);
  expect(desktopSheets.optionsSheetOpen()).toBe(false);
  expect(desktopSheets.anyOpen()).toBe(false);
});
