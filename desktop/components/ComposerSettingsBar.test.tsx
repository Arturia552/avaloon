import {signal} from 'nsh';
import {expect,test} from 'nsh/test';
import {defaultAgents,type AgentConfig,type AgentSelection} from '../../shared/agents';
import type {RepoInfo,RepoStore,Requirement,TaskRow} from '../store/repoStore';
import {
  createComposerSettingsBarState,
  formatQuietBarAgentSummary,
  quietBarTouchHitSlop,
  resolveExecutionOptionsSummary
} from './ComposerSettingsBar';

function makeRequirement(overrides:Partial<Requirement>={}):Requirement{
  return {
    id:'req-1',
    rev:1,
    goal:'test requirement',
    state:'draft',
    executionState:'draft',
    plan:null,
    error:null,
    question:null,
    base:'abc1234',
    branch:'main',
    candidate:null,
    dir:null,
    agents:{
      lead:{provider:'codex',model:'gpt-5.4',effort:'high'},
      worker:{provider:'codex',model:'gpt-5.4',effort:'high'}
    },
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
    state:'paused',
    stage:'',
    current_attempt:null,
    dir:null,
    error:null,
    ...overrides
  };
}

function createMockRepo(options:{mobile?:boolean}={}){
  const repo=signal<RepoInfo|undefined>({root:'/repo/demo',branch:'main',head:'abc1234',changes:[]});
  const requirement=signal('');
  const selectedRequirement=signal<Requirement|undefined>(undefined);
  const enabledSessionTasks=signal<TaskRow[]>([]);
  const sessionReadOnly=signal(false);
  const sessionModeErrorText=signal('');
  const reviewerEnabled=signal(false);
  const reviewerConfig=signal<AgentConfig|null>(null);
  const agents=signal<AgentSelection>(defaultAgents);
  const editAgentOptions=signal(true);
  const readOnly=signal(false);
  const disconnected=signal(false);
  const busy=signal(false);
  const discussing=signal(false);
  const busyActions=signal<Set<string>>(new Set());

  const calls:{
    readOnly:boolean[];
    reviewer:boolean[];
    skip:Array<boolean|{module?:boolean;full?:boolean}>;
  }={readOnly:[],reviewer:[],skip:[]};

  const store={
    mobile:!!options.mobile,
    repo,
    activeRepo:()=>repo()?.root??'',
    requirement,
    selectedRequirement,
    enabledSessionTasks,
    sessionReadOnly,
    sessionModeError:(_target?:boolean)=>sessionModeErrorText(),
    reviewerEnabled,
    reviewerConfig,
    agents,
    editAgentOptions,
    readOnly,
    disconnected,
    busy,
    discussing,
    actionBusy:(action:string)=>busyActions().has(action),
    setSessionReadOnly:(next:boolean)=>{
      calls.readOnly.push(next);
      sessionReadOnly.set(next);
      return Promise.resolve(true);
    },
    setReviewerEnabled:(next:boolean)=>{
      calls.reviewer.push(next);
      reviewerEnabled.set(next);
      return Promise.resolve(true);
    },
    setSkipVerification:(next:boolean|{module?:boolean;full?:boolean})=>{
      calls.skip.push(next);
      const cur=selectedRequirement();
      if(cur){
        const mod=typeof next==='boolean'?next:next.module;
        const full=typeof next==='boolean'?next:next.full;
        selectedRequirement.set({
          ...cur,
          ...(mod!==undefined?{skipModuleVerification:mod}:{}),
          ...(full!==undefined?{skipFullVerification:full}:{})
        });
      }
      return Promise.resolve(true);
    }
  } as unknown as RepoStore;

  return {
    store,
    calls,
    repo,
    requirement,
    selectedRequirement,
    enabledSessionTasks,
    sessionReadOnly,
    sessionModeErrorText,
    reviewerEnabled,
    reviewerConfig,
    agents,
    editAgentOptions,
    readOnly,
    disconnected,
    busy,
    discussing,
    busyActions
  };
}

