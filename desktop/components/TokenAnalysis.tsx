import {computed,linkedSignal,reduceMotion,signal,Text,View} from 'nsh';
import {Button,Pagination} from 'nsh/base';
import {Bar,Grid,Plot,PlotAxis,type PlotMotion,type Scale} from 'nsh/base/plot';
import {
  Action,AppProgress,AppTab,AppTabs,Collapsible,Glyph,captionClass,chatType,elevatedShadow,focusRingClass,
  formatDuration,layoutSpace,mobileMinimalCardSurface,motion,spring,tabular,typeClass
} from '../../shared/ui';

export type TokenRole='lead'|'worker'|'build'|'review'|'predict';
export type TokenCounts={
  recorded:boolean;
  records:number;
  total:number|null;
  input:number|null;
  cached:number|null;
  uncached:number|null;
  output:number|null;
  cacheHitRate:number|null;
  pairedCacheHitRate?:number|null;
  knownCached?:number|null;
  cachedRecords?:number;
};
type Counts=TokenCounts;
type Context={used:number;size:number;source:'estimated'|'reported'|null};
type Task=Counts & {taskId:string;taskTitle:string|null};
type Attempt=Counts & {role:TokenRole;taskId:string|null;attempt:string|null;contextUsage:Context|null};
type Model={provider:string|null;model:string|null};
type Point=Attempt & Model & {
  at:number;
  offsetMs:number;
  source:'coordinator_call'|'coordinator_analysis'|'usage'|'worker_context_rollover'|'missing';
  tokenSource:'thread_delta'|'response'|null;
};
type Breakdown={
  summary:Counts;
  byRole:(Counts & {role:TokenRole})[];
  byTask:Task[];
  byAttempt:Attempt[];
  byModel:(Counts & Model)[];
  timeline:Point[];
};
export type RetroTokens={
  recorded:boolean;
  input:number;
  cached:number;
  output:number;
  cacheHitRate:number;
  breakdown?:Breakdown|null;
};

type Metric='total'|'input'|'cached'|'uncached'|'output'|'cacheHitRate';
const metrics:Array<{key:Metric;label:string}>=[
  {key:'total',label:'总量'},{key:'input',label:'输入'},{key:'cached',label:'缓存读取'},
  {key:'uncached',label:'非缓存输入'},{key:'output',label:'输出'},{key:'cacheHitRate',label:'命中率'}
];

