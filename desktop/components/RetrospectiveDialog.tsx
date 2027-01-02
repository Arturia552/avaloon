import {batch,cleanup,Clipboard,computed,effect,linkedSignal,platform,reduceMotion,resource,signal,Storage,Text,untracked,View,type Signal,type ViewStyle} from 'nsh';
import {Table,TableBody,TableCell,TableHead,TableHeader,TableRow} from 'nsh/base';
import {Bar,Grid,Plot,PlotAxis,type ColorScale,type PlotMotion} from 'nsh/base/plot';
import {formatAccessError,type RequestFn} from '../../shared/request';
import {taskWorkspaceLabel,type TaskWorkspace} from '../../shared/tasks';
import {
  MAX_MEMORY_BODY_CHARS,MAX_MEMORY_TITLE_CHARS,REPO_MEMORY_KINDS,REPO_MEMORY_ROUTES,
  buildRetroRuleDraft,formatMemoryTagsInput,normalizeRepoMemory,parseMemoryTagsInput,
  repoMemoryKindLabel,type RepoMemory,type RepoMemoryKind,type RepoMemoryTab
} from '../store/repoMemoryStore';
import {TokenAnalysis,compactCompatDetail,coverageDetail,fmtTokens,hasPairedFallback,roleLabel,tokenCard,tokenMarkdown,type RetroTokens,type TokenCounts,type TokenRole} from './TokenAnalysis';
import {TaskWorkspaceBadge} from './inspectorShared';
import {estimateTokenCost,formatTokenCost,type TokenCostModel,type TokenPrices} from './TokenCost';
import {
  Action,AppDialog,AppInput,AppProgress,AppScroll,AppSelect,AppSheet,AppSwitch,AppTab,AppTabs,IconButton,SkeletonBlock,StatusDot,Toolbar,
  captionClass,chatType,codeFont,color,createDelayedReveal,createRetainedValue,dialogStyles,elevatedShadow,focusRingClass,formatDuration,hapticImpact,hapticSelection,layoutSpace,mobileMinimalCardSurface,motion,pushToast,space,spring,tabular,textScale,typeClass,withAlpha,type SemanticTone
} from '../../shared/ui';

export type RetroTarget={kind:'repo';id:string;root:string};
export type RetroWorkspaceKind=TaskWorkspace;

export type RetroTokenBucket=TokenCounts & {
  byModel?:TokenCostModel[];
};

export type RetroWorkspaceBreakdown={
  workspace:RetroWorkspaceKind;
  taskCount:number;
  succeededTasks:number;
  failedTasks:number;
  successRate:number|null;
  activeMs:number;
  activeWallMs:number;
  sleepMs:number;
  tokens?:RetroTokenBucket|null;
};

export type RetroBoardMetrics={
  postCount:number;
  postsByKind:Record<string,number>;
  postsByAuthorKind?:Record<string,number>;
  wakeCount:number;
  reworkWakeCount:number;
  sleepCount:number;
  totalSleepMs:number;
  sleepWallMs?:number;
  circuitBreakerCount:number;
  circuitBreakersByReason?:Record<string,number>;
};

export type RetroWatchdogMetrics={
  totalEvents:number;
  byIncident:Record<string,number>;
  byLevel?:Record<string,number>;
  activeStallEvents?:number;
  l3PauseCount?:number;
};

export type RetroRolloverMetrics={
  totalCount:number;
  proactiveCount:number;
  workerProactiveCount?:number;
  coordinatorCapsuleCount?:number;
  compactRecoveryCount:number;
  hotExtractCount?:number;
  deterministicCount?:number;
  forkCount?:number;
  tokens?:RetroTokenBucket|null;
  proactiveTokens?:RetroTokenBucket|null;
  compactRecoveryTokens?:RetroTokenBucket|null;
  forkTokens?:RetroTokenBucket|null;
};

export type RetroSpan={
  id:string;
  role:TokenRole;
  label:string;
  state:string;
  startMs:number;
  waitMs:number;
  execStartMs:number;
  endMs:number;
  durationMs:number;
  sleepMs?:number;
  workspace?:RetroWorkspaceKind;
  commandCount:number;
  failedCommands:number;
  declinedCommands?:number;
  critical:boolean;
  reason?:string;
  phases?:{text:string;durationMs:number;passed?:boolean|null}[];
  decisions?:string[];
  failure?:{phase?:string|null;firstFailedCase?:string|null;lastObservedState?:string|null};
};

export type RetroCommandStat={
  owner:string;
  command:string;
  durationMs:number;
  outcome?:'success'|'no_match'|'cancelled'|'declined'|'failed'|null;
  exit?:number|null;
  rawExitCode?:number|null;
  error?:string|null;
};

export type RetroData={
  kind:'repo';
  id:string;
  root?:string;
  title:string;
  state:string;
  error?:string|null;
  metrics:{
    wallMs:number;
    activeWallMs?:number;
    leadWallMs?:number;
    buildWallMs?:number;
    waitOnlyWallMs?:number;
    sleepOnlyWallMs?:number;
    sleepMs?:number;
    sleepWallMs?:number;
    unobservedMs?:number;
    leadMs:number;
    workerSumMs:number;
    workerWallMs:number;
    waitMs:number;
    buildMs:number;
    speedup:number;
    taskCount:number;
    succeededTasks:number;
    failedTasks:number;
    retryCount:number;
    commandCount:number;
    failedCommandCount:number;
    declinedCommandCount?:number;
    conflictCount:number;
    tokens?:RetroTokens|null;
  };
  sleepMs?:number;
  workspaceBreakdown?:RetroWorkspaceBreakdown[];
  boardMetrics?:RetroBoardMetrics|null;
  watchdogMetrics?:RetroWatchdogMetrics|null;
  rolloverMetrics?:RetroRolloverMetrics|null;
  spans:RetroSpan[];
  slowCommands:RetroCommandStat[];
  failedCommands:RetroCommandStat[];
};

const TOKEN_PRICE_STORAGE_KEY='token-prices-usd/v1';

async function loadSavedTokenPrices():Promise<TokenPrices|null>{
  try{
    const raw=await Storage.getItem(TOKEN_PRICE_STORAGE_KEY);
    if(raw==null)return null;
    const parsed=JSON.parse(raw);
    return parsed && typeof parsed==='object' && !Array.isArray(parsed)
      ? parsed as TokenPrices
      : null;
  }catch{
    return null;
  }
}

export function workspaceLabel(workspace:RetroWorkspaceKind,short=false):string{
  if(!short)return `${taskWorkspaceLabel(workspace)} (${workspace})`;
  switch(workspace){
    case 'readonly':return '只读';
    case 'direct':return '直改';
    case 'worktree':return '隔离';
    case 'canvas':return '画布';
  }
}

export function boardPostKindLabel(kind:string):string{
  switch(kind){
    case 'contract':return '契约';
    case 'decision':return '裁决';
    case 'question':return '提问';
    case 'answer':return '答复';
    case 'request':return '请求';
    case 'handoff':return '交接';
    case 'blocker':return '阻塞';
    case 'status':return '进展';
    case 'notice':return '通知';
    default:return kind;
  }
}

export function breakerReasonLabel(reason:string):string{
  switch(reason){
    case 'taskPostLimit':return '单任务发帖上限';
    case 'sessionPostLimit':return '会话发帖上限';
    case 'wakeLimit':return '唤醒次数上限';
    case 'reworkWakeLimit':return '返工唤醒上限';
    case 'pingPongLimit':return 'A-B 乒乓熔断';
    default:return reason;
  }
}

export function watchdogIncidentLabel(incident:string):string{
  switch(incident){
    case 'wait_cycle':return '互等环路';
    case 'orphan_sleep':return '孤儿休眠';
    case 'all_sleeping_deadlock':return '全员休眠死锁';
    case 'sleep_timeout':return '休眠超时';
    case 'unresolved_blocker':return '未决阻塞';
    case 'repeated_command_failure_loop':return '命令重复失败空转';
    case 'active_worker_stall':return '活跃任务空转';
    case 'excessive_context_rollover':return '高频上下文重开';
    default:return incident;
  }
}

export function effectiveSleepMs(d:RetroData):number{
  return Math.max(0,d.sleepMs??d.metrics.sleepMs??d.boardMetrics?.totalSleepMs??0);
}

function formatCompactTokens(bucket?:RetroTokenBucket|null,detail=''):string{
  const details=[
    bucket?.recorded && bucket.total==null?coverageDetail(bucket,true,''):'',
    bucket?.recorded?compactCompatDetail(bucket):'',
    detail
  ].filter(Boolean).join('，');
  const suffix=details?'（'+details+'）':'';
  if(!bucket?.recorded)return '未记录'+suffix;
  if(bucket.total!=null)return fmtTokens(bucket.total)+suffix;
  if(bucket.knownTotal!=null)return '已知 '+fmtTokens(bucket.knownTotal)+'+'+suffix;
  return '未知'+suffix;
}

function formatCountedTokens(bucket:RetroTokenBucket|null|undefined,count:number,detail=''):string{
  if(!bucket?.recorded)return (count>0?'未记录':'0')+(detail?'（'+detail+'）':'');
  return formatCompactTokens(bucket,detail);
}

function formatPercentRate(rate:number|null|undefined):string{
  if(rate==null)return '--';
  if(rate>0 && rate<0.001)return '<0.1%';
  return Math.round(rate*1000)/10+'%';
}

function formatBucketCacheHit(bucket?:RetroTokenBucket|null):string{
  if(!bucket?.recorded)return '';
  if(bucket.cacheHitRate!=null)return '缓存命中 '+formatPercentRate(bucket.cacheHitRate);
  if(hasPairedFallback(bucket))return '配对命中 '+formatPercentRate(bucket.pairedCacheHitRate);
  return '缓存命中 未知';
}

function configuredCostEstimate(
  byModel:readonly TokenCostModel[]|null|undefined,
  prices:TokenPrices|null
){
  if(!prices || !Object.keys(prices).length || !byModel?.length)return null;
  const estimate=estimateTokenCost(byModel,prices);
  return estimate.total!=null || estimate.rows.some(row=>row.price!=null)?estimate:null;
}

export function estimateBucketCost(
  bucket:RetroTokenBucket|null|undefined,
  prices:TokenPrices|null
):string|null{
  const estimate=configuredCostEstimate(bucket?.byModel,prices);
  return estimate?formatTokenCost(estimate.total):null;
}