test('item visibility adapts across empty repo, new/existing orchestration, native dialog, and delivered sessions',()=>{
  const mock=createMockRepo();
  const state=createComposerSettingsBarState(mock.store);

  // New session in orchestration mode: all 3 items visible.
  expect(state.showBar()).toBe(true);
  expect(state.showAgent()).toBe(true);
  expect(state.showNativeMode()).toBe(true);
  expect(state.showExecutionOptions()).toBe(true);
  expect(state.controls.hasRequirement()).toBe(false);

  // Switching new session to native dialog hides execution options only.
  mock.sessionReadOnly.set(true);
  expect(state.showBar()).toBe(true);
  expect(state.showAgent()).toBe(true);
  expect(state.showNativeMode()).toBe(true);
  expect(state.showExecutionOptions()).toBe(false);

  // Existing orchestration session shows all 3 items with hasRequirement=true.
  mock.sessionReadOnly.set(false);
  mock.requirement.set('req-1');
  mock.selectedRequirement.set(makeRequirement({state:'draft',executionState:'draft'}));
  expect(state.showBar()).toBe(true);
  expect(state.showAgent()).toBe(true);
  expect(state.showNativeMode()).toBe(true);
  expect(state.showExecutionOptions()).toBe(true);
  expect(state.controls.hasRequirement()).toBe(true);

  // Legacy existing session without agent config hides only item 1.
  mock.editAgentOptions.set(false);
  expect(state.showAgent()).toBe(false);
  expect(state.showNativeMode()).toBe(true);
  expect(state.showExecutionOptions()).toBe(true);
  mock.editAgentOptions.set(true);

  // Existing session in native dialog hides execution options.
  mock.sessionReadOnly.set(true);
  expect(state.showExecutionOptions()).toBe(false);
  expect(state.showAgent()).toBe(true);
  expect(state.showNativeMode()).toBe(true);

  // Delivered sessions (merged / applied) automatically hide execution options while keeping agent and native mode.
  mock.sessionReadOnly.set(false);
  mock.selectedRequirement.set(makeRequirement({state:'merged',executionState:'merged'}));
  expect(state.controls.isDelivered()).toBe(true);
  expect(state.showExecutionOptions()).toBe(false);
  expect(state.showAgent()).toBe(true);
  expect(state.showNativeMode()).toBe(true);

  mock.selectedRequirement.set(makeRequirement({state:'applied',executionState:'applied'}));
  expect(state.controls.isDelivered()).toBe(true);
  expect(state.showExecutionOptions()).toBe(false);

  // No active repo hides the entire bar.
  mock.repo.set(undefined);
  expect(state.showBar()).toBe(false);
  expect(state.showAgent()).toBe(false);
  expect(state.showNativeMode()).toBe(false);
  expect(state.showExecutionOptions()).toBe(false);
});

test('execution options summary copy and tone reflect default, AI review, and skip-verification priority',()=>{
  expect(resolveExecutionOptionsSummary({
    hasRequirement:false,
    skipModuleVerification:false,
    skipFullVerification:false,
    reviewerEnabled:false
  })).toEqual({
    label:'',
    tone:'muted',
    active:false,
    accessibilityLabel:'执行选项',
    hint:'执行选项 · 配置 AI 代码审查'
  });

  expect(resolveExecutionOptionsSummary({
    hasRequirement:true,
    skipModuleVerification:false,
    skipFullVerification:false,
    reviewerEnabled:true
  })).toEqual({
    label:'AI 审查',
    tone:'lead',
    active:true,
    accessibilityLabel:'执行选项，AI 审查',
    hint:'执行选项 · 已启用 AI 代码审查'
  });

  expect(resolveExecutionOptionsSummary({
    hasRequirement:true,
    skipModuleVerification:true,
    skipFullVerification:false,
    reviewerEnabled:false
  })).toEqual({
    label:'跳过模块',
    tone:'warning',
    active:true,
    accessibilityLabel:'执行选项，跳过模块',
    hint:'执行选项 · 已开启跳过模块检查'
  });

  expect(resolveExecutionOptionsSummary({
    hasRequirement:true,
    skipModuleVerification:false,
    skipFullVerification:true,
    reviewerEnabled:false
  })).toEqual({
    label:'跳过全量',
    tone:'warning',
    active:true,
    accessibilityLabel:'执行选项，跳过全量',
    hint:'执行选项 · 已开启跳过全量测试'
  });

  // Skip verification takes visual precedence over AI review, while hint lists both.
  expect(resolveExecutionOptionsSummary({
    hasRequirement:true,
    skipModuleVerification:true,
    skipFullVerification:true,
    reviewerEnabled:true
  })).toEqual({
    label:'已免验证',
    tone:'warning',
    active:true,
    accessibilityLabel:'执行选项，已免验证',
    hint:'执行选项 · 已开启跳过模块检查与全量测试 · 已启用 AI 代码审查'
  });

  // Reactive store integration including legacy skipVerification fallback.
  const mock=createMockRepo();
  const state=createComposerSettingsBarState(mock.store);
  mock.requirement.set('req-1');
  mock.selectedRequirement.set(makeRequirement({skipVerification:true}));
  expect(state.executionOptionsSummary().label).toBe('已免验证');
  expect(state.executionOptionsSummary().tone).toBe('warning');

  mock.selectedRequirement.set(makeRequirement({skipModuleVerification:true,skipFullVerification:false}));
  mock.reviewerEnabled.set(true);
  expect(state.executionOptionsSummary().label).toBe('跳过模块');
  expect(state.executionOptionsSummary().tone).toBe('warning');
  expect(state.executionOptionsSummary().hint).toContain('已启用 AI 代码审查');

  mock.selectedRequirement.set(makeRequirement({skipModuleVerification:false,skipFullVerification:false}));
  expect(state.executionOptionsSummary().label).toBe('AI 审查');
  expect(state.executionOptionsSummary().tone).toBe('lead');
});