export function roleLabel(role:TokenRole){
  if(role==='lead')return '协调员';
  if(role==='build')return '候选整合';
  if(role==='review')return '候选审查';
  if(role==='predict')return '输入预测';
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

function pairedHitDetail(row:Counts):string{
  if(!hasPairedFallback(row))return '';
  const parts=['配对命中率 '+percent(row.pairedCacheHitRate)];
  if(row.knownCached!=null)parts.push('已知缓存读取 '+row.knownCached);
  if(row.cachedRecords!=null)parts.push(row.cachedRecords+'/'+row.records+' 条');
  return parts.join('，');
}

function share(row:Counts,summary:Counts){
  return row.total!=null && summary.total!=null && summary.total>0?row.total/summary.total:null;
}

function metricValue(row:Counts,key:Metric){
  return key==='cacheHitRate'?percent(row.cacheHitRate):String(row[key]??'未知');
}

function usage(row:Counts){
  const base=metrics.map(m=>m.label+' '+metricValue(row,m.key)).join(' / ');
  const detail=pairedHitDetail(row);
  return detail?base+'（'+detail+'）':base;
}

function fmtTokens(n:number|null){
  if(n==null)return '未知';
  if(n>=1_000_000)return (n/1_000_000).toFixed(2)+'M';
  if(n>=1000)return (n/1000).toFixed(1)+'k';
  return String(n);
}

export function tokenCard(tokens?:RetroTokens|null){
  const row=tokens?.breakdown?.summary??tokens;
  if(!row?.recorded)return {value:'未记录',sub:''};
  const total='total' in row?row.total:
    row.input!=null && row.output!=null?row.input+row.output:null;
  const hit='total' in row && hasPairedFallback(row)
    ? '缓存命中 未知（配对 '+percent(row.pairedCacheHitRate)+'）'
    : '缓存命中 '+percent(row.cacheHitRate);
  return {
    value:total==null?'数据不完整':fmtTokens(total),
    sub:hit+' / 输出 '+fmtTokens(row.output)
  };
}

function fallback(tokens?:RetroTokens|null){
  if(!tokens?.recorded)return '本次会话未记录 Token 用量。';
  return '旧版仅有汇总，可能缺报。输入 '+(tokens.input??'未知')+' / 缓存读取 '+(tokens.cached??'未知')+
    ' / 输出 '+(tokens.output??'未知')+' / 命中率 '+percent(tokens.cacheHitRate);
}

function summaryNote(row:Counts){
  if(!row.recorded)return '本次会话未报告 Token 用量，仅有执行或上下文记录。';
  const detail=pairedHitDetail(row);
  return '输入已包含缓存读取。缺报的指标显示为未知。'+(detail?'已上报缓存子集：'+detail+'。':'');
}

function taskLabel(task:Task){
  return task.taskTitle?task.taskTitle.replace(/[\r\n]+/g,' ')+' ('+task.taskId+')':task.taskId;
}

function attemptLabel(row:Attempt,tasks:Map<string,string>){
  const owner=row.taskId?(tasks.get(row.taskId)??row.taskId):roleLabel(row.role);
  return owner+' / 轮次 '+(row.attempt??'未知');
}

function contextLabel(context:Context|null){
  if(!context)return '上下文未记录';
  const source=context.source==='estimated'?'估算':context.source==='reported'?'上报':'来源未知';
  return '上下文 '+context.used+' / '+context.size+' ('+percent(context.used/context.size)+'，'+source+')';
}

const sourceLabels:Record<Point['source'],string>={coordinator_call:'协调员调用',coordinator_analysis:'分析汇总',usage:'用量记录',worker_context_rollover:'上下文重开提取',missing:'用量缺报'};
function sourceLabel(point:Point){
  const method=point.tokenSource==='thread_delta'?'线程增量':point.tokenSource==='response'?'单次响应':null;
  return [sourceLabels[point.source],method,point.provider??'服务商未知',point.model??'模型未知'].filter(Boolean).join(' / ');
}

export function tokenMarkdown(tokens?:RetroTokens|null){
  const b=tokens?.breakdown;
  const lines=['## Token 分析'];
  if(!b?.summary.records)return lines.concat(fallback(tokens)).join('\n');
  const tasks=new Map<string,string>();
  lines.push('- 总览 ('+b.summary.records+' 条记录) '+usage(b.summary),'- '+summaryNote(b.summary),'','### 角色占比');
  for(const r of b.byRole)lines.push('- '+roleLabel(r.role)+' '+percent(share(r,b.summary))+' / '+usage(r));
  if(b.byTask.length){
    lines.push('','### 任务消耗');
    for(const t of b.byTask){
      const label=taskLabel(t);
      tasks.set(t.taskId,label);
      lines.push('- '+label+' / '+usage(t));
    }
  }
  lines.push('','### 执行轮次');
  for(const r of b.byAttempt){
    lines.push('- '+attemptLabel(r,tasks)+' ('+r.records+' 条记录) / '+usage(r)+' / '+contextLabel(r.contextUsage));
  }
  lines.push('','### 调用增量与上下文趋势','上下文为窗口快照，不计入消耗。');
  for(const point of b.timeline){
    lines.push('- +'+point.offsetMs+' ms / '+attemptLabel(point,tasks)+' / '+sourceLabel(point),
      '  - '+usage(point)+' / '+contextLabel(point.contextUsage));
  }
  return lines.join('\n');
}

const nestedItemClass=(compact:boolean)=>compact
  ? `${layoutSpace.rowPad} gap-1`
  : `${layoutSpace.rowPad} rounded-lg bg-sidebar/55 border border-border/70 gap-1`;
const nestedItemStyle=(compact:boolean)=>compact?mobileMinimalCardSurface({tone:'muted',radius:14}):undefined;

function TaskUsage(p:{tasks:()=>Task[];compact:()=>boolean}){
  const sort=signal<{key:Metric;descending:boolean}>({key:'total',descending:true});
  const rows=computed(()=>{
    const {key,descending}=sort();
    return [...p.tasks()].sort((a,b)=>{
      const x=a[key],y=b[key];
      if(x==null || y==null)return Number(x==null)-Number(y==null);
      return descending?y-x:x-y;
    });
  });
  return <If when={p.tasks().length>0} else={<Text class={captionClass}>暂无任务用量</Text>}>
    <View class="gap-2">
      <View class="flex-row flex-wrap items-center gap-2">
        <Text class={captionClass}>排序</Text>
        <Each of={metrics} key="index">{m=>
          <Action size="sm" touch={p.compact()} variant={sort().key===m().key?'tonal':'ghost'}
            selected={sort().key===m().key} label={m().label+(sort().key===m().key?(sort().descending?' 降序':' 升序'):'')}
            onPress={()=>sort.set({key:m().key,descending:sort().key!==m().key || !sort().descending})}/>
        }</Each>
      </View>
      <Each of={rows()} key={t=>t.taskId}>{task=>
        <View class={nestedItemClass(p.compact())} style={nestedItemStyle(p.compact())}>
          <View class="flex-row flex-wrap justify-between gap-1">
            <Text class="text-foreground" style={{...chatType.role,flexShrink:1}}>{taskLabel(task())}</Text>
            <Text class="text-lead-ink" style={{...chatType.role,...tabular}}>{metricValue(task(),sort().key)}</Text>
          </View>
          <Text class={captionClass} style={tabular}>{usage(task())}</Text>
        </View>
      }</Each>
    </View>
  </If>;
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
          itemStyle={{minHeight:p.compact()?32:26,fontSize:p.compact()?12:11,fontWeight:500}}>
          <Text class={captionClass} style={tabular}>{(start()+1)+'-'+end()+' / '+p.points().length}</Text>
        </Pagination>
      </If>
    </View>
    <If when={page().some(point=>point.contextUsage)} else={<Text class={captionClass}>本页无上下文快照</Text>}>
      <Text class={captionClass}>按记录顺序显示窗口占用率。灰线表示未记录。快照不计入用量。</Text>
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
        <Text class="text-foreground" style={chatType.role}>{'#'+(start()+i()+1)+' +'+formatDuration(point().offsetMs)+' / '+attemptLabel(point(),p.tasks())}</Text>
        <Text class={captionClass}>{sourceLabel(point())}</Text>
        <Text class={captionClass} style={tabular}>{usage(point())}</Text>
        <Text class={captionClass} style={tabular}>{contextLabel(point().contextUsage)}</Text>
      </View>
    }</Each>
  </View>;
}

