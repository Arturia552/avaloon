import {expect,test} from 'nsh/test';
import {
  activeWorkspaceBreakdown,
  boardPostKindLabel,
  breakerReasonLabel,
  buildRetroMarkdown,
  effectiveSleepMs,
  estimateBucketCost,
  hasBoardActivity,
  hasRolloverActivity,
  watchdogIncidentLabel,
  workspaceLabel,
  type RetroData,
  type RetroTokenBucket
} from './RetrospectiveDialog';
import {roleLabel,tokenCard,tokenMarkdown,type RetroTokens} from './TokenAnalysis';

function makeTokenBucket(overrides:Partial<RetroTokenBucket>={}):RetroTokenBucket{
  const input=overrides.input===undefined?100_000:overrides.input;
  const cached=overrides.cached===undefined?40_000:overrides.cached;
  const output=overrides.output===undefined?10_000:overrides.output;
  return {
    records:1,
    recorded:true,
    input,
    cached,
    output,
    total:input!=null && output!=null?input+output:null,
    uncached:input!=null && cached!=null?input-cached:null,
    cacheHitRate:input!=null && cached!=null && input>0?Math.round(cached*1000/input)/1000:null,
    byModel:[
      {
        provider:'codex',
        model:'gpt-5',
        records:1,
        recorded:true,
        input,
        cached,
        output
      }
    ],
    ...overrides
  };
}

function makeBaseRetro(overrides:Partial<RetroData>={}):RetroData{
  return {
    kind:'repo',
    id:'req-arch-1',
    root:'/repo',
    title:'架构指标与休眠扣除复盘',
    state:'merged',
    error:null,
    metrics:{
      wallMs:60_000,
      activeWallMs:35_000,
      leadWallMs:5_000,
      buildWallMs:8_000,
      waitOnlyWallMs:2_000,
      sleepOnlyWallMs:23_000,
      sleepMs:30_000,
      sleepWallMs:25_000,
      unobservedMs:0,
      leadMs:5_000,
      workerSumMs:40_000,
      workerWallMs:22_000,
      waitMs:2_000,
      buildMs:8_000,
      speedup:1.82,
      taskCount:3,
      succeededTasks:2,
      failedTasks:1,
      retryCount:1,
      commandCount:9,
      failedCommandCount:2,
      declinedCommandCount:0,
      conflictCount:0,
      tokens:null
    },
    sleepMs:30_000,
    workspaceBreakdown:[
      {
        workspace:'readonly',
        taskCount:1,
        succeededTasks:1,
        failedTasks:0,
        successRate:1,
        activeMs:10_000,
        activeWallMs:10_000,
        sleepMs:0,
        tokens:makeTokenBucket({input:20_000,cached:10_000,output:2_000,total:22_000,uncached:10_000,cacheHitRate:0.5})
      },
      {
        workspace:'direct',
        taskCount:1,
        succeededTasks:0,
        failedTasks:1,
        successRate:0,
        activeMs:12_000,
        activeWallMs:12_000,
        sleepMs:10_000,
        tokens:makeTokenBucket({input:50_000,cached:10_000,output:5_000,total:55_000,uncached:40_000,cacheHitRate:0.2})
      },
      {
        workspace:'worktree',
        taskCount:1,
        succeededTasks:1,
        failedTasks:0,
        successRate:1,
        activeMs:18_000,
        activeWallMs:18_000,
        sleepMs:20_000,
        tokens:makeTokenBucket()
      }
    ],
    boardMetrics:{
      postCount:6,
      postsByKind:{contract:1,handoff:2,question:2,blocker:1},
      postsByAuthorKind:{coordinator:1,worker:4,system:1},
      wakeCount:3,
      reworkWakeCount:1,
      sleepCount:2,
      totalSleepMs:30_000,
      sleepWallMs:25_000,
      circuitBreakerCount:1,
      circuitBreakersByReason:{wakeLimit:1}
    },
    watchdogMetrics:{
      totalEvents:4,
      byIncident:{
        sleep_timeout:1,
        repeated_command_failure_loop:1,
        active_worker_stall:1,
        excessive_context_rollover:1
      },
      byLevel:{L1:2,L2:1,L3:1},
      activeStallEvents:3,
      l3PauseCount:1
    },
    rolloverMetrics:{
      totalCount:3,
      proactiveCount:2,
      workerProactiveCount:1,
      coordinatorCapsuleCount:1,
      compactRecoveryCount:1,
      hotExtractCount:2,
      deterministicCount:1,
      forkCount:2,
      tokens:makeTokenBucket({input:200_000,cached:80_000,output:20_000,total:220_000,uncached:120_000}),
      proactiveTokens:makeTokenBucket({input:140_000,cached:60_000,output:14_000,total:154_000,uncached:80_000}),
      compactRecoveryTokens:makeTokenBucket({input:60_000,cached:20_000,output:6_000,total:66_000,uncached:40_000})
    },
    spans:[
      {
        id:'t-wt',
        role:'worker',
        label:'1. 隔离开发',
        state:'done',
        startMs:5_000,
        waitMs:2_000,
        execStartMs:7_000,
        endMs:45_000,
        durationMs:18_000,
        sleepMs:20_000,
        workspace:'worktree',
        commandCount:4,
        failedCommands:0,
        critical:true
      }
    ],
    slowCommands:[],
    failedCommands:[],
    ...overrides
  };
}

