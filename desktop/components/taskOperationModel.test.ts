import {expect,test} from 'nsh/test';
import type {TaskCommand} from '../store/repoTypes';
import {
  DEFAULT_OPERATION_WINDOW,
  foldTaskOperations,
  operationStateMeta,
  sliceOperationEntries,
  summarizeTaskOperations
} from './taskOperationModel';

function makeCommand(overrides:Partial<TaskCommand> & {key:string;raw:string}):TaskCommand{
  return {
    key:overrides.key,
    label:overrides.label??overrides.raw,
    raw:overrides.raw,
    running:overrides.running??false,
    failed:overrides.failed??false,
    duration:overrides.duration,
    error:overrides.error,
    outcome:overrides.outcome,
    rawStatus:overrides.rawStatus,
    rawExitCode:overrides.rawExitCode,
    output:overrides.output,
    autoReview:overrides.autoReview
  };
}

test('consecutive routine operations fold by category while all commands fold into command groups',()=>{
  const commands:TaskCommand[]=[
    makeCommand({key:'1',raw:'File /C:/Users/57249/.gemini/config/skills/frontend-design/SKILL.md',duration:8}),
    makeCommand({key:'2',raw:'Run mcp_workbench_board_board_read',duration:8}),
    makeCommand({key:'3',raw:'Run mcp_workbench_board_memory_read',duration:5}),
    makeCommand({key:'4',raw:'File /D:/rust/.worktrees/agent/w1/desktop/components/RepoInspectorTasks.tsx',duration:11}),
    makeCommand({key:'5',raw:'File /D:/rust/.worktrees/agent/w1/desktop/components/inspectorShared.tsx',duration:45}),
    makeCommand({key:'6',raw:'File /D:/rust/.worktrees/agent/w1/DESIGN.md',duration:22}),
    makeCommand({key:'7',raw:'git status --short; ls -la',failed:true,outcome:'failed',rawExitCode:1,duration:1500,output:'fatal',error:'命令异常退出'}),
    makeCommand({key:'8',raw:'File /D:/rust/.worktrees/agent/w1/shared/ui/tokens.ts',duration:34}),
    makeCommand({key:'9',raw:'File /D:/rust/.worktrees/agent/w1/shared/ui/Button.tsx',duration:25}),
    makeCommand({key:'10',raw:'git diff --stat',running:true}),
    makeCommand({key:'11',raw:'git push origin main',outcome:'declined',autoReview:{escalated:true,reason:'禁止直接推送'}}),
    makeCommand({key:'12',raw:'rg missing_symbol desktop/',outcome:'no_match',duration:19}),
    makeCommand({key:'13',raw:'git log -1',duration:12}),
    makeCommand({key:'14',raw:'git branch --show-current',duration:9})
  ];

  const summary=summarizeTaskOperations(commands);
  expect(summary.totalCount).toBe(14);
  expect(summary.counts).toEqual({file:6,tool:2,command:6});
  expect(summary.breakdownText).toBe('文件 6 · 工具 2 · 命令 6');
  expect(summary.issueCount).toBe(2);
  expect(summary.runningCount).toBe(1);
  expect(summary.attentionCount).toBe(3);
  expect(summary.routineCount).toBe(11);
  expect(summary.hasFilterToggle).toBe(true);
  expect(summary.defaultFilter).toBe('attention');
  expect(summary.attentionFilterLabel).toBe('需关注');
  expect(summary.attentionEntries.map(e=>
    e.kind==='group'
      ? `group:${e.items[0].key}:${e.label}:${e.count}:${e.state}`
      : `item:${e.item.key}`
  )).toEqual([
    'group:7:命令执行:1:failed',
    'group:10:命令执行:1:running',
    'group:11:命令执行:1:declined'
  ]);

  expect(summary.allEntries.map(entry=>
    entry.kind==='group'
      ? `${entry.label}[${entry.state}]${entry.totalDuration!=null?` (${entry.totalDuration}ms)`:''}`
      : `${entry.item.key}:${entry.item.state}`
  )).toEqual([
    '1:success',
    '工具调用 x2[success] (13ms)',
    '文件操作 x3[success] (78ms)',
    '命令执行[failed] (1500ms)',
    '文件操作 x2[success] (59ms)',
    '命令执行[running]',
    '命令执行[declined]',
    '命令执行[no_match] (19ms)',
    '命令执行 x2[success] (21ms)'
  ]);

  const fileGroup=summary.allEntries[2];
  expect(fileGroup.kind).toBe('group');
  if(fileGroup.kind==='group'){
    expect(fileGroup.key).toBe('group:file:4');
    expect(fileGroup.items.map(item=>item.title)).toEqual([
      'components/RepoInspectorTasks.tsx',
      'components/inspectorShared.tsx',
      'DESIGN.md'
    ]);
  }

  const failedCmdGroup=summary.allEntries[3];
  expect(failedCmdGroup.kind).toBe('group');
  if(failedCmdGroup.kind==='group'){
    expect(failedCmdGroup.key).toBe('group:command:7');
    expect(failedCmdGroup.count).toBe(1);
    expect(failedCmdGroup.state).toBe('failed');
    expect(failedCmdGroup.isIssue).toBe(true);
    expect(failedCmdGroup.isRunning).toBe(false);
    expect(failedCmdGroup.needsAttention).toBe(true);
    expect(failedCmdGroup.hasError).toBe(true);
    expect(failedCmdGroup.totalDuration).toBe(1500);
    expect(failedCmdGroup.items[0].title).toBe('git status --short; ls -la');
  }
});