function TokenDetails(p:{data:()=>Breakdown;compact:()=>boolean}){
  const tab=signal<'tasks'|'runs'|'calls'>(p.data().byTask.length?'tasks':'runs');
  const tasks=computed(()=>new Map(p.data().byTask.map(t=>[t.taskId,taskLabel(t)])));
  const summary=()=>p.data().summary;
  return <View class={`${p.compact()?'px-4 pb-4':'px-3 pb-3'} pt-3 border-t border-border/60 ${layoutSpace.cardGap}`}>
    <View class="flex-row flex-wrap gap-2">
      <Each of={metrics} key="index">{m=>
        <View class="flex-1 gap-1" style={{minWidth:88}}>
          <Text class={captionClass}>{m().label}</Text>
          <Text class={`${typeClass.title} text-foreground`} style={tabular}>{metricValue(summary(),m().key)}</Text>
          <If when={m().key==='cacheHitRate' && hasPairedFallback(summary())}>
            <Text class={captionClass} style={tabular}>{'配对 '+percent(summary().pairedCacheHitRate)}</Text>
          </If>
        </View>
      }</Each>
    </View>
    <Text class={captionClass}>{summaryNote(summary())}</Text>
    <View class="gap-2">
      <Text class="text-foreground" style={chatType.role}>角色占比</Text>
      <Each of={p.data().byRole} key={r=>r.role}>{r=>{
        const ratio=()=>share(r(),summary());
        return <View class="gap-1">
          <View class="flex-row flex-wrap justify-between gap-1">
            <Text class={captionClass}>{roleLabel(r().role)}</Text>
            <Text class={captionClass} style={tabular}>
              {metricValue(r(),'total')+' / '+percent(ratio())
                +(hasPairedFallback(r())?' (配对命中 '+percent(r().pairedCacheHitRate)+')':'')}
            </Text>
          </View>
          <If when={ratio()!=null}>
            <AppProgress class="w-full" value={ratio()!*100} accessibilityLabel={roleLabel(r().role)+' Token 占比'}
              tone={r().role==='lead'?'primary':r().role==='worker'?'success':'default'}/>
          </If>
        </View>;
      }}</Each>
    </View>
    <AppTabs orientation="horizontal" variant="segmented" equal={p.compact()} accessibilityLabel="Token 明细">
      <AppTab label="任务消耗" selected={tab()==='tasks'} onPress={()=>tab.set('tasks')}/>
      <AppTab label="执行轮次" selected={tab()==='runs'} onPress={()=>tab.set('runs')}/>
      <AppTab label={p.compact()?'调用':'调用与上下文'} selected={tab()==='calls'} onPress={()=>tab.set('calls')}/>
    </AppTabs>
    <If when={tab()==='tasks'}><TaskUsage tasks={()=>p.data().byTask} compact={p.compact}/></If>
    <If when={tab()==='runs'}>
      <View class="gap-2">
        <Each of={p.data().byAttempt} key="index">{run=>
          <View class={nestedItemClass(p.compact())} style={nestedItemStyle(p.compact())}>
            <Text class="text-foreground" style={chatType.role}>{attemptLabel(run(),tasks())}</Text>
            <Text class={captionClass} style={tabular}>{run().records+' 条记录 / '+usage(run())}</Text>
            <Text class={captionClass} style={tabular}>{contextLabel(run().contextUsage)}</Text>
          </View>
        }</Each>
      </View>
    </If>
    <If when={tab()==='calls'}><TokenTimeline points={()=>p.data().timeline} tasks={tasks} compact={p.compact}/></If>
  </View>;
}