test('native mode exposes exact sessionModeError and blocks toggle while disabled',()=>{
  const mock=createMockRepo();
  const state=createComposerSettingsBarState(mock.store);

  expect(state.nativeModeDisabled()).toBe(false);
  expect(state.nativeModeDisabledReason()).toBe('');

  // Blocked by sessionModeError (e.g. undelivered candidate or active tasks).
  mock.sessionModeErrorText.set('当前存在未交付候选，请先合并或应用后再切回原生对话');
  expect(state.nativeModeDisabled()).toBe(true);
  expect(state.nativeModeDisabledReason()).toBe('当前存在未交付候选，请先合并或应用后再切回原生对话');
  expect(state.nativeModeHint()).toBe('当前存在未交付候选，请先合并或应用后再切回原生对话');
  expect(state.toggleNativeMode()).toBe(false);
  expect(mock.calls.readOnly).toEqual([]);

  // Clear mode error, then test disconnected / readOnly / busy fallbacks.
  mock.sessionModeErrorText.set('');
  mock.disconnected.set(true);
  expect(state.nativeModeDisabled()).toBe(true);
  expect(state.nativeModeDisabledReason()).toBe('当前未连接，暂不可切换模式');
  expect(state.toggleNativeMode()).toBe(false);

  mock.disconnected.set(false);
  mock.readOnly.set(true);
  mock.busy.set(true);
  expect(state.nativeModeDisabled()).toBe(true);
  expect(state.nativeModeDisabledReason()).toBe('当前会话只读，暂不可切换模式');
  expect(state.toggleNativeMode()).toBe(false);

  mock.readOnly.set(false);
  mock.busy.set(false);
  mock.busyActions.set(new Set(['set-read-only']));
  expect(state.nativeModeDisabled()).toBe(true);
  expect(state.nativeModeDisabledReason()).toBe('正在切换对话模式');
  expect(state.toggleNativeMode()).toBe(false);

  // Re-enabled -> direct one-click roundtrip.
  mock.busyActions.set(new Set());
  expect(state.nativeModeDisabled()).toBe(false);
  expect(state.toggleNativeMode()).toBe(true);
  expect(state.nativeModeActive()).toBe(true);
  expect(state.toggleNativeMode()).toBe(true);
  expect(state.nativeModeActive()).toBe(false);
  expect(mock.calls.readOnly).toEqual([true,false]);
});

