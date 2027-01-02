import {computed,linkedSignal,platform,reduceMotion,signal,Text,View} from 'nsh';
import {Button,Pagination} from 'nsh/base';
import {Bar,Grid,Plot,PlotAxis,type PlotMotion,type Scale} from 'nsh/base/plot';
import {
  Action,AppProgress,AppTab,AppTabs,Collapsible,Glyph,captionClass,chatType,controlMetrics,elevatedShadow,focusRingClass,
  formatDuration,hapticSelection,layoutSpace,mobileControlMetrics,mobileMinimalCardSurface,motion,pressTransition,spring,tabular,typeClass,
  type SemanticTone
} from '../../shared/ui';
import {hasNonWorktreeWorkspace,taskWorkspaceLabel,type TaskWorkspace} from '../../shared/tasks';
import {TaskWorkspaceBadge,workspaceBadgeMeta} from './inspectorShared';
import {TokenCost,hasCachedWriteTokens,hasThoughtTokens,type TokenPrices,type TotalSource} from './TokenCost';

export type TokenRole='lead'|'worker'|'build'|'review'|'predict'|'router';
export type {TotalSource};
export type CacheInclusion='included'|'excluded'|'unknown';
export type ThreadTotal={
  input?:number;
  cached?:number;
  output?:number;
  thought?:number;
  total?:number;
};
export type TokenCounts={
  recorded:boolean;
  records:number;
  total:number|null;
  input:number|null;
  cached:number|null;
  uncached:number|null;
  output:number|null;
  thought?:number|null;
  cachedWrite?:number|null;
  unincludedThought?:number|null;
  cacheHitRate:number|null;
  totalSource?:TotalSource|null;
  pairedCacheHitRate?:number|null;
  knownTotal?:number|null;
  knownInput?:number|null;
  knownCached?:number|null;
  knownUncached?:number|null;
  knownOutput?:number|null;
  knownThought?:number|null;
  knownCachedWrite?:number|null;
  knownUnincludedThought?:number|null;
  recordedRecords?:number;
  missingRecords?:number;
  snapshotRecords?:number;
  legacyRecords?:number;
  unrecoverableRawRecords?:number;
  ambiguousCacheRecords?:number;
  inputRecords?:number;
  cachedRecords?:number;
  uncachedRecords?:number;
  outputRecords?:number;
  totalRecords?:number;
  thoughtRecords?:number;
  cachedWriteRecords?:number;
  cancelledNoUsageRecords?:number;
};
type Counts=TokenCounts;
type Context={used:number;size:number;source:'estimated'|'reported'|null};
type Task=Counts & {taskId:string;taskTitle:string|null;workspace?:TaskWorkspace|null};
type Attempt=Counts & {
  role:TokenRole;
  taskId:string|null;
  attempt:string|null;
  contextUsage:Context|null;
  threadTotal?:ThreadTotal|null;
};
type Model={provider:string|null;model:string|null};
type ModelRow=Counts & Model;
type WorkspaceRow=Counts & {workspace:TaskWorkspace};
type Point=Attempt & Model & {
  at:number;
  offsetMs:number;
  source:'coordinator_call'|'coordinator_analysis'|'usage'|'worker_context_rollover'|'usage_snapshot'|'missing';
  tokenSource:'thread_delta'|'thread_delta_snapshot'|'response'|null;
  cacheInclusion?:CacheInclusion|null;
  thoughtInOutput?:boolean|null;
  cachedWriteInInput?:boolean|null;
  legacyCompat?:boolean;
  unrecoverableRaw?:boolean;
};
type Breakdown={
  summary:Counts;
  byRole:(Counts & {role:TokenRole})[];
  byTask:Task[];
  byAttempt:Attempt[];
  byModel:ModelRow[];
  byWorkspace?:WorkspaceRow[];
  timeline:Point[];
};
export type RetroTokens={
  recorded:boolean;
  input:number;
  cached:number;
  output:number;
  total?:number|null;
  cacheHitRate:number;
  breakdown?:Breakdown|null;
};

type Metric='total'|'input'|'cached'|'uncached'|'output'|'cacheHitRate';
const metrics:Array<{key:Metric;label:string}>=[
  {key:'total',label:'总量'},{key:'input',label:'输入'},{key:'cached',label:'缓存读取'},
  {key:'uncached',label:'非缓存输入'},{key:'output',label:'输出'},{key:'cacheHitRate',label:'命中率'}
];

function workspaceProgressTone(workspace:TaskWorkspace):SemanticTone{
  if(workspace==='canvas')return 'lead';
  if(workspace==='direct')return 'warning';
  if(workspace==='readonly')return 'muted';
  return 'default';
}

export function roleLabel(role:TokenRole){
  if(role==='lead')return '协调员';
  if(role==='build')return '候选整合';
  if(role==='review')return '候选审查';
  if(role==='predict')return '输入预测';
  if(role==='router')return '意图路由';
  return '子任务';
}

function percent(rate:number|null|undefined){
  if(rate==null)return '未知';
  if(rate>0 && rate<0.001)return '<0.1%';
  return Math.round(rate*1000)/10+'%';
}

export function hasPairedFallback(row?:TokenCounts|null):row is TokenCounts & {pairedCacheHitRate:number}{
  return !!row && row.cacheHitRate==null && row.pairedCacheHitRate!=null;
}

function coverageCounts(row:Counts){
  const missing=row.missingRecords??(row.recordedRecords!=null?Math.max(0,row.records-row.recordedRecords):0);
  const snapshots=row.snapshotRecords??0;
  const recorded=row.recordedRecords??Math.max(0,row.records-missing);
  return {recorded,missing,snapshots};
}