test('buildRetroMarkdown renders sleep deduction, workspace breakdown, board, watchdog, and rollover sections',()=>{
  const prices={[JSON.stringify(['codex','gpt-5'])]:{input:2,cached:0.5,output:8}};
  const md=buildRetroMarkdown(makeBaseRetro(),prices);

  expect(md).toContain('已扣除休眠');
  expect(md).toContain('休眠等待累计：');
  expect(md).toContain('纯休眠耗时');
  expect(md).toContain('## 工作区模式分布');
  expect(md).toContain('只读 (readonly)');
  expect(md).toContain('主工作区 (direct)');
  expect(md).toContain('隔离工作区 (worktree)');
  expect(md).toContain('估算费用 $');
  expect(md).toContain('## 公告板与休眠统计');
  expect(md).toContain('发帖：6 条');
  expect(md).toContain('唤醒：3 次（返工唤醒 1 次）');
  expect(md).toContain('唤醒次数上限 1');
  expect(md).toContain('## Watchdog 守护事件');
  expect(md).toContain('活跃空转 3 次');
  expect(md).toContain('L3 暂停 1 次');
  expect(md).toContain('命令重复失败空转 1');
  expect(md).toContain('活跃任务空转 1');
  expect(md).toContain('高频上下文重开 1');
  expect(md).toContain('## 上下文重开与派生');
  expect(md).toContain('75% 主动重开：2 次 | 超限恢复：1 次 | 线程派生：2 次');
  expect(md).toContain('已扣休眠');
  expect(md).toContain('[隔离]');
});

test('buildRetroMarkdown stays backward compatible when new architecture fields are absent',()=>{
  const legacy:RetroData={
    kind:'repo',
    id:'req-legacy',
    title:'旧版复盘快照',
    state:'merged',
    metrics:{
      wallMs:12_000,
      activeWallMs:12_000,
      waitOnlyWallMs:0,
      unobservedMs:0,
      leadMs:2_000,
      workerSumMs:10_000,
      workerWallMs:10_000,
      waitMs:0,
      buildMs:0,
      speedup:1,
      taskCount:1,
      succeededTasks:1,
      failedTasks:0,
      retryCount:0,
      commandCount:2,
      failedCommandCount:0,
      conflictCount:0,
      tokens:null
    },
    spans:[
      {
        id:'t1',
        role:'worker',
        label:'1. 常规任务',
        state:'done',
        startMs:2_000,
        waitMs:0,
        execStartMs:2_000,
        endMs:12_000,
        durationMs:10_000,
        commandCount:2,
        failedCommands:0,
        critical:true
      }
    ],
    slowCommands:[],
    failedCommands:[]
  };
  const md=buildRetroMarkdown(legacy);
  expect(md).not.toContain('已扣除休眠');
  expect(md).not.toContain('## 工作区模式分布');
  expect(md).not.toContain('## 公告板与休眠统计');
  expect(md).not.toContain('## Watchdog 守护事件');
  expect(md).not.toContain('## 上下文重开与派生');
});