test('single and non-success commands always fold into level-1 command groups while single files and tools stay items',()=>{
  const commands:TaskCommand[]=[
    makeCommand({key:'f1',raw:'File /D:/rust/.worktrees/agent/w1/desktop/App.tsx',duration:6}),
    makeCommand({key:'t1',raw:'Run mcp_workbench_board_board_read',duration:4}),
    makeCommand({key:'c1',raw:'git status --short',duration:15}),
    makeCommand({key:'c2',raw:'cargo check',failed:true,outcome:'failed',duration:420,error:'compile error'}),
    makeCommand({key:'c3',raw:'git diff --stat',duration:11}),
    makeCommand({key:'c4',raw:'npm run dev',running:true}),
    makeCommand({key:'c5',raw:'rm -rf /tmp/demo',outcome:'declined',duration:3}),
    makeCommand({key:'c6',raw:'rm -rf dist',outcome:'success',duration:25,autoReview:{escalated:true,reason:'危险删除'}}),
    makeCommand({key:'c7',raw:'eslint src',outcome:'success',duration:30,error:'lint error'}),
    makeCommand({key:'c8',raw:'rg nonexistent src/',outcome:'no_match',duration:14}),
    makeCommand({key:'c9',raw:'sleep 30',outcome:'cancelled',duration:99}),
    makeCommand({key:'c10',raw:'git rev-parse HEAD',duration:7}),
    makeCommand({key:'c11',raw:'git branch --show-current',duration:8}),
    makeCommand({key:'f_err',raw:'File /D:/rust/.worktrees/agent/w1/desktop/missing.ts',failed:true,outcome:'failed',error:'not found'}),
    makeCommand({key:'t_run',raw:'Run grep_search',running:true})
  ];

  const summary=summarizeTaskOperations(commands);

  // Single routine file & tool stay item entries; single routine command folds to count=1 group.
  expect(summary.allEntries[0].kind).toBe('item');
  expect(summary.allEntries[1].kind).toBe('item');

  const singleRoutineCmd=summary.allEntries[2];
  expect(singleRoutineCmd.kind).toBe('group');
  if(singleRoutineCmd.kind==='group'){
    expect(singleRoutineCmd.label).toBe('命令执行');
    expect(singleRoutineCmd.count).toBe(1);
    expect(singleRoutineCmd.state).toBe('success');
    expect(singleRoutineCmd.isIssue).toBe(false);
    expect(singleRoutineCmd.isRunning).toBe(false);
    expect(singleRoutineCmd.needsAttention).toBe(false);
    expect(singleRoutineCmd.totalDuration).toBe(15);
    expect(singleRoutineCmd.items[0].key).toBe('c1');
  }

  // Non-collapsible commands never merge with adjacent routine commands or each other.
  const directFolded=foldTaskOperations(summary.items);
  expect(directFolded.map(entry=>
    entry.kind==='group'
      ? `${entry.category}:${entry.label}:${entry.count}:${entry.state}:${operationStateMeta(entry).label}`
      : `item:${entry.item.category}:${entry.item.key}`
  )).toEqual([
    'item:file:f1',
    'item:tool:t1',
    'command:命令执行:1:success:成功',
    'command:命令执行:1:failed:失败',
    'command:命令执行:1:success:成功',
    'command:命令执行:1:running:运行中',
    'command:命令执行:1:declined:已拒绝',
    'command:命令执行:1:success:审查拦截',
    'command:命令执行:1:success:异常',
    'command:命令执行:1:no_match:无匹配',
    'command:命令执行:1:cancelled:已取消',
    'command:命令执行 x2:2:success:成功',
    'item:file:f_err',
    'item:tool:t_run'
  ]);

  // Every command entry in allEntries and attentionEntries is a group without raw command text in its label.
  for(const entry of [...summary.allEntries,...summary.attentionEntries]){
    if(entry.kind==='item'){
      expect(entry.item.category).not.toBe('command');
    }else if(entry.category==='command'){
      expect(entry.label.startsWith('命令执行')).toBe(true);
    }
  }

  // attentionEntries folds attention commands into 1-item groups while keeping attention files/tools as items.
  expect(summary.attentionEntries.map(entry=>
    entry.kind==='group'
      ? `group:${entry.items[0].key}:${entry.label}:${entry.count}:${operationStateMeta(entry).label}`
      : `item:${entry.item.category}:${entry.item.key}`
  )).toEqual([
    'group:c2:命令执行:1:失败',
    'group:c4:命令执行:1:运行中',
    'group:c5:命令执行:1:已拒绝',
    'group:c6:命令执行:1:审查拦截',
    'group:c7:命令执行:1:异常',
    'item:file:f_err',
    'item:tool:t_run'
  ]);
});