export function activeWorkspaceBreakdown(d:RetroData):RetroWorkspaceBreakdown[]{
  return (d.workspaceBreakdown??[]).filter(
    ws=>ws.taskCount>0 || ws.activeMs>0 || ws.sleepMs>0 || (ws.tokens?.records??0)>0
  );
}

export function hasBoardActivity(bm?:RetroBoardMetrics|null):boolean{
  return !!bm && (bm.postCount>0 || bm.wakeCount>0 || bm.totalSleepMs>0 || bm.circuitBreakerCount>0);
}

export function hasRolloverActivity(rm?:RetroRolloverMetrics|null):boolean{
  return !!rm && (
    rm.totalCount>0
    || (rm.forkCount??0)>0
    || (rm.tokens?.records??0)>0
    || (rm.forkTokens?.records??0)>0
  );
}

function sortedCountEntries(map?:Record<string,number>):Array<[string,number]>{
  return Object.entries(map??{}).filter(([,count])=>count>0).sort((a,b)=>b[1]-a[1] || a[0].localeCompare(b[0]));
}

function sharePercent(part:number,total:number){
  if(total<=0 || part<=0)return 0;
  return Math.min(100,Math.round(part*1000/total)/10);
}

function failureDetails(s:RetroSpan){
  const f=s.failure;
  if(!f)return [];
  const details:string[]=[];
  if(f.phase)details.push('失败阶段 '+f.phase);
  details.push('首个失败用例 '+(f.firstFailedCase||'未记录'));
  details.push('最后记录状态：'+(f.lastObservedState||'未记录'));
  return details;
}

function commandStatus(c:RetroCommandStat):{label:string;tone:SemanticTone}{
  const outcome=c.outcome??(c.exit==null?null:c.exit===0?'success':'failed');
  switch(outcome){
    case 'success':return {label:'成功',tone:'success'};
    case 'no_match':return {label:'无匹配',tone:'muted'};
    case 'cancelled':return {label:'已取消',tone:'muted'};
    case 'declined':return {label:'已拒绝',tone:'warning'};
    case 'failed':{
      const code=c.rawExitCode??(c.outcome==null?c.exit:null);
      return {label:code==null?'失败':'失败('+code+')',tone:'danger'};
    }
    default:return {label:'未完成',tone:'muted'};
  }
}

function commandSummary(m:RetroData['metrics']){
  return `命令共 ${m.commandCount} 条，失败 ${m.failedCommandCount} 条`+
    (m.declinedCommandCount==null?'':`，拒绝 ${m.declinedCommandCount} 条`);
}

export function buildRetroMarkdown(d:RetroData,prices:TokenPrices|null=null):string{
  const m=d.metrics;
  const sleepMs=effectiveSleepMs(d);
  const sleepOnlyWallMs=m.sleepOnlyWallMs??0;
  const lines:string[]=[
    `# 会话复盘：${d.title}`,
    `- 类型：仓库开发会话 | 状态：${d.state}`,
    `- 总耗时：${formatDuration(m.wallMs)}${m.activeWallMs!=null && m.activeWallMs<m.wallMs?'（活跃执行 '+formatDuration(m.activeWallMs)+(sleepMs>0?'，已扣除休眠 '+formatDuration(sleepMs):'')+'）':''} | 协调员：${formatDuration(m.leadMs)} | 子任务累计：${formatDuration(m.workerSumMs)} | 并行提速：${m.speedup.toFixed(2)}x`,
    `- 调度等待累计：${formatDuration(m.waitMs)}${sleepMs>0?' | 休眠等待累计：'+formatDuration(sleepMs):''}${m.buildMs>0?' | 候选处理累计：'+formatDuration(m.buildMs):''}`,
    `- 任务统计：${m.succeededTasks}/${m.taskCount} 成功，${m.failedTasks} 失败，${m.retryCount} 次重试/替换`,
    '- '+commandSummary(m)
  ];
  if(m.waitOnlyWallMs!=null && m.unobservedMs!=null){
    lines.push('- 纯等待耗时 '+formatDuration(m.waitOnlyWallMs)+(sleepOnlyWallMs>0?' | 纯休眠耗时 '+formatDuration(sleepOnlyWallMs):'')+' | 空闲或未记录耗时 '+formatDuration(m.unobservedMs));
  }
  lines.push('',tokenMarkdown(m.tokens));
  const sessionEstimate=configuredCostEstimate(m.tokens?.breakdown?.byModel,prices);
  if(sessionEstimate){
    lines.push('','### 预估费用 (USD)','- 合计：'+formatTokenCost(sessionEstimate.total));
    for(const row of sessionEstimate.rows){
      lines.push('- '+row.label+'：'+formatTokenCost(row.cost,row.issue));
    }
  }
  const workspaces=activeWorkspaceBreakdown(d);
  if(workspaces.length){
    lines.push('','## 工作区模式分布');
    for(const ws of workspaces){
      const costText=estimateBucketCost(ws.tokens,prices);
      const tokenText=formatCompactTokens(ws.tokens,formatBucketCacheHit(ws.tokens));
      lines.push(
        `- ${workspaceLabel(ws.workspace)}：${ws.succeededTasks}/${ws.taskCount} 成功（${formatPercentRate(ws.successRate)}） | 活跃 ${formatDuration(ws.activeMs)}`
        +(ws.sleepMs>0?` | 休眠 ${formatDuration(ws.sleepMs)}`:'')
        +` | Token ${tokenText}`
        +(costText?` | 估算费用 ${costText}`:'')
      );
    }
  }
  if(hasBoardActivity(d.boardMetrics)){
    const bm=d.boardMetrics!;
    lines.push('','## 公告板与休眠统计');
    const kindSummary=sortedCountEntries(bm.postsByKind).map(([k,v])=>`${boardPostKindLabel(k)} ${v}`).join('，');
    lines.push(`- 发帖：${bm.postCount} 条${kindSummary?'（'+kindSummary+'）':''}`);
    lines.push(`- 唤醒：${bm.wakeCount} 次${bm.reworkWakeCount>0?'（返工唤醒 '+bm.reworkWakeCount+' 次）':''} | 休眠：${bm.sleepCount} 次，累计 ${formatDuration(bm.totalSleepMs)}`);
    if(bm.circuitBreakerCount>0){
      const reasonSummary=sortedCountEntries(bm.circuitBreakersByReason).map(([k,v])=>`${breakerReasonLabel(k)} ${v}`).join('，');
      lines.push(`- 熔断：${bm.circuitBreakerCount} 次${reasonSummary?'（'+reasonSummary+'）':''}`);
    }
  }
  if(d.watchdogMetrics && d.watchdogMetrics.totalEvents>0){
    const wm=d.watchdogMetrics;
    lines.push('','## Watchdog 守护事件');
    const incSummary=sortedCountEntries(wm.byIncident).map(([k,v])=>`${watchdogIncidentLabel(k)} ${v}`).join('，');
    const lvlSummary=sortedCountEntries(wm.byLevel).map(([k,v])=>`${k} ${v}`).join(' / ');
    lines.push(`- 总事件：${wm.totalEvents} 次${wm.activeStallEvents?'（活跃空转 '+wm.activeStallEvents+' 次）':''}${wm.l3PauseCount?' | L3 暂停 '+wm.l3PauseCount+' 次':''}${lvlSummary?' | 分级 '+lvlSummary:''}`);
    if(incSummary)lines.push(`- 分类：${incSummary}`);
  }
  if(hasRolloverActivity(d.rolloverMetrics)){
    const rm=d.rolloverMetrics!;
    const hasRollover=rm.totalCount>0 || !!rm.tokens?.recorded;
    const forkCount=rm.forkCount??0;
    const hasFork=forkCount>0 || !!rm.forkTokens?.recorded;
    lines.push('','## 上下文重开与派生');
    lines.push(`- 75% 主动重开：${rm.proactiveCount} 次 | 超限恢复：${rm.compactRecoveryCount} 次${rm.forkCount?' | 线程派生：'+rm.forkCount+' 次':''}`);
    if(hasRollover){
      const costText=estimateBucketCost(rm.tokens,prices);
      const rolloverHit=formatBucketCacheHit(rm.tokens);
      lines.push(
        `- 重开 Token：${formatCountedTokens(rm.tokens,rm.totalCount,rolloverHit)}`
        +`（主动重开 ${formatCountedTokens(rm.proactiveTokens,rm.proactiveCount)} / 超限恢复 ${formatCountedTokens(rm.compactRecoveryTokens,rm.compactRecoveryCount)}）`
        +(costText?' | 估算费用 '+costText:'')
      );
    }else{
      lines.push('- 重开 Token：未触发上下文重开');
    }
    if(hasFork){
      const forkCost=estimateBucketCost(rm.forkTokens,prices);
      const forkHit=formatBucketCacheHit(rm.forkTokens);
      lines.push(
        `- 派生任务 Token：${formatCountedTokens(rm.forkTokens,forkCount,forkHit)}`
        +(forkCost?` | 估算费用 ${forkCost}`:'')
      );
    }
  }
  const critical=d.spans.filter(s=>s.critical);
  if(critical.length){
    lines.push('','## 关键路径');
    for(const s of critical){
      lines.push(`- ${s.label}${s.workspace?' ['+workspaceLabel(s.workspace,true)+']':''}：执行 ${formatDuration(s.durationMs)}${s.waitMs>0?'（等待 '+formatDuration(s.waitMs)+'）':''}${(s.sleepMs??0)>0?'（已扣休眠 '+formatDuration(s.sleepMs!)+'）':''}`);
    }
  }
  const builds=d.spans.filter(s=>s.reason || s.phases?.length || s.decisions?.length || s.failure);
  if(builds.length){
    lines.push('','## 候选处理记录');
    for(const s of builds){
      lines.push('- '+s.label+(s.reason?' ('+s.reason+')':'')+' '+formatDuration(s.durationMs));
      if(s.waitMs>0)lines.push('  - 等待交付队列 '+formatDuration(s.waitMs));
      for(const phase of s.phases??[])lines.push('  - '+phase.text+' '+formatDuration(phase.durationMs)+(phase.passed===false?' (失败)':''));
      for(const detail of [...(s.decisions??[]),...failureDetails(s)])lines.push('  - '+detail);
    }
  }
  if(d.slowCommands.length){
    lines.push('','## 最慢命令（前 5 条）');
    for(const c of d.slowCommands.slice(0,5)){
      lines.push(`- [${formatDuration(c.durationMs)}] (${c.owner}) \`${c.command}\` ${commandStatus(c).label}`);
    }
  }
  return lines.join('\n');
}