export function coverageDetail(row:TokenCounts,flat=false,prefix='已报 '):string{
  const {recorded,missing,snapshots}=coverageCounts(row);
  if(missing<=0 && snapshots<=0)return '';
  const notes:string[]=[];
  if(snapshots>0)notes.push('含 '+snapshots+' 条中断快照');
  if(missing>0)notes.push('缺 '+missing+' 条');
  const base=prefix+recorded+'/'+row.records+' 条';
  if(!notes.length)return base;
  return flat?base+'，'+notes.join('，'):base+'（'+notes.join('，')+'）';
}

function pairedHitDetail(row:Counts):string{
  if(!hasPairedFallback(row))return '';
  const parts=['配对命中率 '+percent(row.pairedCacheHitRate)];
  if(row.knownCached!=null)parts.push('已知缓存读取 '+(row.cached==null?row.knownCached+'+':row.knownCached));
  if(row.cachedRecords!=null)parts.push(row.cachedRecords+'/'+row.records+' 条');
  return parts.join('，');
}

function totalSourceLabel(source?:TotalSource|null):string{
  if(source==='reported')return 'CLI 上报';
  if(source==='legacy_derived')return '历史兼容推导 (input+output)';
  if(source==='mixed')return '混合 (CLI 上报 + 历史推导)';
  return '';
}

function totalSourceShort(source?:TotalSource|null):string{
  if(source==='reported')return 'CLI 上报';
  if(source==='legacy_derived')return '历史估算';
  if(source==='mixed')return '含历史估算';
  return '';
}

export function compactCompatDetail(row?:TokenCounts|null):string{
  if(!row)return '';
  const notes:string[]=[];
  const legacy=row.legacyRecords??0;
  const unrec=row.unrecoverableRawRecords??0;
  const amb=row.ambiguousCacheRecords??0;
  if(legacy>0 && unrec===legacy){
    notes.push('历史兼容估算 '+legacy+' 条（原始不可恢复）');
  }else{
    if(legacy>0)notes.push('历史兼容 '+legacy+' 条');
    else if(row.totalSource==='legacy_derived')notes.push('历史兼容估算');
    else if(row.totalSource==='mixed')notes.push('含历史估算');
    if(unrec>0)notes.push('原始不可恢复 '+unrec+' 条');
  }
  if(amb>0)notes.push('模糊缓存 '+amb+' 条');
  return notes.join('，');
}

function knownSubsetDetail(row:Counts):string{
  const parts:string[]=[];
  const coverage=coverageDetail(row,true);
  const {recorded}=coverageCounts(row);
  if(coverage)parts.push(coverage);
  if(row.total==null && row.knownTotal!=null)parts.push('已知总量 '+row.knownTotal+'+');
  if(row.input==null && row.knownInput!=null)parts.push('已知输入 '+row.knownInput+'+');
  if(row.uncached==null && row.knownUncached!=null)parts.push('已知非缓存输入 '+row.knownUncached+'+');
  if(row.output==null && row.knownOutput!=null)parts.push('已知输出 '+row.knownOutput+'+');
  const paired=hasPairedFallback(row);
  if(paired)parts.push('配对命中率 '+percent(row.pairedCacheHitRate));
  if(paired || (row.cached==null && row.knownCached!=null)){
    if(row.knownCached!=null)parts.push('已知缓存读取 '+row.knownCached+'+');
    if(row.cachedRecords!=null && (!coverage || row.cachedRecords!==recorded)){
      parts.push((coverage?'缓存 ':'')+row.cachedRecords+'/'+row.records+' 条');
    }
  }
  if(row.thought==null && row.knownThought!=null && row.knownThought>0){
    parts.push('已知思考 '+row.knownThought+'+');
  }
  if(row.cachedWrite==null && row.knownCachedWrite!=null && row.knownCachedWrite>0){
    parts.push('已知缓存写入 '+row.knownCachedWrite+'+');
  }
  const compat=compactCompatDetail(row);
  if(compat)parts.push(compat);
  return parts.join('，');
}

function share(row:Counts,summary:Counts){
  return row.total!=null && summary.total!=null && summary.total>0?row.total/summary.total:null;
}

function metricValue(row:Counts,key:Metric){
  return key==='cacheHitRate'?percent(row.cacheHitRate):String(row[key]??'未知');
}

function knownMetricValue(row:Counts,key:Metric):number|null{
  if(key==='total')return row.knownTotal??null;
  if(key==='input')return row.knownInput??null;
  if(key==='cached')return row.knownCached??null;
  if(key==='uncached')return row.knownUncached??null;
  if(key==='output')return row.knownOutput??null;
  if(key==='cacheHitRate')return hasPairedFallback(row)?row.pairedCacheHitRate:null;
  return null;
}

function metricKnownFallback(row:Counts,key:Metric):string{
  if(row[key]!=null){
    if(key==='total' && row.totalSource)return totalSourceShort(row.totalSource);
    return '';
  }
  const known=knownMetricValue(row,key);
  if(known==null)return '';
  if(key==='cacheHitRate')return '配对 '+percent(known);
  if(key==='total'){
    const {recorded,missing,snapshots}=coverageCounts(row);
    const suffix=missing>0 || snapshots>0?' ('+recorded+'/'+row.records+' 条)':'';
    const src=row.totalSource?' · '+totalSourceShort(row.totalSource):'';
    return '已知 '+fmtTokens(known)+'+'+suffix+src;
  }
  return '已知 '+fmtTokens(known)+'+';
}

