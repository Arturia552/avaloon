import {expect,test} from 'nsh/test';
import type {Requirement,TaskRow} from '../store/repoStore';
import {getRestartSleepingRecoveryState} from './CoordinatorAction';

function makeRequirement(overrides:Partial<Requirement>={}):Requirement{
  return {
    id:'req-1',
    rev:1,
    goal:'test requirement',
    state:'stopped',
    executionState:'stopped',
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
    state:'sleeping',
    stage:'等待公告板回复',
    current_attempt:null,
    dir:null,
    error:null,
    ...overrides
  };
}

test('restart sleeping recovery banner activates for stopped sessions with sleeping tasks',()=>{
  const req=makeRequirement({
    state:'stopped',
    executionState:'stopped',
    canResume:true,
    sleepingCount:2,
    restartSleepingRecovery:true
  });
  const tasks=[
    makeTask({id:'t-sleep-1',state:'sleeping'}),
    makeTask({id:'t-sleep-2',state:'sleeping'}),
    makeTask({id:'t-stopped',state:'stopped'}),
    makeTask({id:'t-done',state:'artifact_ready'})
  ];

  const state=getRestartSleepingRecoveryState(req,tasks);
  expect(state.visible).toBe(true);
  expect(state.sleepingCount).toBe(2);
  expect(state.stoppedCount).toBe(1);
  expect(state.canResume).toBe(true);
  expect(state.title).toContain('2');
  expect(state.description).toContain('中断了 1 个任务');
  expect(state.actionLabel).toBe('一键继续执行');

  // Without stopped tasks, description reflects sleeping-only stopped session.
  const sleepingOnly=getRestartSleepingRecoveryState(
    makeRequirement({sleepingCount:1,restartSleepingRecovery:true,canResume:true}),
    [makeTask({id:'t-sleep-1',state:'sleeping'})]
  );
  expect(sleepingOnly.visible).toBe(true);
  expect(sleepingOnly.stoppedCount).toBe(0);
  expect(sleepingOnly.description).toContain('仍保留 1 个休眠任务');

  // Falls back cleanly when older snapshot omits restartSleepingRecovery/sleepingCount.
  const fallback=getRestartSleepingRecoveryState(
    makeRequirement({state:'stopped',executionState:'stopped'}),
    [makeTask({id:'t-sleep-1',state:'sleeping'}),makeTask({id:'t-stopped',state:'stopped'})]
  );
  expect(fallback.visible).toBe(true);
  expect(fallback.sleepingCount).toBe(1);
  expect(fallback.canResume).toBe(true);
});

test('restart sleeping recovery banner hides on non-stopped, read-only, or handed-off sessions and respects resume blockers',()=>{
  const tasks=[makeTask({id:'t-sleep-1',state:'sleeping'})];

  expect(getRestartSleepingRecoveryState(undefined,tasks).visible).toBe(false);
  expect(getRestartSleepingRecoveryState(
    makeRequirement({state:'running',executionState:'running',sleepingCount:1,restartSleepingRecovery:false}),
    tasks
  ).visible).toBe(false);
  expect(getRestartSleepingRecoveryState(
    makeRequirement({state:'stopped',executionState:'stopped',sleepingCount:0,restartSleepingRecovery:false}),
    [makeTask({id:'t-stopped',state:'stopped'})]
  ).visible).toBe(false);
  expect(getRestartSleepingRecoveryState(
    makeRequirement({readOnly:true,sleepingCount:1,restartSleepingRecovery:true}),
    tasks
  ).visible).toBe(false);
  expect(getRestartSleepingRecoveryState(
    makeRequirement({handoffToPc:'pc-2',sleepingCount:1,restartSleepingRecovery:true}),
    tasks
  ).visible).toBe(false);
  expect(getRestartSleepingRecoveryState(
    makeRequirement({sleepingCount:1,restartSleepingRecovery:true}),
    tasks,
    {sessionReadOnly:true}
  ).visible).toBe(false);

  // Viewer read-only mode keeps banner informational without resume button.
  const viewer=getRestartSleepingRecoveryState(
    makeRequirement({sleepingCount:1,restartSleepingRecovery:true,canResume:true}),
    tasks,
    {readOnly:true}
  );
  expect(viewer.visible).toBe(true);
  expect(viewer.canResume).toBe(false);

  // Unrecovered resume_failed task blocks one-click resume until handled.
  const blocked=getRestartSleepingRecoveryState(
    makeRequirement({sleepingCount:1,restartSleepingRecovery:true,canResume:false}),
    [makeTask({id:'t-sleep-1',state:'sleeping'}),makeTask({id:'t-rf',state:'resume_failed'})]
  );
  expect(blocked.visible).toBe(true);
  expect(blocked.canResume).toBe(false);
});