const cardClass=(compact:boolean,extra='')=>compact
  ? `${layoutSpace.cardPadMobile}${extra?' '+extra:''}`
  : `${layoutSpace.cardPadDesktop} rounded-[10px] border border-border bg-card${extra?' '+extra:''}`;
const cardStyle=(compact:boolean,extra?:ViewStyle):ViewStyle|undefined=>compact
  ? (extra?{...mobileMinimalCardSurface(),...extra}:mobileMinimalCardSurface())
  : extra;
const containerCardClass=(compact:boolean)=>compact
  ? 'overflow-hidden'
  : 'rounded-[10px] border border-border bg-card overflow-hidden';
const nestedItemClass=(compact:boolean,extra='')=>compact
  ? `${layoutSpace.rowPad}${extra?' '+extra:''}`
  : `${layoutSpace.rowPad} rounded-lg bg-sidebar/55 border border-border/70${extra?' '+extra:''}`;
const nestedItemStyle=(compact:boolean)=>compact?mobileMinimalCardSurface({level:'inset'}):undefined;

function MetricCard(p:{label:string;value:string;sub:string;compact?:boolean}){
  return <View class={`flex-1 ${cardClass(!!p.compact,'gap-1')}`}
    style={cardStyle(!!p.compact,{minWidth:p.compact?144:180})}>
    <Text class={captionClass} style={tabular}>{p.label}</Text>
    <Text class={`${typeClass.display} text-foreground`} style={tabular}>{p.value}</Text>
    <If when={!!p.sub}><Text class={captionClass} style={tabular}>{p.sub}</Text></If>
  </View>;
}

function PhaseBar(p:{label:string;ms:number;percent:number;accessibilityLabel:string;compact?:boolean}){
  return <View class="flex-row items-center gap-3" style={{minWidth:0}}>
    <Text class={captionClass} style={{width:Math.round((p.compact?84:96)*textScale()),flexShrink:0}}>{p.label}</Text>
    <View class="flex-1" style={{minWidth:0}}><AppProgress value={p.percent} accessibilityLabel={p.accessibilityLabel} class="w-full"/></View>
    <Text class={`shrink-0 ${captionClass}`} style={{...tabular,textAlign:'right'}}>{formatDuration(p.ms)+' ('+(p.ms>0 && p.percent===0?'<0.1':p.percent)+'%)'}</Text>
  </View>;
}

function BuildDetails(p:{span:()=>RetroSpan}){
  const details=()=>[...(p.span().decisions??[]),...failureDetails(p.span())];
  return <If when={!!p.span().reason || !!p.span().phases?.length || !!details().length}>
    <View class="gap-1">
      <If when={p.span().reason}>{reason=><Text class={captionClass} style={{userSelect:'text'}}>{reason()}</Text>}</If>
      <If when={p.span().waitMs>0}><Text class={captionClass} style={tabular}>{'等待交付队列 '+formatDuration(p.span().waitMs)}</Text></If>
      <Each of={p.span().phases??[]} key="index">{phase=><Text class={phase().passed===false?`${typeClass.caption} text-destructive`:captionClass} style={tabular}>
        {phase().text+' '+formatDuration(phase().durationMs)+(phase().passed===false?' (失败)':'')}
      </Text>}</Each>
      <Each of={details()} key="index">{detail=><Text class={captionClass} style={{userSelect:'text'}}>{detail()}</Text>}</Each>
    </View>
  </If>;
}

function SpanLabels(p:{span:()=>RetroSpan;compact?:boolean;showCommandCount?:boolean}){
  const showCount=()=>(p.showCommandCount??p.compact) && p.span().commandCount>0;
  const hasSleep=()=>(p.span().sleepMs??0)>0;
  return <If when={p.span().critical || !!p.span().workspace || hasSleep() || showCount() || p.span().failedCommands>0 || (p.span().declinedCommands??0)>0}>
    <View class="flex-row flex-wrap items-center gap-2">
      <If when={p.span().critical}>
        <Text class={`${typeClass.micro} text-lead-ink font-medium`}>关键路径</Text>
      </If>
      <If when={p.span().workspace}>
        {ws=><TaskWorkspaceBadge workspace={ws()} mixed/>}
      </If>
      <If when={hasSleep()}>
        <Text class={`${typeClass.micro} text-muted-foreground`} style={tabular}>{'休眠 '+formatDuration(p.span().sleepMs!)}</Text>
      </If>
      <If when={showCount()}>
        <Text class={`${typeClass.micro} text-muted-foreground`} style={tabular}>{p.span().commandCount+' 条命令'}</Text>
      </If>
      <If when={p.span().failedCommands>0}>
        <Text class={`${typeClass.micro} text-destructive`} style={tabular}>{p.span().failedCommands+' 条失败'}</Text>
      </If>
      <If when={(p.span().declinedCommands??0)>0}>
        <Text class={`${typeClass.micro} text-warning`} style={tabular}>{p.span().declinedCommands+' 条被拒绝'}</Text>
      </If>
    </View>
  </If>;
}

type SpanTone='failed'|'critical'|'lead'|'normal';
type TimelineRow={
  span:RetroSpan;
  axisLabel:string;
  durationText:string;
  barStart:number;
  waitBar:number;
  execBar:number;
  sleepBar:number;
  tone:SpanTone;
};

const timelinePlotMotion:PlotMotion={
  pointer:spring.snappy,
  enter:{duration:motion.instant,easing:'easeOut'},
  exit:{duration:motion.dismiss,easing:'easeIn'},
  appear:{duration:motion.base,easing:'easeOut'}
};

function spanTone(s:RetroSpan):SpanTone{
  if(s.state==='failed')return 'failed';
  if(s.critical)return 'critical';
  if(s.role==='lead')return 'lead';
  return 'normal';
}

function spanTimingText(s:RetroSpan):string{
  return `起点 +${formatDuration(s.startMs)}${s.waitMs>0?' · 等待 '+formatDuration(s.waitMs):''} · 活跃 ${formatDuration(s.durationMs)}${(s.sleepMs??0)>0?' · 休眠 '+formatDuration(s.sleepMs!):''}`;
}

function spanSummaryText(s:RetroSpan):string{
  const tags:string[]=[];
  if(s.workspace)tags.push(workspaceLabel(s.workspace,true));
  if(s.critical)tags.push('关键路径');
  if(s.commandCount>0)tags.push(s.commandCount+' 条命令');
  if(s.failedCommands>0)tags.push(s.failedCommands+' 条失败');
  if((s.declinedCommands??0)>0)tags.push(s.declinedCommands+' 条被拒绝');
  return `${roleLabel(s.role)} ${s.label} · ${spanTimingText(s)}`+(tags.length?' · '+tags.join(' · '):'');
}

function hasSpanDetails(s:RetroSpan):boolean{
  return s.critical || (s.sleepMs??0)>0 || s.failedCommands>0 || (s.declinedCommands??0)>0
    || !!s.reason || !!s.phases?.length || !!s.decisions?.length || !!s.failure;
}

function MetricTag(p:{label:string;tone?:'muted'|'warning'|'danger'|'lead'}){
  const bg=p.tone==='danger'?'bg-destructive/10':p.tone==='warning'?'bg-warning/10':p.tone==='lead'?'bg-accent':'bg-secondary';
  const fg=p.tone==='danger'?'text-destructive':p.tone==='warning'?'text-warning':p.tone==='lead'?'text-lead-ink':'text-muted-foreground';
  return <View class={`px-2 py-1 rounded-md ${bg}`}>
    <Text class={`${typeClass.micro} ${fg}`} style={tabular}>{p.label}</Text>
  </View>;
}

function WorkspaceBreakdownCard(p:{items:()=>RetroWorkspaceBreakdown[];prices:()=>TokenPrices|null;compact:()=>boolean}){
  return <If when={p.items().length>0}>
    <View testID="retro-workspace-breakdown" class={cardClass(p.compact(),layoutSpace.cardGap)} style={cardStyle(p.compact())}>
      <View class="flex-row flex-wrap items-center justify-between gap-2">
        <Text role="header" accessibilityLevel={3} class="text-foreground" style={chatType.role}>工作区模式分布</Text>
        <Text class={captionClass}>按 readonly / direct / worktree / canvas 汇总</Text>
      </View>
      <View class="gap-2">
        <Each of={p.items()} key={ws=>ws.workspace}>
          {ws=>{
            const cost=computed(()=>estimateBucketCost(ws().tokens,p.prices()));
            const tokenSummary=computed(()=>{
              const t=ws().tokens;
              const base='Token '+formatCompactTokens(t);
              const hitText=formatBucketCacheHit(t);
              const hit=hitText?' · '+hitText:'';
              const usd=cost()?' · 估算 '+cost():'';
              return base+hit+usd;
            });
            return <View class={nestedItemClass(p.compact(),'gap-1')} style={nestedItemStyle(p.compact())}>
              <View class="flex-row flex-wrap items-center justify-between gap-2">
                <View class="flex-row items-center gap-2" style={{minWidth:0}}>
                  <TaskWorkspaceBadge workspace={ws().workspace} mixed/>
                  <Text class={captionClass} style={codeFont}>{ws().workspace}</Text>
                </View>
                <Text class={ws().failedTasks>0?`${typeClass.caption} text-destructive`:captionClass} style={tabular}>
                  {ws().succeededTasks+'/'+ws().taskCount+' 成功 ('+formatPercentRate(ws().successRate)+')'}
                </Text>
              </View>
              <Text class={captionClass} style={tabular}>
                {'活跃耗时 '+formatDuration(ws().activeMs)+(ws().sleepMs>0?' · 已扣休眠 '+formatDuration(ws().sleepMs):'')+' · '+tokenSummary()}
              </Text>
            </View>;
          }}
        </Each>
      </View>
    </View>
  </If>;
}