function displayTotal(row:Counts):string{
  if(row.total!=null)return String(row.total);
  if(row.knownTotal!=null)return '已知 '+fmtTokens(row.knownTotal)+'+';
  return '未知';
}

function metricHighlight(row:Counts,key:Metric):string{
  if(row[key]!=null)return metricValue(row,key);
  return metricKnownFallback(row,key) || '未知';
}

function metricSortValue(row:Counts,key:Metric):number|null{
  return row[key]??knownMetricValue(row,key);
}

function thoughtSubLabel(row:Counts):string{
  const notes:string[]=[];
  if(row.thought==null && row.knownThought!=null && row.knownThought>0){
    notes.push('已知 '+fmtTokens(row.knownThought)+'+');
  }
  if(row.unincludedThought!=null){
    notes.push(row.unincludedThought>0?'独立于输出 '+fmtTokens(row.unincludedThought):'已含于输出');
  }else if(row.knownUnincludedThought!=null && row.knownUnincludedThought>0){
    notes.push('已知独立 '+fmtTokens(row.knownUnincludedThought)+'+');
  }else{
    notes.push('归属不明');
  }
  return notes.join(' · ');
}

function extraBreakdownText(row:Counts,thoughtInOutput?:boolean|null):string{
  const extras:string[]=[];
  if(hasThoughtTokens(row)){
    const val=row.thought!=null?String(row.thought):row.knownThought!=null?'已知 '+row.knownThought+'+':'未知';
    const inclusion=thoughtInOutput===true?'，含于输出'
      :thoughtInOutput===false?'，独立于输出'
      :row.unincludedThought!=null && row.unincludedThought>0?'，独立 '+row.unincludedThought
      :row.unincludedThought===0?'，含于输出'
      :'，归属不明';
    extras.push('思考 '+val+'（不重计'+inclusion+'）');
  }
  if(hasCachedWriteTokens(row)){
    const val=row.cachedWrite!=null?String(row.cachedWrite):row.knownCachedWrite!=null?'已知 '+row.knownCachedWrite+'+':'未知';
    extras.push('缓存写入 '+val+'（不重计）');
  }
  return extras.join(' / ');
}

function usage(row:Counts,thoughtInOutput?:boolean|null){
  const base=metrics.map(m=>m.label+' '+metricValue(row,m.key)).join(' / ');
  const extra=extraBreakdownText(row,thoughtInOutput);
  const full=extra?base+' / '+extra:base;
  const detail=knownSubsetDetail(row);
  return detail?full+'（'+detail+'）':full;
}

function cachedWriteSubLabel(row:Counts):string{
  return row.cachedWrite==null && row.knownCachedWrite!=null
    ? '已知 '+fmtTokens(row.knownCachedWrite)+'+'
    : '独立分项';
}

export function fmtTokens(n:number|null|undefined){
  if(n==null)return '未知';
  if(n>=1_000_000)return (n/1_000_000).toFixed(2)+'M';
  if(n>=1000)return (n/1000).toFixed(1)+'k';
  return String(n);
}

export function tokenCard(tokens?:RetroTokens|null){
  const summaryRow=tokens?.breakdown?.summary??null;
  if(summaryRow){
    if(!summaryRow.recorded){
      const cancelled=summaryRow.cancelledNoUsageRecords??0;
      return {value:'未记录',sub:cancelled>0?'已忽略 '+cancelled+' 次无用量取消':''};
    }
    const total=summaryRow.total;
    const knownTotal=summaryRow.knownTotal??null;
    const hit=hasPairedFallback(summaryRow)
      ? '缓存命中 未知（配对 '+percent(summaryRow.pairedCacheHitRate)+'）'
      : '缓存命中 '+percent(summaryRow.cacheHitRate);
    const outputText=summaryRow.output!=null
      ? '输出 '+fmtTokens(summaryRow.output)
      : summaryRow.knownOutput!=null
        ? '已知输出 '+fmtTokens(summaryRow.knownOutput)+'+'
        : '输出 未知';
    const coverage=total==null?coverageDetail(summaryRow):'';
    const compat=compactCompatDetail(summaryRow);
    return {
      value:total!=null?fmtTokens(total):knownTotal!=null?'已知 '+fmtTokens(knownTotal)+'+':'未知',
      sub:[coverage,compat,hit,outputText].filter(Boolean).join(' / ')
    };
  }
  if(!tokens?.recorded){
    return {value:'未记录',sub:''};
  }
  const legacyTotal=tokens.total??null;
  return {
    value:legacyTotal!=null?'已知 '+fmtTokens(legacyTotal)+'+':'未知',
    sub:[
      '旧版汇总',
      tokens.input>0?'缓存命中 '+percent(tokens.cacheHitRate):'缓存命中 未知',
      tokens.output!=null?'输出 '+fmtTokens(tokens.output):'输出 未知'
    ].filter(Boolean).join(' / ')
  };
}

function fallback(tokens?:RetroTokens|null){
  const cancelled=tokens?.breakdown?.summary?.cancelledNoUsageRecords??0;
  if(!tokens?.recorded){
    return cancelled>0
      ? '本次会话未记录 Token 用量（已忽略 '+cancelled+' 次未产生用量的取消）。'
      : '本次会话未记录 Token 用量。';
  }
  return '旧版仅有汇总，无法恢复逐轮原始数据。总量 '+(tokens.total!=null?'已知 '+tokens.total+'+':'未知')+
    ' / 输入 '+(tokens.input??'未知')+' / 缓存读取 '+(tokens.cached??'未知')+
    ' / 输出 '+(tokens.output??'未知')+' / 命中率 '+percent(tokens.cacheHitRate);
}