test('sliceOperationEntries counts attention items folded inside hidden command groups',()=>{
  const commands:TaskCommand[]=[];
  // First 12 entries: alternating files and tools so none merge.
  for(let i=0;i<DEFAULT_OPERATION_WINDOW;i++){
    const raw=i%2===0
      ? `File /D:/rust/.worktrees/agent/w1/src/file_${i}.ts`
      : `Run mcp_workbench_board_board_read`;
    commands.push(makeCommand({key:'v'+i,raw}));
  }
  // Hidden entries beyond DEFAULT_OPERATION_WINDOW:
  // 1) failed command group (needsAttention)
  // 2) no_match command group (not attention)
  // 3) running command group (needsAttention)
  // 4) routine command group (not attention)
  // 5) failed file item (needsAttention)
  commands.push(
    makeCommand({key:'h1',raw:'cargo test',failed:true,outcome:'failed',duration:500}),
    makeCommand({key:'h2',raw:'rg missing src/',outcome:'no_match',duration:12}),
    makeCommand({key:'h3',raw:'npm run build',running:true}),
    makeCommand({key:'h4',raw:'git status',duration:10}),
    makeCommand({key:'h5',raw:'File /D:/rust/.worktrees/agent/w1/src/broken.ts',failed:true,outcome:'failed'})
  );

  const summary=summarizeTaskOperations(commands);
  expect(summary.allEntries.length).toBe(DEFAULT_OPERATION_WINDOW+5);

  const compactWindow=sliceOperationEntries(summary.allEntries,false);
  expect(compactWindow.truncated).toBe(true);
  expect(compactWindow.entries.length).toBe(DEFAULT_OPERATION_WINDOW);
  expect(compactWindow.hiddenCount).toBe(5);
  expect(compactWindow.hiddenAttentionCount).toBe(3);

  const expandedWindow=sliceOperationEntries(summary.allEntries,true);
  expect(expandedWindow.truncated).toBe(false);
  expect(expandedWindow.hiddenCount).toBe(0);
  expect(expandedWindow.hiddenAttentionCount).toBe(0);
});