test('architecture metric helpers handle filtering, fallbacks, cost estimation, and labels',()=>{
  const emptyWs:RetroData=makeBaseRetro({
    sleepMs:undefined,
    metrics:{...makeBaseRetro().metrics,sleepMs:undefined},
    workspaceBreakdown:[
      {workspace:'readonly',taskCount:0,succeededTasks:0,failedTasks:0,successRate:null,activeMs:0,activeWallMs:0,sleepMs:0,tokens:null},
      {workspace:'direct',taskCount:1,succeededTasks:1,failedTasks:0,successRate:1,activeMs:5000,activeWallMs:5000,sleepMs:0,tokens:null},
      {workspace:'worktree',taskCount:0,succeededTasks:0,failedTasks:0,successRate:null,activeMs:0,activeWallMs:0,sleepMs:0,tokens:null}
    ]
  });
  expect(effectiveSleepMs(emptyWs)).toBe(30_000);
  expect(activeWorkspaceBreakdown(emptyWs).map(w=>w.workspace)).toEqual(['direct']);
  expect(hasBoardActivity(null)).toBe(false);
  expect(hasBoardActivity({postCount:0,postsByKind:{},wakeCount:0,reworkWakeCount:0,sleepCount:0,totalSleepMs:0,circuitBreakerCount:0})).toBe(false);
  expect(hasRolloverActivity({totalCount:0,proactiveCount:0,compactRecoveryCount:0,forkCount:1})).toBe(true);

  const bucket=makeTokenBucket();
  expect(estimateBucketCost(bucket,null)).toBe(null);
  expect(estimateBucketCost(bucket,{})).toBe(null);
  expect(estimateBucketCost(bucket,{[JSON.stringify(['codex','gpt-5'])]:{input:2,cached:0.5,output:8}})).toBe('$0.22');

  expect(workspaceLabel('readonly',true)).toBe('只读');
  expect(workspaceLabel('direct',true)).toBe('直改');
  expect(workspaceLabel('worktree',true)).toBe('隔离');
  expect(boardPostKindLabel('handoff')).toBe('交接');
  expect(breakerReasonLabel('pingPongLimit')).toBe('A-B 乒乓熔断');
  expect(watchdogIncidentLabel('repeated_command_failure_loop')).toBe('命令重复失败空转');
  expect(watchdogIncidentLabel('active_worker_stall')).toBe('活跃任务空转');
  expect(watchdogIncidentLabel('excessive_context_rollover')).toBe('高频上下文重开');
});