function summaryNote(row:Counts){
  const cancelled=row.cancelledNoUsageRecords??0;
  const cancelledText=cancelled>0?'已忽略 '+cancelled+' 次未产生用量的取消。':'';
  if(!row.recorded)return '本次会话未报告 Token 用量，仅有执行或上下文记录。'+cancelledText;
  const parts=['总量严格采用后端统计（优先 CLI 上报），思考与缓存写入仅作分项展示、不重复计入总量。输入在缓存包含关系明确时含缓存读取，缺失或包含不明项显示为未知。'];
  if(row.totalSource)parts.push('总量来源：'+totalSourceLabel(row.totalSource)+'。');
  const coverage=coverageDetail(row);
  if(coverage)parts.push('记录覆盖：'+coverage+'。');
  if((row.legacyRecords??0)>0)parts.push('含 '+row.legacyRecords+' 条历史兼容记录。');
  if((row.unrecoverableRawRecords??0)>0)parts.push('含 '+row.unrecoverableRawRecords+' 条原始 CLI 数据不可恢复记录。');
  if((row.ambiguousCacheRecords??0)>0)parts.push('含 '+row.ambiguousCacheRecords+' 条缓存包含关系不明记录（未向输入累加缓存）。');
  const detail=pairedHitDetail(row);
  if(detail)parts.push('已上报明确配对缓存子集：'+detail+'。');
  if(cancelledText)parts.push(cancelledText);
  return parts.join('');
}

function modelLabel(model:Model){
  return (model.provider??'服务商未知')+' / '+(model.model??'模型未知');
}

function summaryHeaderBadge(summary:Counts):string{
  const {missing,snapshots}=coverageCounts(summary);
  const notes:string[]=[];
  if(snapshots>0)notes.push(snapshots+' 快照');
  if(missing>0)notes.push('缺 '+missing+' 条');
  if((summary.ambiguousCacheRecords??0)>0)notes.push(summary.ambiguousCacheRecords+' 模糊缓存');
  if((summary.legacyRecords??0)>0)notes.push(summary.legacyRecords+' 历史兼容');
  else if(summary.totalSource==='legacy_derived')notes.push('历史估算');
  return summary.records+' 条记录'+(notes.length?'（'+notes.join('，')+'）':'');
}

function taskLabel(task:Task){
  return task.taskTitle?task.taskTitle.replace(/[\r\n]+/g,' ')+' ('+task.taskId+')':task.taskId;
}

function attemptLabel(row:Attempt,tasks:Map<string,string>){
  const owner=row.taskId?(tasks.get(row.taskId)??row.taskId):roleLabel(row.role);
  return owner+' / 轮次 '+(row.attempt??'未知');
}

function contextLabel(context:Context|null){
  if(!context)return '上下文窗口占用：未记录';
  const source=context.source==='estimated'?'估算':context.source==='reported'?'上报':'来源未知';
  return '上下文窗口占用 '+context.used+' / '+context.size+' ('+percent(context.used/context.size)+'，'+source+'，非消耗)';
}

function threadTotalLabel(threadTotal?:ThreadTotal|null):string{
  if(!threadTotal)return '';
  const parts:string[]=[];
  if(threadTotal.total!=null)parts.push('总量 '+threadTotal.total);
  if(threadTotal.input!=null)parts.push('输入 '+threadTotal.input);
  if(threadTotal.cached!=null)parts.push('缓存读取 '+threadTotal.cached);
  if(threadTotal.output!=null)parts.push('输出 '+threadTotal.output);
  if(threadTotal.thought!=null && threadTotal.thought>0)parts.push('思考 '+threadTotal.thought);
  if(!parts.length)return '';
  return '线程累计（只读快照，不计入消耗加总）：'+parts.join(' / ');
}

const sourceLabels:Record<Point['source'],string>={
  coordinator_call:'协调员调用',
  coordinator_analysis:'分析汇总',
  usage:'用量记录',
  worker_context_rollover:'上下文重开提取',
  usage_snapshot:'中断快照',
  missing:'用量缺报'
};
const tokenSourceLabels:Record<Exclude<Point['tokenSource'],null>,string>={
  thread_delta:'线程增量',
  thread_delta_snapshot:'中断快照增量',
  response:'单次响应'
};
function sourceLabel(point:Point){
  const method=point.tokenSource?tokenSourceLabels[point.tokenSource]:null;
  const totalTag=point.totalSource==='reported'?'CLI 上报总量'
    :point.totalSource==='legacy_derived'?'历史推导总量'
    :null;
  const cacheTag=point.cacheInclusion==='unknown'?'缓存包含不明':null;
  const compatTag=point.legacyCompat
    ?(point.unrecoverableRaw?'历史兼容（原始不可恢复）':'历史兼容')
    :point.unrecoverableRaw
      ?'原始数据不可恢复'
      :null;
  return [
    sourceLabels[point.source],
    method,
    totalTag,
    cacheTag,
    compatTag,
    point.provider??'服务商未知',
    point.model??'模型未知'
  ].filter(Boolean).join(' / ');
}

