import {expect,test} from 'nsh/test';
import type {TaskCommand} from '../store/repoTypes';
import {normalizeRepoPath,splitPathParts} from './inspectorShared';
import {
  DEFAULT_OPERATION_WINDOW,
  commandStates,
  formatCompactFilePath,
  normalizeTaskOperation,
  operationStateMeta,
  simplifyToolName,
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

test('normalizeRepoPath and splitPathParts clean leading-slash Windows and worktree paths without regressions',()=>{
  expect(normalizeRepoPath('/D:/rust/.worktrees/agent/worker-1/desktop/components/RepoInspectorTasks.tsx'))
    .toBe('desktop/components/RepoInspectorTasks.tsx');
  expect(normalizeRepoPath('D:\\rust\\.worktrees\\agent\\worker-1\\src\\lib.rs'))
    .toBe('src/lib.rs');
  expect(normalizeRepoPath('.worktrees/agent/worker-1/desktop/App.tsx'))
    .toBe('desktop/App.tsx');
  expect(normalizeRepoPath('/C:/Users/57249/.gemini/config/skills/rust-best-practices/SKILL.md'))
    .toBe('C:/Users/57249/.gemini/config/skills/rust-best-practices/SKILL.md');
  expect(normalizeRepoPath('C:\\Users\\57249\\project\\src\\index.ts'))
    .toBe('C:/Users/57249/project/src/index.ts');
  // Preserve POSIX absolute paths and repo-relative paths.
  expect(normalizeRepoPath('/Users/alice/repo/src/main.rs')).toBe('/Users/alice/repo/src/main.rs');
  expect(normalizeRepoPath('desktop/components/RepoInspectorTasks.tsx')).toBe('desktop/components/RepoInspectorTasks.tsx');

  expect(splitPathParts('/C:/Users/57249/.gemini/config/skills/rust-best-practices/SKILL.md'))
    .toEqual({name:'SKILL.md',dir:'skills/rust-best-practices/'});
  expect(splitPathParts('/D:/rust/.worktrees/agent/worker-1/desktop/components/RepoInspectorTasks.tsx'))
    .toEqual({name:'RepoInspectorTasks.tsx',dir:'desktop/components/'});
  expect(splitPathParts('DESIGN.md')).toEqual({name:'DESIGN.md',dir:''});
});

test('file operations strip leading slashes and worktree prefixes while preserving raw details',()=>{
  const wtFile=normalizeTaskOperation(makeCommand({
    key:'f1',
    raw:'File /D:/rust/.worktrees/agent/worker-4d44e25c/desktop/components/RepoInspectorTasks.tsx',
    duration:11
  }));
  expect(wtFile.category).toBe('file');
  expect(wtFile.title).toBe('components/RepoInspectorTasks.tsx');
  expect(wtFile.detailText).toBe('desktop/components/RepoInspectorTasks.tsx');
  expect(wtFile.raw).toBe('File /D:/rust/.worktrees/agent/worker-4d44e25c/desktop/components/RepoInspectorTasks.tsx');
  expect(wtFile.hasExpandableDetail).toBe(true);

  const rootFile=normalizeTaskOperation(makeCommand({
    key:'f2',
    raw:'File /D:/rust/.worktrees/agent/worker-4d44e25c/DESIGN.md',
    duration:8
  }));
  expect(rootFile.category).toBe('file');
  expect(rootFile.title).toBe('DESIGN.md');

  const winAbs=normalizeTaskOperation(makeCommand({
    key:'f3',
    raw:'File /C:/Users/57249/.gemini/config/skills/rust-best-practices/SKILL.md',
    duration:8
  }));
  expect(winAbs.category).toBe('file');
  expect(winAbs.title).toBe('rust-best-practices/SKILL.md');
  expect(winAbs.detailText).toBe('C:/Users/57249/.gemini/config/skills/rust-best-practices/SKILL.md');

  // Very long parent directory falls back to basename so the file name stays visible.
  const longParent=formatCompactFilePath('/D:/rust/.worktrees/agent/w1/very-long-directory-segment-that-exceeds-compact-width/RepoInspectorTasks.tsx');
  expect(longParent.display).toBe('RepoInspectorTasks.tsx');

  // Preserve line-range suffixes cleanly.
  expect(formatCompactFilePath('/D:/rust/.worktrees/agent/w1/desktop/components/RepoInspectorTasks.tsx:10-42').display)
    .toBe('components/RepoInspectorTasks.tsx:10-42');
  expect(formatCompactFilePath('/D:/rust/.worktrees/agent/w1/src/lib.rs (1-80)').display)
    .toBe('src/lib.rs (1-80)');
});

test('MCP and tool names simplify cleanly while shell commands stay stripped',()=>{
  expect(simplifyToolName('mcp_workbench_board_board_read')).toBe('board_read');
  expect(simplifyToolName('mcp_workbench_board_memory_read')).toBe('memory_read');
  expect(simplifyToolName('mcp__workbench_board__board_post')).toBe('board_post');
  expect(simplifyToolName('mcp__github__list_pull_requests')).toBe('github:list_pull_requests');
  expect(simplifyToolName('mcp_figma_get_node')).toBe('figma:get_node');
  expect(simplifyToolName('mcp_board_board_read')).toBe('board_read');
  expect(simplifyToolName('default_api:read_file')).toBe('read_file');
  expect(simplifyToolName('workbench_board.context_search')).toBe('context_search');

  const mcpRun=normalizeTaskOperation(makeCommand({
    key:'t1',
    raw:'Run mcp_workbench_board_board_read',
    duration:8
  }));
  expect(mcpRun.category).toBe('tool');
  expect(mcpRun.title).toBe('board_read');
  expect(mcpRun.raw).toBe('Run mcp_workbench_board_board_read');

  const plainRun=normalizeTaskOperation(makeCommand({
    key:'t2',
    raw:'Run grep_search',
    duration:15
  }));
  expect(plainRun.category).toBe('tool');
  expect(plainRun.title).toBe('grep_search');

  const runWithPath=normalizeTaskOperation(makeCommand({
    key:'t3',
    raw:'Run read_file /D:/rust/.worktrees/agent/worker-1/desktop/components/inspectorShared.tsx'
  }));
  expect(runWithPath.category).toBe('tool');
  expect(runWithPath.title).toBe('read_file components/inspectorShared.tsx');

  const codexTool=normalizeTaskOperation(makeCommand({
    key:'t4',
    raw:'workbench_board.memory_read'
  }));
  expect(codexTool.category).toBe('tool');
  expect(codexTool.title).toBe('memory_read');

  const shellCmd=normalizeTaskOperation(makeCommand({
    key:'c1',
    raw:'pwsh -NoProfile -Command "git status --short; ls -la"',
    label:'git status --short; ls -la'
  }));
  expect(shellCmd.category).toBe('command');
  expect(shellCmd.title).toBe('git status --short; ls -la');
  expect(shellCmd.raw).toBe('pwsh -NoProfile -Command "git status --short; ls -la"');

  // Underscore CLI commands with flags remain shell commands.
  const cliScript=normalizeTaskOperation(makeCommand({
    key:'c2',
    raw:'sync_assets --check'
  }));
  expect(cliScript.category).toBe('command');
  expect(cliScript.title).toBe('sync_assets --check');
});

test('commandStates maps running to primary and escalated autoReview stays attention-worthy',()=>{
  expect(commandStates.running.tone).toBe('primary');
  expect(commandStates.failed.tone).toBe('danger');
  expect(commandStates.declined.tone).toBe('warning');

  const escalatedSuccess=normalizeTaskOperation(makeCommand({
    key:'rev1',
    raw:'rm -rf dist',
    outcome:'success',
    autoReview:{escalated:true,trigger:'destructive',reason:'需要人工审查'}
  }));
  expect(escalatedSuccess.isIssue).toBe(true);
  expect(escalatedSuccess.needsAttention).toBe(true);
  expect(escalatedSuccess.collapsible).toBe(false);
  expect(operationStateMeta(escalatedSuccess).tone).toBe('danger');
});

test('consecutive routine operations fold by category while attention items are never collapsed',()=>{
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
  expect(summary.attentionEntries.map(e=>e.item.key)).toEqual(['7','10','11']);

  expect(summary.allEntries.map(entry=>
    entry.kind==='group'
      ? `${entry.label} (${entry.totalDuration}ms)`
      : `${entry.item.key}:${entry.item.state}`
  )).toEqual([
    '1:success',
    '工具调用 x2 (13ms)',
    '文件操作 x3 (78ms)',
    '7:failed',
    '文件操作 x2 (59ms)',
    '10:running',
    '11:declined',
    '12:no_match',
    '命令执行 x2 (21ms)'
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
});

test('attention-first defaults adapt to issue-only, running-only, all-routine, and all-attention tasks',()=>{
  const issueAndRoutine=summarizeTaskOperations([
    makeCommand({key:'a',raw:'File /D:/rust/.worktrees/agent/w1/a.ts'}),
    makeCommand({key:'b',raw:'cargo check',failed:true,outcome:'failed'})
  ]);
  expect(issueAndRoutine.hasFilterToggle).toBe(true);
  expect(issueAndRoutine.defaultFilter).toBe('attention');
  expect(issueAndRoutine.attentionFilterLabel).toBe('仅异常');

  const runningAndRoutine=summarizeTaskOperations([
    makeCommand({key:'a',raw:'File /D:/rust/.worktrees/agent/w1/a.ts'}),
    makeCommand({key:'b',raw:'cargo check',running:true})
  ]);
  expect(runningAndRoutine.hasFilterToggle).toBe(true);
  expect(runningAndRoutine.defaultFilter).toBe('attention');
  expect(runningAndRoutine.attentionFilterLabel).toBe('运行中');

  const allRoutine=summarizeTaskOperations([
    makeCommand({key:'a',raw:'File /D:/rust/.worktrees/agent/w1/a.ts'}),
    makeCommand({key:'b',raw:'File /D:/rust/.worktrees/agent/w1/b.ts'})
  ]);
  expect(allRoutine.hasFilterToggle).toBe(false);
  expect(allRoutine.defaultFilter).toBe('all');

  const allAttention=summarizeTaskOperations([
    makeCommand({key:'a',raw:'git status',failed:true,outcome:'failed'})
  ]);
  expect(allAttention.hasFilterToggle).toBe(false);
  expect(allAttention.defaultFilter).toBe('all');
});

test('sliceOperationEntries caps long all-view lists and supports expanding remaining entries',()=>{
  // Alternate categories so none collapse into groups, producing 16 distinct entries.
  const commands:TaskCommand[]=[];
  for(let i=0;i<16;i++){
    const raw=i%2===0
      ? `File /D:/rust/.worktrees/agent/w1/src/file_${i}.ts`
      : `Run mcp_workbench_board_board_read`;
    commands.push(makeCommand({
      key:'k'+i,
      raw,
      failed:i===14,
      outcome:i===14?'failed':'success'
    }));
  }
  const summary=summarizeTaskOperations(commands);
  expect(summary.allEntries.length).toBe(16);

  const compactWindow=sliceOperationEntries(summary.allEntries,false);
  expect(compactWindow.truncated).toBe(true);
  expect(compactWindow.entries.length).toBe(DEFAULT_OPERATION_WINDOW);
  expect(compactWindow.hiddenCount).toBe(4);
  expect(compactWindow.hiddenAttentionCount).toBe(1);

  const expandedWindow=sliceOperationEntries(summary.allEntries,true);
  expect(expandedWindow.truncated).toBe(false);
  expect(expandedWindow.entries.length).toBe(16);
  expect(expandedWindow.hiddenCount).toBe(0);
  expect(expandedWindow.hiddenAttentionCount).toBe(0);

  const shortWindow=sliceOperationEntries(summary.allEntries.slice(0,8),false);
  expect(shortWindow.truncated).toBe(false);
  expect(shortWindow.entries.length).toBe(8);
});