test('one-click direct toggles work uniformly on desktop and mobile without restore confirmation',()=>{
  for(const mobile of [false,true]){
    const mock=createMockRepo({mobile});
    const state=createComposerSettingsBarState(mock.store);

    // On a new session without requirement, AI review toggles directly while skip toggles are no-ops.
    expect(state.toggleReviewer()).toBe(true);
    expect(state.toggleReviewer()).toBe(true);
    expect(mock.calls.reviewer).toEqual([true,false]);
    expect(state.toggleSkipModule()).toBe(false);
    expect(state.toggleSkipFull()).toBe(false);
    expect(mock.calls.skip).toEqual([]);

    // On an existing session, both enable and disable (restore) execute immediately in one click.
    mock.requirement.set('req-1');
    mock.selectedRequirement.set(makeRequirement({skipModuleVerification:false,skipFullVerification:false}));

    expect(state.toggleSkipModule()).toBe(true);
    expect(state.controls.skipModuleVerification()).toBe(true);
    expect(state.executionOptionsSummary().label).toBe('跳过模块');

    expect(state.toggleSkipFull()).toBe(true);
    expect(state.controls.skipFullVerification()).toBe(true);
    expect(state.executionOptionsSummary().label).toBe('已免验证');

    // Direct restore on both desktop and mobile (no confirmation gate).
    expect(state.toggleSkipModule()).toBe(true);
    expect(state.controls.skipModuleVerification()).toBe(false);
    expect(state.executionOptionsSummary().label).toBe('跳过全量');

    expect(state.toggleSkipFull()).toBe(true);
    expect(state.controls.skipFullVerification()).toBe(false);
    expect(state.executionOptionsSummary().label).toBe('');

    expect(mock.calls.skip).toEqual([
      {module:true},
      {full:true},
      {module:false},
      {full:false}
    ]);

    // In-flight skip busy, disconnected mobile, or delivered state blocks toggles.
    mock.busyActions.set(new Set(['set-skip-verification']));
    expect(state.toggleSkipModule()).toBe(false);
    expect(state.toggleSkipFull()).toBe(false);

    mock.busyActions.set(new Set());
    if(mobile){
      mock.disconnected.set(true);
      expect(state.toggleSkipModule()).toBe(false);
      expect(state.toggleReviewer()).toBe(false);
      mock.disconnected.set(false);
    }

    mock.selectedRequirement.set(makeRequirement({state:'merged',executionState:'merged'}));
    expect(state.toggleSkipModule()).toBe(false);
    expect(state.toggleReviewer()).toBe(false);
  }
});

test('desktop pause/resume availability, quiet-bar agent summary, and mobile touch hitSlop',()=>{
  const desktop=createMockRepo({mobile:false});
  const dState=createComposerSettingsBarState(desktop.store);
  desktop.requirement.set('req-1');
  desktop.selectedRequirement.set(makeRequirement({state:'running',executionState:'running'}));
  expect(dState.controls.canPause()).toBe(true);
  expect(dState.controls.canResume()).toBe(false);

  // Native dialog suppresses pause/resume.
  desktop.sessionReadOnly.set(true);
  expect(dState.controls.canPause()).toBe(false);
  expect(dState.controls.canResume()).toBe(false);

  // Paused resumable session enables resume on desktop.
  desktop.sessionReadOnly.set(false);
  desktop.selectedRequirement.set(makeRequirement({state:'paused',executionState:'paused'}));
  desktop.enabledSessionTasks.set([makeTask({state:'paused'})]);
  expect(dState.controls.canPause()).toBe(false);
  expect(dState.controls.canResume()).toBe(true);

  desktop.enabledSessionTasks.set([makeTask({state:'resume_failed'})]);
  expect(dState.controls.canResume()).toBe(false);

  // Mobile never exposes desktop pause/resume rows.
  const mobile=createMockRepo({mobile:true});
  const mState=createComposerSettingsBarState(mobile.store);
  mobile.requirement.set('req-1');
  mobile.selectedRequirement.set(makeRequirement({state:'running',executionState:'running'}));
  expect(mState.controls.canPause()).toBe(false);
  mobile.selectedRequirement.set(makeRequirement({state:'paused',executionState:'paused'}));
  expect(mState.controls.canResume()).toBe(false);

  // Quiet-bar agent summary uses space-separated short model name + English effort and falls back to provider label.
  expect(formatQuietBarAgentSummary({
    lead:{provider:'codex',model:'gpt-5.4',effort:'high'},
    worker:null
  })).toBe('GPT-5.4 High');
  expect(formatQuietBarAgentSummary({
    lead:{provider:'antigravity',model:'gemini-2.5-pro',effort:'medium'},
    worker:{provider:'codex',model:'gpt-5.4',effort:'low'}
  })).toBe('Gemini 2.5 Pro Medium');
  expect(formatQuietBarAgentSummary({
    lead:{provider:'codex',model:null,effort:null},
    worker:null
  })).toBe('Codex CLI');

  // Mobile hitSlop expands 28pt quiet-bar buttons to 44pt (iOS) / 48pt (Android) touch targets.
  expect(quietBarTouchHitSlop(28,44)).toEqual({top:8,bottom:8,left:2,right:2});
  expect(quietBarTouchHitSlop(28,48)).toEqual({top:10,bottom:10,left:2,right:2});
  expect(quietBarTouchHitSlop(26,undefined)).toBeUndefined();
});