export function tokenMarkdown(tokens?:RetroTokens|null){
  const b=tokens?.breakdown;
  const lines=['## Token 分析'];
  if(!b?.summary.records)return lines.concat(fallback(tokens)).join('\n');
  const tasks=new Map<string,string>();
  lines.push('- 总览 ('+b.summary.records+' 条记录) '+usage(b.summary),'- '+summaryNote(b.summary),'','### 角色占比');
  for(const r of b.byRole)lines.push('- '+roleLabel(r.role)+' '+percent(share(r,b.summary))+' / '+usage(r));
  if(b.byWorkspace?.length){
    lines.push('','### 工作区占比');
    for(const w of b.byWorkspace){
      lines.push('- '+taskWorkspaceLabel(w.workspace)+' '+percent(share(w,b.summary))+' / '+usage(w));
    }
  }
  if(b.byTask.length){
    lines.push('','### 任务消耗');
    for(const t of b.byTask){
      const label=taskLabel(t);
      tasks.set(t.taskId,label);
      lines.push('- '+label+(t.workspace?' ['+taskWorkspaceLabel(t.workspace)+']':'')+' / '+usage(t));
    }
  }
  if(b.byModel.length){
    lines.push('','### 模型消耗');
    for(const m of b.byModel){
      lines.push('- '+modelLabel(m)+' ('+m.records+' 条记录) / '+usage(m));
    }
  }
  lines.push('','### 执行轮次');
  for(const r of b.byAttempt){
    const tt=threadTotalLabel(r.threadTotal);
    lines.push('- '+attemptLabel(r,tasks)+' ('+r.records+' 条记录) / '+usage(r)+' / '+contextLabel(r.contextUsage)+(tt?' / '+tt:''));
  }
  lines.push('','### 调用增量与上下文趋势','上下文窗口占用与线程累计均为只读快照，不计入单轮消耗加总。');
  for(const point of b.timeline){
    const tt=threadTotalLabel(point.threadTotal);
    lines.push(
      '- +'+point.offsetMs+' ms / '+attemptLabel(point,tasks)+' / '+sourceLabel(point),
      '  - 单轮消耗：'+usage(point,point.thoughtInOutput)+' / '+contextLabel(point.contextUsage)+(tt?' / '+tt:'')
    );
  }
  return lines.join('\n');
}

const nestedItemClass=(compact:boolean)=>compact
  ? `${layoutSpace.rowPad} gap-1`
  : `${layoutSpace.rowPad} rounded-lg bg-sidebar/55 border border-border/70 gap-1`;
const nestedItemStyle=(compact:boolean)=>compact?mobileMinimalCardSurface({level:'inset'}):undefined;

function TaskUsage(p:{tasks:()=>Task[];compact:()=>boolean}){
  const sort=signal<{key:Metric;descending:boolean}>({key:'total',descending:true});
  const mixedWorkspace=computed(()=>hasNonWorktreeWorkspace(p.tasks().map(t=>({workspace:t.workspace??undefined}))));
  const rows=computed(()=>{
    const {key,descending}=sort();
    return [...p.tasks()].sort((a,b)=>{
      const x=metricSortValue(a,key),y=metricSortValue(b,key);
      if(x==null || y==null)return Number(x==null)-Number(y==null);
      return descending?y-x:x-y;
    });
  });
  return <If when={p.tasks().length>0} else={<Text class={captionClass}>暂无任务用量</Text>}>
    <View class="gap-2">
      <View class="flex-row flex-wrap items-center gap-2">
        <Text class={captionClass}>{sort().descending?'降序排列':'升序排列'}</Text>
        <Each of={metrics} key="index">{m=>
          <Action size={!platform.desktop?'md':'sm'} centered touch={!platform.desktop} variant="ghost"
            selected={sort().key===m().key} label={m().label}
            accessibilityLabel={sort().key===m().key?m().label+(sort().descending?' 降序':' 升序'):undefined}
            onPress={()=>sort.set({key:m().key,descending:sort().key!==m().key || !sort().descending})}/>
        }</Each>
      </View>
      <Each of={rows()} key={t=>t.taskId}>{task=>
        <View class={nestedItemClass(p.compact())} style={nestedItemStyle(p.compact())}>
          <View class="flex-row flex-wrap items-center justify-between gap-2">
            <View class="flex-1 flex-row flex-wrap items-center gap-2" style={{minWidth:0}}>
              <Text class="text-foreground" style={{...chatType.role,minWidth:0,flexShrink:1}}>{taskLabel(task())}</Text>
              <If when={!!task().workspace}>
                <TaskWorkspaceBadge workspace={task().workspace} mixed={mixedWorkspace()}/>
              </If>
            </View>
            <Text class="text-lead-ink" style={{...chatType.role,...tabular}}>{metricHighlight(task(),sort().key)}</Text>
          </View>
          <Text class={captionClass} style={tabular}>{usage(task())}</Text>
        </View>
      }</Each>
    </View>
  </If>;
}

function ModelUsage(p:{models:()=>ModelRow[];compact:()=>boolean;onPricesChange?:(prices:TokenPrices)=>void}){
  return <View class="gap-2">
    <TokenCost byModel={p.models()} compact={p.compact()} onPricesChange={p.onPricesChange}/>
    <If when={p.models().length>0} else={<Text class={captionClass}>暂无模型用量明细</Text>}>
      <View class="gap-2">
        <Each of={p.models()} key={m=>JSON.stringify([m.provider,m.model])}>{model=>
          <View class={nestedItemClass(p.compact())} style={nestedItemStyle(p.compact())}>
            <View class="flex-row flex-wrap justify-between gap-1">
              <Text class="text-foreground" style={{...chatType.role,minWidth:0,flexShrink:1}}>{modelLabel(model())}</Text>
              <Text class="text-lead-ink" style={{...chatType.role,...tabular}}>{displayTotal(model())}</Text>
            </View>
            <Text class={captionClass} style={tabular}>{model().records+' 条记录 / '+usage(model())}</Text>
          </View>
        }</Each>
      </View>
    </If>
  </View>;
}

