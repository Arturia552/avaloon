import {batch,cleanup,Clipboard,computed,effect,linkedSignal,reduceMotion,resource,signal,Text,View,type ViewStyle} from 'nsh';
import {
  Accordion,AccordionHeader,AccordionItem,AccordionPanel,AccordionTrigger,
  Table,TableBody,TableCell,TableHead,TableHeader,TableRow
} from 'nsh/base';
import {Bar,Grid,Plot,PlotAxis,type ColorScale,type PlotMotion} from 'nsh/base/plot';
import {formatAccessError,type RequestFn} from '../../shared/request';
import {TokenAnalysis,roleLabel,tokenCard,tokenMarkdown,type RetroTokens,type TokenRole} from './TokenAnalysis';
import {
  Action,AppDialog,AppProgress,AppScroll,AppSheet,AppTab,AppTabs,Glyph,IconButton,StatusDot,StatusHint,Toolbar,
  captionClass,chatType,codeFont,color,dialogStyles,easeOutCurve,elevatedShadow,focusRingClass,formatDuration,layoutSpace,mobileMinimalCardSurface,motion,pushToast,space,spring,tabular,tooltip,typeClass,typeScale,withAlpha,type SemanticTone
} from '../../shared/ui';

export type RetroTarget={kind:'repo';id:string;root:string};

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

export type AiRetroReport={
  summary:string;
  bottlenecks:{title:string;impact:string;evidence:string;detail:string}[];
  suggestions:{category:string;title:string;action:string}[];
  feedbackPrompt:string;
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
  spans:RetroSpan[];
  slowCommands:RetroCommandStat[];
  failedCommands:RetroCommandStat[];
  ai:{updatedAt:number;report:AiRetroReport}|null;
};

function impactTone(impact:string):SemanticTone{
  if(impact==='high')return 'danger';
  if(impact==='medium')return 'warning';
  return 'muted';
}