function ArchitectureMetricsSection(p:{data:()=>RetroData;prices:()=>TokenPrices|null;compact:()=>boolean}){
  const board=computed(()=>{
    const bm=p.data().boardMetrics;
    return hasBoardActivity(bm)?bm!:null;
  });
  const watchdog=computed(()=>{
    const wm=p.data().watchdogMetrics;
    return wm && wm.totalEvents>0?wm:null;
  });
  const rollover=computed(()=>{
    const rm=p.data().rolloverMetrics;
    return hasRolloverActivity(rm)?rm!:null;
  });

  return <If when={Boolean(board() || watchdog() || rollover())}>
    <View testID="retro-architecture-metrics" class={p.compact()?layoutSpace.sectionGapMobile:layoutSpace.sectionGapDesktop}>
      <If when={board()}>
        {bm=>{
          const kindEntries=computed(()=>sortedCountEntries(bm().postsByKind));
          const breakerEntries=computed(()=>sortedCountEntries(bm().circuitBreakersByReason));
          return <View testID="retro-board-metrics" class={cardClass(p.compact(),layoutSpace.cardGap)} style={cardStyle(p.compact())}>
            <View class="flex-row flex-wrap items-center justify-between gap-2">
              <Text role="header" accessibilityLevel={3} class="text-foreground" style={chatType.role}>公告板协作与休眠</Text>
              <Text class={bm().circuitBreakerCount>0?`${typeClass.caption} text-destructive`:captionClass} style={tabular}>
                {'发帖 '+bm().postCount+' · 唤醒 '+bm().wakeCount+(bm().circuitBreakerCount>0?' · 熔断 '+bm().circuitBreakerCount:'')}
              </Text>
            </View>
            <Text class={captionClass} style={tabular}>
              {'休眠 '+bm().sleepCount+' 次，累计 '+formatDuration(bm().totalSleepMs)
                +(bm().sleepWallMs && bm().sleepWallMs!==bm().totalSleepMs?'（墙钟 '+formatDuration(bm().sleepWallMs!)+'）':'')
                +(bm().reworkWakeCount>0?' · 返工唤醒 '+bm().reworkWakeCount+' 次':'')}
            </Text>
            <If when={kindEntries().length>0 || breakerEntries().length>0}>
              <View class="flex-row flex-wrap gap-2">
                <Each of={kindEntries()} key={entry=>entry[0]}>
                  {entry=><MetricTag label={boardPostKindLabel(entry()[0])+' '+entry()[1]}
                    tone={entry()[0]==='blocker'?'warning':'muted'}/>}
                </Each>
                <Each of={breakerEntries()} key={entry=>entry[0]}>
                  {entry=><MetricTag label={'熔断: '+breakerReasonLabel(entry()[0])+' '+entry()[1]} tone="danger"/>}
                </Each>
              </View>
            </If>
          </View>;
        }}
      </If>

      <If when={watchdog()}>
        {wm=>{
          const incidentEntries=computed(()=>sortedCountEntries(wm().byIncident));
          const levelSummary=computed(()=>sortedCountEntries(wm().byLevel).map(([k,v])=>`${k} ${v}`).join(' / '));
          return <View testID="retro-watchdog-metrics" class={cardClass(p.compact(),layoutSpace.cardGap)} style={cardStyle(p.compact())}>
            <View class="flex-row flex-wrap items-center justify-between gap-2">
              <Text role="header" accessibilityLevel={3} class="text-foreground" style={chatType.role}>Watchdog 守护检测</Text>
              <Text class={(wm().l3PauseCount??0)>0?`${typeClass.caption} text-destructive`:captionClass} style={tabular}>
                {'触发 '+wm().totalEvents+' 次'
                  +((wm().activeStallEvents??0)>0?' · 活跃空转 '+wm().activeStallEvents+' 次':'')
                  +((wm().l3PauseCount??0)>0?' · L3 暂停 '+wm().l3PauseCount+' 次':'')}
              </Text>
            </View>
            <If when={!!levelSummary()}>
              <Text class={captionClass} style={tabular}>{'升级分布：'+levelSummary()}</Text>
            </If>
            <If when={incidentEntries().length>0}>
              <View class="flex-row flex-wrap gap-2">
                <Each of={incidentEntries()} key={entry=>entry[0]}>
                  {entry=>{
                    const isActiveStall=()=>entry()[0]==='repeated_command_failure_loop'
                      || entry()[0]==='active_worker_stall'
                      || entry()[0]==='excessive_context_rollover';
                    return <MetricTag label={watchdogIncidentLabel(entry()[0])+' '+entry()[1]}
                      tone={isActiveStall()?'warning':'muted'}/>;
                  }}
                </Each>
              </View>
            </If>
          </View>;
        }}
      </If>

      <If when={rollover()}>
        {rm=>{
          const totalCost=computed(()=>estimateBucketCost(rm().tokens,p.prices()));
          const forkCost=computed(()=>estimateBucketCost(rm().forkTokens,p.prices()));
          const hasFork=computed(()=>(rm().forkCount??0)>0 || !!rm().forkTokens?.recorded);
          const rolloverTokenLine=computed(()=>{
            const cur=rm();
            if(cur.totalCount<=0 && !cur.tokens?.recorded)return '未触发上下文重开';
            const rolloverDetails=[totalCost()?'估算 '+totalCost():'',formatBucketCacheHit(cur.tokens)].filter(Boolean).join('，');
            return '重开 Token 成本 '+formatCountedTokens(cur.tokens,cur.totalCount,rolloverDetails)
              +' · 主动重开 '+formatCountedTokens(cur.proactiveTokens,cur.proactiveCount)
              +' / 超限恢复 '+formatCountedTokens(cur.compactRecoveryTokens,cur.compactRecoveryCount);
          });
          const forkTokenLine=computed(()=>{
            const cur=rm();
            const count=cur.forkCount??0;
            const cost=forkCost();
            const hit=formatBucketCacheHit(cur.forkTokens);
            const details=[cost?'估算 '+cost:'',hit].filter(Boolean).join('，');
            return '派生任务 Token '+formatCountedTokens(cur.forkTokens,count,details);
          });
          const hasTags=computed(()=>
            (rm().workerProactiveCount??0)>0
            || (rm().coordinatorCapsuleCount??0)>0
            || (rm().hotExtractCount??0)>0
            || (rm().deterministicCount??0)>0
            || (rm().forkCount??0)>0
          );
          return <View testID="retro-rollover-metrics" class={cardClass(p.compact(),layoutSpace.cardGap)} style={cardStyle(p.compact())}>
            <View class="flex-row flex-wrap items-center justify-between gap-2">
              <Text role="header" accessibilityLevel={3} class="text-foreground" style={chatType.role}>上下文滚动重开与派生</Text>
              <Text class={rm().compactRecoveryCount>0?`${typeClass.caption} text-warning`:captionClass} style={tabular}>
                {'75% 主动重开 '+rm().proactiveCount+' · 超限恢复 '+rm().compactRecoveryCount
                  +((rm().forkCount??0)>0?' · 派生 '+rm().forkCount:'')}
              </Text>
            </View>
            <Text class={captionClass} style={tabular}>{rolloverTokenLine()}</Text>
            <If when={hasFork()}>
              <Text class={captionClass} style={tabular}>{forkTokenLine()}</Text>
            </If>
            <If when={hasTags()}>
              <View class="flex-row flex-wrap gap-2">
                <If when={(rm().workerProactiveCount??0)>0}>
                  <MetricTag label={'Worker 75% 重开 '+rm().workerProactiveCount}/>
                </If>
                <If when={(rm().coordinatorCapsuleCount??0)>0}>
                  <MetricTag label={'协调员胶囊重开 '+rm().coordinatorCapsuleCount} tone="lead"/>
                </If>
                <If when={(rm().hotExtractCount??0)>0}>
                  <MetricTag label={'热提取 '+rm().hotExtractCount}/>
                </If>
                <If when={(rm().deterministicCount??0)>0}>
                  <MetricTag label={'确定性降级 '+rm().deterministicCount}/>
                </If>
                <If when={(rm().forkCount??0)>0}>
                  <MetricTag label={'会话派生 '+rm().forkCount} tone="lead"/>
                </If>
              </View>
            </If>
          </View>;
        }}
      </If>
    </View>
  </If>;
}