type ContextRow={
  seq:number;
  point:Point;
  pct:number|null;
  missingPct:number|null;
};

const contextPlotMotion:PlotMotion={
  pointer:spring.snappy,
  enter:{duration:motion.instant,easing:'easeOut'},
  exit:{duration:motion.dismiss,easing:'easeIn'}
};

function TokenTimeline(p:{points:()=>Point[];tasks:()=>Map<string,string>;compact:()=>boolean}){
  const pageNum=signal(1);
  const pageSize=20;
  const totalPages=computed(()=>Math.max(1,Math.ceil(p.points().length/pageSize)));
  const currentPage=computed(()=>Math.min(pageNum(),totalPages()));
  const start=()=>(currentPage()-1)*pageSize;
  const page=computed(()=>p.points().slice(start(),start()+pageSize));
  const end=()=>start()+page().length;
  const hovered=linkedSignal<number|null>(()=>{
    void p.points();
    void currentPage();
    return null;
  });
  const rows=computed<ContextRow[]>(()=>page().map((point,i)=>{
    const ctx=point.contextUsage;
    if(ctx && ctx.size>0){
      const rawPct=(ctx.used*100)/ctx.size;
      return {
        seq:start()+i+1,
        point,
        pct:ctx.used>0?Math.min(100,Math.max(2,rawPct)):0,
        missingPct:null
      };
    }
    return {seq:start()+i+1,point,pct:null,missingPct:3};
  }));
  const hoveredRow=computed(()=>{
    const i=hovered();
    return i==null?null:rows()[i]??null;
  });
  const xScale=computed(():Scale=>({
    type:'band',
    paddingInner:0.2,
    paddingOuter:0.08,
    maxBandWidth:32,
    ...(p.points().length>pageSize && rows().length<pageSize?{bandCount:pageSize}:{})
  }));
  const plotValue=computed(()=>{
    const row=hoveredRow();
    return row
      ? {text:'#'+row.seq+' / '+contextLabel(row.point.contextUsage)}
      : {text:`本页共 ${rows().length} 条记录`};
  });
  return <View class="gap-2">
    <View class="flex-row flex-wrap justify-between items-center gap-2">
      <Text class="text-foreground" style={chatType.role}>上下文趋势</Text>
      <If when={p.points().length>pageSize}>
        <Pagination testID="token-timeline-pagination" compact
          page={currentPage()} totalPages={totalPages()}
          onChange={e=>pageNum.set(e.page)}
          accessibilityLabel="上下文趋势分页"
          previousAccessibilityLabel="上一页"
          nextAccessibilityLabel="下一页"
          class="flex-row items-center gap-2"
          itemClass={`px-2 py-1 rounded-md bg-secondary text-foreground hover:bg-muted active:bg-accent disabled:opacity-45 items-center justify-center ${focusRingClass}`}
          itemStyle={{
            minHeight:platform.desktop?controlMetrics.sm.minHeight:mobileControlMetrics.sm.minHeight,
            fontSize:!platform.desktop?mobileControlMetrics.sm.fontSize:controlMetrics.sm.fontSize,
            fontWeight:500
          }}>
          <Text class={captionClass} style={tabular}>{(start()+1)+'-'+end()+' / '+p.points().length}</Text>
        </Pagination>
      </If>
    </View>
    <If when={page().some(point=>point.contextUsage)} else={<Text class={captionClass}>本页无上下文快照</Text>}>
      <Text class={captionClass}>按记录顺序显示上下文窗口占用率。灰线表示未记录。窗口占用与线程累计均为只读快照，不计入消耗。</Text>
      <View class="rounded-lg bg-secondary/40 border border-border/60 pt-3 pr-3 pb-6" style={{paddingLeft:44}}>
        <Plot testID="token-context-plot"
          data={rows()}
          xScale={xScale()}
          yScale={{type:'linear',domain:[0,100]}}
          interactive
          motion={reduceMotion()?undefined:contextPlotMotion}
          accessibilityLabel="上下文窗口占用率趋势"
          accessibilityValue={plotValue()}
          crossLineClass="w-full bg-accent/55 rounded-sm"
          tooltipPlacement="top"
          tooltipOffset={4}
          onHoverChange={e=>hovered.set(e.index)}
          class={`w-full rounded ${focusRingClass}`}
          style={{height:p.compact()?88:96}}
          tooltipContent={
            <If when={hoveredRow()}>
              {row=><View class="rounded-lg bg-popover border border-border px-3 py-2 gap-1"
                style={{boxShadow:elevatedShadow(),maxWidth:260}}>
                <Text class={`${typeClass.caption} font-medium text-foreground`} style={tabular}>
                  {'#'+row().seq+' +'+formatDuration(row().point.offsetMs)+' / '+attemptLabel(row().point,p.tasks())}
                </Text>
                <Text class={captionClass} style={tabular}>{contextLabel(row().point.contextUsage)}</Text>
              </View>}
            </If>
          }>
          <Grid y={[0,50,100]} class="stroke-border/70"/>
          <PlotAxis placement="left" labelPlacement="outside" tickValues={[0,50,100]}
            format={v=>v+'%'}
            labelClass={`${typeClass.micro} text-muted-foreground pr-2`}
            labelStyle={tabular}/>
          <PlotAxis placement="bottom" labelPlacement="outside" ticks={Math.min(5,Math.max(1,rows().length))}
            format={v=>{const row=rows()[Math.round(v)];return row?'#'+row.seq:null;}}
            labelClass={`${typeClass.micro} text-muted-foreground pt-1`}
            labelStyle={tabular}/>
          <Bar stack="context" value="pct" class="fill-lead-ink"
            cornerRadii={{topLeft:2,topRight:2}} inactiveOpacity={0.45}/>
          <Bar stack="context" value="missingPct" class="fill-muted-foreground/65"
            inactiveOpacity={0.45}/>
        </Plot>
      </View>
    </If>
    <Text class="text-foreground" style={chatType.role}>调用增量</Text>
    <Each of={page()} key="index">{(point,i)=>
      <View class={nestedItemClass(p.compact())} style={nestedItemStyle(p.compact())}>
        <Text class="text-foreground" style={{...chatType.role,...tabular}}>{'#'+(start()+i()+1)+' +'+formatDuration(point().offsetMs)+' / '+attemptLabel(point(),p.tasks())}</Text>
        <Text class={captionClass}>{sourceLabel(point())}</Text>
        <Text class={captionClass} style={tabular}>{'单轮消耗：'+usage(point(),point().thoughtInOutput)}</Text>
        <Text class={captionClass} style={tabular}>{contextLabel(point().contextUsage)}</Text>
        <If when={threadTotalLabel(point().threadTotal)}>
          {label=><Text class={captionClass} style={tabular}>{label()}</Text>}
        </If>
      </View>
    }</Each>
  </View>;
}