export function TokenAnalysis(p:{tokens:()=>RetroTokens|null|undefined;compact:()=>boolean}){
  const open=signal(false);
  const breakdown=()=>p.tokens()?.breakdown;
  return <View testID="token-analysis"
    class={p.compact()?'overflow-hidden':'rounded-[10px] border border-border bg-card overflow-hidden'}
    style={p.compact()?mobileMinimalCardSurface():undefined}>
    <Button expanded={open()} accessibilityLabel="Token 分析" onPress={()=>open.set(!open())}
      class={`flex-row items-center ${p.compact()?'px-4 py-3':layoutSpace.rowPad} gap-2 hover:bg-muted/45 `+focusRingClass}
      style={{minHeight:p.compact()?48:40}}>
      <Text class="flex-1 text-foreground" style={chatType.role}>Token 分析</Text>
      <Text class={captionClass}>{breakdown()?breakdown()!.summary.records+' 条记录':p.tokens()?.recorded?'仅汇总':'未记录'}</Text>
      <Glyph name={open()?'chevronDown':'chevronRight'} size={14} tone="muted"/>
    </Button>
    <Collapsible open={open()} reveal revealSpring={spring.fluid} content={
      <If when={breakdown()?.summary.records?breakdown():null} else={
        <View class={`${p.compact()?'px-4 pb-4':'px-3 pb-3'} pt-3 border-t border-border/60`}><Text class={captionClass} style={tabular}>{fallback(p.tokens())}</Text></View>
      }>
        {data=><TokenDetails data={data} compact={p.compact}/>}
      </If>
    }/>
  </View>;
}