function impactLabel(impact:string){
  if(impact==='high')return '高影响';
  if(impact==='medium')return '中影响';
  return '低影响';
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

export function buildRetroMarkdown(d:RetroData):string{
  const m=d.metrics;
  const lines:string[]=[
    `# 会话复盘：${d.title}`,
    `- 类型：仓库开发会话 | 状态：${d.state}`,
    `- 总耗时：${formatDuration(m.wallMs)}${m.activeWallMs!=null && m.activeWallMs<m.wallMs?'（活跃执行 '+formatDuration(m.activeWallMs)+'）':''} | 协调员：${formatDuration(m.leadMs)} | 子任务累计：${formatDuration(m.workerSumMs)} | 并行提速：${m.speedup.toFixed(2)}x`,
    `- 调度等待累计：${formatDuration(m.waitMs)}${m.buildMs>0?' | 候选处理累计：'+formatDuration(m.buildMs):''}`,
    `- 任务统计：${m.succeededTasks}/${m.taskCount} 成功，${m.failedTasks} 失败，${m.retryCount} 次重试/替换`,
    '- '+commandSummary(m)
  ];
  if(m.waitOnlyWallMs!=null && m.unobservedMs!=null)lines.push('- 纯等待耗时 '+formatDuration(m.waitOnlyWallMs)+' | 空闲或未记录耗时 '+formatDuration(m.unobservedMs));
  lines.push('',tokenMarkdown(m.tokens));
  const critical=d.spans.filter(s=>s.critical);
  if(critical.length){
    lines.push('','## 关键路径');
    for(const s of critical){
      lines.push(`- ${s.label}：执行 ${formatDuration(s.durationMs)}${s.waitMs>0?'（等待 '+formatDuration(s.waitMs)+'）':''}`);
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
  if(d.ai?.report){
    const r=d.ai.report;
    lines.push('','## AI 深度诊断',r.summary);
    if(r.bottlenecks.length){
      lines.push('','### 主要瓶颈');
      for(const b of r.bottlenecks){
        lines.push(`- [${impactLabel(b.impact)}] **${b.title}**：${b.detail}（证据：${b.evidence}）`);
      }
    }
    if(r.suggestions.length){
      lines.push('','### 改进建议');
      for(const s of r.suggestions){
        lines.push(`- [${s.category}] **${s.title}**：${s.action}`);
      }
    }
  }
  return lines.join('\n');
}

export function buildFeedbackPrompt(d:RetroData):string{
  if(d.ai?.report?.feedbackPrompt?.trim())return d.ai.report.feedbackPrompt.trim();
  const m=d.metrics;
  const critical=d.spans.filter(s=>s.critical).map(s=>`${s.label} (${formatDuration(s.durationMs)})`).join(' -> ');
  const topSlow=d.slowCommands.slice(0,3).map(c=>`${c.command} (${formatDuration(c.durationMs)}，${commandStatus(c).label})`).join('，');
  const parts=[
    `基于上次会话「${d.title}」的复盘数据（总耗时 ${formatDuration(m.wallMs)}，并行提速 ${m.speedup.toFixed(2)}x，${commandSummary(m)}，重试 ${m.retryCount} 次），请帮我优化以下效能瓶颈。`
  ];
  if(critical)parts.push(`- 关键路径：${critical}`);
  if(topSlow)parts.push(`- 慢命令热点：${topSlow}`);
  if(d.error)parts.push(`- 异常记录：${d.error}`);
  parts.push('请结合当前仓库代码或工作流配置，给出可直接落地的提速与防错改动方案。');
  return parts.join('\n');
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
const nestedItemStyle=(compact:boolean)=>compact?mobileMinimalCardSurface({tone:'muted',radius:14}):undefined;

function MetricCard(p:{label:string;value:string;sub:string;compact?:boolean}){
  return <View class={`flex-1 ${cardClass(!!p.compact,'gap-1')}`}
    style={cardStyle(!!p.compact,{minWidth:p.compact?144:180})}>
    <Text class={captionClass}>{p.label}</Text>
    <Text class={`${typeClass.display} text-foreground`} style={tabular}>{p.value}</Text>
    <If when={!!p.sub}><Text class={captionClass} style={tabular}>{p.sub}</Text></If>
  </View>;
}

function PhaseBar(p:{label:string;ms:number;percent:number;accessibilityLabel:string;compact?:boolean}){
  return <View class="flex-row items-center gap-3">
    <Text class={captionClass} style={{width:p.compact?84:96}}>{p.label}</Text>
    <View class="flex-1"><AppProgress value={p.percent} accessibilityLabel={p.accessibilityLabel} class="w-full"/></View>
    <Text class={captionClass} style={{...tabular,textAlign:'right'}}>{formatDuration(p.ms)+' ('+(p.ms>0 && p.percent===0?'<0.1':p.percent)+'%)'}</Text>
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
  return <If when={p.span().critical || showCount() || p.span().failedCommands>0 || (p.span().declinedCommands??0)>0}>
    <View class="flex-row flex-wrap items-center gap-2">
      <If when={p.span().critical}>
        <Text class={`${typeClass.micro} text-lead-ink font-medium`}>关键路径</Text>
      </If>
      <If when={showCount()}>
        <Text class={`${typeClass.micro} text-muted-foreground`} style={tabular}>{p.span().commandCount+' 条命令'}</Text>
      </If>
      <If when={p.span().failedCommands>0}>
        <Text class={`${typeClass.micro} text-destructive`}>{p.span().failedCommands+' 条失败'}</Text>
      </If>
      <If when={(p.span().declinedCommands??0)>0}>
        <Text class={`${typeClass.micro} text-warning`}>{p.span().declinedCommands+' 条被拒绝'}</Text>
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
  return `起点 +${formatDuration(s.startMs)}${s.waitMs>0?' · 等待 '+formatDuration(s.waitMs):''} · 执行 ${formatDuration(s.durationMs)}`;
}

function spanSummaryText(s:RetroSpan):string{
  const tags:string[]=[];
  if(s.critical)tags.push('关键路径');
  if(s.commandCount>0)tags.push(s.commandCount+' 条命令');
  if(s.failedCommands>0)tags.push(s.failedCommands+' 条失败');
  if((s.declinedCommands??0)>0)tags.push(s.declinedCommands+' 条被拒绝');
  return `${roleLabel(s.role)} ${s.label} · ${spanTimingText(s)}`+(tags.length?' · '+tags.join(' · '):'');
}

function hasSpanDetails(s:RetroSpan):boolean{
  return s.critical || s.failedCommands>0 || (s.declinedCommands??0)>0
    || !!s.reason || !!s.phases?.length || !!s.decisions?.length || !!s.failure;
}

function OverviewTab(p:{data:()=>RetroData;compact:()=>boolean}){
  const m=()=>p.data().metrics;
  const tokens=computed(()=>tokenCard(m().tokens));
  const activeMs=()=>m().activeWallMs??m().wallMs;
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
      return {
        span:s,
        axisLabel:`${roleLabel(s.role)} · ${s.label}`,
        durationText:formatDuration(s.durationMs),
        barStart:start,
        waitBar:wait,
        execBar:exec,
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

  return <View class={p.compact()?layoutSpace.sectionGapMobile:layoutSpace.sectionGapDesktop}>
    <View class="flex-row flex-wrap gap-3">
      <MetricCard compact={p.compact()} label="总耗时" value={formatDuration(m().wallMs)}
        sub={'活跃执行 '+formatDuration(activeMs())}/>
      <MetricCard compact={p.compact()} label="并行提速" value={m().speedup.toFixed(2)+'x'}
        sub={'子任务总工时 '+formatDuration(m().workerSumMs)+' / 实际耗时 '+formatDuration(m().workerWallMs)}/>
      <MetricCard compact={p.compact()} label={'任务与命令 (重试 '+m().retryCount+' 次)'} value={m().succeededTasks+'/'+m().taskCount+' 成功'}
        sub={commandSummary(m())}/>
      <MetricCard compact={p.compact()} label="Token 与缓存" value={tokens().value} sub={tokens().sub}/>
    </View>

    <TokenAnalysis tokens={()=>m().tokens} compact={p.compact}/>

    <View class={cardClass(p.compact(),layoutSpace.cardGap)} style={cardStyle(p.compact())}>
      <Text class="text-foreground" style={chatType.role}>{m().activeWallMs!=null?'活跃耗时占比':'总耗时占比'}</Text>
      <View class="gap-2">
        <PhaseBar compact={p.compact()} label="协调员" ms={m().leadWallMs??m().leadMs} percent={sharePercent(m().leadWallMs??m().leadMs,activeMs())} accessibilityLabel="协调员耗时占比"/>
        <If when={!(m().taskCount===0 && m().workerWallMs===0)}>
          <PhaseBar compact={p.compact()} label="子任务执行" ms={m().workerWallMs} percent={sharePercent(m().workerWallMs,activeMs())} accessibilityLabel="子任务耗时占比"/>
        </If>
        <If when={m().buildMs>0}>
          <PhaseBar compact={p.compact()} label="候选整合验证" ms={m().buildWallMs??m().buildMs} percent={sharePercent(m().buildWallMs??m().buildMs,activeMs())} accessibilityLabel="候选整合耗时占比"/>
        </If>
      </View>
      <If when={m().unobservedMs!=null && m().waitOnlyWallMs!=null}>
        <Text class={captionClass} style={tabular}>{'纯等待 '+formatDuration(m().waitOnlyWallMs!)+' · 空闲或未记录 '+formatDuration(m().unobservedMs!)}</Text>
      </If>
    </View>

    <View class={containerCardClass(p.compact())} style={cardStyle(p.compact())}>
      <View class={`flex-row flex-wrap items-center justify-between gap-2 ${p.compact()?'px-4 pt-4 pb-2':layoutSpace.rowPad}`}>
        <View class="flex-row items-center gap-2">
          <Text class="text-foreground" style={chatType.role}>执行时间轴</Text>
          <If when={!p.compact() && p.data().spans.length>0}>
            <Text class={captionClass} style={tabular}>{'0 - '+formatDuration(totalSpanMs())}</Text>
          </If>
        </View>
        <View class="flex-row flex-wrap items-center gap-3">
          <View class="flex-row items-center gap-1"><View class="w-2.5 h-2 rounded-sm bg-lead-ink"/><Text class={captionClass}>关键路径</Text></View>
          <View class="flex-row items-center gap-1"><View class="w-2.5 h-2 rounded-sm bg-primary/70"/><Text class={captionClass}>常规执行</Text></View>
          <View class="flex-row items-center gap-1"><View class="w-2.5 h-2 rounded-sm bg-muted"/><Text class={captionClass}>等待</Text></View>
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
                        <View class="px-1 rounded bg-secondary" style={{flexShrink:0}}>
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
                        <View class="px-1 rounded bg-secondary" style={{flexShrink:0}}>
                          <Text class={`${typeClass.micro} text-muted-foreground`}>{roleLabel(span().role)}</Text>
                        </View>
                        <Text class={`flex-1 ${typeClass.caption} font-medium text-foreground`} tooltip={tooltip(span().label)}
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
                  const colorClass=s.state==='failed'?'bg-destructive':s.critical?'bg-lead-ink':s.role==='lead'?'bg-ring':'bg-primary/75';
                  return {leftPct,waitPct,execPct,colorClass};
                });
                return <View class={nestedItemClass(true,'gap-2')} style={nestedItemStyle(true)}>
                  <View class="flex-row items-center justify-between gap-2" style={{minWidth:0}}>
                    <View class="flex-1 flex-row items-center gap-2" style={{minWidth:0}}>
                      <View class="px-2 rounded bg-secondary" style={{flexShrink:0}}>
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
        <Text class="text-foreground" style={chatType.role}>最慢命令（前 12 条）</Text>
      </View>
      <If when={p.data().slowCommands.length>0} else={
        <View class={p.compact()?'px-4 pb-4':'px-3 pb-3'}><Text class={captionClass}>暂无命令耗时记录</Text></View>
      }>
        <If when={p.compact()} else={
          <Table class="w-full" accessibilityLabel="最慢命令列表">
            <TableHeader>
              <TableRow class={`flex-row items-center ${layoutSpace.rowPad} bg-sidebar/55 border-y border-border/70 gap-3`}>
                <TableHead class="flex-1"><Text class={captionClass}>命令</Text></TableHead>
                <TableHead style={{width:150}}><Text class={captionClass}>执行者</Text></TableHead>
                <TableHead style={{width:90}}><Text class={captionClass}>状态</Text></TableHead>
                <TableHead style={{width:78}}><Text class={captionClass} style={{textAlign:'right'}}>耗时</Text></TableHead>
              </TableRow>
            </TableHeader>
            <TableBody>
              <Each of={p.data().slowCommands} key="index">
                {(cmd,idx)=><TableRow class={`flex-row items-center ${layoutSpace.rowPad} gap-3`+(idx()%2===1?' bg-sidebar/35':'')}>
                  <TableCell class="flex-1" style={{minWidth:0}}>
                    <Text class={`${typeClass.caption} text-foreground`} tooltip={tooltip(cmd().command)}
                      style={{...codeFont,numberOfLines:1,textOverflow:'ellipsis'}}>
                      {cmd().command}
                    </Text>
                  </TableCell>
                  <TableCell style={{width:150,minWidth:0}}>
                    <Text class={captionClass} style={{numberOfLines:1,textOverflow:'ellipsis'}}>{cmd().owner}</Text>
                  </TableCell>
                  <TableCell style={{width:90}}>
                    <View class="flex-row items-center gap-2">
                      <StatusDot tone={commandStatus(cmd()).tone}/>
                      <Text class={captionClass} style={tabular}>{commandStatus(cmd()).label}</Text>
                    </View>
                  </TableCell>
                  <TableCell style={{width:78}}>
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
          <Text class="text-destructive" style={chatType.role}>{failedTitle()}</Text>
        </View>
        <View testID="retro-failed-commands-list" role="list" accessibilityLabel={failedTitle()} class="w-full">
          <Each of={p.data().failedCommands} key="index">
            {(cmd,idx)=><View class={`${p.compact()?'px-4 py-3':layoutSpace.rowPad} gap-1`+(idx()>0?' border-t border-destructive/15':'')+(idx()%2===1?' bg-destructive/[0.05]':'')}>
              <View class="flex-row items-center justify-between gap-2">
                <Text class={`flex-1 ${typeClass.caption} text-foreground`} tooltip={tooltip(cmd().command)}
                  style={{...codeFont,numberOfLines:1,textOverflow:'ellipsis'}}>
                  {cmd().command}
                </Text>
                <Text class={`${typeClass.caption} text-destructive`} style={{...tabular,flexShrink:0}}>
                  {commandStatus(cmd()).label+' '+formatDuration(cmd().durationMs)}
                </Text>
              </View>
              <If when={!!cmd().error}>
                <Text class={`${typeClass.micro} text-muted-foreground`} style={{...codeFont,numberOfLines:3}}>{cmd().error!}</Text>
              </If>
            </View>}
          </Each>
        </View>
      </View>
    </If>
  </View>;
}

function AiTab(p:{
  data:()=>RetroData;
  compact:()=>boolean;
  analyzing:()=>boolean;
  analyzeError:()=>string;
  openBottlenecks:()=>string[];
  onBottlenecksChange:(value:string[])=>void;
  onAnalyze:()=>void;
  onFeedback:()=>void;
}){
  return <View class={p.compact()?layoutSpace.sectionGapMobile:layoutSpace.sectionGapDesktop}>
    <If when={!!p.analyzeError()}>
      <View class={p.compact()?layoutSpace.cardPadMobile:`${layoutSpace.cardPadDesktop} rounded-[10px] bg-destructive/10`}
        style={p.compact()?mobileMinimalCardSurface({tone:'danger'}):{borderWidth:1,borderColor:color.tintDangerBorder}}>
        <Text class="text-destructive" style={{...typeScale.label,fontWeight:400}}>{p.analyzeError()}</Text>
      </View>
    </If>
    <If when={p.analyzing()}>
      <View class={p.compact()?'py-8 px-4 items-center gap-3':'py-8 px-4 items-center gap-3 rounded-[10px] border border-border bg-card'}
        style={cardStyle(p.compact())}>
        <AppProgress class="w-48" indeterminate accessibilityLabel="AI 正在生成复盘诊断"/>
        <Text class={`${typeClass.label} text-foreground`}>分析耗时、关键路径和命令</Text>
        <Text class={captionClass}>诊断结果将自动保存到本会话</Text>
      </View>
    </If>
    <If when={!p.analyzing() && !p.data().ai?.report}>
      <View class={p.compact()?'py-10 px-4 items-center gap-3':'py-10 px-4 items-center gap-3 rounded-[10px] border border-border bg-card'}
        style={cardStyle(p.compact())}>
        <Glyph name="skill" size={24} tone="muted"/>
        <Text class={captionClass} style={{textAlign:'center',maxWidth:460}}>
          协调员会分析耗时、关键路径、慢命令和失败记录，找出瓶颈并提出建议。
        </Text>
        <Action variant="primary" size={p.compact()?'lg':'md'} centered touch={p.compact()} fullWidth={p.compact()} label="开始诊断" onPress={p.onAnalyze}/>
      </View>
    </If>
    <If when={!p.analyzing()?p.data().ai?.report:undefined}>
      {rep=><View class={p.compact()?layoutSpace.sectionGapMobile:layoutSpace.sectionGapDesktop}>
        <View class={cardClass(p.compact(),'gap-2')} style={cardStyle(p.compact())}>
          <Text class="text-foreground" style={chatType.role}>核心结论</Text>
          <Text class="text-foreground" style={{...typeScale.label,fontWeight:400,userSelect:'text'}}>{rep().summary}</Text>
        </View>

        <If when={rep().bottlenecks.length>0}>
          <View class="gap-2">
            <Text class={p.compact()?'px-1 text-foreground':'text-foreground'} style={chatType.role}>主要瓶颈</Text>
            <Accordion multiple value={p.openBottlenecks()} onChange={e=>p.onBottlenecksChange(e.value)} class="gap-2">
              <Each of={rep().bottlenecks} key="index">
                {(b,idx)=>{
                  const key=()=>'b-'+idx();
                  const isOpen=()=>p.openBottlenecks().includes(key());
                  return <AccordionItem value={key()}>
                    <View class={containerCardClass(p.compact())} style={cardStyle(p.compact())}>
                      <AccordionHeader>
                        <AccordionTrigger class={`w-full flex-row items-center gap-2 ${p.compact()?'px-4 py-3':layoutSpace.rowPad} hover:bg-muted/45 `+focusRingClass}>
                          <StatusDot tone={impactTone(b().impact)}/>
                          <Text class={`flex-1 ${typeClass.label} text-foreground`} style={{textAlign:'left'}}>{b().title}</Text>
                          <Text class={captionClass}>{impactLabel(b().impact)}</Text>
                          <View style={{flexShrink:0,transform:[{rotate:isOpen()?'90deg':'0deg'}],transitionProperty:'transform',
                            transitionDuration:reduceMotion()?0:motion.reveal,transitionTimingFunction:easeOutCurve}}>
                            <Glyph name="chevronRight" size={14} tone="muted"/>
                          </View>
                        </AccordionTrigger>
                      </AccordionHeader>
                      <AccordionPanel reveal revealSpring={spring.fluid}>
                        <View class={`${p.compact()?'px-4 pb-4 pt-3':'px-3 pb-3 pt-2'} border-t border-border/60 gap-2`}>
                          <Text class="text-foreground" style={{...typeScale.label,fontWeight:400,userSelect:'text'}}>{b().detail}</Text>
                          <View class={nestedItemClass(p.compact())} style={nestedItemStyle(p.compact())}>
                            <Text class={captionClass} style={codeFont}>{'证据：'+b().evidence}</Text>
                          </View>
                        </View>
                      </AccordionPanel>
                    </View>
                  </AccordionItem>;
                }}
              </Each>
            </Accordion>
          </View>
        </If>

        <If when={rep().suggestions.length>0}>
          <View class="gap-2">
            <Text class={p.compact()?'px-1 text-foreground':'text-foreground'} style={chatType.role}>改进建议</Text>
            <View class="gap-2">
              <Each of={rep().suggestions} key="index">
                {s=><View class={cardClass(p.compact(),'gap-1')} style={cardStyle(p.compact())}>
                  <View class="flex-row items-center gap-2">
                    <View class="px-2 rounded bg-lead-avatar">
                      <Text class={`${typeClass.micro} text-lead-ink font-medium`}>{s().category}</Text>
                    </View>
                    <Text class={`${typeClass.label} text-foreground`}>{s().title}</Text>
                  </View>
                  <Text class={captionClass} style={{userSelect:'text'}}>{s().action}</Text>
                </View>}
              </Each>
            </View>
          </View>
        </If>

        <If when={!!rep().feedbackPrompt}>
          <View class={cardClass(p.compact(),'gap-2')} style={cardStyle(p.compact())}>
            <View class="flex-row items-center justify-between gap-2">
              <Text class="text-foreground" style={chatType.role}>新会话草稿预览</Text>
              <Action variant="primary" size="sm" centered touch={p.compact()} icon="reuse" label="填入新会话" onPress={p.onFeedback}/>
            </View>
            <View class={nestedItemClass(p.compact())} style={nestedItemStyle(p.compact())}>
              <Text class={`${typeClass.caption} text-foreground`} style={codeFont}>{rep().feedbackPrompt}</Text>
            </View>
          </View>
        </If>
      </View>}
    </If>
  </View>;
}

/** Modal dialog/sheet presenting session retrospective timelines, command hotspots, and AI diagnostics. */
export function RetrospectiveDialog(p:{
  target:()=>RetroTarget|null;
  request:RequestFn;
  compact:()=>boolean;
  viewportWidth:()=>number;
  onClose:()=>void;
  onFeedback:(prompt:string,root:string)=>void;
}){
  const tab=linkedSignal<'overview'|'commands'|'ai'>(()=>{void p.target();return 'overview';});
  const aiOverride=linkedSignal<RetroData|null>(()=>{void p.target();return null;});
  const analyzing=linkedSignal(()=>{void p.target();return false;});
  const analyzeError=linkedSignal(()=>{void p.target();return '';});

  const fetched=resource(
    ()=>{
      const t=p.target();
      return t?JSON.stringify([t.kind,t.id]):false;
    },
    async(_,{signal:abort})=>{
      const t=p.target()!;
      return await p.request<RetroData>('/retrospective',{kind:t.kind,id:t.id,root:t.root},{signal:abort});
    }
  );

  let closed=false;
  let aiAbort:AbortController|undefined;
  cleanup(()=>{closed=true;aiAbort?.abort();});

  effect(()=>{
    void p.target();
    aiAbort?.abort();
    aiAbort=undefined;
  });

  const data=computed(()=>aiOverride()??fetched()??null);
  const openBottlenecks=linkedSignal<string[]>(()=>(data()?.ai?.report?.bottlenecks??[]).map((_,i)=>'b-'+i));

  async function runAiDiagnosis(){
    const t=p.target();
    if(closed || !t || analyzing())return;
    aiAbort?.abort();
    const controller=new AbortController();
    aiAbort=controller;
    batch(()=>{
      analyzing.set(true);
      analyzeError.set('');
      tab.set('ai');
    });
    try{
      const next=await p.request<RetroData>('/retrospective/analyze',{kind:t.kind,id:t.id,root:t.root},{signal:controller.signal});
      if(closed || controller.signal.aborted)return;
      if(p.target()?.id===t.id && p.target()?.kind===t.kind){
        aiOverride.set(next);
        pushToast('AI 诊断已保存','success');
      }
    }catch(e){
      if(!closed && !controller.signal.aborted)analyzeError.set(formatAccessError(e));
    }finally{
      if(aiAbort===controller)aiAbort=undefined;
      if(!closed && !controller.signal.aborted)analyzing.set(false);
    }
  }

  const copying=signal(false);
  async function copyMarkdown(){
    const d=data();
    if(!d || copying())return;
    copying.set(true);
    try{
      await Clipboard.writeText(buildRetroMarkdown(d));
      pushToast('已复制 Markdown 报告','success');
    }catch(e){pushToast('复制复盘报告失败：'+formatAccessError(e),'danger');}
    finally{copying.set(false);}
  }

  function sendFeedback(){
    const d=data();
    const root=d?.root || p.target()?.root;
    if(!d || !root)return;
    p.onFeedback(buildFeedbackPrompt(d),root);
  }

  const cardWidth=()=>Math.min(960,Math.max(320,p.viewportWidth()-40));

  function body(){
    const headerSummary=()=>{
      const d=data();
      if(!d)return '';
      return (d.title==='会话复盘'?'':'会话复盘 · ')+'总耗时 '+formatDuration(d.metrics.wallMs);
    };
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
            <Action variant={data()?.ai?'secondary':tab()==='ai'?'tonal':'primary'} size="sm" centered busy={analyzing()}
              disabled={analyzing() || !data()}
              label={analyzing()?'正在诊断':data()?.ai?'重新诊断':'开始 AI 诊断'}
              onPress={()=>void runAiDiagnosis()}/>
            <IconButton size="sm" icon="copy" disabled={!data()} busy={copying()}
              label="复制 Markdown" hint="复制 Markdown 报告" onPress={copyMarkdown}/>
            <Action variant="ghost" size="sm" centered disabled={!data()}
              label="填入新会话" hint="将优化建议填入新会话草稿" onPress={sendFeedback}/>
            <IconButton size="sm" icon="close" label="关闭复盘" onPress={p.onClose}/>
          </Toolbar>
        </View>
      }>
        <View class="px-4 pt-3 pb-2 gap-2">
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
            <IconButton size="md" touch icon="close" label="关闭复盘" onPress={p.onClose}/>
          </View>
          <Toolbar axis="horizontal" accessibilityLabel="复盘操作" class="flex-row flex-wrap items-center gap-2">
            <Action variant={data()?.ai?'secondary':tab()==='ai'?'tonal':'primary'} size="sm" centered touch busy={analyzing()}
              disabled={analyzing() || !data()}
              label={analyzing()?'正在诊断':data()?.ai?'重新诊断':'开始 AI 诊断'}
              onPress={()=>void runAiDiagnosis()}/>
            <Action variant="secondary" size="sm" centered touch disabled={!data()}
              label="填入新会话" hint="将优化建议填入新会话草稿" onPress={sendFeedback}/>
            <IconButton size="sm" touch compact icon="copy" disabled={!data()} busy={copying()}
              label="复制 Markdown" hint="复制 Markdown 报告" onPress={copyMarkdown}/>
          </Toolbar>
        </View>
      </If>

      <View class={p.compact()?'px-4 pb-2':'pb-2'} style={p.compact()?undefined:dialogStyles.body}>
        <AppTabs variant="segmented" equal={p.compact()} align={p.compact()?'stretch':undefined}
          orientation="horizontal" accessibilityLabel="复盘视图切换">
          <AppTab label="概览" selected={tab()==='overview'} onPress={()=>tab.set('overview')}/>
          <AppTab label="命令热点"
            selected={tab()==='commands'} onPress={()=>tab.set('commands')}/>
          <AppTab label="AI 诊断"
            dot={data()?.ai?'success':undefined}
            selected={tab()==='ai'} onPress={()=>tab.set('ai')}/>
        </AppTabs>
      </View>

      <AppScroll class="flex-1">
        <View class={p.compact()?`px-4 pt-2 pb-5 ${layoutSpace.sectionGapMobile}`:'pt-2 pb-5'} style={p.compact()?undefined:dialogStyles.body}>
          <If when={fetched.loading() && !data()}>
            <View class="py-10 items-center gap-2">
              <StatusHint label="正在汇总会话指标" trigger={
                <View class="py-2"><AppProgress class="w-48" indeterminate accessibilityLabel="正在汇总会话指标"/></View>
              }/>
            </View>
          </If>
          <If when={fetched.error() && !data()}>
            {err=><View class={p.compact()?`${layoutSpace.cardPadMobile} gap-2`:`${layoutSpace.cardPadDesktop} rounded-[10px] bg-destructive/10 gap-2`}
              style={p.compact()?mobileMinimalCardSurface({tone:'danger'}):{borderWidth:1,borderColor:color.tintDangerBorder}}>
              <Text class="text-destructive" style={{...typeScale.label,fontWeight:400}}>{formatAccessError(err())}</Text>
              <View class="flex-row"><Action size="sm" centered touch={p.compact()} label="重试" busy={fetched.loading()} busyLabel="正在读取复盘" onPress={()=>fetched.refetch()}/></View>
            </View>}
          </If>
          <If when={data()}>
            {d=><>
              <If when={tab()==='overview'}><OverviewTab data={d} compact={p.compact}/></If>
              <If when={tab()==='commands'}><CommandsTab data={d} compact={p.compact}/></If>
              <If when={tab()==='ai'}>
                <AiTab data={d} compact={p.compact} analyzing={analyzing} analyzeError={analyzeError}
                  openBottlenecks={openBottlenecks} onBottlenecksChange={v=>openBottlenecks.set(v)}
                  onAnalyze={()=>void runAiDiagnosis()} onFeedback={sendFeedback}/>
              </If>
            </>}
          </If>
        </View>
      </AppScroll>
    </View>;
  }

  return <If when={p.compact()} else={
    <AppDialog open={!!p.target()} accessibilityLabel="会话复盘" padding={space.xl}
      onOpenChange={e=>{if(!e.open)p.onClose();}}
      cardStyle={{width:cardWidth(),maxWidth:'100%',height:'84%',maxHeight:740,overflow:'hidden',flexDirection:'column'}}>
      {body()}
    </AppDialog>
  }>
    <AppSheet side="right" fullScreen surface="canvas" open={!!p.target()} accessibilityLabel="会话复盘"
      onOpenChange={e=>{if(!e.open)p.onClose();}}>
      {body()}
    </AppSheet>
  </If>;
}