function TokenDetails(p:{data:()=>Breakdown;compact:()=>boolean;onPricesChange?:(prices:TokenPrices)=>void}){
  const tab=signal<'tasks'|'runs'|'models'|'calls'>(p.data().byTask.length?'tasks':'runs');
  const tasks=computed(()=>new Map(p.data().byTask.map(t=>[t.taskId,taskLabel(t)])));
  const summary=()=>p.data().summary;
  return <View class={`${p.compact()?'px-4 pb-4':'px-3 pb-3'} pt-3 border-t border-border/60 ${layoutSpace.cardGap}`}>
    <View class="flex-row flex-wrap gap-2">
      <Each of={metrics} key="index">{m=>{
        const sub=()=>metricKnownFallback(summary(),m().key);
        return <View class="flex-1 gap-1" style={{minWidth:88}}>
          <Text class={captionClass}>{m().label}</Text>
          <Text class={`${typeClass.title} text-foreground`} style={tabular}>{metricValue(summary(),m().key)}</Text>
          <If when={!!sub()}>
            <Text class={captionClass} style={tabular}>{sub()}</Text>
          </If>
        </View>;
      }}</Each>
      <If when={hasThoughtTokens(summary())}>
        <View class="flex-1 gap-1" style={{minWidth:104}}>
          <Text class={captionClass}>思考 (不重计)</Text>
          <Text class={`${typeClass.title} text-foreground`} style={tabular}>{summary().thought!=null?String(summary().thought):'未知'}</Text>
          <Text class={captionClass} style={tabular}>{thoughtSubLabel(summary())}</Text>
        </View>
      </If>
      <If when={hasCachedWriteTokens(summary())}>
        <View class="flex-1 gap-1" style={{minWidth:104}}>
          <Text class={captionClass}>缓存写入 (不重计)</Text>
          <Text class={`${typeClass.title} text-foreground`} style={tabular}>{summary().cachedWrite!=null?String(summary().cachedWrite):'未知'}</Text>
          <Text class={captionClass} style={tabular}>{cachedWriteSubLabel(summary())}</Text>
        </View>
      </If>
    </View>
    <Text class={captionClass}>{summaryNote(summary())}</Text>
    <View class="gap-2">
      <Text class="text-foreground" style={chatType.role}>角色占比</Text>
      <Each of={p.data().byRole} key={r=>r.role}>{r=>{
        const ratio=()=>share(r(),summary());
        const detail=()=>{
          const hints:string[]=[];
          const coverage=coverageDetail(r(),true);
          if(coverage)hints.push(coverage);
          const compat=compactCompatDetail(r());
          if(compat)hints.push(compat);
          if(hasPairedFallback(r()))hints.push('配对命中 '+percent(r().pairedCacheHitRate));
          return displayTotal(r())+' / '+percent(ratio())+(hints.length?' ('+hints.join('，')+')':'');
        };
        return <View class="gap-1">
          <View class="flex-row flex-wrap justify-between gap-1">
            <Text class={captionClass}>{roleLabel(r().role)}</Text>
            <Text class={captionClass} style={tabular}>{detail()}</Text>
          </View>
          <If when={ratio()!=null}>
            <AppProgress class="w-full" value={ratio()!*100} accessibilityLabel={roleLabel(r().role)+' Token 占比'}
              tone={r().role==='lead'?'primary':r().role==='worker'?'success':'default'}/>
          </If>
        </View>;
      }}</Each>
    </View>
    <If when={(p.data().byWorkspace?.length??0)>0}>
      <View testID="token-by-workspace" class="gap-2">
        <Text class="text-foreground" style={chatType.role}>工作区占比</Text>
        <Each of={p.data().byWorkspace??[]} key={w=>w.workspace}>{w=>{
          const meta=()=>workspaceBadgeMeta(w().workspace);
          const ratio=()=>share(w(),summary());
          const detail=()=>{
            const hints:string[]=[];
            const coverage=coverageDetail(w(),true);
            if(coverage)hints.push(coverage);
            const compat=compactCompatDetail(w());
            if(compat)hints.push(compat);
            if(hasPairedFallback(w()))hints.push('配对命中 '+percent(w().pairedCacheHitRate));
            return displayTotal(w())+' / '+percent(ratio())+(hints.length?' ('+hints.join('，')+')':'');
          };
          return <View class="gap-1">
            <View class="flex-row flex-wrap items-center justify-between gap-1">
              <View class="flex-row items-center gap-1">
                <If when={meta().icon}>
                  {icon=><Glyph name={icon()} size={12} tone={meta().iconTone??'muted'} animate={false}/>}
                </If>
                <Text class={captionClass}>{meta().label}</Text>
              </View>
              <Text class={captionClass} style={tabular}>{detail()}</Text>
            </View>
            <If when={ratio()!=null}>
              <AppProgress class="w-full" value={ratio()!*100} accessibilityLabel={meta().label+'工作区 Token 占比'}
                tone={workspaceProgressTone(w().workspace)}/>
            </If>
          </View>;
        }}</Each>
      </View>
    </If>
    <AppTabs orientation="horizontal" variant="segmented" equal={p.compact()} accessibilityLabel="Token 明细">
      <AppTab label={p.compact()?'任务':'任务消耗'} accessibilityLabel="任务消耗" selected={tab()==='tasks'} onPress={()=>{hapticSelection();tab.set('tasks');}}/>
      <AppTab label={p.compact()?'轮次':'执行轮次'} accessibilityLabel="执行轮次" selected={tab()==='runs'} onPress={()=>{hapticSelection();tab.set('runs');}}/>
      <AppTab label={p.compact()?'模型':'模型与费用'} accessibilityLabel="模型与费用" selected={tab()==='models'} onPress={()=>{hapticSelection();tab.set('models');}}/>
      <AppTab label={p.compact()?'调用':'调用与上下文'} accessibilityLabel="调用与上下文" selected={tab()==='calls'} onPress={()=>{hapticSelection();tab.set('calls');}}/>
    </AppTabs>
    <If when={tab()==='tasks'}><TaskUsage tasks={()=>p.data().byTask} compact={p.compact}/></If>
    <If when={tab()==='runs'}>
      <View class="gap-2">
        <Each of={p.data().byAttempt} key="index">{run=>
          <View class={nestedItemClass(p.compact())} style={nestedItemStyle(p.compact())}>
            <Text class="text-foreground" style={chatType.role}>{attemptLabel(run(),tasks())}</Text>
            <Text class={captionClass} style={tabular}>{run().records+' 条记录 / '+usage(run())}</Text>
            <Text class={captionClass} style={tabular}>{contextLabel(run().contextUsage)}</Text>
            <If when={threadTotalLabel(run().threadTotal)}>
              {label=><Text class={captionClass} style={tabular}>{label()}</Text>}
            </If>
          </View>
        }</Each>
      </View>
    </If>
    <If when={tab()==='models'}><ModelUsage models={()=>p.data().byModel} compact={p.compact} onPricesChange={p.onPricesChange}/></If>
    <If when={tab()==='calls'}><TokenTimeline points={()=>p.data().timeline} tasks={tasks} compact={p.compact}/></If>
  </View>;
}