function OverviewTab(p:{data:()=>RetroData;compact:()=>boolean}){
  const m=()=>p.data().metrics;
  const tokens=computed(()=>tokenCard(m().tokens));
  const activeMs=()=>m().activeWallMs??m().wallMs;
  const sleepMs=()=>effectiveSleepMs(p.data());
  const sleepOnlyWallMs=()=>m().sleepOnlyWallMs??0;
  const savedPrices=signal<TokenPrices|null>(null);
  let disposed=false;
  let pricesTouched=false;
  cleanup(()=>{disposed=true;});
  effect(()=>{
    queueMicrotask(()=>{
      if(disposed)return;
      void loadSavedTokenPrices().then(parsed=>{
        if(!disposed && !pricesTouched && parsed)savedPrices.set(parsed);
      });
    });
  });
  function handlePricesChange(next:TokenPrices){
    pricesTouched=true;
    savedPrices.set(next);
  }

  const activeWorkspaces=computed(()=>activeWorkspaceBreakdown(p.data()));
  const totalSpanMs=computed(()=>{
    const d=p.data();
    const maxEnd=d.spans.reduce((acc,s)=>Math.max(acc,s.endMs),0);
    return Math.max(1,d.metrics.wallMs,maxEnd);
  });
  const hoveredSpan=linkedSignal<number|null>(()=>{
    void p.data().id;
    return null;
  });
  const timelineRows=computed<TimelineRow[]>(()=>{
    const total=totalSpanMs();
    const minExec=Math.max(1,total*0.015);
    return p.data().spans.map(s=>{
      const start=Math.min(Math.max(0,s.startMs),Math.max(0,total-minExec));
      const wait=Math.min(Math.max(0,s.waitMs),Math.max(0,total-start-minExec));
      const exec=Math.min(Math.max(minExec,s.durationMs),Math.max(0,total-start-wait));
      const sleep=Math.min(Math.max(0,s.sleepMs??0),Math.max(0,total-start-wait-exec));
      return {
        span:s,
        axisLabel:`${roleLabel(s.role)} · ${s.label}`,
        durationText:formatDuration(s.durationMs),
        barStart:start,
        waitBar:wait,
        execBar:exec,
        sleepBar:sleep,
        tone:spanTone(s)
      };
    });
  });
  const timelineColors=computed(():ColorScale=>({
    type:'ordinal',
    domain:['failed','critical','lead','normal'],
    range:[color.error,color.leadInk,color.focus,withAlpha(color.accent,0.75)]
  }));
  const activeSpan=computed(()=>{
    const i=hoveredSpan();
    return i==null?null:timelineRows()[i]??null;
  });
  const activeSpanValue=computed(()=>{
    const row=activeSpan();
    return row
      ? {text:spanSummaryText(row.span)}
      : {text:`共 ${timelineRows().length} 个阶段，总耗时 ${formatDuration(totalSpanMs())}`};
  });
  const notableSpans=computed(()=>p.data().spans.filter(hasSpanDetails));
  const hasFailedSpan=computed(()=>p.data().spans.some(s=>s.state==='failed'));
  const hasSleepSpan=computed(()=>p.data().spans.some(s=>(s.sleepMs??0)>0));

  return <View class={p.compact()?layoutSpace.sectionGapMobile:layoutSpace.sectionGapDesktop}>
    <View class="flex-row flex-wrap gap-3">
      <MetricCard compact={p.compact()} label="总耗时" value={formatDuration(m().wallMs)}
        sub={'活跃执行 '+formatDuration(activeMs())+(sleepMs()>0?' · 已扣休眠 '+formatDuration(sleepMs()):'')}/>
      <MetricCard compact={p.compact()} label="并行提速" value={m().speedup.toFixed(2)+'x'}
        sub={(sleepMs()>0?'活跃工时 ':'子任务总工时 ')+formatDuration(m().workerSumMs)+' / 实际耗时 '+formatDuration(m().workerWallMs)}/>
      <MetricCard compact={p.compact()} label={'任务与命令 (重试 '+m().retryCount+' 次)'} value={m().succeededTasks+'/'+m().taskCount+' 成功'}
        sub={commandSummary(m())}/>
      <MetricCard compact={p.compact()} label="Token 与缓存" value={tokens().value} sub={tokens().sub}/>
    </View>

    <TokenAnalysis tokens={()=>m().tokens} compact={p.compact} onPricesChange={handlePricesChange}/>

    <WorkspaceBreakdownCard items={activeWorkspaces} prices={savedPrices} compact={p.compact}/>

    <ArchitectureMetricsSection data={p.data} prices={savedPrices} compact={p.compact}/>

    <View class={cardClass(p.compact(),layoutSpace.cardGap)} style={cardStyle(p.compact())}>
      <Text role="header" accessibilityLevel={3} class="text-foreground" style={chatType.role}>{m().activeWallMs!=null?'活跃耗时占比':'总耗时占比'}</Text>
      <View class="gap-2">
        <PhaseBar compact={p.compact()} label="协调员" ms={m().leadWallMs??m().leadMs} percent={sharePercent(m().leadWallMs??m().leadMs,activeMs())} accessibilityLabel="协调员耗时占比"/>
        <If when={!(m().taskCount===0 && m().workerWallMs===0)}>
          <PhaseBar compact={p.compact()} label="子任务执行" ms={m().workerWallMs} percent={sharePercent(m().workerWallMs,activeMs())} accessibilityLabel="子任务耗时占比"/>
        </If>
        <If when={m().buildMs>0}>
          <PhaseBar compact={p.compact()} label="候选整合验证" ms={m().buildWallMs??m().buildMs} percent={sharePercent(m().buildWallMs??m().buildMs,activeMs())} accessibilityLabel="候选整合耗时占比"/>
        </If>
      </View>
      <If when={sleepMs()>0}>
        <Text testID="retro-sleep-deduction-note" class={captionClass} style={tabular}>
          {'休眠等待已从活跃耗时、关键路径与并行提速中扣除：累计休眠 '+formatDuration(sleepMs())
            +(sleepOnlyWallMs()>0?'（纯休眠墙钟 '+formatDuration(sleepOnlyWallMs())+'）':'')}
        </Text>
      </If>
      <If when={m().unobservedMs!=null && m().waitOnlyWallMs!=null}>
        <Text class={captionClass} style={tabular}>
          {'纯等待 '+formatDuration(m().waitOnlyWallMs!)
            +(sleepOnlyWallMs()>0?' · 纯休眠 '+formatDuration(sleepOnlyWallMs()):'')
            +' · 空闲或未记录 '+formatDuration(m().unobservedMs!)}
        </Text>
      </If>
    </View>

    <View class={containerCardClass(p.compact())} style={cardStyle(p.compact())}>
      <View class={`flex-row flex-wrap items-center justify-between gap-2 ${p.compact()?'px-4 pt-4 pb-2':layoutSpace.rowPad}`}>
        <View class="flex-row items-center gap-2">
          <Text role="header" accessibilityLevel={3} class="text-foreground" style={chatType.role}>执行时间轴</Text>
          <If when={!p.compact() && p.data().spans.length>0}>
            <Text class={captionClass} style={tabular}>{'0 - '+formatDuration(totalSpanMs())}</Text>
          </If>
        </View>
        <View class="flex-row flex-wrap items-center gap-3">
          <View class="flex-row items-center gap-1"><View class="w-2.5 h-2 rounded-sm bg-lead-ink"/><Text class={captionClass}>关键路径</Text></View>
          <View class="flex-row items-center gap-1"><View class="w-2.5 h-2 rounded-sm bg-primary/70"/><Text class={captionClass}>常规执行</Text></View>
          <View class="flex-row items-center gap-1"><View class="w-2.5 h-2 rounded-sm bg-muted"/><Text class={captionClass}>等待</Text></View>
          <If when={hasSleepSpan()}>
            <View class="flex-row items-center gap-1"><View class="w-2.5 h-2 rounded-sm bg-muted-foreground/35"/><Text class={captionClass}>休眠</Text></View>
          </If>
          <If when={hasFailedSpan()}>
            <View class="flex-row items-center gap-1"><View class="w-2.5 h-2 rounded-sm bg-destructive"/><Text class={captionClass}>失败</Text></View>
          </If>
        </View>
      </View>
      <If when={p.data().spans.length>0} else={
        <View class={p.compact()?'px-4 pb-4':'px-3 pb-3'}><Text class={captionClass}>暂无时间轴记录</Text></View>
      }>
        <If when={p.compact()} else={
          <View class="border-t border-border/70">
            <View class="pt-3 pb-7" style={{paddingLeft:220,paddingRight:80}}>
              <Plot testID="retro-timeline-plot"
                data={timelineRows()}
                xScale={{type:'linear',domain:[0,totalSpanMs()]}}
                yScale={{type:'band',paddingInner:0.38,paddingOuter:0.16,maxBandWidth:20}}
                colorScale={timelineColors()}
                interactive
                motion={reduceMotion()?undefined:timelinePlotMotion}
                appearGeneration={p.data().id}
                accessibilityLabel="执行时间轴"
                accessibilityValue={activeSpanValue()}
                crossLineClass="bg-accent/55 rounded"
                tooltipPlacement="pointer"
                tooltipOffset={8}
                onHoverChange={e=>hoveredSpan.set(e.index)}
                class={`w-full rounded ${focusRingClass}`}
                style={{height:Math.max(88,timelineRows().length*32)}}
                tooltipContent={
                  <If when={activeSpan()}>
                    {row=><View class="rounded-lg bg-popover border border-border px-3 py-2 gap-1"
                      style={{boxShadow:elevatedShadow(),maxWidth:300}}>
                      <View class="flex-row items-center gap-2" style={{minWidth:0}}>
                        <View class="px-1 rounded-md bg-secondary" style={{flexShrink:0}}>
                          <Text class={`${typeClass.micro} text-muted-foreground`}>{roleLabel(row().span.role)}</Text>
                        </View>
                        <Text class={`flex-1 ${typeClass.caption} font-medium text-foreground`}
                          style={{minWidth:0,numberOfLines:2,textOverflow:'ellipsis'}}>
                          {row().span.label}
                        </Text>
                      </View>
                      <Text class={captionClass} style={tabular}>{spanTimingText(row().span)}</Text>
                      <SpanLabels span={()=>row().span} showCommandCount/>
                    </View>}
                  </If>
                }>
                <Grid ticks={5} class="stroke-border/70"/>
                <PlotAxis placement="left" labelPlacement="outside"
                  format={v=>timelineRows()[Math.round(v)]?.axisLabel??null}
                  labelClass={`${typeClass.caption} text-foreground pr-3`}
                  labelStyle={{maxWidth:196,numberOfLines:1,textOverflow:'ellipsis',textAlign:'right'}}/>
                <PlotAxis placement="right" labelPlacement="outside"
                  format={v=>timelineRows()[Math.round(v)]?.durationText??null}
                  labelClass={`${typeClass.caption} font-medium text-foreground pl-3`}
                  labelStyle={tabular}/>
                <PlotAxis placement="bottom" labelPlacement="outside" ticks={5}
                  format={v=>v<=0?'0':formatDuration(v)}
                  labelClass={`${typeClass.micro} text-muted-foreground pt-2`}
                  labelStyle={tabular}
                  lineClass="h-px bg-border"
                  tickClass="w-px h-1 bg-border"/>
                <Bar stack="timeline" base="barStart" value="waitBar" class="fill-muted"
                  cornerRadii={{topLeft:2,bottomLeft:2}} inactiveOpacity={0.45}/>
                <Bar stack="timeline" value="execBar" color="tone"
                  cornerRadii={3} inactiveOpacity={0.45}/>
                <Bar stack="timeline" value="sleepBar" class="fill-muted-foreground/35"
                  cornerRadii={{topRight:2,bottomRight:2}} inactiveOpacity={0.45}/>
              </Plot>
            </View>
            <View testID="retro-timeline-readout" class={`${layoutSpace.rowPad} border-t border-border/60 bg-sidebar/35`}>
              <Text class={captionClass} style={tabular}>
                {activeSpan()?spanSummaryText(activeSpan()!.span):'悬停或聚焦图表后使用方向键查看阶段明细'}
              </Text>
            </View>
            <If when={notableSpans().length>0}>
              <View class="px-3 py-2 border-t border-border/60 gap-2">
                <Each of={notableSpans()} key={s=>s.id}>
                  {span=><View class={nestedItemClass(false,'gap-1')}>
                    <View class="flex-row items-center justify-between gap-2" style={{minWidth:0}}>
                      <View class="flex-1 flex-row items-center gap-2" style={{minWidth:0}}>
                        <View class="px-1 rounded-md bg-secondary" style={{flexShrink:0}}>
                          <Text class={`${typeClass.micro} text-muted-foreground`}>{roleLabel(span().role)}</Text>
                        </View>
                        <Text class={`flex-1 ${typeClass.caption} font-medium text-foreground`}
                          style={{minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
                          {span().label}
                        </Text>
                      </View>
                      <Text class={`${typeClass.caption} font-medium text-foreground`} style={{...tabular,flexShrink:0}}>
                        {formatDuration(span().durationMs)}
                      </Text>
                    </View>
                    <SpanLabels span={span} showCommandCount/>
                    <BuildDetails span={span}/>
                  </View>}
                </Each>
              </View>
            </If>
          </View>
        }>
          <View class="px-4 pb-4 gap-2">
            <Each of={p.data().spans} key={s=>s.id}>
              {span=>{
                const bar=computed(()=>{
                  const s=span(),total=totalSpanMs();
                  const leftPct=Math.min(96,Math.max(0,(s.startMs*100)/total));
                  const waitPct=Math.min(100-leftPct,Math.max(0,(s.waitMs*100)/total));
                  const execPct=Math.min(100-leftPct-waitPct,Math.max(2,(s.durationMs*100)/total));
                  const sleepPct=Math.min(100-leftPct-waitPct-execPct,Math.max(0,((s.sleepMs??0)*100)/total));
                  const colorClass=s.state==='failed'?'bg-destructive':s.critical?'bg-lead-ink':s.role==='lead'?'bg-ring':'bg-primary/75';
                  return {leftPct,waitPct,execPct,sleepPct,colorClass};
                });
                return <View class={nestedItemClass(true,'gap-2')} style={nestedItemStyle(true)}>
                  <View class="flex-row items-center justify-between gap-2" style={{minWidth:0}}>
                    <View class="flex-1 flex-row items-center gap-2" style={{minWidth:0}}>
                      <View class="px-2 rounded-md bg-secondary" style={{flexShrink:0}}>
                        <Text class={`${typeClass.micro} text-muted-foreground`}>{roleLabel(span().role)}</Text>
                      </View>
                      <Text class={`flex-1 ${typeClass.label} text-foreground`} style={{minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
                        {span().label}
                      </Text>
                    </View>
                    <Text class={`${typeClass.caption} font-medium text-foreground`} style={{...tabular,flexShrink:0}}>{formatDuration(span().durationMs)}</Text>
                  </View>
                  <View class="h-3 rounded bg-card/85 overflow-hidden flex-row items-center">
                    <View style={{width:`${bar().leftPct}%`,height:'100%'}}/>
                    <If when={bar().waitPct>0.5}>
                      <View class="bg-muted" style={{width:`${bar().waitPct}%`,height:6}}/>
                    </If>
                    <View class={'rounded-sm '+bar().colorClass} style={{width:`${bar().execPct}%`,height:8}}/>
                    <If when={bar().sleepPct>0.5}>
                      <View class="bg-muted-foreground/35" style={{width:`${bar().sleepPct}%`,height:6}}/>
                    </If>
                  </View>
                  <BuildDetails span={span}/>
                  <SpanLabels span={span} compact/>
                </View>;
              }}
            </Each>
          </View>
        </If>
      </If>
    </View>
  </View>;
}

function CommandsTab(p:{data:()=>RetroData;compact:()=>boolean}){
  const failedTitle=()=>{
    const total=p.data().metrics.failedCommandCount,shown=p.data().failedCommands.length;
    return '失败命令 ('+total+')'+(shown<total?' 显示前 '+shown+' 条':'');
  };
  return <View class={p.compact()?layoutSpace.sectionGapMobile:layoutSpace.sectionGapDesktop}>
    <Text class={p.compact()?`px-1 ${captionClass}`:captionClass} style={tabular}>{commandSummary(p.data().metrics)}</Text>
    <View class={containerCardClass(p.compact())} style={cardStyle(p.compact())}>
      <View class={p.compact()?'px-4 pt-4 pb-2':layoutSpace.rowPad}>
        <Text role="header" accessibilityLevel={3} class="text-foreground" style={chatType.role}>最慢命令（前 12 条）</Text>
      </View>
      <If when={p.data().slowCommands.length>0} else={
        <View class={p.compact()?'px-4 pb-4':'px-3 pb-3'}><Text class={captionClass}>暂无命令耗时记录</Text></View>
      }>
        <If when={p.compact()} else={
          <Table class="w-full" accessibilityLabel="最慢命令列表">
            <TableHeader>
              <TableRow class={`flex-row items-center ${layoutSpace.rowPad} bg-sidebar/55 border-y border-border/70 gap-3`}>
                <TableHead class="flex-1"><Text class={captionClass}>命令</Text></TableHead>
                <TableHead style={{width:Math.round(150*textScale())}}><Text class={captionClass}>执行者</Text></TableHead>
                <TableHead style={{width:Math.round(90*textScale())}}><Text class={captionClass}>状态</Text></TableHead>
                <TableHead style={{width:Math.round(78*textScale())}}><Text class={captionClass} style={{textAlign:'right'}}>耗时</Text></TableHead>
              </TableRow>
            </TableHeader>
            <TableBody>
              <Each of={p.data().slowCommands} key="index">
                {(cmd,idx)=><TableRow class={`flex-row items-center ${layoutSpace.rowPad} gap-3`+(idx()%2===1?' bg-sidebar/35':'')}>
                  <TableCell class="flex-1" style={{minWidth:0}}>
                    <Text class={`${typeClass.caption} text-foreground`}
                      style={{...codeFont,numberOfLines:1,textOverflow:'ellipsis'}}>
                      {cmd().command}
                    </Text>
                  </TableCell>
                  <TableCell style={{width:Math.round(150*textScale()),minWidth:0}}>
                    <Text class={captionClass} style={{numberOfLines:1,textOverflow:'ellipsis'}}>{cmd().owner}</Text>
                  </TableCell>
                  <TableCell style={{width:Math.round(90*textScale()),minWidth:0}}>
                    <View class="flex-row items-center gap-2">
                      <StatusDot tone={commandStatus(cmd()).tone}/>
                      <Text class={captionClass} style={{...tabular,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>{commandStatus(cmd()).label}</Text>
                    </View>
                  </TableCell>
                  <TableCell style={{width:Math.round(78*textScale())}}>
                    <Text class={`${typeClass.caption} font-medium text-foreground`} style={{...tabular,textAlign:'right'}}>{formatDuration(cmd().durationMs)}</Text>
                  </TableCell>
                </TableRow>}
              </Each>
            </TableBody>
          </Table>
        }>
          <View class="px-4 pb-4 gap-2">
            <Each of={p.data().slowCommands} key="index">
              {cmd=><View class={nestedItemClass(true,'gap-2')} style={nestedItemStyle(true)}>
                <Text class={`${typeClass.caption} text-foreground`} style={{...codeFont,numberOfLines:2,textOverflow:'ellipsis'}}>
                  {cmd().command}
                </Text>
                <View class="flex-row items-center justify-between gap-2" style={{minWidth:0}}>
                  <View class="flex-1 flex-row items-center gap-2" style={{minWidth:0}}>
                    <View style={{flexShrink:0}}><StatusDot tone={commandStatus(cmd()).tone}/></View>
                    <Text class={captionClass} style={{...tabular,flexShrink:0}}>{commandStatus(cmd()).label}</Text>
                    <Text class={captionClass} style={{flexShrink:1,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>{cmd().owner}</Text>
                  </View>
                  <Text class={`${typeClass.caption} font-medium text-foreground`} style={{...tabular,flexShrink:0}}>{formatDuration(cmd().durationMs)}</Text>
                </View>
              </View>}
            </Each>
          </View>
        </If>
      </If>
    </View>

    <If when={p.data().failedCommands.length>0}>
      <View class={p.compact()?'overflow-hidden':'rounded-[10px] bg-destructive/[0.06] overflow-hidden'}
        style={p.compact()?mobileMinimalCardSurface({tone:'danger'}):{borderWidth:1,borderColor:color.tintDangerBorder}}>
        <View class={p.compact()?'px-4 py-3 border-b border-destructive/15':`${layoutSpace.rowPad} bg-destructive/10`}>
          <Text role="header" accessibilityLevel={3} class="text-destructive" style={{...chatType.role,...tabular}}>{failedTitle()}</Text>
        </View>
        <View testID="retro-failed-commands-list" role="list" accessibilityLabel={failedTitle()} class="w-full">
          <Each of={p.data().failedCommands} key="index">
            {(cmd,idx)=><View class={`${p.compact()?'px-4 py-3':layoutSpace.rowPad} gap-1`+(idx()>0?' border-t border-destructive/15':'')+(idx()%2===1?' bg-destructive/[0.05]':'')}>
              <View class="flex-row items-center justify-between gap-2" style={{minWidth:0}}>
                <Text class={`flex-1 ${typeClass.caption} text-foreground`}
                  style={{...codeFont,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
                  {cmd().command}
                </Text>
                <Text class={`${typeClass.caption} text-destructive`} style={{...tabular,flexShrink:0}}>
                  {commandStatus(cmd()).label+' '+formatDuration(cmd().durationMs)}
                </Text>
              </View>
              <If when={!!cmd().error}>
                <Text class={`${typeClass.micro} text-muted-foreground`} style={{...codeFont,numberOfLines:3,textOverflow:'ellipsis'}}>{cmd().error!}</Text>
              </If>
            </View>}
          </Each>
        </View>
      </View>
    </If>
  </View>;
}

const RETRO_RULE_KIND_ITEMS:readonly {value:RepoMemoryKind;title:string}[]=
  REPO_MEMORY_KINDS.map(value=>({value,title:repoMemoryKindLabel(value)}));

function RetrospectiveLoadingSkeleton(p:{tab:()=>'overview'|'commands';compact:()=>boolean}){
  return <View testID="retro-loading-skeleton" accessibilityLabel="正在汇总会话指标" accessibilityLiveRegion="polite"
    class={p.compact()?layoutSpace.sectionGapMobile:layoutSpace.sectionGapDesktop}>
    <If when={p.tab()==='commands'} else={<>
      <View class="flex-row flex-wrap gap-3">
        <Each of={[0,1,2,3]} key="index">{()=><View class={`flex-1 ${cardClass(p.compact(),'gap-2')}`}
          style={cardStyle(p.compact(),{minWidth:p.compact()?144:180})}>
          <SkeletonBlock width={64} height={14}/>
          <SkeletonBlock width={88} height={24}/>
          <SkeletonBlock width="82%" height={14}/>
        </View>}</Each>
      </View>

      <View class={cardClass(p.compact(),'flex-row items-center justify-between gap-2')}
        style={cardStyle(p.compact(),{minHeight:p.compact()?48:40})}>
        <SkeletonBlock width={84} height={16}/>
        <SkeletonBlock width={96} height={14}/>
      </View>

      <View class={cardClass(p.compact(),layoutSpace.cardGap)} style={cardStyle(p.compact())}>
        <SkeletonBlock width={92} height={16}/>
        <View class="gap-2">
          <Each of={[0,1,2]} key="index">{item=><View class="flex-row items-center gap-3">
            <SkeletonBlock width={Math.round((p.compact()?84:96)*textScale())} height={14}/>
            <SkeletonBlock class="flex-1" height={6} radius={3}/>
            <SkeletonBlock width={item()===1?64:76} height={14}/>
          </View>}</Each>
        </View>
      </View>

      <View class={cardClass(p.compact(),layoutSpace.cardGap)} style={cardStyle(p.compact())}>
        <View class="flex-row items-center justify-between gap-2">
          <SkeletonBlock width={84} height={16}/>
          <SkeletonBlock width={144} height={14}/>
        </View>
        <View class="gap-2">
          <Each of={[0,1,2]} key="index">{item=><View class={nestedItemClass(p.compact(),'gap-2')} style={nestedItemStyle(p.compact())}>
            <View class="flex-row items-center justify-between gap-2">
              <SkeletonBlock width={item()===1?'48%':'60%'} height={14}/>
              <SkeletonBlock width={52} height={14}/>
            </View>
            <SkeletonBlock width={item()===0?'88%':item()===1?'64%':'76%'} height={10}/>
          </View>}</Each>
        </View>
      </View>
    </>}>
      <SkeletonBlock width={168} height={14}/>
      <View class={cardClass(p.compact(),layoutSpace.cardGap)} style={cardStyle(p.compact())}>
        <SkeletonBlock width={128} height={16}/>
        <View class="gap-2">
          <Each of={[0,1,2,3]} key="index">{item=><View class={nestedItemClass(p.compact(),'flex-row items-center justify-between gap-3')}
            style={nestedItemStyle(p.compact())}>
            <SkeletonBlock width={item()%2===0?'58%':'46%'} height={14}/>
            <View class="flex-row items-center gap-3 shrink-0">
              <SkeletonBlock width={56} height={14}/>
              <SkeletonBlock width={48} height={14}/>
            </View>
          </View>}</Each>
        </View>
      </View>
    </If>
  </View>;
}

function RetrospectiveContent(p:{
  target:()=>RetroTarget;
  request:RequestFn;
  compact:()=>boolean;
  readOnly?:()=>boolean;
  onMemorySaved?:(memory:RepoMemory)=>void;
  onOpenRepoMemory?:(root:string,tab?:RepoMemoryTab)=>void;
  saving:Signal<boolean>;
  onClose:()=>void;
}){
  const isTouch=()=>!platform.desktop;
  const targetKey=()=>`${p.target().kind}\0${p.target().id}\0${p.target().root}`;
  const tab=linkedSignal<'overview'|'commands'>(()=>{void targetKey();return 'overview';});
  const ruleOpen=linkedSignal(()=>{void targetKey();return false;});
  const ruleKind=signal<RepoMemoryKind>('workflow');
  const ruleTitle=signal('');
  const ruleBody=signal('');
  const ruleTags=signal('');
  const rulePinned=signal(false);
  const ruleError=signal('');
  const ruleSaving=p.saving;
  const savedRule=linkedSignal<RepoMemory|null>(()=>{void targetKey();return null;});
  let disposed=false;
  cleanup(()=>{
    disposed=true;
    if(untracked(ruleSaving))ruleSaving.set(false);
  });

  const fetched=resource(
    ()=>{
      const t=p.target();
      return JSON.stringify([t.kind,t.id,t.root]);
    },
    async(_,{signal:abort})=>{
      const t=untracked(p.target);
      return await p.request<RetroData>('/retrospective',{kind:t.kind,id:t.id,root:t.root},{signal:abort});
    }
  );

  const data=()=>fetched()??null;
  const showInitialSkeleton=createDelayedReveal(()=>fetched.loading() && !data() && !fetched.error());
  const memoryRoot=()=>p.target().root || data()?.root || '';
  const canSaveRule=()=>Boolean(data() && memoryRoot() && !p.readOnly?.());

  const copying=signal(false);
  async function copyMarkdown(){
    const d=data();
    if(!d || copying())return;
    copying.set(true);
    try{
      const prices=await loadSavedTokenPrices();
      await Clipboard.writeText(buildRetroMarkdown(d,prices));
      pushToast('已复制 Markdown 报告','success');
    }catch(e){pushToast('复制复盘报告失败：'+formatAccessError(e),'danger');}
    finally{copying.set(false);}
  }

  function openRuleEditor(){
    const d=data();
    if(!d || !canSaveRule())return;
    hapticSelection();
    const draft=buildRetroRuleDraft(d);
    batch(()=>{
      ruleKind.set(draft.kind);
      ruleTitle.set(draft.title);
      ruleBody.set(draft.body);
      ruleTags.set(formatMemoryTagsInput(draft.tags));
      rulePinned.set(draft.pinned);
      ruleError.set('');
      ruleOpen.set(true);
    });
  }

  async function saveRetroRule(){
    const d=data();
    const root=memoryRoot();
    if(!d || !root || ruleSaving() || p.readOnly?.())return;
    const title=ruleTitle().replace(/\s+/g,' ').trim();
    const body=ruleBody().trim();
    if(!title){
      ruleError.set('请输入复盘规则标题');
      return;
    }
    if(Array.from(title).length>MAX_MEMORY_TITLE_CHARS){
      ruleError.set(`标题不能超过 ${MAX_MEMORY_TITLE_CHARS} 个字符`);
      return;
    }
    if(!body){
      ruleError.set('请输入复盘规则内容');
      return;
    }
    if(Array.from(body).length>MAX_MEMORY_BODY_CHARS){
      ruleError.set(`内容不能超过 ${MAX_MEMORY_BODY_CHARS} 个字符`);
      return;
    }
    const tags=parseMemoryTagsInput(ruleTags());
    ruleError.set('');
    ruleSaving.set(true);
    try{
      const raw=await p.request<unknown>(REPO_MEMORY_ROUTES.create,{
        root,
        kind:ruleKind(),
        title,
        body,
        ...(tags.length?{tags}:{}),
        pinned:rulePinned(),
        status:'active',
        sourceSessionId:d.id
      });
      const created=normalizeRepoMemory(raw);
      if(!created)throw new Error('保存复盘规则响应无效');
      if(disposed)return;
      hapticImpact('light');
      batch(()=>{
        savedRule.set(created);
        ruleOpen.set(false);
        ruleError.set('');
      });
      p.onMemorySaved?.(created);
      pushToast('已保存为仓库复盘规则','success');
    }catch(err){
      if(!disposed)ruleError.set(formatAccessError(err,'保存复盘规则失败'));
    }finally{
      if(!disposed)ruleSaving.set(false);
    }
  }

  const headerSummary=()=>{
    const d=data();
    if(!d)return '';
    const sleep=effectiveSleepMs(d);
    return (d.title==='会话复盘'?'':'会话复盘 · ')
      +'总耗时 '+formatDuration(d.metrics.wallMs)
      +(sleep>0?' · 已扣休眠 '+formatDuration(sleep):'');
  };

  function handleClose(){
    if(!ruleSaving())p.onClose();
  }

  return <View testID="retrospective-dialog" class={p.compact()?'flex-1 bg-background':'flex-1'} style={{minHeight:0,flexDirection:'column'}}>
    <If when={p.compact()} else={
      <View class="flex-wrap py-3" style={dialogStyles.header}>
        <View class={`flex-1 ${layoutSpace.tightGap}`} style={{minWidth:180}}>
          <Text role="header" accessibilityLevel={2} class="text-foreground"
            style={{...dialogStyles.title,numberOfLines:1,textOverflow:'ellipsis'}}>
            {data()?.title || '会话复盘'}
          </Text>
          <If when={!!headerSummary()}>
            <Text class={captionClass} style={{...dialogStyles.description,...tabular,numberOfLines:1,textOverflow:'ellipsis'}}>
              {headerSummary()}
            </Text>
          </If>
        </View>
        <Toolbar axis="horizontal" accessibilityLabel="复盘操作" style={{...dialogStyles.actions,paddingTop:0}}>
          <If when={canSaveRule()}>
            <Action variant="tonal" size="sm" leadingIcon="skill"
              label={ruleOpen()?'收起规则':'保存为复盘规则'}
              hint="将本次复盘结论沉淀为仓库长期记忆"
              disabled={ruleSaving()}
              onPress={()=>ruleOpen()?ruleOpen.set(false):openRuleEditor()}/>
          </If>
          <IconButton size="sm" icon="copy" disabled={!data()} busy={copying()}
            label="复制 Markdown" hint="复制 Markdown 报告" onPress={copyMarkdown}/>
          <IconButton size="sm" icon="close" disabled={ruleSaving()} label="关闭复盘" onPress={handleClose}/>
        </Toolbar>
      </View>
    }>
      <View class="px-4 pt-3 pb-2">
        <View class="flex-row items-center justify-between gap-2" style={{minWidth:0}}>
          <View class={`flex-1 ${layoutSpace.tightGap}`} style={{minWidth:0}}>
            <Text role="header" accessibilityLevel={2} class={`${typeClass.title} text-foreground`}
              style={{numberOfLines:1,textOverflow:'ellipsis'}}>
              {data()?.title || '会话复盘'}
            </Text>
            <If when={!!headerSummary()}>
              <Text class={captionClass} style={{...tabular,numberOfLines:1,textOverflow:'ellipsis'}}>
                {headerSummary()}
              </Text>
            </If>
          </View>
          <Toolbar axis="horizontal" accessibilityLabel="复盘操作" class="flex-row items-center gap-1 shrink-0">
            <IconButton size={isTouch()?'md':'sm'} touch={isTouch()} icon="copy" disabled={!data()} busy={copying()}
              label="复制 Markdown" hint="复制 Markdown 报告" onPress={copyMarkdown}/>
            <IconButton size={isTouch()?'md':'sm'} touch={isTouch()} icon="close" disabled={ruleSaving()} label="关闭复盘" onPress={handleClose}/>
          </Toolbar>
        </View>
      </View>
    </If>

    <View class={p.compact()?'px-4 pb-2':'pb-2'} style={p.compact()?undefined:dialogStyles.body}>
      <AppTabs variant="segmented" equal={p.compact()} align={p.compact()?'stretch':undefined}
        orientation="horizontal" accessibilityLabel="复盘视图切换">
        <AppTab label="概览" selected={tab()==='overview'} onPress={()=>{hapticSelection();tab.set('overview');}}/>
        <AppTab label="命令热点" selected={tab()==='commands'} onPress={()=>{hapticSelection();tab.set('commands');}}/>
      </AppTabs>
    </View>

    <AppScroll class="flex-1" style={{minHeight:0}} keyboardShouldPersistTaps={p.compact()?'handled':undefined}>
      <View class={p.compact()?`px-4 pt-2 pb-5 ${layoutSpace.sectionGapMobile}`:'pt-2 pb-5'} style={p.compact()?undefined:dialogStyles.body}>
        <If when={p.compact() && canSaveRule() && !ruleOpen()}>
          <View class="flex-row items-center justify-between gap-2">
            <Action variant="tonal" size={isTouch()?'md':'sm'} touch={isTouch()} leadingIcon="skill" label="保存为复盘规则"
              onPress={openRuleEditor}/>
          </View>
        </If>

        <If when={!ruleOpen() ? savedRule() : null}>
          {saved=><View testID="retro-rule-saved-banner"
            class={cardClass(p.compact(),'flex-row flex-wrap items-center justify-between gap-2')}
            style={cardStyle(p.compact())}>
            <View class="flex-1 flex-row items-center gap-2" style={{minWidth:180}}>
              <View class="shrink-0"><StatusDot tone="success"/></View>
              <Text class={`flex-1 ${typeClass.caption} text-foreground`} style={{minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
                {'已保存为复盘规则: '+saved().title}
              </Text>
            </View>
            <If when={!!p.onOpenRepoMemory && !!memoryRoot()}>
              <Action variant="subtle" size={isTouch()?'md':'sm'} compact={!isTouch()} touch={isTouch()} label="查看仓库记忆"
                onPress={()=>p.onOpenRepoMemory?.(memoryRoot(),'active')}/>
            </If>
          </View>}
        </If>

        <If when={ruleOpen() && canSaveRule()}>
          <View testID="retro-save-rule-card" class={cardClass(p.compact(),layoutSpace.cardGap)} style={cardStyle(p.compact())}>
            <View class="flex-row items-center justify-between gap-2">
              <Text role="header" accessibilityLevel={3} class={`${typeClass.heading} text-foreground`}>
                保存为复盘规则
              </Text>
              <IconButton size={isTouch()?'md':'sm'} compact={!isTouch()} touch={isTouch()} icon="close" label="收起保存表单" disabled={ruleSaving()} onPress={()=>ruleOpen.set(false)}/>
            </View>
            <Text class={captionClass}>
              规则将写入当前仓库记忆并关联本会话，后续协调员分析会自动引用。
            </Text>
            <View class="flex-row flex-wrap items-center gap-3">
              <View class="gap-1">
                <Text class="text-foreground" style={dialogStyles.label}>记忆分类</Text>
                <AppSelect compact accessibilityLabel="复盘规则分类"
                  disabled={ruleSaving()}
                  items={[...RETRO_RULE_KIND_ITEMS]}
                  value={ruleKind()}
                  minWidth={136}
                  onChange={e=>{
                    const val=String(e.value??'workflow') as RepoMemoryKind;
                    ruleKind.set(val);
                  }}/>
              </View>
              <View class="flex-1 gap-1" style={{minWidth:160}}>
                <Text class="text-foreground" style={dialogStyles.label}>标签（可选）</Text>
                <AppInput autoCorrect={false} spellCheck={false} accessibilityLabel="复盘规则标签" placeholder="例如 retrospective, pitfall"
                  readonly={ruleSaving()}
                  value={ruleTags()} onChange={e=>ruleTags.set(e.value)}/>
              </View>
            </View>
            <View class="gap-1">
              <Text class="text-foreground" style={dialogStyles.label}>规则标题</Text>
              <AppInput accessibilityLabel="复盘规则标题" placeholder="简明概括本次复盘沉淀的经验或约束"
                readonly={ruleSaving()}
                value={ruleTitle()} onChange={e=>ruleTitle.set(e.value)}/>
            </View>
            <View class="gap-1">
              <Text class="text-foreground" style={dialogStyles.label}>规则内容</Text>
              <AppInput multiline accessibilityLabel="复盘规则内容" placeholder="记录根因、约束和后续预防措施…"
                readonly={ruleSaving()}
                value={ruleBody()} onChange={e=>ruleBody.set(e.value)}
                style={{minHeight:120,maxHeight:240}}/>
            </View>
            <View class={nestedItemClass(p.compact())} style={nestedItemStyle(p.compact())}>
              <AppSwitch accessibilityLabel="置顶复盘规则" checked={rulePinned()} disabled={ruleSaving()} onChange={e=>rulePinned.set(e.checked)}>
                <Text class={`flex-1 ${typeClass.label} text-foreground`} style={{minWidth:0}}>
                  置顶规则（自动注入子任务上下文）
                </Text>
              </AppSwitch>
            </View>
            <If when={!!ruleError()}>
              <Text testID="retro-save-rule-error" accessibilityLiveRegion="polite" class={`${typeClass.caption} text-destructive`}>
                {ruleError()}
              </Text>
            </If>
            <View style={dialogStyles.actions}>
              <Action variant="ghost" size={isTouch()?'md':'sm'} touch={isTouch()} label="取消" disabled={ruleSaving()} onPress={()=>ruleOpen.set(false)}/>
              <Action variant="primary" size={isTouch()?'md':'sm'} touch={isTouch()} label="保存规则"
                busy={ruleSaving()} busyLabel="保存中" disabled={ruleSaving()}
                onPress={()=>void saveRetroRule()}/>
            </View>
          </View>
        </If>

        <If when={showInitialSkeleton()}>
          <RetrospectiveLoadingSkeleton tab={tab} compact={p.compact}/>
        </If>
        <If when={fetched.error() && !data()}>
          {err=><View class={p.compact()?`${layoutSpace.cardPadMobile} gap-2`:`${layoutSpace.cardPadDesktop} rounded-[10px] bg-destructive/10 gap-2`}
            style={p.compact()?mobileMinimalCardSurface({tone:'danger'}):{borderWidth:1,borderColor:color.tintDangerBorder}}>
            <Text accessibilityLiveRegion="polite" class={`${typeClass.label} text-destructive`}>{formatAccessError(err())}</Text>
            <View class="flex-row"><Action size={isTouch()?'md':'sm'} centered touch={isTouch()} label="重试" busy={fetched.loading()} busyLabel="正在读取复盘" onPress={()=>fetched.refetch()}/></View>
          </View>}
        </If>
        <If when={data()}>
          {d=><>
            <If when={tab()==='overview'}><OverviewTab data={d} compact={p.compact}/></If>
            <If when={tab()==='commands'}><CommandsTab data={d} compact={p.compact}/></If>
          </>}
        </If>
      </View>
    </AppScroll>
  </View>;
}

/** Modal dialog/sheet presenting session retrospective metrics, timelines, and command hotspots. */
export function RetrospectiveDialog(p:{
  target:()=>RetroTarget|null;
  request:RequestFn;
  compact:()=>boolean;
  viewportWidth:()=>number;
  readOnly?:()=>boolean;
  onMemorySaved?:(memory:RepoMemory)=>void;
  onOpenRepoMemory?:(root:string,tab?:RepoMemoryTab)=>void;
  onSavingChange?:(saving:boolean)=>void;
  onClose:()=>void;
}){
  const retained=createRetainedValue(p.target);
  const isOpen=()=>Boolean(p.target());
  const mounted=computed(()=>Boolean(retained.value()));
  const ruleSaving=linkedSignal(()=>{
    void mounted();
    void p.compact();
    return false;
  });
  const effectiveSaving=computed(()=>isOpen() && ruleSaving());
  let lastReportedSaving=false;
  function reportSaving(next:boolean){
    if(next===lastReportedSaving)return;
    lastReportedSaving=next;
    untracked(()=>p.onSavingChange?.(next));
  }
  effect(()=>{
    reportSaving(effectiveSaving());
  });
  cleanup(()=>{
    reportSaving(false);
  });
  const cardWidth=()=>Math.min(960,Math.max(320,p.viewportWidth()-40));
  const content=()=><If when={retained.value()}>
    {target=><RetrospectiveContent
      target={target}
      request={p.request}
      compact={p.compact}
      readOnly={p.readOnly}
      onMemorySaved={p.onMemorySaved}
      onOpenRepoMemory={p.onOpenRepoMemory}
      saving={ruleSaving}
      onClose={p.onClose}/>}
  </If>;

  return <If when={p.compact()} else={
    <AppDialog open={isOpen()} accessibilityLabel="会话复盘" padding={space.xl}
      closeOnEscape={!ruleSaving()} closeOnBackdropPress={!ruleSaving()}
      onOpenChange={e=>{if(!e.open && !ruleSaving())p.onClose();}}
      onClose={retained.clear}
      cardStyle={{width:cardWidth(),maxWidth:'100%',height:'84%',maxHeight:740,overflow:'hidden',flexDirection:'column'}}>
      {content()}
    </AppDialog>
  }>
    <AppSheet side="right" fullScreen surface="canvas" open={isOpen()} accessibilityLabel="会话复盘"
      closeOnEscape={!ruleSaving()} closeOnBackdropPress={!ruleSaving()}
      onOpenChange={e=>{if(!e.open && !ruleSaving())p.onClose();}}
      onClose={retained.clear}>
      {content()}
    </AppSheet>
  </If>;
}