test('review and predict token roles and paired cache hit rate fallback render when cache is partially missing',()=>{
  expect(roleLabel('lead')).toBe('协调员');
  expect(roleLabel('worker')).toBe('子任务');
  expect(roleLabel('build')).toBe('候选整合');
  expect(roleLabel('review')).toBe('候选审查');
  expect(roleLabel('predict')).toBe('输入预测');

  const tokens:RetroTokens={
    recorded:true,
    input:7000,
    cached:3500,
    output:540,
    cacheHitRate:0.7,
    breakdown:{
      summary:{
        recorded:true,
        records:3,
        total:7540,
        input:7000,
        cached:null,
        uncached:null,
        output:540,
        cacheHitRate:null,
        pairedCacheHitRate:0.7,
        knownCached:3500,
        cachedRecords:2
      },
      byRole:[
        {
          role:'lead',
          recorded:true,
          records:1,
          total:2200,
          input:2000,
          cached:null,
          uncached:null,
          output:200,
          cacheHitRate:null,
          pairedCacheHitRate:null,
          knownCached:null,
          cachedRecords:0
        },
        {
          role:'review',
          recorded:true,
          records:1,
          total:4300,
          input:4000,
          cached:3000,
          uncached:1000,
          output:300,
          cacheHitRate:0.75,
          pairedCacheHitRate:0.75,
          knownCached:3000,
          cachedRecords:1
        },
        {
          role:'predict',
          recorded:true,
          records:1,
          total:1040,
          input:1000,
          cached:500,
          uncached:500,
          output:40,
          cacheHitRate:0.5,
          pairedCacheHitRate:0.5,
          knownCached:500,
          cachedRecords:1
        }
      ],
      byTask:[],
      byAttempt:[
        {
          role:'review',
          taskId:null,
          attempt:'review:v1',
          recorded:true,
          records:1,
          total:4300,
          input:4000,
          cached:3000,
          uncached:1000,
          output:300,
          cacheHitRate:0.75,
          pairedCacheHitRate:0.75,
          knownCached:3000,
          cachedRecords:1,
          contextUsage:{used:24000,size:128000,source:'estimated'}
        },
        {
          role:'predict',
          taskId:null,
          attempt:'predict:req-1',
          recorded:true,
          records:1,
          total:1040,
          input:1000,
          cached:500,
          uncached:500,
          output:40,
          cacheHitRate:0.5,
          pairedCacheHitRate:0.5,
          knownCached:500,
          cachedRecords:1,
          contextUsage:null
        }
      ],
      byModel:[],
      timeline:[]
    }
  };

  const card=tokenCard(tokens);
  expect(card.value).toBe('7.5k');
  expect(card.sub).toBe('缓存命中 未知（配对 70%） / 输出 540');

  const tokenMd=tokenMarkdown(tokens);
  expect(tokenMd).toContain('缓存读取 未知 / 非缓存输入 未知 / 输出 540 / 命中率 未知（配对命中率 70%，已知缓存读取 3500，2/3 条）');
  expect(tokenMd).toContain('已上报缓存子集：配对命中率 70%，已知缓存读取 3500，2/3 条。');
  expect(tokenMd).toContain('- 候选审查 57% / 总量 4300 / 输入 4000 / 缓存读取 3000 / 非缓存输入 1000 / 输出 300 / 命中率 75%');
  expect(tokenMd).toContain('- 输入预测 13.8% / 总量 1040 / 输入 1000 / 缓存读取 500 / 非缓存输入 500 / 输出 40 / 命中率 50%');
  expect(tokenMd).toContain('候选审查 / 轮次 review:v1');
  expect(tokenMd).toContain('输入预测 / 轮次 predict:req-1');

  const retro=makeBaseRetro({
    metrics:{...makeBaseRetro().metrics,tokens},
    workspaceBreakdown:[
      {
        workspace:'worktree',
        taskCount:2,
        succeededTasks:2,
        failedTasks:0,
        successRate:1,
        activeMs:15_000,
        activeWallMs:15_000,
        sleepMs:0,
        tokens:makeTokenBucket({
          records:2,
          input:60_000,
          cached:null,
          uncached:null,
          output:6_000,
          total:66_000,
          cacheHitRate:null,
          pairedCacheHitRate:0.6,
          knownCached:24_000,
          cachedRecords:1
        })
      }
    ]
  });
  const fullMd=buildRetroMarkdown(retro);
  expect(fullMd).toContain('候选审查');
  expect(fullMd).toContain('输入预测');
  expect(fullMd).toContain('Token 66.0k（配对命中 60%）');
});