export function TokenAnalysis(p:{
  tokens:()=>RetroTokens|null|undefined;
  compact:()=>boolean;
  onPricesChange?:(prices:TokenPrices)=>void;
}){
  const open=signal(false);
  const breakdown=()=>p.tokens()?.breakdown;
  const headerRadius=()=>p.compact()
    ?(open()?'rounded-t-[20px]':'rounded-[20px]')
    :(open()?'rounded-t-[9px]':'rounded-[9px]');
  return <View testID="token-analysis"
    class={p.compact()?'':'rounded-[10px] border border-border bg-card'}
    style={p.compact()?mobileMinimalCardSurface():undefined}>
    <Button expanded={open()} accessibilityLabel="Token 分析" onPress={()=>open.set(!open())}
      class={`flex-row items-center ${p.compact()?'px-4 py-2':layoutSpace.rowPad} ${headerRadius()} gap-2 hover:bg-muted/45 active:bg-accent/60 `+focusRingClass}
      style={{minHeight:40,...pressTransition()}}>
      <Text class="flex-1 text-foreground" style={{...chatType.role,minWidth:0}}>Token 分析</Text>
      <Text class={`shrink-0 ${captionClass}`} style={tabular}>{breakdown()?summaryHeaderBadge(breakdown()!.summary):p.tokens()?.recorded?'仅汇总':'未记录'}</Text>
      <View class="shrink-0"><Glyph name={open()?'chevronDown':'chevronRight'} size={14} tone="muted"/></View>
    </Button>
    <Collapsible open={open()} reveal revealSpring={spring.fluid} content={
      <If when={breakdown()?.summary.records?breakdown():null} else={
        <View class={`${p.compact()?'px-4 pb-4':'px-3 pb-3'} pt-3 border-t border-border/60`}><Text class={captionClass} style={tabular}>{fallback(p.tokens())}</Text></View>
      }>
        {data=><TokenDetails data={data} compact={p.compact} onPricesChange={p.onPricesChange}/>}
      </If>
    }/>
  </View>;
}
