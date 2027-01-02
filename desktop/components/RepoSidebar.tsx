import {Animated,batch,cleanup,computed,createAnimatedValue,effect,keyboardFrame,keymap,lifecycle,linkedSignal,List,platform,reduceMotion,safeArea,signal,Text,untracked,View,type CompositeAnimation,type JSX,type PressEvent} from 'nsh';
import {Accordion,AccordionHeader,AccordionItem,AccordionPanel,AccordionTrigger,Button} from 'nsh/base';
import {formatAccessError} from '../../shared/request';
import {
  Action,AppContextMenu,AppInput,AppMenuItem,AppMenuSeparator,AppScroll,AppSelect,AppTab,AppTabs,EmptyState,Glyph,IconButton,MotionScope,Spinner,StatusDot,
  captionClass,chatLayout,chatType,codeFont,controlMetrics,createDelayedReveal,discussionBadgeSurface,discussionPillSurface,easeOutCurve,focusRingClass,fontScalePercent,hapticSelection,layoutSpace,
  mobileFloatingHeaderPadBottom,mobileFloatingHeaderPadTop,mobileGlassBottomFadeTail,mobileGlassBottomOffset,
  mobileGlassBottomPadBottom,mobileGlassBottomPadTop,mobileGlassEdgeMask,mobileGlassIslandSurface,
  mobileGlassTopFadeTail,mobileGlassTopOffset,mobileControlMetrics,mobileMinimalCardSurface,mobileTouchSize,motion,pressScale,pressTransition,radius,space,spring,tabular,textScale,toneTextClass,tooltip,typeClass,typeScale,type SemanticTone,type StatusDotProps
} from '../../shared/ui';
import {matchRanges} from './matchRanges';
import {
  isRequirementActive,isRequirementHandedOff,isTaskComplete,repoBasename,requirementGroup,requirementStateLabel,
  createMachineSearch,type SessionSearchSource,type RepoMessage,type RepoStore,type Requirement,type SessionSearchHit,type SessionSearchMatchSource,type TaskRow
} from '../store/repoStore';
import type {CrossPcAttentionItem,PeerStore} from '../store/peerStore';
import type {QuotaStore} from '../store/quotaStore';
import type {UpdateStatusDot} from '../windowsUpdate';
import type {QuotaProviderId} from '../../shared/quota';
import type {PeerLinkMode,PeerRole} from '../../shared/remote-protocol';
import {SidebarQuotaSection} from './QuotaPanel';

function repoDisplayNames(roots:readonly string[]):Map<string,string>{
  const names=new Map<string,string>();
  const groups=new Map<string,string[]>();
  for(const root of roots){
    const base=repoBasename(root);
    const list=groups.get(base);
    if(list)list.push(root);
    else groups.set(base,[root]);
  }
  for(const [base,group] of groups){
    if(group.length===1){
      names.set(group[0],base);
      continue;
    }
    const parts=new Map(group.map(root=>[root,root.split(/[\\/]+/).filter(Boolean)]));
    const maxDepth=Math.max(...group.map(root=>parts.get(root)!.length),1);
    const depth=new Map(group.map(root=>[root,2]));
    for(let step=0;step<maxDepth;step++){
      const counts=new Map<string,number>();
      for(const root of group){
        const segs=parts.get(root)!;
        const label=segs.slice(-depth.get(root)!).join('/') || base;
        counts.set(label,(counts.get(label)??0)+1);
      }
      let changed=false;
      for(const root of group){
        const segs=parts.get(root)!;
        const d=depth.get(root)!;
        const label=segs.slice(-d).join('/') || base;
        if((counts.get(label)??0)>1 && d<segs.length){
          depth.set(root,d+1);
          changed=true;
        }
      }
      if(!changed)break;
    }
    for(const root of group){
      const segs=parts.get(root)!;
      names.set(root,segs.slice(-depth.get(root)!).join('/') || base);
    }
  }
  return names;
}

export function reqStatusTone(state:string):SemanticTone{
  if(['failed','inspect','integration_conflict','delivery_interrupted'].includes(state))return 'danger';
  if(['ready','paused'].includes(state))return 'warning';
  if(isRequirementActive(state) || ['delivering','deleting','waiting','queued','handing_off'].includes(state))return 'primary';
  if(state==='artifact_ready' || state==='completed')return 'success';
  if(state==='draft')return 'lead';
  return 'muted';
}

export function isRequirementPulsing(state:string):boolean{
  return isRequirementActive(state) || state==='delivering' || state==='deleting' || state==='handing_off';
}

const collapsedToneRank:Partial<Record<SemanticTone,number>>={
  danger:5,
  warning:4,
  primary:3,
  success:2,
  lead:1
};

export function collapsedRepoTone(reqs:readonly Pick<Requirement,'state'>[]):SemanticTone|undefined{
  let best:SemanticTone|undefined;
  let bestRank=0;
  for(const req of reqs){
    const tone=reqStatusTone(req.state);
    const rank=collapsedToneRank[tone]??0;
    if(rank===5)return 'danger';
    if(rank>bestRank){
      best=tone;
      bestRank=rank;
    }
  }
  return best;
}

export function requirementInlineStatus(item:Pick<Requirement,'state'|'executionState'|'candidateReview'> & {error?:string|null}):string{
  switch(item.state){
    case 'applied':return '已应用';
    case 'draft':return '讨论中';
    case 'ready':return '待确认';
    case 'building':return '处理候选';
    case 'delivering':return '交付中';
    case 'artifact_ready':
      if(item.candidateReview?.status==='running')return '审查中';
      return item.error?.trim()?'交付异常':'待合并';
    case 'completed':return '已完成';
    case 'failed':
    case 'inspect':
      return '需处理';
    case 'integration_conflict':return '整合冲突';
    case 'delivery_interrupted':return '交付中断';
    case 'paused':return '已暂停';
    case 'deleting':return '清理中';
    case 'waiting':
    case 'queued':
      return '排队中';
    case 'handing_off':return '迁移中';
    case 'handed_off':return '已迁移';
    default:return requirementStateLabel(item);
  }
}

export type SidebarListRowKind='empty-repo'|'repo-trigger'|'session';

export function sidebarListRowClass(
  kind:SidebarListRowKind,
  opts:{mobile:boolean;compact:boolean}
):string{
  if(opts.mobile){
    switch(kind){
      case 'empty-repo':
      case 'repo-trigger':
        return `flex-1 flex-row items-center gap-2 px-2 py-1 rounded-[14px] active:bg-accent ${focusRingClass}`;
      case 'session':
        return `flex-1 flex-row items-center py-2 pl-10 pr-2 rounded-[14px] active:bg-accent ${focusRingClass}`;
    }
  }
  const row='flex-row items-center py-1 rounded-lg hover:bg-muted/80 active:bg-accent '+focusRingClass;
  switch(kind){
    case 'empty-repo':
      return 'flex-1 gap-1 px-2 selected:bg-accent disabled:opacity-50 '+row;
    case 'repo-trigger':
      return 'group flex-1 gap-1 px-2 '+row;
    case 'session':
      return 'w-full pr-2 selected:bg-accent '+row;
  }
}

export function sidebarRepoTriggerSelectedBg(mobile:boolean,isCurrent:boolean,requirement:string):boolean{
  return !mobile && isCurrent && !requirement;
}

const SIDEBAR_SESSION_VIRTUALIZE_THRESHOLD=24;

function shouldVirtualizeSidebarSessions(
  count:number,
  threshold=SIDEBAR_SESSION_VIRTUALIZE_THRESHOLD
):boolean{
  return count>threshold;
}

function shouldRevealSidebarAccordion(reducedMotion:boolean,query:string):boolean{
  return !reducedMotion && !query.trim();
}

type SidebarAccordionRepo={root:string;reqs:readonly Requirement[]};

function resolveOpenAccordionRepos(
  repos:readonly SidebarAccordionRepo[],
  expandedRepos:Readonly<Record<string,boolean>>,
  query:string
):string[]{
  const searching=!!query.trim();
  const open:string[]=[];
  for(const entry of repos){
    if(entry.reqs.length>0 && (searching || !!expandedRepos[entry.root])){
      open.push(entry.root);
    }
  }
  return open;
}

function syncExpandedAccordionRepos(
  repos:readonly SidebarAccordionRepo[],
  expandedRepos:Readonly<Record<string,boolean>>,
  nextOpen:readonly string[],
  query:string,
  toggleRepoExpanded:(root:string)=>void
):boolean{
  if(query.trim())return false;
  const nextSet=new Set(nextOpen);
  let changed=false;
  batch(()=>{
    for(const entry of repos){
      if(!entry.reqs.length)continue;
      const want=nextSet.has(entry.root);
      if(!!expandedRepos[entry.root]!==want){
        toggleRepoExpanded(entry.root);
        changed=true;
      }
    }
  });
  return changed;
}

export function createMobileSessionTap(active:()=>boolean){
  let pressed:string|undefined;
  function cancel(){pressed=undefined;}
  effect(()=>{
    active();
    return cancel;
  });
  return {
    cancel,
    begin(key:string){pressed=active()?key:undefined;},
    accept(key:string,clickCount:number){
      const matches=pressed===key;
      cancel();
      // Keyboard and accessibility activation have no pointer down.
      return active() && (clickCount===0 || matches);
    }
  };
}

function sessionButtonLabel(title:string){
  // Keep Android's clickable name distinct from a literal ad-skip action.
  return platform.os==='android'?title.replace(/跳过/g,'跳 过'):title;
}

export type SearchMatchSourceMeta={label:string;bg:string;text:string};

export function searchMatchSourceMeta(source:SessionSearchMatchSource|undefined):SearchMatchSourceMeta|undefined{
  switch(source){
    case 'metadata':return {label:'标题',bg:'bg-muted/80',text:'text-muted-foreground'};
    case 'message':return {label:'消息',bg:'bg-secondary',text:'text-muted-foreground'};
    case 'board':return {label:'公告板',bg:'bg-action-soft',text:'text-action-soft-foreground'};
    case 'timeline':return {label:'时间线',bg:'bg-lead-avatar',text:'text-lead-ink'};
    case 'memory':return {label:'记忆',bg:'bg-success/12',text:'text-success'};
    default:return undefined;
  }
}

function splitHighlight(text:string,tokens:readonly string[]):Array<{text:string;hit:boolean}>{
  if(!text || !tokens.length)return [{text,hit:false}];
  const out:Array<{text:string;hit:boolean}>=[];
  let cursor=0;
  for(const {start:s,end:e} of matchRanges(text,[...tokens])){
    if(s>cursor)out.push({text:text.slice(cursor,s),hit:false});
    out.push({text:text.slice(s,e),hit:true});
    cursor=e;
  }
  if(cursor<text.length)out.push({text:text.slice(cursor),hit:false});
  return out;
}

export function HighlightedText(p:{text:string;tokens:readonly string[];class:string;hitClass?:string;style?:Record<string,unknown>}){
  const parts=()=>splitHighlight(p.text,p.tokens);
  return <Text class={p.class} style={p.style}>
    <Each of={parts()} key="index">
      {part=><If when={part().hit} else={part().text}>
        <Text class={p.hitClass??'font-bold text-foreground'}>{part().text}</Text>
      </If>}
    </Each>
  </Text>;
}

function SidebarSearchSnippet(p:{hit:SessionSearchHit;tokens:readonly string[];indent?:boolean}){
  const badge=()=>searchMatchSourceMeta(p.hit.matchSource);
  return <If when={!!badge() || !!p.hit.subtitle}>
    <View class={`flex-row items-center gap-1${p.indent?' pl-4':''}`} style={{minWidth:0}}>
      <If when={badge()}>
        {src=><View testID={'sidebar-match-source-'+p.hit.id+'-'+p.hit.matchSource}
          class={`shrink-0 px-1 rounded ${src().bg}`}>
          <Text class={`${typeClass.micro} font-medium ${src().text}`}>{src().label}</Text>
        </View>}
      </If>
      <If when={!!p.hit.subtitle}>
        <HighlightedText
          text={p.hit.subtitle}
          tokens={p.tokens}
          class={`flex-1 ${captionClass}`}
          hitClass="font-semibold text-foreground"
          style={{minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}/>
      </If>
    </View>
  </If>;
}

function MobileSessionRow(p:{
  label:string;
  hint:string;
  trailingStatus:string;
  tone:SemanticTone;
  badge:boolean;
  activity:StatusDotProps['activity'];
  dotTestID:string;
  current:boolean;
  narrow:boolean;
  disabled:boolean;
  active?:MobileActiveItem;
  searchHit?:SessionSearchHit;
  searchTokens?:readonly string[];
  onPressDown:()=>void;
  onPress:(e:PressEvent)=>void;
}){
  const android=platform.os==='android';
  const plainStatusClass=()=>p.tone==='lead'?'text-lead-ink':'text-muted-foreground';
  const status=()=><If when={p.badge} else={
    <Text class={`shrink-0 ${typeClass.caption} font-normal ${plainStatusClass()}`} style={{numberOfLines:1}}>
      {p.trailingStatus}
    </Text>
  }>
    <View class="flex-row items-center gap-1 shrink-0 px-2 rounded-full"
      style={{...discussionBadgeSurface(p.tone),minHeight:20}}>
      <If when={p.activity}>
        <View testID={p.dotTestID} class="shrink-0"><StatusDot tone={p.tone} activity={p.activity}/></View>
      </If>
      <Text class={`${typeClass.caption} font-medium ${toneTextClass(p.tone)}`} style={{numberOfLines:1}}>
        {p.trailingStatus}
      </Text>
    </View>
  </If>;
  return <View testID={p.active?'sidebar-active-req-'+p.active.req.id:undefined}
    role="button" accessible focusable
    accessibilityLabel={sessionButtonLabel([p.label,p.active?.repoName,p.hint].filter(Boolean).join('，'))}
    accessibilityState={{selected:p.current}} disabled={p.disabled} onPressDown={p.onPressDown} onPress={p.onPress}
    class={sidebarListRowClass('session',{mobile:true,compact:p.narrow})}
    classList={{'bg-accent':p.current}}
    style={{
      minWidth:0,
      minHeight:mobileControlMetrics.md.minHeight,
      ...(p.active?{paddingLeft:space.md,paddingRight:space.md}:{}),
      ...pressTransition()
    }}>
    <View
      importantForAccessibility={android?'no-hide-descendants':undefined}
      accessibilityElementsHidden={android||undefined}
      class="flex-1 gap-1"
      style={{minWidth:0}}>
      <View class="flex-row items-center gap-2" style={{minWidth:0}}>
        <Text class={p.current?'flex-1 text-action-soft-foreground':'flex-1 text-foreground'}
          style={{...typeScale.label,minWidth:0,fontWeight:p.current?600:400,numberOfLines:1,textOverflow:'ellipsis'}}>
          {p.label}
        </Text>
        <If when={!p.narrow && !!p.trailingStatus}>{status()}</If>
      </View>
      <If when={p.narrow && !!p.trailingStatus}>
        <View class="flex-row items-center" style={{minWidth:0}}>{status()}</View>
      </If>
      <If when={p.active}>
        {entry=><View class="flex-row items-center gap-1" style={{minWidth:0}}>
          <View accessible={false} class="shrink-0"><Glyph name="folder" size={12} tone="muted" animate={false}/></View>
          <Text class={`flex-1 ${captionClass}`} style={{...tabular,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
            {entry().repoName+(entry().detail?' · '+entry().detail:'')}
          </Text>
        </View>}
      </If>
      <If when={p.searchHit}>
        {hit=><SidebarSearchSnippet hit={hit()} tokens={p.searchTokens??[]}/>}
      </If>
    </View>
  </View>;
}

const MOBILE_RUNNING_STATES=new Set([
  'planning','running','building','delivering','deleting','handing_off','waiting','queued'
]);
const MOBILE_ATTENTION_STATES=new Set([
  'ready','artifact_ready','paused','failed','inspect','integration_conflict','delivery_interrupted'
]);
const MOBILE_TERMINAL_STATES=new Set([
  'merged','applied','completed','stopped','handed_off'
]);

function isMobileRunningRequirement(req:Requirement):boolean{
  if(MOBILE_RUNNING_STATES.has(req.state))return true;
  if(req.state==='artifact_ready')return !req.error && req.candidateReview?.status==='running';
  return !MOBILE_ATTENTION_STATES.has(req.state) && !MOBILE_TERMINAL_STATES.has(req.state) && MOBILE_RUNNING_STATES.has(req.executionState??'');
}

function mobileRequirementTone(req:Requirement):SemanticTone{
  if(req.state==='artifact_ready' && req.error)return 'danger';
  return reqStatusTone(req.state);
}

type DraftPendingDecision='awaitingAnswer'|'awaitingConfirmation';

function draftPendingDecisionStatus(req:Requirement,messages:readonly RepoMessage[]|undefined):DraftPendingDecision|null{
  if(req.state!=='draft')return null;
  if(req.question)return 'awaitingAnswer';
  if(!messages?.length)return null;
  for(let i=messages.length-1;i>=0;i--){
    const msg=messages[i];
    if(msg.requirement!==req.id)continue;
    const status=msg.discussion?.status;
    if(status==='awaitingConfirmation' || status==='awaitingAnswer')return status;
    return null;
  }
  return null;
}

function formatMobileActiveDetail(
  req:Requirement,
  tasks:readonly TaskRow[]|undefined,
  branch:string,
  statusLabel:string,
  draftPending?:DraftPendingDecision|null
):string{
  let total=0,running=0,sleeping=0,done=0,failed=0;
  if(tasks?.length){
    for(const t of tasks){
      if(!t.enabled)continue;
      total++;
      if(t.state==='running')running++;
      else if(t.state==='sleeping')sleeping++;
      else if(isTaskComplete(t.state))done++;
      else if(t.state==='failed' || t.state==='resume_failed')failed++;
    }
  }
  if(req.state==='running'){
    if(total>0){
      if(running>0)return done>0?`${running} 运行 · ${done}/${total} 完成`:`${running}/${total} 任务执行中`;
      if(sleeping>0)return `${sleeping} 个任务休眠中 (${done}/${total})`;
      return `共 ${total} 个任务`;
    }
    return branch?`分支 ${branch}`:'';
  }
  if(req.state==='planning'){
    const activeStep=req.analysisSteps?.findLast(s=>s.running && !!s.label?.trim());
    if(activeStep)return activeStep.label.trim();
    return branch?`分支 ${branch}`:'';
  }
  if(req.state==='building' || req.state==='delivering'){
    const stage=req.buildView?.stage?.trim()||'';
    if(stage && stage!==statusLabel)return stage;
    if(total>0)return `${done}/${total} 任务就绪`;
    return branch?`分支 ${branch}`:'';
  }
  if(req.state==='artifact_ready'){
    if(req.error)return req.error.split(/\r?\n/)[0].trim();
    const rev=req.candidateReview;
    if(rev?.status==='running')return rev.step?.trim() || 'AI 审查运行中';
    if(rev?.status==='succeeded' && rev.findings.length>0 && !rev.submission){
      return `AI 审查 ${rev.findings.length} 项建议`;
    }
    return req.branch || branch?`分支 ${req.branch || branch}`:'';
  }
  if(req.state==='ready'){
    const planned=req.planTasks?.length??0;
    return planned>0?`${planned} 项待执行任务`:'计划待批准';
  }
  if(req.state==='paused'){
    if(total>0)return `已完成 ${done}/${total} 任务`;
    return branch?`分支 ${branch}`:'';
  }
  if(['failed','inspect','integration_conflict','delivery_interrupted'].includes(req.state)){
    if(failed>0)return `${failed} 项任务失败`;
    const firstErr=req.error?.split(/\r?\n/)[0]?.trim()||'';
    if(firstErr)return firstErr;
    return branch?`分支 ${branch}`:'';
  }
  if(req.state==='draft'){
    return draftPending==='awaitingAnswer'?'等待回答问题':'等待确认方案';
  }
  return branch?`分支 ${branch}`:'';
}

export type MobileSidebarView='repos'|'active';
export const MOBILE_SIDEBAR_VIEW_STORAGE_KEY='mobile-sidebar-view';

export function parseStoredMobileSidebarView(raw:string|null):MobileSidebarView{
  return raw?.trim()==='active'?'active':'repos';
}
type MobileActiveItem={
  key:string;
  root:string;
  repoName:string;
  req:Requirement;
  tone:SemanticTone;
  activity:StatusDotProps['activity'];
  statusLabel:string;
  detail:string;
  priority:number;
};
type MobileActiveGroups={
  running:MobileActiveItem[];
  attention:MobileActiveItem[];
  total:number;
  attentionTone:SemanticTone;
  attentionActivity:StatusDotProps['activity'];
  overallTone:SemanticTone;
};
type MobileRepoActivitySummary={
  attention:number;
  attentionTone:SemanticTone;
  running:number;
  runningActivity:StatusDotProps['activity'];
};

const EMPTY_MOBILE_REPO_ACTIVITY:ReadonlyMap<string,MobileRepoActivitySummary>=new Map();

const EMPTY_MOBILE_ACTIVE_GROUPS:MobileActiveGroups={
  running:[],
  attention:[],
  total:0,
  attentionTone:'warning',
  attentionActivity:'static',
  overallTone:'primary'
};

function sameMobileActiveList(a:readonly MobileActiveItem[],b:readonly MobileActiveItem[]):boolean{
  if(a===b)return true;
  if(a.length!==b.length)return false;
  for(let i=0;i<a.length;i++){
    const x=a[i],y=b[i];
    if(x!==y && (
      x.key!==y.key
      || x.repoName!==y.repoName
      || x.tone!==y.tone
      || x.activity!==y.activity
      || x.statusLabel!==y.statusLabel
      || x.detail!==y.detail
      || x.priority!==y.priority
      || !sameSidebarRequirement(x.req,y.req)
    ))return false;
  }
  return true;
}

const EMPTY_REQUIREMENTS:Requirement[]=[];
const EMPTY_STRING_SET:ReadonlySet<string>=new Set();
const EMPTY_EXPANDED:Readonly<Record<string,boolean>>={};

function sameStringArray(a:readonly string[]|undefined,b:readonly string[]):boolean{
  if(a===b)return true;
  if(!a || a.length!==b.length)return false;
  for(let i=0;i<a.length;i++){
    if(a[i]!==b[i])return false;
  }
  return true;
}

function sameSidebarRequirement(a:Requirement,b:Requirement):boolean{
  return a===b || (
    a.id===b.id
    && a.goal===b.goal
    && a.state===b.state
    && a.executionState===b.executionState
    && a.candidate===b.candidate
    && a.candidateReview?.status===b.candidateReview?.status
    && a.candidateReview?.step===b.candidateReview?.step
    && (a.candidateReview?.findings?.length??0)===(b.candidateReview?.findings?.length??0)
    && a.candidateReview?.submission?.status===b.candidateReview?.submission?.status
    && a.handoffToPc===b.handoffToPc
    && Boolean(a.question)===Boolean(b.question)
    && a.question?.mergeCandidate===b.question?.mergeCandidate
    && a.buildView?.stage===b.buildView?.stage
    && a.error===b.error
    && (a.planTasks?.length??0)===(b.planTasks?.length??0)
    && (a.analysisSteps?.length??0)===(b.analysisSteps?.length??0)
    && a.analysisSteps?.at(-1)?.label===b.analysisSteps?.at(-1)?.label
    && a.analysisSteps?.at(-1)?.running===b.analysisSteps?.at(-1)?.running
    && a.branch===b.branch
  );
}

function sameRequirementList(a:readonly Requirement[]|undefined,b:readonly Requirement[]|undefined):boolean{
  if(a===b)return true;
  if(!a || !b || a.length!==b.length)return false;
  for(let i=0;i<a.length;i++){
    if(!sameSidebarRequirement(a[i],b[i]))return false;
  }
  return true;
}

type AttentionSeverityTone='danger'|'warning'|'success';
type RepoAttentionSummary={count:number;tone:AttentionSeverityTone};

const EMPTY_ATTENTION_ITEMS:CrossPcAttentionItem[]=[];
const EMPTY_ATTENTION_MAP:ReadonlyMap<string,CrossPcAttentionItem>=new Map();
const EMPTY_MACHINE_ATTENTION_MAP:ReadonlyMap<string,ReadonlyMap<string,CrossPcAttentionItem>>=new Map();
const attentionSeverityRank:Record<AttentionSeverityTone,number>={danger:3,warning:2,success:1};

function desktopPendingTone(req:Requirement,attention?:CrossPcAttentionItem):AttentionSeverityTone|undefined{
  if(isRequirementHandedOff(req))return undefined;
  if(req.state==='artifact_ready'){
    if(req.error)return 'danger';
    if(req.candidateReview?.status==='running' && (!attention || attention.badge==='待审查合并'))return undefined;
  }
  if(!attention && requirementGroup(req.state)!=='待你决定')return undefined;
  const tone=attention?.tone??reqStatusTone(req.state);
  return tone==='danger' || tone==='warning'?tone:'success';
}

function attentionTimestamp(item:CrossPcAttentionItem):number{
  const ts=item.updatedAt;
  return typeof ts==='number' && Number.isFinite(ts)?ts:0;
}

function attentionTooltipText(item:CrossPcAttentionItem):string{
  const detail=item.detail?.trim();
  return detail?`${item.badge} · ${detail}`:item.badge;
}

function desktopSessionDotActivity(
  item:Pick<Requirement,'state'>,
  attention?:CrossPcAttentionItem
):StatusDotProps['activity']{
  if(attention?.tone==='warning')return 'waiting';
  return isRequirementPulsing(item.state)?'running':'static';
}

function summarizeRepoAttention(
  root:string,
  reqs:readonly Requirement[],
  attentionByKey:ReadonlyMap<string,CrossPcAttentionItem>|undefined
):RepoAttentionSummary|undefined{
  const prefix=root+'\0';
  let count=0;
  let tone:AttentionSeverityTone='success';
  let bestRank=0;
  for(const req of reqs){
    const nextTone=desktopPendingTone(req,attentionByKey?.get(prefix+req.id));
    if(!nextTone)continue;
    count++;
    const rank=attentionSeverityRank[nextTone];
    if(rank>bestRank){
      bestRank=rank;
      tone=nextTone;
    }
  }
  return count>0?{count,tone}:undefined;
}

function rootAttentionSortKey(
  root:string,
  rawReqs:readonly Requirement[]|undefined,
  attentionByKey:ReadonlyMap<string,CrossPcAttentionItem>|undefined
):string{
  if(!attentionByKey)return 'mobile';
  if(!rawReqs?.length || !attentionByKey.size)return '';
  const prefix=root+'\0';
  let sig='';
  for(let i=0;i<rawReqs.length;i++){
    const id=rawReqs[i].id;
    const att=attentionByKey.get(prefix+id);
    if(att)sig+=`${id}\x1f${attentionTimestamp(att)}\0`;
  }
  return sig;
}

const desktopRowHeight=36;
const desktopRowOptions={mobile:false,compact:false};
const desktopRepoTextStart=space.sm+space.md+space.lg+2*space.xs;

function CollapsedRepoAttentionBadge(p:{root:string;summary:RepoAttentionSummary}){
  return <View testID={'sidebar-repo-attention-'+p.root} class="shrink-0 justify-center px-1 rounded-full"
    style={{...discussionBadgeSurface(p.summary.tone),minHeight:20}}>
    <Text class={typeClass.micro+' font-semibold '+toneTextClass(p.summary.tone)} style={tabular}>
      {p.summary.count+' 待办'}
    </Text>
  </View>;
}

function sameInboxItem(x:CrossPcAttentionItem,y:CrossPcAttentionItem):boolean{
  return x===y || (
    x.key===y.key && x.pcId===y.pcId && x.pcName===y.pcName && x.isLocal===y.isLocal
    && x.root===y.root && x.repoName===y.repoName && x.requirementId===y.requirementId
    && x.title===y.title && x.badge===y.badge && x.tone===y.tone
    && (x.detail??undefined)===(y.detail??undefined)
    && (x.updatedAt??0)===(y.updatedAt??0)
  );
}

function sameInboxList(a:readonly CrossPcAttentionItem[]|undefined,b:readonly CrossPcAttentionItem[]):boolean{
  if(a===b)return true;
  if(!a || a.length!==b.length)return false;
  for(let i=0;i<a.length;i++){
    if(!sameInboxItem(a[i],b[i]))return false;
  }
  return true;
}

function sortRequirementsForSidebar(
  raw:readonly Requirement[]|undefined,
  root?:string,
  attentionByKey?:ReadonlyMap<string,CrossPcAttentionItem>
):Requirement[]{
  if(!raw?.length)return EMPTY_REQUIREMENTS;
  if(!attentionByKey){
    const order=(state:string)=>{
      const g=requirementGroup(state);
      return g==='待你决定'?0:g==='进行中'?1:g==='排队'?2:3;
    };
    return raw.slice().reverse().sort((a,b)=>order(a.state)-order(b.state));
  }
  const keyPrefix=(root??'')+'\0';
  const nonAttentionOrder=(state:string)=>{
    const g=requirementGroup(state);
    return g==='进行中'?1:g==='排队'?2:3;
  };
  return raw.slice().reverse().sort((a,b)=>{
    const attA=attentionByKey.get(keyPrefix+a.id);
    const attB=attentionByKey.get(keyPrefix+b.id);
    if(attA && attB)return attentionTimestamp(attB)-attentionTimestamp(attA);
    if(attA)return -1;
    if(attB)return 1;
    return nonAttentionOrder(a.state)-nonAttentionOrder(b.state);
  });
}

function countActiveRequirements(reqs:readonly Requirement[]):number{
  let running=0;
  for(const req of reqs){
    if(isRequirementActive(req.state) || isRequirementActive(req.executionState))running++;
  }
  return running;
}

type StoreRepoEntry={root:string;displayName:string;branch:string;reqs:Requirement[]};
type CachedRootSummary={
  rawReqs:readonly Requirement[]|undefined;
  branch:string;
  attentionSig:string;
  reqs:Requirement[];
  running:number;
  entry?:StoreRepoEntry;
};
type CachedStoreSummary={
  roots:readonly string[];
  names:Map<string,string>;
  byRoot:Map<string,CachedRootSummary>;
  allRepos:StoreRepoEntry[];
  running:number;
};

type MachineEntry={
  id:string;
  name:string;
  isLocal:boolean;
  linkMode:PeerLinkMode;
  online:boolean;
  role:PeerRole;
  running:number;
  store:RepoStore;
  repos:StoreRepoEntry[];
};

function peerLinkBadgeMeta(mode:PeerLinkMode,online:boolean):{label:string;bg:string;text:string}{
  if(!online || mode==='offline')return {label:'离线只读',bg:'bg-muted/75',text:'text-muted-foreground'};
  if(mode==='direct')return {label:'直连',bg:'bg-card border border-border/70',text:'text-foreground'};
  return {label:'隧道',bg:'bg-muted/80',text:'text-muted-foreground'};
}

const cachedSidebarTopHeights=new Map<string,number>();
const cachedSidebarBottomHeights=new Map<string,number>();
function rememberSidebarHeight(cache:Map<string,number>,key:string,height:number){
  if(cache.size>=16 && !cache.has(key)){
    const oldest=cache.keys().next().value;
    if(oldest!==undefined)cache.delete(oldest);
  }
  cache.set(key,height);
}

export type MobileSidebarSearch={
  sources:()=>SessionSearchSource[];
  open:(pc:string,hit:SessionSearchHit)=>void;
};

export function desktopSearchSources(repo:RepoStore,ps:PeerStore|undefined,all:boolean){
  if(!ps?.federated())return [{pcId:'local',pcName:'',store:repo}];
  const current=ps.selectedMachine();
  return [
    {pcId:'local',pcName:'本机',store:ps.localRepo},
    ...ps.peers().map(peer=>({pcId:peer.pcId,pcName:peer.name,store:ps.getStore(peer.pcId)}))
  ].filter(src=>all || src.pcId===current);
}

export function SearchScopeTabs(p:{all:()=>boolean;select:(all:boolean)=>void}){
  return <AppTabs variant="segmented" equal compact={platform.desktop} orientation="horizontal" accessibilityLabel="搜索范围">
    <AppTab label="当前 PC" selected={!p.all()} onPress={()=>p.select(false)}/>
    <AppTab label="全部 PC" selected={p.all()} onPress={()=>p.select(true)}/>
  </AppTabs>;
}

export function searchFeedback(search:ReturnType<typeof createMachineSearch>){
  return computed(()=>{
    const machines=search.machines();
    const failed:string[]=[],cached:string[]=[];
    for(const {src,result} of machines){
      const name=src.pcName || '当前 PC';
      if(result?.status==='failed')failed.push(name);
      if(result?.status==='cached' && src.store)cached.push(name);
    }
    const failure=failed.length>0 && failed.length===machines.length;
    const retained=machines.some(m=>m.result?.status==='failed' && m.result.hits.length);
    const message=[
      failure?'搜索失败，无法读取可用缓存。':failed.length?failed.join('、')+' 未能完成搜索。':'',
      retained?'已保留上次结果。':'',
      cached.length?cached.join('、')+' 仅显示缓存结果。':''
    ].join('');
    return {message,failure,limited:machines.some(m=>m.result && m.result.status!=='live')};
  });
}

export function SearchNotice(p:{message:string;busy:boolean;retry:()=>void}){
  return <If when={!!p.message}>
    <View accessibilityLiveRegion="polite" class="flex-row items-center gap-2 py-1" style={{minWidth:0}}>
      <Text class={`flex-1 ${typeClass.caption} text-warning`} style={{minWidth:0}}>{p.message}</Text>
      <Action size="sm" touch={!platform.desktop} label="重试" accessibilityLabel="重试搜索" busy={p.busy} onPress={p.retry}/>
    </View>
  </If>;
}

export function createSidebarSearch(){
  const open=signal(false),filter=signal(''),all=signal(false);
  function close(){
    batch(()=>{open.set(false);filter.set('');all.set(false);});
  }
  return {open,filter,all,close};
}

export function RepoSidebar(p:{
  sidebarSearch?:ReturnType<typeof createSidebarSearch>;
  mobileSearch?:MobileSidebarSearch;
  repo:RepoStore;
  visible:()=>boolean;
  peerStore?:PeerStore;
  quota?:QuotaStore;
  quotaCanLogin?:()=>boolean;
  onQuotaLogin?:(provider:QuotaProviderId)=>void;
  compact:()=>boolean;
  railCollapsed:()=>boolean;
  mobileView?:()=>MobileSidebarView;
  onMobileViewChange?:(view:MobileSidebarView)=>void;
  settingsOpen:()=>boolean;
  onOpenSettings:()=>void;
  onOpenSearch?:()=>void;
  onToggleRail:()=>void;
  onCloseDrawer:()=>void;
  onRemoteSettings?:()=>void;
  remoteStatus?:()=>{name:string;status:string;tone:SemanticTone};
  updateStatusDot?:()=>UpdateStatusDot|undefined;
  apkStatusDot?:()=>UpdateStatusDot|undefined;
}){
  const r=()=>p.repo;
  const isMobile=p.repo.mobile;
  const ps=p.peerStore;
  const federated=()=>!isMobile && !!ps?.federated();
  const settingsActive=()=>p.settingsOpen();
  const phone=()=>isMobile && p.compact();
  const {open:searchOpen,filter,all:searchAll,close:closeSidebarSearch}=p.sidebarSearch??createSidebarSearch();
  function openSidebarSearch(){searchOpen.set(true);}
  const localMobileView=signal<MobileSidebarView>('repos');
  const mobileView=():MobileSidebarView=>p.mobileView?p.mobileView():localMobileView();
  function setMobileView(next:MobileSidebarView){
    if(!p.mobileView)localMobileView.set(next);
    p.onMobileViewChange?.(next);
  }
  const query=computed(()=>searchOpen() && p.visible()?filter().trim().toLowerCase():'');
  const searchTokens=computed(()=>query().split(/\s+/).filter(Boolean));
  const mobileIslandSize=()=>mobileTouchSize()??44;
  const mobileWidth=signal(0);
  const narrowMobile=computed(()=>mobileWidth()<304*textScale());
  const keyboardHeight=()=>keyboardFrame().height;
  const keyboardOpen=computed(()=>keyboardHeight()>0);
  const hasPhoneBottomDock=computed(()=>!searchOpen() && (!phone() || !keyboardOpen()));
  // 抽屉使用独立 Overlay，宽屏分栏由 MobileShell 避让键盘。
  const mobileBottomInset=()=>keyboardOpen()?(phone()?Math.max(safeArea().bottom,keyboardHeight()):0):safeArea().bottom;
  const measuredTop=linkedSignal<{key:string;height:number}|null>(()=>{void phone();return null;});
  const measuredBottom=linkedSignal<{key:string;height:number}|null>(()=>{void phone();void hasPhoneBottomDock();return null;});
  const phoneHeaderMotion=isMobile?(()=>{
    const scrollY=createAnimatedValue(0);
    const clamp=scrollY.diffClamp(0,24,{snap:true});
    return {
      scrollY,
      translateY:clamp.interpolate({inputRange:[0,24],outputRange:[0,-4],extrapolate:'clamp'}),
      scale:clamp.interpolate({inputRange:[0,24],outputRange:[1,0.98],extrapolate:'clamp'}),
      opacity:clamp.interpolate({inputRange:[0,24],outputRange:[1,0.94],extrapolate:'clamp'})
    };
  })():undefined;
  const hasPhoneRemote=()=>!!(p.onRemoteSettings && p.remoteStatus?.());
  const phoneBottomKey=computed(()=>`${Math.round(mobileBottomInset())}:${mobileIslandSize()}:${fontScalePercent()}:${hasPhoneRemote()}`);
  const estimatedPhoneBottomHeight=computed(()=>mobileGlassBottomOffset(mobileBottomInset(),true,
    hasPhoneRemote()?Math.max(0,Math.round(36*textScale())+space.sm-mobileIslandSize())+2:2));
  const phoneBottomOverlayHeight=computed(()=>{
    if(!hasPhoneBottomDock())return mobileBottomInset();
    const key=phoneBottomKey();
    const measured=measuredBottom();
    if(measured && measured.key===key)return measured.height;
    return cachedSidebarBottomHeights.get(key)??estimatedPhoneBottomHeight();
  });
  let railDisposed=false;
  cleanup(()=>{railDisposed=true;});
  const mobileViewOpacity=createAnimatedValue(1);
  const mobileViewShift=createAnimatedValue(0);
  let lastMobileView=untracked(mobileView);
  let mobileViewAnimDirty=false;
  let mobileViewAnimSeq=0;
  let mobileViewAnim:CompositeAnimation|null=null;
  const stopMobileViewAnim=()=>{
    if(mobileViewAnim){
      mobileViewAnim.stop();
      mobileViewAnim=null;
    }
  };
  cleanup(()=>{mobileViewAnimSeq++;stopMobileViewAnim();});
  if(isMobile){
    effect(()=>{
      const visible=p.visible() && !p.railCollapsed();
      const next=mobileView();
      const searching=searchOpen();
      const reduced=reduceMotion();
      if(next===lastMobileView){
        if((reduced || !visible || searching) && mobileViewAnimDirty){
          const seq=++mobileViewAnimSeq;
          stopMobileViewAnim();
          queueMicrotask(()=>{
            if(railDisposed || seq!==mobileViewAnimSeq)return;
            mobileViewAnimDirty=false;
            mobileViewOpacity.set(1);
            mobileViewShift.set(0);
          });
        }
        return;
      }
      const prev=lastMobileView;
      lastMobileView=next;
      const seq=++mobileViewAnimSeq;
      stopMobileViewAnim();
      if(!visible || searching || reduced){
        queueMicrotask(()=>{
          if(railDisposed || seq!==mobileViewAnimSeq)return;
          mobileViewAnimDirty=false;
          mobileViewOpacity.set(1);
          mobileViewShift.set(0);
        });
        return;
      }
      const initialShift=next==='active' && prev==='repos'?10:-10;
      queueMicrotask(()=>{
        if(railDisposed || seq!==mobileViewAnimSeq || reduceMotion() || searchOpen() || !p.visible() || p.railCollapsed())return;
        mobileViewAnimDirty=true;
        mobileViewOpacity.set(0.65);
        mobileViewShift.set(initialShift);
        const anim=Animated.parallel([
          Animated.timing(mobileViewOpacity,{toValue:1,duration:motion.fast,easing:'easeOut'}),
          Animated.spring(mobileViewShift,{toValue:0,...spring.snappy})
        ]);
        mobileViewAnim=anim;
        void anim.start(()=>{if(mobileViewAnim===anim)mobileViewAnim=null;});
      });
    });
  }
  if(phoneHeaderMotion){
    let lastPhone=untracked(phone);
    let lastQuery=untracked(query);
    let lastHeaderView=untracked(mobileView);
    effect(()=>{
      const isPhone=phone();
      const q=query();
      const view=mobileView();
      if(!isPhone){
        lastPhone=false;
        lastQuery=q;
        lastHeaderView=view;
        return;
      }
      const changed=!lastPhone || q!==lastQuery || view!==lastHeaderView;
      lastPhone=true;
      lastQuery=q;
      lastHeaderView=view;
      if(!changed)return;
      let active=true;
      queueMicrotask(()=>{
        if(active && !railDisposed)phoneHeaderMotion.scrollY.set(0);
      });
      return ()=>{active=false;};
    });
  }
  const initialCollapsed=untracked(()=>p.railCollapsed());
  const expandedMounted=computed<boolean>((prev:boolean|undefined)=>Boolean(prev || !p.railCollapsed()));
  const collapsedMounted=computed<boolean>((prev:boolean|undefined)=>Boolean(prev || p.railCollapsed()));
  const expandedOpacity=createAnimatedValue(initialCollapsed?0:1);
  const expandedShift=createAnimatedValue(0);
  const collapsedOpacity=createAnimatedValue(initialCollapsed?1:0);
  const collapsedShift=createAnimatedValue(0);
  let lastRailCollapsed=initialCollapsed;
  let railAnimDirty=false;
  let railAnimSeq=0;
  let railAnim:CompositeAnimation|null=null;
  const stopRailAnim=()=>{
    if(railAnim){
      railAnim.stop();
      railAnim=null;
    }
  };
  cleanup(()=>{railAnimSeq++;stopRailAnim();});
  effect(()=>{
    const collapsed=p.railCollapsed();
    const isCompact=p.compact();
    const reduced=reduceMotion();
    if(collapsed===lastRailCollapsed){
      if(reduced && railAnimDirty){
        const seq=++railAnimSeq;
        stopRailAnim();
        queueMicrotask(()=>{
          if(railDisposed || seq!==railAnimSeq)return;
          railAnimDirty=false;
          expandedOpacity.set(collapsed?0:1);
          expandedShift.set(0);
          collapsedOpacity.set(collapsed?1:0);
          collapsedShift.set(0);
        });
      }
      return;
    }
    lastRailCollapsed=collapsed;
    const seq=++railAnimSeq;
    stopRailAnim();
    if(isCompact || reduced){
      queueMicrotask(()=>{
        if(railDisposed || seq!==railAnimSeq)return;
        railAnimDirty=false;
        expandedOpacity.set(collapsed?0:1);
        expandedShift.set(0);
        collapsedOpacity.set(collapsed?1:0);
        collapsedShift.set(0);
      });
      return;
    }
    queueMicrotask(()=>{
      if(railDisposed || seq!==railAnimSeq)return;
      railAnimDirty=true;
      if(collapsed){
        expandedOpacity.set(0);
        expandedShift.set(0);
        collapsedOpacity.set(0);
        collapsedShift.set(-8);
        const anim=Animated.parallel([
          Animated.timing(collapsedOpacity,{toValue:1,duration:motion.fast,easing:'easeOut'}),
          Animated.spring(collapsedShift,{toValue:0,...spring.snappy})
        ]);
        railAnim=anim;
        void anim.start(()=>{if(railAnim===anim)railAnim=null;});
      }else{
        collapsedOpacity.set(0);
        collapsedShift.set(0);
        expandedOpacity.set(0);
        expandedShift.set(-14);
        const anim=Animated.parallel([
          Animated.timing(expandedOpacity,{toValue:1,duration:motion.fast,easing:'easeOut'}),
          Animated.spring(expandedShift,{toValue:0,...spring.fluid})
        ]);
        railAnim=anim;
        void anim.start(()=>{if(railAnim===anim)railAnim=null;});
      }
    });
  });
  const chevronStyle=(open:boolean)=>({
    flexShrink:0,
    transform:[{rotate:open?'90deg':'0deg'}],
    transitionProperty:'transform',
    transitionDuration:reduceMotion()?0:motion.reveal,
    transitionTimingFunction:easeOutCurve
  });

  const sessionsActive=()=>!isMobile || (p.visible() && !p.railCollapsed() && lifecycle()==='active');
  const railHidden=()=>p.railCollapsed() || !sessionsActive();
  const mobileTap=isMobile?createMobileSessionTap(sessionsActive):undefined;
  const openingRepo=linkedSignal<{root:string;error?:string}|null>(()=>{
    void sessionsActive();void mobileView();void searchOpen();void settingsActive();
    return null;
  });

  async function openMobileRepo(root:string,create=false){
    if(!sessionsActive())return;
    const store=r();
    if(store.repoFor(root)){
      openNewReq(root);
      return;
    }
    const previous=openingRepo();
    if(previous?.root===root && !previous.error)return;
    hapticSelection();
    const pending={root};
    openingRepo.set(pending);
    const current=()=>!railDisposed && openingRepo()===pending && sessionsActive();
    try{
      const opened=await store.openUnloadedSidebarRepo(root,create,current);
      if(current() && opened)p.onCloseDrawer();
    }catch(e){
      if(current())openingRepo.set({root,error:formatAccessError(e)});
    }finally{
      if(current())openingRepo.set(null);
    }
  }

  function openRepoReq(root:string,rid:string){
    if(!sessionsActive())return;
    openingRepo.set(null);
    if(isMobile && (r().activeRepo()!==root || r().requirement()!==rid))hapticSelection();
    const terms=platform.desktop && searchTokens().length?searchTokens():undefined;
    p.onCloseDrawer();
    void r().selectRequirement(root,rid,terms);
  }

  function openNewReq(root:string){
    openingRepo.set(null);
    if(isMobile && (r().activeRepo()!==root || r().requirement()))hapticSelection();
    p.onCloseDrawer();
    void r().startNewRequirement(root);
  }

  function addLocalRepo(){
    p.onCloseDrawer();
    ps?.selectLocalMachine();
    (ps?.localRepo??r()).openAddRepoDialog();
  }

  function startPrimaryNewReq(){
    const cur=r();
    const root=cur.activeRepo() || cur.repos()[0];
    if(root){
      if(!cur.disconnected())openNewReq(root);
    }else if(!isMobile)addLocalRepo();
  }

  function AddRepoButton(){
    return <IconButton size={p.railCollapsed()?'lg':'md'} icon="folderPlus" label="添加本地仓库" onPress={addLocalRepo}/>;
  }

  function SettingsButton(){
    const statusDot=()=>p.updateStatusDot?.()??p.apkStatusDot?.();
    const label=()=>['设置',statusDot()?.label].filter(Boolean).join('，');
    const hint=()=>isMobile?(statusDot()?'打开运行环境查看更新':undefined):label()+' ('+keymap.label('mod+,')+')';
    const island=()=>isMobile && !p.railCollapsed();
    return <If when={!isMobile && !p.railCollapsed()} else={
      <View class={island()?'relative self-start items-center justify-center rounded-full overflow-hidden':'relative self-center'}
        style={island()?{minWidth:mobileIslandSize(),minHeight:mobileIslandSize(),...mobileGlassIslandSurface()}:undefined}>
        <IconButton icon="settings" label={label()} round={island()} touch={isMobile} selected={settingsActive()}
          hint={hint()} onPress={p.onOpenSettings}/>
        <If when={statusDot()}>
          {dot=><View class="absolute" style={{top:7,right:7,pointerEvents:'none'}}><StatusDot tone={dot().tone} activity={dot().activity} pulse={dot().pulse}/></View>}
        </If>
      </View>
    }>
      <Button accessibilityLabel={label()} tooltip={tooltip(hint())} selected={settingsActive()} onPress={p.onOpenSettings}
        class={`w-full flex-row items-center ${layoutSpace.inlineGap} ${layoutSpace.rowPad} rounded-lg hover:bg-muted/85 active:bg-accent selected:bg-accent ${focusRingClass}`}
        style={{minHeight:desktopRowHeight,...pressTransition()}}>
        <Glyph name="settings" size={16} navigation selected={settingsActive()} tone="muted" animate={false}/>
        <Text class={settingsActive()?'shrink-0 text-action-soft-foreground':'shrink-0 text-foreground'}
          style={{...typeScale.label,fontWeight:settingsActive()?600:500}}>设置</Text>
        <View class="flex-1 flex-row items-center justify-end gap-1" style={{minWidth:0}}>
          <If when={statusDot()}>
            {dot=><>
              <StatusDot tone={dot().tone} activity={dot().activity} pulse={dot().pulse}/>
              <Text class={`${typeClass.caption} ${toneTextClass(dot().tone)}`} style={{flexShrink:1}}>{dot().label}</Text>
            </>}
          </If>
        </View>
        <Glyph name="chevronRight" size={14} tone="muted"/>
      </Button>
    </If>;
  }

  const allDesktopAttention=computed<CrossPcAttentionItem[]>((previous:CrossPcAttentionItem[]|undefined)=>{
    if(isMobile)return previous===EMPTY_ATTENTION_ITEMS?previous:EMPTY_ATTENTION_ITEMS;
    let next:CrossPcAttentionItem[];
    if(ps){
      next=ps.attentionInbox();
    }else{
      const store=r();
      const roots=store.repos();
      store.snapshots();
      const nativeStore=typeof store.snapshotStore==='function'?store.snapshotStore():null;
      next=nativeStore && roots.length
        ? (nativeStore.attentionInbox([{pcId:'local',pcName:'本机',isLocal:true,roots}]) as CrossPcAttentionItem[])
        : EMPTY_ATTENTION_ITEMS;
    }
    if(!next.length)return previous===EMPTY_ATTENTION_ITEMS?previous:EMPTY_ATTENTION_ITEMS;
    if(previous && sameInboxList(previous,next))return previous;
    return next;
  });

  const attentionByMachine=computed<ReadonlyMap<string,ReadonlyMap<string,CrossPcAttentionItem>>>(()=>{
    const items=allDesktopAttention();
    if(!items.length)return EMPTY_MACHINE_ATTENTION_MAP;
    const byMachine=new Map<string,Map<string,CrossPcAttentionItem>>();
    for(const item of items){
      let byKey=byMachine.get(item.pcId);
      if(!byKey){
        byKey=new Map();
        byMachine.set(item.pcId,byKey);
      }
      const key=item.root+'\0'+item.requirementId;
      if(!byKey.has(key))byKey.set(key,item);
    }
    return byMachine;
  });

  const desktopActivityOpen=signal(false);
  const desktopWidth=signal(0);
  const branchWidth=computed(()=>{
    // Reserve eight characters for the repository name before showing a branch.
    const available=desktopWidth()-2*space.md-desktopRepoTextStart-space.sm-space.gutter-space.xs;
    return Math.min(84,available-Math.round(8*typeScale.label.fontSize*textScale()));
  });

  function repoTransientStatus(root:string,cur=r()){
    if(cur.actionBusy('remove-repo',root,''))return '正在移除';
    if(cur.repoLoading(root))return '正在读取';
    return '';
  }

  function requirementBusyStatus(root:string,item:Requirement,store:RepoStore=r()){
    if(store.actionBusy('rename',root,item.id))return '正在重命名';
    if(store.actionBusy('delete',root,item.id))return '正在删除';
    return '';
  }

  function requirementStatus(root:string,item:Requirement,store:RepoStore=r()){
    const busy=requirementBusyStatus(root,item,store);
    if(busy)return busy;
    if(item.state==='artifact_ready'){
      if(item.candidateReview?.status==='running')return '候选审查中';
      if(item.error?.trim())return '交付异常，候选已保留';
    }
    const label=requirementStateLabel(item);
    return label===item.state?requirementInlineStatus(item):label;
  }

  const storeCache=new WeakMap<RepoStore,CachedStoreSummary>();
  const patchableCache=new WeakMap<RepoStore,Map<string,{tasksRef:readonly TaskRow[]|undefined;set:ReadonlySet<string>}>>();

  function readPatchableReqs(store:RepoStore,root:string):ReadonlySet<string>{
    const tasks=store.snapshots()[root]?.tasks;
    let byRoot=patchableCache.get(store);
    if(!byRoot){
      byRoot=new Map();
      patchableCache.set(store,byRoot);
    }
    const cached=byRoot.get(root);
    if(cached && cached.tasksRef===tasks)return cached.set;
    if(!tasks?.length){
      byRoot.set(root,{tasksRef:tasks,set:EMPTY_STRING_SET});
      return EMPTY_STRING_SET;
    }
    const next=new Set<string>();
    for(const t of tasks){
      if(t.artifact || t.dir)next.add(t.requirement);
    }
    if(!next.size){
      byRoot.set(root,{tasksRef:tasks,set:EMPTY_STRING_SET});
      return EMPTY_STRING_SET;
    }
    if(cached && cached.set.size===next.size){
      let same=true;
      for(const id of next){
        if(!cached.set.has(id)){same=false;break;}
      }
      if(same){
        cached.tasksRef=tasks;
        return cached.set;
      }
    }
    byRoot.set(root,{tasksRef:tasks,set:next});
    return next;
  }

  const sidebarSearchTargets=computed<SessionSearchSource[]>(()=>{
    if(!query())return [];
    if(!isMobile || !p.mobileSearch)return desktopSearchSources(r(),ps,searchAll());
    return p.mobileSearch.sources().filter(src=>src.store || searchAll());
  });
  const search=createMachineSearch(sidebarSearchTargets,searchTokens,()=>40,()=>ps?.snapshotStore()??null);
  const sidebarSearching=search.searching;
  const feedback=searchFeedback(search);
  const searchHitsByMachine=computed(()=>{
    const byMachine=new Map<string,Map<string,SessionSearchHit>>();
    for(const {src,result} of search.machines()){
      if(!result?.hits.length || !src.store)continue;
      const hits=new Map<string,SessionSearchHit>();
      for(const hit of result.hits)hits.set(hit.root+'\0'+hit.id,hit);
      byMachine.set(src.pcId,hits);
    }
    return byMachine;
  });

  function filterRepoEntries(allRepos:StoreRepoEntry[],q:string,hitsForMachine?:Map<string,SessionSearchHit>):StoreRepoEntry[]{
    if(!q)return allRepos;
    const toks=q.split(/\s+/).filter(Boolean);
    const out:StoreRepoEntry[]=[];
    for(const entry of allRepos){
      const repoHay=[repoBasename(entry.root),entry.displayName,entry.branch].join(' ').toLowerCase();
      const repoMatch=toks.every(tok=>repoHay.includes(tok));
      if(repoMatch && !hitsForMachine?.size){
        out.push(entry);
        continue;
      }
      const matchedReqs=entry.reqs.filter(item=>{
        if(repoMatch)return true;
        if(hitsForMachine?.has(entry.root+'\0'+item.id))return true;
        const goal=(item.goal?.trim()||'未命名会话').toLowerCase();
        return toks.every(tok=>goal.includes(tok));
      });
      if(hitsForMachine?.size && matchedReqs.length>1){
        matchedReqs.sort((a,b)=>{
          const ha=hitsForMachine.get(entry.root+'\0'+a.id);
          const hb=hitsForMachine.get(entry.root+'\0'+b.id);
          if(ha && hb)return ha.score-hb.score || ha.rank-hb.rank || ha.order-hb.order;
          if(ha)return -1;
          if(hb)return 1;
          return 0;
        });
      }
      if(repoMatch || matchedReqs.length){
        const sameRef=matchedReqs.length===entry.reqs.length && matchedReqs.every((req,idx)=>req===entry.reqs[idx]);
        out.push(sameRef?entry:{root:entry.root,displayName:entry.displayName,branch:entry.branch,reqs:matchedReqs});
      }
    }
    return out;
  }

  function sameStoreRepoEntries(a:readonly StoreRepoEntry[],b:readonly StoreRepoEntry[]):boolean{
    if(a===b)return true;
    if(a.length!==b.length)return false;
    for(let i=0;i<a.length;i++){
      const x=a[i],y=b[i];
      if(x!==y && (x.root!==y.root || x.displayName!==y.displayName || x.branch!==y.branch || x.reqs!==y.reqs))return false;
    }
    return true;
  }

  function readStoreSummary(
    store:RepoStore,
    attentionByKey?:ReadonlyMap<string,CrossPcAttentionItem>
  ):CachedStoreSummary{
    const roots=store.repos();
    const snaps=store.snapshots();
    const prev=storeCache.get(store);
    const rootsChanged=!prev || !sameStringArray(prev.roots,roots);
    const names=rootsChanged?repoDisplayNames(roots):prev.names;
    let nextByRoot:Map<string,CachedRootSummary>|undefined=rootsChanged?new Map<string,CachedRootSummary>():undefined;
    let anyRootChanged=rootsChanged;
    let running=0;

    const ensureNextByRoot=(index:number)=>{
      if(nextByRoot)return nextByRoot;
      const map=new Map<string,CachedRootSummary>();
      for(let j=0;j<index;j++){
        const rootKey=roots[j];
        const existing=prev?.byRoot.get(rootKey);
        if(existing)map.set(rootKey,existing);
      }
      nextByRoot=map;
      return map;
    };

    for(let i=0;i<roots.length;i++){
      const root=roots[i];
      const snap=snaps[root];
      const rawReqs=snap?.requirements;
      const branch=snap?.repo?.branch??'';
      const attentionSig=rootAttentionSortKey(root,rawReqs,attentionByKey);
      const prevRoot=prev?.byRoot.get(root);
      if(prevRoot && prevRoot.rawReqs===rawReqs && prevRoot.branch===branch && prevRoot.attentionSig===attentionSig){
        nextByRoot?.set(root,prevRoot);
        running+=prevRoot.running;
        continue;
      }
      if(prevRoot && prevRoot.attentionSig===attentionSig && sameRequirementList(prevRoot.rawReqs,rawReqs)){
        prevRoot.rawReqs=rawReqs;
        if(prevRoot.branch===branch){
          nextByRoot?.set(root,prevRoot);
        }else{
          anyRootChanged=true;
          ensureNextByRoot(i).set(root,{...prevRoot,branch});
        }
        running+=prevRoot.running;
        continue;
      }
      anyRootChanged=true;
      const reqs=sortRequirementsForSidebar(rawReqs,root,attentionByKey);
      const rootRunning=countActiveRequirements(reqs);
      ensureNextByRoot(i).set(root,{rawReqs,branch,attentionSig,reqs,running:rootRunning});
      running+=rootRunning;
    }

    if(!anyRootChanged && prev && prev.running===running){
      return prev;
    }

    const byRoot=nextByRoot??prev!.byRoot;
    const allRepos:StoreRepoEntry[]=roots.map(root=>{
      const summary=byRoot.get(root)!;
      const displayName=names.get(root)??repoBasename(root);
      const prevEntry=prev?.byRoot.get(root)?.entry;
      const entry=prevEntry && prevEntry.displayName===displayName && prevEntry.branch===summary.branch && prevEntry.reqs===summary.reqs
        ? prevEntry
        : {root,displayName,branch:summary.branch,reqs:summary.reqs};
      summary.entry=entry;
      return entry;
    });
    const stableAllRepos=prev && sameStoreRepoEntries(prev.allRepos,allRepos)?prev.allRepos:allRepos;
    const nextEntry:CachedStoreSummary={
      roots,
      names,
      byRoot,
      allRepos:stableAllRepos,
      running
    };
    storeCache.set(store,nextEntry);
    return nextEntry;
  }

  const machineEntries=computed<MachineEntry[]>((previous:MachineEntry[]|undefined)=>{
    if(!federated() || !ps)return previous?.length===0?previous:[];
    const q=query();
    const hitsMap=q?searchHitsByMachine():undefined;
    const machineAttention=attentionByMachine();
    const list:MachineEntry[]=[];
    const localSummary=readStoreSummary(ps.localRepo,machineAttention.get('local')??EMPTY_ATTENTION_MAP);
    const localRepos=q?filterRepoEntries(localSummary.allRepos,q,hitsMap?.get('local')):localSummary.allRepos;
    const inScope=(pcId:string)=>!q || searchAll() || pcId===ps.selectedMachine();
    if(inScope('local') && (!q || localRepos.length>0)){
      list.push({
        id:'local',
        name:'本机',
        isLocal:true,
        linkMode:'direct',
        online:true,
        role:'owner',
        running:localSummary.running,
        store:ps.localRepo,
        repos:localRepos
      });
    }
    for(const peer of ps.peers()){
      if(!inScope(peer.pcId))continue;
      const pStore=ps.getStore(peer.pcId);
      const pSummary=readStoreSummary(pStore,machineAttention.get(peer.pcId)??EMPTY_ATTENTION_MAP);
      const peerRepos=q?filterRepoEntries(pSummary.allRepos,q,hitsMap?.get(peer.pcId)):pSummary.allRepos;
      if(q && !peerRepos.length && !peer.name.toLowerCase().includes(q))continue;
      list.push({
        id:peer.pcId,
        name:peer.name,
        isLocal:false,
        linkMode:peer.linkMode,
        online:peer.online,
        role:peer.role,
        running:Math.max(pSummary.running,peer.activeJobs??0),
        store:pStore,
        repos:q && !peerRepos.length?pSummary.allRepos:peerRepos
      });
    }
    if(previous && previous.length===list.length){
      let same=true;
      for(let i=0;i<list.length;i++){
        const a=previous[i],b=list[i];
        if(a.id!==b.id || a.name!==b.name || a.isLocal!==b.isLocal || a.linkMode!==b.linkMode
          || a.online!==b.online || a.role!==b.role || a.running!==b.running
          || a.store!==b.store || !sameStoreRepoEntries(a.repos,b.repos)){
          same=false;
          break;
        }
      }
      if(same)return previous;
    }
    return list;
  });

  const activeMachine=computed(()=>{
    if(!federated() || !ps)return undefined;
    const list=machineEntries();
    return list.find(m=>m.id===ps.selectedMachine())??list[0];
  });

  const activeMachineId=()=>ps?.selectedMachine()??'local';

  const visibleRepos=computed<StoreRepoEntry[]>((previous:StoreRepoEntry[]|undefined)=>{
    if(federated())return previous?.length===0?previous:[];
    const q=query();
    const attention=!isMobile?(attentionByMachine().get('local')??EMPTY_ATTENTION_MAP):undefined;
    const summary=readStoreSummary(r(),attention);
    const next=q?filterRepoEntries(summary.allRepos,q,searchHitsByMachine().get('local')):summary.allRepos;
    return previous && sameStoreRepoEntries(previous,next)?previous:next;
  });
  const visibleRepoNames=computed(()=>{
    const q=query();
    if(!q)return null;
    return repoDisplayNames(visibleRepos().map(x=>x.root));
  });

  const mobileActiveGroups=computed<MobileActiveGroups>((previous:MobileActiveGroups|undefined)=>{
    if(!isMobile)return previous===EMPTY_MOBILE_ACTIVE_GROUPS?previous:EMPTY_MOBILE_ACTIVE_GROUPS;
    const store=r();
    const summary=readStoreSummary(store);
    const snaps=store.snapshots();
    const running:MobileActiveItem[]=[];
    const attention:MobileActiveItem[]=[];
    for(const repo of summary.allRepos){
      const snap=snaps[repo.root];
      let tasksByReq:Map<string,TaskRow[]>|undefined;
      const getReqTasks=(rid:string)=>{
        if(!snap?.tasks?.length)return undefined;
        if(!tasksByReq){
          tasksByReq=new Map();
          for(const t of snap.tasks){
            const list=tasksByReq.get(t.requirement);
            if(list)list.push(t);
            else tasksByReq.set(t.requirement,[t]);
          }
        }
        return tasksByReq.get(rid);
      };
      for(const req of repo.reqs){
        const draftPending=draftPendingDecisionStatus(req,snap?.messages);
        const question=req.question && !req.question.mergeCandidate && !isRequirementHandedOff(req) && !MOBILE_TERMINAL_STATES.has(req.state);
        if(!draftPending && !question && isMobileRunningRequirement(req)){
          const queued=req.state==='waiting' || req.state==='queued';
          const statusLabel=requirementInlineStatus(req);
          running.push({
            key:repo.root+'\0'+req.id,
            root:repo.root,
            repoName:repo.displayName,
            req,
            tone:'primary',
            activity:queued?'static':'running',
            statusLabel,
            detail:formatMobileActiveDetail(req,getReqTasks(req.id),repo.branch,statusLabel),
            priority:queued?1:0
          });
          continue;
        }
        if(MOBILE_ATTENTION_STATES.has(req.state) || draftPending || question){
          const decision=mobileRequirementTone(req)!=='danger' && (question || draftPending);
          const tone=decision?'warning':mobileRequirementTone(req);
          const statusLabel=decision?(question || draftPending==='awaitingAnswer'?'待回答':'待确认'):requirementInlineStatus(req);
          attention.push({
            key:repo.root+'\0'+req.id,
            root:repo.root,
            repoName:repo.displayName,
            req,
            tone,
            activity:tone==='warning'?'waiting':'static',
            statusLabel,
            detail:formatMobileActiveDetail(req,getReqTasks(req.id),repo.branch,statusLabel,draftPending),
            priority:tone==='danger'?0:decision || req.state==='ready'?1:tone==='warning'?2:3
          });
        }
      }
    }
    running.sort((a,b)=>a.priority-b.priority);
    attention.sort((a,b)=>a.priority-b.priority);
    const total=running.length+attention.length;
    const hasDanger=attention.some(item=>item.tone==='danger');
    const hasWarning=attention.some(item=>item.tone==='warning');
    const attentionTone:SemanticTone=hasDanger
      ? 'danger'
      : hasWarning
        ? 'warning'
        : 'success';
    const overallTone:SemanticTone=hasDanger
      ? 'danger'
      : hasWarning
        ? 'warning'
        : running.length>0
          ? 'primary'
          : 'success';
    const attentionActivity:StatusDotProps['activity']=attentionTone==='warning'?'waiting':'static';
    if(previous && previous.total===total
      && previous.attentionTone===attentionTone
      && previous.attentionActivity===attentionActivity
      && previous.overallTone===overallTone
      && sameMobileActiveList(previous.running,running)
      && sameMobileActiveList(previous.attention,attention)){
      return previous;
    }
    if(total===0)return EMPTY_MOBILE_ACTIVE_GROUPS;
    return {running,attention,total,attentionTone,attentionActivity,overallTone};
  });
  const mobileActivityByKey=computed(()=>{
    const {running,attention}=mobileActiveGroups();
    const entries=new Map<string,MobileActiveItem>();
    for(const item of running)entries.set(item.key,item);
    for(const item of attention)entries.set(item.key,item);
    return entries;
  });
  const mobileRepoActivityByRoot=computed<ReadonlyMap<string,MobileRepoActivitySummary>>(()=>{
    const {running,attention}=mobileActiveGroups();
    if(!running.length && !attention.length)return EMPTY_MOBILE_REPO_ACTIVITY;
    const byRoot=new Map<string,MobileRepoActivitySummary>();
    const ensure=(root:string)=>{
      let entry=byRoot.get(root);
      if(!entry){
        entry={attention:0,attentionTone:'success',running:0,runningActivity:'static'};
        byRoot.set(root,entry);
      }
      return entry;
    };
    for(const item of attention){
      const entry=ensure(item.root);
      entry.attention++;
      if(item.tone==='danger')entry.attentionTone='danger';
      else if(item.tone==='warning' && entry.attentionTone!=='danger')entry.attentionTone='warning';
    }
    for(const item of running){
      const entry=ensure(item.root);
      entry.running++;
      if(item.activity==='running')entry.runningActivity='running';
    }
    return byRoot;
  });

  const separateCounts=computed(()=>isMobile && !searchOpen() && narrowMobile() && mobileActiveGroups().total>0);
  const phoneTopKey=computed(()=>`${Math.round(safeArea().top)}:${mobileIslandSize()}:${fontScalePercent()}:${searchOpen()}:${separateCounts()}`);
  const estimatedPhoneTopHeight=computed(()=>mobileGlassTopOffset(safeArea().top,2+(separateCounts()?space.xs+space.sm+typeScale.micro.lineHeight*textScale():0)));
  const phoneTopOverlayHeight=computed(()=>{
    const key=phoneTopKey();
    const measured=measuredTop();
    if(measured && measured.key===key)return measured.height;
    return cachedSidebarTopHeights.get(key)??estimatedPhoneTopHeight();
  });

  const activeTabA11yLabel=computed(()=>{
    const groups=mobileActiveGroups();
    if(groups.total===0)return '活跃会话，当前无活跃项';
    return `活跃会话，${groups.attention.length} 个待处理，${groups.running.length} 个正在执行`;
  });

  function changeMobileView(next:MobileSidebarView){
    if(mobileView()===next)return;
    hapticSelection();
    setMobileView(next);
  }

  function MobileActiveCounts(p:{collapsed?:boolean}){
    const inline=()=>!p.collapsed && !narrowMobile();
    const attentionCount=()=>mobileActiveGroups().attention.length;
    const runningCount=()=>mobileActiveGroups().running.length;
    const overallTone=()=>mobileActiveGroups().overallTone;
    return <If when={inline()} else={
      <View testID="sidebar-mobile-tab-active-count"
        class={p.collapsed
          ? 'items-center'
          : 'self-center flex-row items-center gap-3 px-3 py-1 rounded-full bg-sidebar'}>
        <If when={attentionCount()>0}>
          <Text class={`${typeClass.micro} font-semibold ${toneTextClass(mobileActiveGroups().attentionTone)}`}
            style={{...tabular,numberOfLines:1}}>
            {'待办 '+attentionCount()}
          </Text>
        </If>
        <If when={runningCount()>0}>
          <Text class={`${typeClass.micro} font-medium text-primary`} style={{...tabular,numberOfLines:1}}>
            {'运行 '+runningCount()}
          </Text>
        </If>
      </View>
    }>
      <View testID="sidebar-mobile-tab-active-count"
        class="shrink-0 items-center justify-center px-1 rounded-full"
        style={{...discussionBadgeSurface(overallTone()),minWidth:20,minHeight:20}}>
        <Text class={`${typeClass.micro} font-semibold ${toneTextClass(overallTone())}`}
          style={{...tabular,numberOfLines:1}}>
          {String(mobileActiveGroups().total)}
        </Text>
      </View>
    </If>;
  }

  function renderPhoneSessionMenu(
    root:()=>string,
    item:()=>Requirement,
    searchHit?:()=>SessionSearchHit|undefined,
    active?:()=>MobileActiveItem
  ){
    const rid=()=>item().id;
    const title=()=>item().goal?.trim()||'未命名会话';
    const key=computed(()=>root()+'\0'+rid());
    const entry=()=>active?.()??mobileActivityByKey().get(key());
    const busy=()=>requirementBusyStatus(root(),item());
    const tone=()=>entry()?.tone??mobileRequirementTone(item());
    const trailing=()=>busy() || entry()?.statusLabel || requirementInlineStatus(item());
    const status=()=>entry()?trailing():requirementStatus(root(),item());
    const hasBadge=()=>!busy() && !!entry() && (tone()==='danger' || tone()==='warning' || tone()==='primary' || tone()==='success');
    const menuOpen=linkedSignal(()=>{void key();void sessionsActive();return false;});
    const editable=()=>!r().readOnly() && !isRequirementHandedOff(item());
    function setMenuOpen(open:boolean){
      if(open)mobileTap?.cancel();
      menuOpen.set(open && sessionsActive());
    }
    function manage(action:'rename'|'delete'){
      setMenuOpen(false);
      if(sessionsActive() && editable() && !r().busy(root(),rid()))void r().manage(root(),rid(),action);
    }
    return <AppContextMenu open={menuOpen()} onOpenChange={e=>setMenuOpen(e.open)} trigger={
      <View class="flex-row items-center rounded-[14px]" style={{minWidth:0}}>
        <MobileSessionRow narrow={narrowMobile()} label={title()} hint={status()} trailingStatus={trailing()}
          active={active?.()} tone={tone()} badge={hasBadge()} activity={hasBadge()?entry()?.activity:undefined}
          dotTestID={(active?'sidebar-active-dot-':'sidebar-req-dot-')+rid()+'-'+tone()}
          current={r().activeRepo()===root() && r().requirement()===rid()}
          disabled={!sessionsActive()} searchHit={searchHit?.()} searchTokens={searchTokens()}
          onPressDown={()=>mobileTap!.begin(key())}
          onPress={e=>{if(mobileTap!.accept(key(),e.clickCount))openRepoReq(root(),rid());}}/>
      </View>
    }>
      <>
        <View class={`${layoutSpace.rowPad} ${layoutSpace.tightGap}`}>
          <Text class={`${typeClass.heading} text-foreground`}>{title()}</Text>
          <View class="flex-row items-center gap-2">
            <If when={entry()}>{state=><StatusDot tone={state().tone} activity={state().activity}/>}</If>
            <Text class={`flex-1 ${typeClass.label} text-muted-foreground`}>{status()}</Text>
          </View>
        </View>
        <AppMenuSeparator/>
        <AppMenuItem size="sm" icon="chat" label="打开会话" haptic={false} onSelect={()=>{setMenuOpen(false);openRepoReq(root(),rid());}}/>
        <If when={editable()}>
          <>
            <AppMenuSeparator/>
            <AppMenuItem disabled={r().busy(root(),rid())} size="sm" icon="edit" label="重命名会话" onSelect={()=>manage('rename')}/>
            <AppMenuSeparator/>
            <AppMenuItem disabled={r().busy(root(),rid())} size="sm" icon="trash" label="删除会话" danger onSelect={()=>manage('delete')}/>
          </>
        </If>
      </>
    </AppContextMenu>;
  }

  const revealAccordion=()=>shouldRevealSidebarAccordion(reduceMotion(),query());

  const openRepoRoots=computed<string[]>((previous:string[]|undefined)=>{
    const q=query();
    const next=resolveOpenAccordionRepos(visibleRepos(),q?EMPTY_EXPANDED:r().expandedRepos(),q);
    return previous && sameStringArray(previous,next)?previous:next;
  });

  function handleRepoAccordionChange(next:string[]){
    openingRepo.set(null);
    syncExpandedAccordionRepos(visibleRepos(),r().expandedRepos(),next,query(),r().toggleRepoExpanded);
  }

  const localSearchHits=()=>query()?searchHitsByMachine().get('local'):undefined;

  function sessionEstimatedHeight(variant:'phone'|'single'|'federated'):number{
    const base=variant==='phone'
      ? (narrowMobile()?56:mobileControlMetrics.md.minHeight)
      : (isMobile?mobileControlMetrics.md.minHeight:desktopRowHeight);
    return Math.round((base+(query()?14:0))*textScale());
  }

  function renderRepoSessionItems<T extends {id:string}|{key:string}>(
    reqs:()=>readonly T[],
    wrapperClass:string,
    estimatedItemSize:()=>number,
    renderItem:(item:()=>T)=>JSX.Element
  ){
    return <If when={shouldVirtualizeSidebarSessions(reqs().length)} else={
      <View class={`${wrapperClass} gap-1`} style={{minWidth:0}}>
        <Each of={reqs()} key={item=>'id' in item?item.id:item.key}>
          {item=>renderItem(item)}
        </Each>
      </View>
    }>
      <View class={wrapperClass} style={{minWidth:0}}>
        <List
          viewport="parent"
          each={reqs()}
          keyExtractor={item=>'id' in item?item.id:item.key}
          estimatedItemSize={estimatedItemSize()}
          scrollbar={false}
          class="w-full"
          style={{minWidth:0}}
          contentStyle={{gap:space.xs}}>
          {item=>renderItem(item)}
        </List>
      </View>
    </If>;
  }

  // A phone initially loads only the primary repo. A search can also find sessions outside loaded snapshots.
  const additionalHits=computed(()=>{
    const groups=new Map<string,{key:string;src:SessionSearchSource;root:string;hits:SessionSearchHit[]}>();
    for(const {src,result} of search.machines()){
      const snaps=src.store?.snapshots();
      for(const hit of result?.hits??[]){
        if(snaps?.[hit.root]?.requirements.some(req=>req.id===hit.id))continue;
        const key=src.pcId+'\0'+hit.root;
        let group=groups.get(key);
        if(!group){
          group={key,src,root:hit.root,hits:[]};
          groups.set(key,group);
        }
        group.hits.push(hit);
      }
    }
    return [...groups.values()];
  });
  function openSearchHit(src:SessionSearchSource,hit:SessionSearchHit){
    if(!sessionsActive() || !searchOpen())return;
    const terms=searchTokens();
    p.onCloseDrawer();
    if(!src.store)p.mobileSearch?.open(src.pcId,hit);
    else if(federated() && ps)void ps.selectMachineRequirement(src.pcId,hit.root,hit.id,terms);
    else void src.store.selectRequirement(hit.root,hit.id,platform.desktop?terms:undefined);
  }

  const renderAdditionalHits=()=><Each of={additionalHits()} key={g=>g.key}>
    {group=>{
      const name=()=>[group().src.pcName,repoBasename(group().root)].filter(Boolean).join(' / ');
      if(!isMobile){
        return <View class="gap-1">
          <View class="px-2 pt-2">
            <Text class={`${typeClass.label} text-foreground`} style={{minWidth:0,flexShrink:1}}>
              {name()}{group().src.store?'':' (缓存)'}
            </Text>
          </View>
          {renderRepoSessionItems(()=>group().hits,'pl-3',()=>sessionEstimatedHeight('single'),hit=>
            <Button class={`px-2 py-1 rounded-lg justify-center hover:bg-muted active:bg-accent ${focusRingClass}`}
              style={{minWidth:0,minHeight:36}}
              accessibilityLabel={`${group().src.store?'打开':'切换并打开'} ${name()} ${hit().title} ${requirementStateLabel(hit())}`}
              onPress={()=>openSearchHit(group().src,hit())}>
              <View class="gap-1" style={{minWidth:0}}>
                <HighlightedText class={`${typeClass.label} text-foreground`} text={hit().title} tokens={searchTokens()}
                  style={{minWidth:0,fontWeight:500,numberOfLines:1,textOverflow:'ellipsis'}}/>
                <SidebarSearchSnippet hit={hit()} tokens={searchTokens()}/>
                <Text class={captionClass}>{requirementStateLabel(hit())}{group().src.store?'':' / 切换并打开'}</Text>
              </View>
            </Button>)}
        </View>;
      }
      return <View class="p-2" style={mobileMinimalCardSurface({radius:20})}>
        <View class="flex-row items-center gap-2 px-2 py-1" style={{minWidth:0}}>
          <View accessible={false} class="shrink-0 w-6 h-6 rounded-lg bg-surface-subtle items-center justify-center">
            <Glyph name="folder" size={16} tone="muted" animate={false}/>
          </View>
          <View class="flex-1" style={{minWidth:0}}>
            <Text class={`${typeClass.heading} text-foreground`}
              style={{minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
              {name()}
            </Text>
            <If when={!group().src.store}>
              <Text class={captionClass}>缓存结果</Text>
            </If>
          </View>
          <View class="shrink-0 items-center justify-center px-2 rounded-full"
            style={{...discussionBadgeSurface('muted'),minWidth:20,minHeight:20}}>
            <Text class={`${typeClass.micro} font-semibold text-muted-foreground`} style={tabular}>
              {String(group().hits.length)}
            </Text>
          </View>
        </View>
        <View class="pt-2" style={{minWidth:0}}>
          <View class="pt-2 border-t border-border/60" style={{minWidth:0}}>
            {renderRepoSessionItems(()=>group().hits,'w-full',()=>sessionEstimatedHeight('phone'),hit=>{
              const hitTone=()=>reqStatusTone(hit().state);
              const hitStatus=()=>requirementStateLabel(hit());
              const hitActiveTone=()=>!MOBILE_TERMINAL_STATES.has(hit().state) && (hitTone()==='danger' || hitTone()==='warning' || hitTone()==='primary' || hitTone()==='success');
              const hitStatusClass=()=>{
                const t=hitTone();
                if(MOBILE_TERMINAL_STATES.has(hit().state))return 'font-normal text-muted-foreground';
                return (hitActiveTone()?'font-medium ':'font-normal ')+toneTextClass(t);
              };
              return <Button class={`w-full py-2 pl-10 pr-2 rounded-[14px] justify-center active:bg-accent ${focusRingClass}`}
                style={{minWidth:0,minHeight:mobileControlMetrics.md.minHeight,...pressTransition()}}
                accessibilityLabel={`${group().src.store?'打开':'切换并打开'} ${name()} ${hit().title} ${hitStatus()}`}
                onPress={()=>openSearchHit(group().src,hit())}>
                <View class="gap-1" style={{minWidth:0}}>
                  <View class="flex-row items-center gap-2" style={{minWidth:0}}>
                    <HighlightedText class={`flex-1 ${typeClass.label} text-foreground`} text={hit().title} tokens={searchTokens()}
                      style={{minWidth:0,fontWeight:400,numberOfLines:1,textOverflow:'ellipsis'}}/>
                    <If when={!narrowMobile()}>
                      <Text class={`shrink-0 ${typeClass.caption} ${hitStatusClass()}`} style={{numberOfLines:1}}>
                        {hitStatus()}
                      </Text>
                    </If>
                  </View>
                  <SidebarSearchSnippet hit={hit()} tokens={searchTokens()}/>
                  <If when={narrowMobile() || !group().src.store}>
                    <Text class={captionClass}>
                      {narrowMobile()?hitStatus()+(group().src.store?'':' · 切换并打开'):'切换并打开'}
                    </Text>
                  </If>
                </View>
              </Button>;
            })}
          </View>
        </View>
      </View>;
    }}
  </Each>;

  let searchInput:import('nsh').InputRef|undefined;
  function clearSearch(){
    filter.set('');
    searchInput?.focus();
  }
  const showSidebarSearching=createDelayedReveal(sidebarSearching);
  const hasResults=()=>additionalHits().length>0 || (federated()?machineEntries().length>0:visibleRepos().length>0);
  const renderEmptySearch=()=><If when={!hasResults() && !feedback().failure}>
    <If when={sidebarSearching()} else={
      <EmptyState testID="sidebar-search-empty" compact icon="search"
        style={isMobile?mobileMinimalCardSurface({radius:20}):undefined}
        title={feedback().limited?'已查范围内无匹配':'无匹配结果'}
        description="换个关键词，或清空输入重新搜索。"
        actionLabel="清空搜索" actionVariant={isMobile?'tonal':'secondary'}
        onAction={clearSearch}/>
    }>
      <If when={showSidebarSearching()}>
        <View class="py-6 flex-row justify-center items-center gap-2" accessibilityLiveRegion="polite">
          <Spinner size={14} tone="muted"/>
          <Text class={captionClass}>正在检索</Text>
        </View>
      </If>
    </If>
  </If>;

  const multiplePcs=()=>federated() || (p.mobileSearch?.sources().length??0)>1;
  const renderSearchHeader=()=><If when={searchOpen()}>
    <View class="py-2 gap-2">
      <If when={multiplePcs()}>
        <SearchScopeTabs all={searchAll} select={value=>searchAll.set(value)}/>
        <If when={isMobile && searchAll()}>
          <Text class={captionClass}>其他已配对 PC 仅搜索此设备已缓存的会话和消息。</Text>
        </If>
      </If>
      <If when={!query()}>
        <Text class={captionClass}>搜索{multiplePcs() && searchAll()?'全部 PC':'当前 PC'} 的仓库、会话和消息</Text>
      </If>
      <SearchNotice message={feedback().message} busy={sidebarSearching()} retry={search.retry}/>
      <If when={isMobile && multiplePcs() && searchAll() && !!query() && visibleRepos().length>0}>
        <Text class={`px-2 ${typeClass.label} text-foreground`}>{sidebarSearchTargets()[0]?.pcName} (当前 PC)</Text>
      </If>
    </View>
  </If>;

  function SearchField(){
    const focused=signal(false);
    cleanup(()=>{searchInput=undefined;});
    return <View class={'flex-1 flex-row items-center '+(isMobile
      ? 'gap-1 pl-3 pr-1 rounded-full overflow-hidden'
      : 'border gap-2 pl-3 rounded-lg bg-card '+(focused()?'border-ring ':'border-input ')+(filter()?'pr-1':'pr-3'))}
      onFocusIn={()=>focused.set(true)} onFocusOut={()=>focused.set(false)}
      style={{
        minWidth:0,
        minHeight:isMobile?mobileIslandSize():controlMetrics.md.minHeight,
        ...(isMobile?mobileGlassIslandSurface({elevated:focused()}):{})
      }}>
      <View class="shrink-0"><Glyph name="search" size={isMobile?16:14} tone="muted"/></View>
      <AppInput ref={input=>{searchInput=input;}} variant="plain" autoFocus={p.visible()} autoCorrect={false} accessibilityLabel="搜索仓库或会话" placeholder="搜索仓库或会话"
        class={isMobile?`flex-1 bg-transparent ${typeClass.body} text-foreground py-2`:`flex-1 bg-transparent ${typeClass.caption} text-foreground py-1`}
        style={{minWidth:0}} value={filter()} onChange={e=>{if(searchOpen())filter.set(e.value);}}/>
      <If when={showSidebarSearching() && hasResults()}>
        <View class="shrink-0"><Spinner size={14} tone="muted"/></View>
      </If>
      <If when={!!filter()}>
        <IconButton touch={isMobile} size="sm" icon="close" label="清空搜索" onPress={clearSearch}/>
      </If>
    </View>;
  }

  function renderMobileActiveSection(opt:{
    testID:string;
    title:string;
    items:()=>MobileActiveItem[];
    dotTone:()=>SemanticTone;
    dotActivity:()=>StatusDotProps['activity'];
  }){
    return <If when={opt.items().length>0}>
      <View testID={opt.testID} class={layoutSpace.inlineGap}>
        <View class="flex-row items-center justify-between px-2">
          <View class="flex-row items-center gap-2">
            <View class="shrink-0">
              <StatusDot tone={opt.dotTone()} activity={opt.dotActivity()}/>
            </View>
            <Text role="header" accessibilityLevel={3} class={`${typeClass.caption} font-semibold text-muted-foreground`}>
              {opt.title}
            </Text>
          </View>
          <View class="shrink-0 items-center justify-center px-2 rounded-full"
            style={{...discussionBadgeSurface(opt.dotTone()),minWidth:20,minHeight:20}}>
            <Text class={`${typeClass.micro} font-semibold ${toneTextClass(opt.dotTone())}`} style={tabular}>
              {String(opt.items().length)}
            </Text>
          </View>
        </View>
        <View class="p-2" style={mobileMinimalCardSurface({radius:20})}>
          {renderRepoSessionItems(
            opt.items,
            'w-full',
            ()=>Math.round((narrowMobile()?76:56)*textScale()),
            entry=>renderPhoneSessionMenu(()=>entry().root,()=>entry().req,undefined,entry)
          )}
        </View>
      </View>
    </If>;
  }

  function renderDesktopSession(machine:()=>MachineEntry,root:()=>string,item:()=>Requirement,location?:()=>string){
    const store=()=>machine().store;
    const rid=()=>item().id;
    const rowKey=()=>root()+'\0'+rid();
    const sessionKey=computed(()=>machine().id+'\0'+rowKey());
    const resetOnReuse=()=>{void sessionKey();return false;};
    const hovered=linkedSignal(resetOnReuse);
    const focused=linkedSignal(resetOnReuse);
    const menuOpen=linkedSignal(resetOnReuse);
    const showMore=()=>hovered() || focused() || menuOpen();
    const cross=()=>!!location && machine().id!==activeMachineId();
    const selected=()=>activeMachineId()===machine().id && store().activeRepo()===root() && store().requirement()===rid();
    const title=()=>item().goal?.trim() || '未命名会话';
    const handedOff=()=>isRequirementHandedOff(item());
    const online=()=>machine().online && !store().disconnected();
    const readOnly=()=>handedOff() || !online() || store().readOnly();
    const busy=()=>requirementBusyStatus(root(),item(),store());
    const fullStatus=()=>requirementStatus(root(),item(),store());
    const attention=()=>attentionByMachine().get(machine().id)?.get(rowKey());
    const pendingTone=()=>desktopPendingTone(item(),attention());
    const tone=()=>pendingTone()??(item().state==='artifact_ready'?'primary':reqStatusTone(item().state));
    const hit=()=>query()?searchHitsByMachine().get(machine().id)?.get(rowKey()):undefined;
    const label=computed(()=>{
      const att=attention();
      const target=item().handoffToPc;
      return [title(),machine().name,location?.()??repoBasename(root()),selected()?'当前会话':'',fullStatus(),
        target?'目标 PC '+(ps?.resolvePeerName(target)??target):'',readOnly()?'只读':'',
        att && att.badge!==fullStatus() && att.badge!=='待审查合并'?attentionTooltipText(att):att?.detail].filter(Boolean).join('，');
    });
    const status=()=>{
      if(busy())return fullStatus();
      const badge=attention()?.badge;
      if(badge && badge!=='需处理' && badge!=='待审查合并')return badge;
      return requirementInlineStatus(item()) || fullStatus();
    };
    const open=()=>{
      const terms=searchTokens().length?searchTokens():undefined;
      const id=machine().id,path=root(),req=rid(),target=store();
      p.onCloseDrawer();
      if(ps && federated())void ps.selectMachineRequirement(id,path,req,terms);
      else void target.selectRequirement(path,req,terms);
    };
    const canPatch=()=>!!item().candidate || readPatchableReqs(store(),root()).has(rid());
    const row=()=>
      <Button testID={federated()?(cross()?'inbox-item-':'fed-req-')+machine().id+'-'+rid():undefined}
        accessibilityLabel={label()} tooltip={tooltip(label())} selected={selected()} onPress={open}
        class={sidebarListRowClass('session',desktopRowOptions)}
        style={{minWidth:0,minHeight:location?48:desktopRowHeight,paddingLeft:location?space.sm:desktopRepoTextStart,...pressTransition()}}>
        <View class="flex-1" style={{minWidth:0}}>
          <View class="flex-row items-center gap-2" style={{minWidth:0,minHeight:controlMetrics.sm.iconSize}}>
            <View testID={'sidebar-req-dot-'+rid()+'-'+tone()} class="shrink-0">
              <StatusDot tone={tone()} activity={desktopSessionDotActivity(item(),attention())}/>
            </View>
            <Text class={selected()?'flex-1 text-action-soft-foreground':'flex-1 text-foreground'}
              style={{...typeScale.label,minWidth:0,numberOfLines:1,textOverflow:'ellipsis',fontWeight:selected()?600:500}}>
              {title()}
            </Text>
            <View class="shrink-0 items-end" accessibilityElementsHidden={showMore()}
              style={{minWidth:controlMetrics.sm.iconSize,maxWidth:'60%',visibility:showMore()?'hidden':'visible'}}>
              <If when={!busy() && !!pendingTone()} else={<Text class={captionClass}>{status()}</Text>}>
                <View testID={'sidebar-attention-pill-'+rid()} class="rounded-lg px-1"
                  style={discussionPillSurface({tone:tone(),interactive:false})}>
                  <Text class={typeClass.micro+' font-semibold '+toneTextClass(tone())}>{status()}</Text>
                </View>
              </If>
            </View>
          </View>
          <If when={!!location}>
            <Text class={'pl-4 '+captionClass} style={{numberOfLines:1,textOverflow:'ellipsis'}}>
              {(cross()?machine().name+' / ':'')+location?.()}
            </Text>
          </If>
          <If when={hit()}>
            {h=><SidebarSearchSnippet hit={h()} tokens={searchTokens()} indent/>}
          </If>
        </View>
      </Button>;
    return <AppContextMenu minWidth={196} open={menuOpen()} onOpenChange={e=>menuOpen.set(e.open)} trigger={
      <View class="relative w-full" onMouseEnter={()=>hovered.set(true)} onMouseLeave={()=>hovered.set(false)}
        onFocusIn={()=>focused.set(true)} onFocusOut={()=>focused.set(false)}>
        {row()}
        <If when={showMore()}>
          <View class="absolute right-2 top-1">
            <IconButton size="sm" icon="more" hasPopup expanded={menuOpen()} label={title()+'，更多操作'}
              onPress={()=>menuOpen.set(true)}/>
          </View>
        </If>
      </View>
    }>
      <AppMenuItem size="sm" icon="chat" label="打开会话" onSelect={open}/>
      <If when={online() && !handedOff() && ps?.handoffTargetsFor(machine().id).length?ps:undefined}>
        {peers=><>
          <AppMenuSeparator/>
          <AppMenuItem size="sm" icon="remote" label="迁移会话" disabled={!!busy()}
            onSelect={()=>peers().openHandoffDialog({mode:'transfer',sourcePcId:machine().id,root:root(),requirement:rid(),candidate:item().candidate})}/>
          <AppMenuItem size="sm" icon="branch" label="投递补丁" disabled={!!busy() || !canPatch()}
            onSelect={()=>peers().openHandoffDialog({mode:'patch',sourcePcId:machine().id,root:root(),requirement:rid(),candidate:item().candidate})}/>
        </>}
      </If>
      <If when={handedOff() && online() && item().state!=='handing_off'}>
        <>
          <AppMenuSeparator/>
          <AppMenuItem size="sm" icon="reuse" label={machine().isLocal?'迁回本机':'迁回当前 PC'}
            onSelect={()=>void store().reclaimSession(root(),rid())}/>
        </>
      </If>
      <If when={!readOnly()}>
        <>
          <AppMenuSeparator/>
          <AppMenuItem disabled={store().busy(root(),rid())} size="sm" icon="edit" label="重命名会话"
            onSelect={()=>void store().manage(root(),rid(),'rename')}/>
          <AppMenuItem disabled={store().busy(root(),rid())} size="sm" icon="trash" label="删除会话" danger
            onSelect={()=>void store().manage(root(),rid(),'delete')}/>
        </>
      </If>
    </AppContextMenu>;
  }

  function renderMachineRepos(machine:()=>MachineEntry){
    const machineId=machine().id;
    const store=()=>machine().store;
    const canCreate=()=>machine().online && !store().disconnected();
    const openMachineRepoRoots=computed<string[]>((previous:string[]|undefined)=>{
      const q=query();
      const cur=machine();
      const next=resolveOpenAccordionRepos(cur.repos,q?EMPTY_EXPANDED:cur.store.expandedRepos(),q);
      return previous && sameStringArray(previous,next)?previous:next;
    });
    function handleMachineRepoAccordionChange(next:string[]){
      const cur=machine();
      syncExpandedAccordionRepos(cur.repos,cur.store.expandedRepos(),next,query(),cur.store.toggleRepoExpanded);
    }
    return <View testID={'machine-group-'+machineId} class="gap-1">
      <If when={federated() && !!query()}>
        <View class="flex-row items-center justify-between gap-2 px-2 pt-1">
          <Text role="header" accessibilityLevel={3} class={`${typeClass.caption} font-semibold text-muted-foreground`}
            style={{minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
            {machine().name}
          </Text>
          <If when={!machine().isLocal}>
            <View testID={'peer-link-badge-'+machineId} class={'shrink-0 px-2 rounded '+peerLinkBadgeMeta(machine().linkMode,machine().online).bg}>
              <Text class={`${typeClass.micro} font-medium ${peerLinkBadgeMeta(machine().linkMode,machine().online).text}`}>
                {peerLinkBadgeMeta(machine().linkMode,machine().online).label}
              </Text>
            </View>
          </If>
        </View>
      </If>
      <If when={!query() && machine().repos.length===0}>
        <EmptyState
          compact
          align="start"
          icon={machine().isLocal?'folderPlus':'folder'}
          title={machine().isLocal?'暂无本地仓库':(!machine().online?'离线未缓存仓库':'暂无可访问仓库')}
          description={machine().isLocal?'添加 Git 仓库后可开始会话。':(!machine().online?'恢复连接后会自动同步仓库列表。':'请先在目标 PC 添加本地仓库。')}
          actionLabel={machine().isLocal?'添加本地仓库':undefined}
          actionVariant="secondary"
          onAction={machine().isLocal?addLocalRepo:undefined}/>
      </If>
      <If when={machine().repos.length>0}>
        <Accordion multiple value={openMachineRepoRoots()} class="gap-1"
          onChange={e=>handleMachineRepoAccordionChange(e.value)}>
          <Each of={machine().repos} key={entry=>entry.root}>
            {repoEntry=>{
              const root=repoEntry().root;
              const name=()=>repoEntry().displayName;
              const repoOpen=()=>!!query() || !!store().expandedRepos()[root];
              const current=()=>activeMachineId()===machineId && store().activeRepo()===root;
              const selected=()=>sidebarRepoTriggerSelectedBg(false,current(),store().requirement());
              const transient=()=>repoTransientStatus(root,store());
              const attention=computed(()=>summarizeRepoAttention(root,repoEntry().reqs,attentionByMachine().get(machineId)));
              const badge=()=>!repoOpen() && !query()?attention():undefined;
              const label=()=>{
                const count=repoEntry().reqs.length,summary=attention();
                return [machine().name,name(),repoEntry().branch,current()?'当前仓库':'',
                  count?count+' 个会话':'空仓库',summary?summary.count+' 项待办':'',transient(),
                  !canCreate()?'只读':!count?'新建会话':''].filter(Boolean).join('，');
              };
              const create=()=>{
                if(!canCreate())return;
                p.onCloseDrawer();
                if(ps && federated())void ps.startMachineNewRequirement(machineId,root);
                else void store().startNewRequirement(root);
              };
              const content=()=><>
                <View class="shrink-0" style={{width:space.md}}>
                  <If when={repoEntry().reqs.length>0}>
                    <View style={chevronStyle(repoOpen())}><Glyph name="chevronRight" size={space.md} tone="muted"/></View>
                  </If>
                </View>
                <View class="shrink-0"><Glyph name="folder" size={space.lg} navigation selected={current()} tone="muted" animate={false}/></View>
                <Text class={current()?'flex-1 text-action-soft-foreground':'flex-1 text-foreground'}
                  style={{...typeScale.label,minWidth:0,numberOfLines:1,textOverflow:'ellipsis',fontWeight:current()?600:500}}>
                  {name()}
                </Text>
                <If when={transient()} else={
                  <If when={badge()} else={
                    <If when={!!repoEntry().branch && branchWidth()>=3*typeScale.micro.fontSize*textScale()}>
                      <Text class={typeClass.micro+' text-muted-foreground'}
                        style={{maxWidth:branchWidth(),flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
                        {repoEntry().branch}
                      </Text>
                    </If>
                  }>
                    {summary=><CollapsedRepoAttentionBadge root={root} summary={summary()}/>}
                  </If>
                }>
                  {status=><Text class={'shrink-0 '+captionClass}>{status()}</Text>}
                </If>
              </>;
              const addButton=()=><If when={canCreate()}>
                <IconButton size="sm" icon="plus" label={'在 '+(federated()?machine().name+' / ':'')+name()+' 新建会话'} onPress={create}/>
              </If>;
              const menu=(trigger:JSX.Element)=><If when={canCreate() || machine().isLocal} else={trigger}>
                <AppContextMenu minWidth={176} trigger={trigger}>
                  <If when={canCreate()}>
                    <AppMenuItem size="sm" icon="plus" label="新建会话" onSelect={create}/>
                  </If>
                  <If when={machine().isLocal}>
                    <>
                      <AppMenuItem size="sm" icon="system" label="工作区管理"
                        onSelect={()=>{p.onCloseDrawer();store().openWorkspaces(root);}}/>
                      <AppMenuSeparator/>
                      <AppMenuItem size="sm" icon="minus" disabled={store().busy(root,'')} label="从列表移除" danger
                        onSelect={()=>void store().removeRepo(root)}/>
                    </>
                  </If>
                </AppContextMenu>
              </If>;
              return <If when={repoEntry().reqs.length>0} else={
                menu(<View class="flex-row items-center gap-1">
                  <Button accessibilityLabel={label()} tooltip={tooltip(label())} selected={selected()}
                    disabled={!canCreate()} onPress={create}
                    class={sidebarListRowClass('empty-repo',desktopRowOptions)}
                    style={{minWidth:0,minHeight:desktopRowHeight,...pressTransition()}}>
                    {content()}
                  </Button>
                  {addButton()}
                </View>)
              }>
                <AccordionItem value={root}>
                  {menu(<AccordionHeader class="flex-row items-center gap-1">
                    <AccordionTrigger accessibilityLabel={label()} tooltip={tooltip(label())}
                      class={sidebarListRowClass('repo-trigger',desktopRowOptions)}
                      classList={{'bg-accent':selected()}}
                      style={{minWidth:0,minHeight:desktopRowHeight,...pressTransition()}}>
                      {content()}
                    </AccordionTrigger>
                    {addButton()}
                  </AccordionHeader>)}
                  <AccordionPanel reveal={revealAccordion()} revealSpring={spring.fluid} accessibilityLabel={name()}>
                    {renderRepoSessionItems(()=>repoEntry().reqs,'pt-1',()=>sessionEstimatedHeight('single'),
                      item=>renderDesktopSession(machine,()=>root,item))}
                  </AccordionPanel>
                </AccordionItem>
              </If>;
            }}
          </Each>
        </Accordion>
      </If>
    </View>;
  }

  const desktopMachines=computed<MachineEntry[]>(()=>{
    if(federated()){
      if(query())return machineEntries();
      const current=activeMachine();
      return current?[current]:[];
    }
    return [{id:'local',name:'本机',isLocal:true,online:true,role:'owner',linkMode:'direct',
      running:0,store:r(),repos:visibleRepos()}];
  });

  type ActivityEntry={key:string;machine:MachineEntry;repo:StoreRepoEntry;req:Requirement;danger:boolean};
  const desktopActivity=computed(()=>{
    const pending:ActivityEntry[]=[],running:ActivityEntry[]=[],crossPcInbox:ActivityEntry[]=[];
    const machines=federated()?machineEntries():desktopMachines();
    const activeId=activeMachineId();
    const byMachine=attentionByMachine();
    for(const machine of machines){
      const attention=byMachine.get(machine.id);
      const other=machine.id!==activeId;
      for(const repo of machine.repos){
        for(const req of repo.reqs){
          const key=repo.root+'\0'+req.id;
          const tone=desktopPendingTone(req,attention?.get(key));
          if(!tone && (other || !isMobileRunningRequirement(req)))continue;
          const group=other?crossPcInbox:tone?pending:running;
          group.push({key:machine.id+'\0'+key,machine,repo,req,danger:tone==='danger'});
        }
      }
    }
    const errorsFirst=(a:ActivityEntry,b:ActivityEntry)=>Number(b.danger)-Number(a.danger);
    pending.sort(errorsFirst);
    crossPcInbox.sort(errorsFirst);
    const errors=pending.filter(x=>x.danger).length;
    const exceptions=errors+crossPcInbox.filter(x=>x.danger).length;
    return {pending,running,crossPcInbox,errors,exceptions,total:pending.length+crossPcInbox.length};
  });

  const crossPcInbox=()=>desktopActivity().crossPcInbox;
  const activityLabel=computed(()=>{
    const a=desktopActivity();
    const cross=crossPcInbox().length;
    const first=a.pending[0]?.danger?a.pending[0]:a.crossPcInbox[0];
    return '待办与运行，'+(activeMachine()?.name??'本机')+' '+a.pending.length+' 项待办，'+a.running.length+' 项运行中'
      +(cross?'，跨机待办 '+cross+' 项':'')+'，共 '+a.exceptions+' 项异常'
      +(first?.danger?'，'+first.machine.name+' / '+first.repo.displayName+' / '+(first.req.goal?.trim()||'未命名会话')+'，'+requirementInlineStatus(first.req):'');
  });

  function renderActivitySection(title:string,items:()=>ActivityEntry[],testID?:string){
    return <If when={items().length>0}>
      <View testID={testID} class="gap-1">
        <Text role="header" accessibilityLevel={3} class={'px-2 pt-2 font-semibold '+captionClass}>
          {title+' '+items().length}
        </Text>
        {renderRepoSessionItems(items,'w-full',()=>Math.round(48*textScale()),
          entry=>renderDesktopSession(()=>entry().machine,()=>entry().repo.root,()=>entry().req,()=>entry().repo.displayName))}
      </View>
    </If>;
  }

  function DesktopActivity(){
    return <View class="gap-2">
      <If when={desktopActivity().total+desktopActivity().running.length===0}>
        <EmptyState compact icon="resolveCheck" title="暂无待办或运行中的会话"
          actionLabel="查看仓库" onAction={()=>desktopActivityOpen.set(false)}/>
      </If>
      {renderActivitySection('待你处理',()=>desktopActivity().pending)}
      {renderActivitySection('跨机待办',crossPcInbox,'cross-pc-inbox')}
      {renderActivitySection('正在执行',()=>desktopActivity().running)}
    </View>;
  }

  function DesktopHeader(){
    const machineLabel=(m:MachineEntry)=>m.name+'，'+(m.isLocal?'在线':peerLinkBadgeMeta(m.linkMode,m.online).label)
      +(m.running?'，'+m.running+' 运行':'');
    const paletteHint='搜索与命令 ('+keymap.label('mod+k')+')';
    return <View class="shrink-0 px-3" onLayout={e=>{
      const width=e.bounds.size.width;
      if(width>0 && Math.abs(width-untracked(desktopWidth))>0.5)desktopWidth.set(width);
    }}>
      <View class="flex-row items-center gap-1" style={{minHeight:chatLayout.toolbar}}>
        <If when={searchOpen()} else={<>
          <Text role="header" accessibilityLevel={2} class="flex-1 text-foreground"
            style={{...chatType.role,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
            {desktopActivityOpen()?'待办与运行':'仓库'}
          </Text>
          <If when={p.compact()}>
            <IconButton size="md" icon="search" label="搜索仓库或会话" onPress={openSidebarSearch}/>
          </If>
          <If when={!!p.onOpenSearch}>
            <If when={p.compact()} else={
              <IconButton size="md" icon="search" label="搜索与命令" hint={paletteHint} onPress={p.onOpenSearch}/>
            }>
              <Action size="md" centered label="命令" variant="ghost" accessibilityLabel="搜索与命令" hint={paletteHint} onPress={p.onOpenSearch}/>
            </If>
          </If>
          <AddRepoButton/>
          <If when={p.compact()} else={
            <IconButton size="md" icon="sidebar" label="收起导航" hint={'收起导航 ('+keymap.label('mod+b')+')'} onPress={p.onToggleRail}/>
          }>
            <IconButton size="md" icon="close" label="关闭导航" onPress={p.onCloseDrawer}/>
          </If>
        </>}>
          <>
            <SearchField/>
            <Action size="md" centered label="取消" accessibilityLabel="取消搜索" variant="ghost" onPress={closeSidebarSearch}/>
          </>
        </If>
      </View>
      <If when={!searchOpen()}>
        <View class="gap-1">
          <If when={activeMachine()}>
            {current=><AppSelect testID="federated-machine-switcher" compact
              accessibilityLabel={'切换 PC，当前 '+machineLabel(current())}
              tooltip={tooltip(machineLabel(current()))} value={current().id}
              items={machineEntries().map(m=>({value:m.id,title:machineLabel(m)}))}
              onChange={e=>{if(e.value && e.value!==current().id)ps?.setSelectedMachine(e.value);}}
              trigger={
                <View class="flex-1 flex-row items-center gap-2" style={{minWidth:0}}>
                  <Glyph name="remote" tone="muted" size={16}/>
                  <Text class={'flex-1 text-foreground '+typeClass.label} style={{minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
                    {current().name}
                  </Text>
                  <Text class={'shrink-0 '+captionClass}>
                    {current().isLocal?'在线':peerLinkBadgeMeta(current().linkMode,current().online).label}
                  </Text>
                  <Glyph name="chevronDown" size={14} tone="muted"/>
                </View>
              }/>}
          </If>
          <Button accessibilityLabel={desktopActivityOpen()?'返回全部仓库':activityLabel()}
            tooltip={tooltip(desktopActivityOpen()?'返回全部仓库':activityLabel())}
            onPress={()=>desktopActivityOpen.set(!desktopActivityOpen())}
            class={'w-full flex-col justify-center gap-1 rounded-lg py-1 px-2 hover:bg-muted/80 active:bg-accent '+focusRingClass}
            style={{minHeight:desktopRowHeight,...pressTransition()}}>
            <If when={desktopActivityOpen()} else={<>
              <View class="flex-row flex-wrap items-center gap-1">
                <Text class={typeClass.label+' flex-1 text-foreground'}>待办与运行</Text>
                <Text class={typeClass.caption+' font-semibold '+(desktopActivity().errors?'text-destructive':'text-foreground')} style={tabular}>
                  {desktopActivity().pending.length+' 待办'}
                </Text>
                <Text class={captionClass} style={tabular}>{desktopActivity().running.length+' 运行'}</Text>
              </View>
              <If when={desktopActivity().exceptions>0 || crossPcInbox().length>0}>
                <View class="flex-row flex-wrap items-center gap-2">
                  <If when={crossPcInbox().length>0}>
                    <Text class={captionClass}>{'跨机待办 '+crossPcInbox().length}</Text>
                  </If>
                  <If when={desktopActivity().exceptions>0}>
                    <Text class={typeClass.caption+' font-semibold text-destructive'}>{desktopActivity().exceptions+' 异常'}</Text>
                  </If>
                </View>
              </If>
            </>}>
              <View class="flex-row items-center gap-2">
                <Glyph name="arrowLeft" size={16} tone="muted"/>
                <Text class={typeClass.label+' text-foreground'}>全部仓库</Text>
              </View>
            </If>
          </Button>
        </View>
      </If>
    </View>;
  }

  function CollapsedNavigation(){
    const root=()=>r().activeRepo();
    const name=()=>root()?repoBasename(root()):'仓库';
    const current=()=>r().snapshots()[root()]?.requirements.find(req=>req.id===r().requirement());
    const context=()=>{
      const req=current();
      const session=req?[req.goal?.trim()||'未命名会话',requirementStatus(root(),req)].join('，')
        :r().requirement()?'当前会话 '+r().requirement():'新建会话';
      return [activeMachine()?.name??'本机',root()?root():'未选中仓库',root()?session:'',r().readOnly()?'只读':''].filter(Boolean).join('，');
    };
    const createLabel=()=>'在 '+(root()?name():repoBasename(r().repos()[0]??''))+' 新建会话';
    const open=(activity:boolean)=>{
      desktopActivityOpen.set(activity);
      p.onToggleRail();
    };
    return <AppScroll class="flex-1 w-full" style={{minHeight:0}} scrollbar={false}>
      <View class="items-center gap-2 py-1">
        <If when={!!p.onOpenSearch}>
          <IconButton icon="search" label="搜索与命令" hint={'搜索与命令 ('+keymap.label('mod+k')+')'} onPress={p.onOpenSearch}/>
        </If>
        <If when={r().repos().length>0} else={<AddRepoButton/>}>
          <IconButton icon="compose" label={createLabel()} disabled={r().disconnected()}
            selected={!!root() && !r().requirement()} onPress={startPrimaryNewReq}/>
        </If>
        <Button accessibilityLabel={'展开仓库列表，'+context()} tooltip={tooltip(context())}
          selected={!!root()} onPress={()=>open(false)}
          class={'items-center justify-center rounded-lg hover:bg-muted active:bg-accent selected:bg-accent '+focusRingClass}
          style={{width:'72%',minHeight:controlMetrics.lg.minHeight,...pressTransition()}}>
          <Text class={typeClass.label+' font-semibold '+(root()?'text-action-soft-foreground':'text-foreground')} style={{numberOfLines:1,textOverflow:'ellipsis'}}>
            {Array.from(name()).slice(0,2).join('').toUpperCase()}
          </Text>
        </Button>
        <Button accessibilityLabel={'查看'+activityLabel()} tooltip={tooltip(activityLabel())}
          onPress={()=>open(true)}
          class={'flex-col items-center justify-center rounded-lg py-1 hover:bg-muted active:bg-accent '+focusRingClass}
          style={{width:'84%',minHeight:controlMetrics.lg.minHeight,...pressTransition()}}>
          <Text class={typeClass.label+' font-semibold text-foreground'} style={tabular}>
            {desktopActivity().total>99?'99+':String(desktopActivity().total)}
          </Text>
          <Text class={captionClass}>待办</Text>
          <If when={desktopActivity().exceptions>0}>
            <Text class={typeClass.micro+' font-semibold text-destructive'} style={tabular}>
              {(desktopActivity().exceptions>99?'99+':desktopActivity().exceptions)+' 异常'}
            </Text>
          </If>
        </Button>
      </View>
    </AppScroll>;
  }

  return <View testID="sidebar-rail" class="flex-1 w-full" classList={{'bg-sidebar':!phone(),'overflow-hidden':!phone()}}>
    <If when={expandedMounted()}>
      <MotionScope active={()=>!p.railCollapsed() && (!isMobile || p.visible())}>
        <View class="flex-1 flex-col"
          classList={{relative:isMobile}}
          onLayout={isMobile?e=>{
            const width=e.bounds.size.width;
            if(width>0 && !p.railCollapsed())mobileWidth.set(width);
          }:undefined}
          importantForAccessibility={railHidden()?'no-hide-descendants':'auto'}
          accessibilityElementsHidden={railHidden()}
          style={{
            minHeight:0,
            display:!phone() && p.railCollapsed()?'none':'flex',
            pointerEvents:!phone() && p.railCollapsed()?'none':'auto',
            ...(!phone() && !reduceMotion()?{opacity:expandedOpacity,transform:[{translateX:expandedShift}]}:{})
          }}>
        <If when={!isMobile}><DesktopHeader/></If>
        <AppScroll class="flex-1"
          onScrollDragStart={isMobile?()=>mobileTap?.cancel():undefined}
          scrollValue={phone() && !reduceMotion()?phoneHeaderMotion?.scrollY:undefined}
          scrollbarInset={isMobile?{top:phoneTopOverlayHeight(),bottom:phoneBottomOverlayHeight()}:undefined}
          keyboardShouldPersistTaps={isMobile?'handled':undefined}
          style={{minHeight:0}}>
          <View class={isMobile?(narrowMobile()?`px-2 ${layoutSpace.cardGap}`:`px-3 ${layoutSpace.cardGap}`):p.compact()?'px-2 pt-1 pb-12 gap-1':'px-3 pt-1 pb-4 gap-1'}
            style={isMobile?{paddingTop:phoneTopOverlayHeight()+space.sm,paddingBottom:phoneBottomOverlayHeight()+space.md}:undefined}>
            {renderSearchHeader()}
            <If when={!isMobile && (!searchOpen() || !!query())}>
              <If when={desktopActivityOpen() && !searchOpen()} else={
                <View testID="federated-machine-groups" class="gap-2">
                  <Each of={desktopMachines()} key={m=>m.id}>
                    {machine=>renderMachineRepos(machine)}
                  </Each>
                  <If when={federated() && !!query() && !machineEntries().length}>
                    {renderEmptySearch()}
                  </If>
                </View>
              }>
                <DesktopActivity/>
              </If>
            </If>

            <If when={isMobile && !searchOpen() && mobileView()==='active'}>
              <View testID="sidebar-mobile-active-view" class={layoutSpace.sectionGapMobile}
                style={reduceMotion()?undefined:{opacity:mobileViewOpacity,transform:[{translateX:mobileViewShift}]}}>
                <If when={mobileActiveGroups().total>0} else={
                  <View testID="sidebar-mobile-active-empty"
                    style={mobileMinimalCardSurface({radius:20})}>
                    <EmptyState
                      icon="resolveCheck"
                      title="暂无活跃会话"
                      description="待处理或运行中的会话将汇总在这里。"
                      actionLabel="查看全部仓库"
                      actionVariant="tonal"
                      onAction={()=>changeMobileView('repos')}/>
                  </View>
                }>
                  <>
                    {renderMobileActiveSection({
                      testID:'sidebar-mobile-active-attention',
                      title:'待你处理',
                      items:()=>mobileActiveGroups().attention,
                      dotTone:()=>mobileActiveGroups().attentionTone,
                      dotActivity:()=>mobileActiveGroups().attentionActivity
                    })}
                    {renderMobileActiveSection({
                      testID:'sidebar-mobile-active-running',
                      title:'正在执行',
                      items:()=>mobileActiveGroups().running,
                      dotTone:()=>'primary',
                      dotActivity:()=>mobileActiveGroups().running.some(item=>item.activity==='running')?'running':'static'
                    })}
                  </>
                </If>
              </View>
            </If>

            <If when={isMobile && !searchOpen() && mobileView()==='repos' && visibleRepos().length===0}>
              <View testID="sidebar-mobile-repos-empty"
                style={mobileMinimalCardSurface({radius:20})}>
                <EmptyState
                  icon="folder"
                  title="尚未添加仓库"
                  description="在 PC 侧栏添加本地 Git 仓库后将同步到这里。"
                  actionLabel={p.onRemoteSettings?'切换 PC':undefined}
                  actionVariant="tonal"
                  onAction={p.onRemoteSettings}/>
              </View>
            </If>

            <If when={isMobile && (searchOpen()?!!query():mobileView()==='repos') && visibleRepos().length>0}>
              <View style={reduceMotion() || searchOpen()?undefined:{opacity:mobileViewOpacity,transform:[{translateX:mobileViewShift}]}}>
                <Accordion multiple value={openRepoRoots()} class={layoutSpace.cardGap}
                  onChange={e=>handleRepoAccordionChange(e.value)}>
                  <Each of={visibleRepos()} key={repo=>repo.root}>
                    {repo=>{
                      const root=repo().root;
                      const name=()=>visibleRepoNames()?.get(root)??repo().displayName;
                      const expanded=()=>!!query() || !!r().expandedRepos()[root];
                      const current=()=>r().activeRepo()===root;
                      const reading=()=>r().repoLoading(root) && !r().repoFor(root);
                      const showReading=createDelayedReveal(reading);
                      const error=()=>openingRepo()?.root===root && !r().repoFor(root)?openingRepo()?.error:undefined;
                      const collapsedActivity=()=>!expanded() && !query()?mobileRepoActivityByRoot().get(root):undefined;
                      const hasMeta=()=>!!repo().branch || repo().reqs.length>0;
                      const showBothCollapsedBadges=()=>mobileWidth()>=360*textScale();
                      const repoLabel=()=>{
                        const act=collapsedActivity();
                        return [
                          name(),
                          repo().branch,
                          current()?'当前仓库':'',
                          repo().reqs.length?repo().reqs.length+' 个会话':'',
                          act?.attention?act.attention+' 项待办':'',
                          act?.running?act.running+' 项运行中':'',
                          reading()?'正在读取':error()
                        ].filter(Boolean).join('，');
                      };
                      const repoMeta=()=><>
                        <View accessible={false}
                          class={`shrink-0 w-6 h-6 rounded-lg items-center justify-center ${current()?'bg-action-soft':'bg-surface-subtle'}`}>
                          <If when={showReading()} else={
                            <Glyph name="folder" size={16} navigation selected={current()} tone={current()?'action-soft':'muted'} animate={false}/>
                          }>
                            <Spinner size={14} tone={current()?'action-soft':'muted'}/>
                          </If>
                        </View>
                        <View class="flex-1" style={{minWidth:0}}>
                          <View class="flex-row items-center gap-1" style={{minWidth:0}}>
                            <Text class={current()?'text-action-soft-foreground':'text-foreground'}
                              style={{...typeScale.heading,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>{name()}</Text>
                            <If when={repo().reqs.length>0}>
                              <View accessible={false} class="shrink-0" style={chevronStyle(expanded())}>
                                <Glyph name="chevronRight" size={12} tone="muted"/>
                              </View>
                            </If>
                          </View>
                          <If when={hasMeta()}>
                            <View class="flex-row items-center gap-2" style={{minWidth:0}}>
                              <If when={!!repo().branch}>
                                <View class="flex-row items-center gap-1" style={{minWidth:0,flexShrink:1}}>
                                  <View accessible={false} class="shrink-0">
                                    <Glyph name="branch" size={12} tone="muted" animate={false}/>
                                  </View>
                                  <Text class={captionClass}
                                    style={{...codeFont,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
                                    {repo().branch}
                                  </Text>
                                </View>
                              </If>
                              <If when={repo().reqs.length>0}>
                                <Text class={`shrink-0 ${captionClass}`} style={tabular}>
                                  {repo().reqs.length+' 个会话'}
                                </Text>
                              </If>
                            </View>
                          </If>
                          <If when={error()}>
                            {message=><Text accessibilityLiveRegion="polite" class={`${typeClass.caption} text-destructive`}>{message()+'，轻点重试'}</Text>}
                          </If>
                        </View>
                        <If when={collapsedActivity()}>
                          {act=><View testID={'sidebar-mobile-repo-badge-'+root} class="shrink-0 flex-row items-center gap-1">
                            <If when={act().attention>0}>
                              <View class="flex-row items-center justify-center px-2 rounded-full"
                                style={{...discussionBadgeSurface(act().attentionTone),minHeight:20}}>
                                <Text class={`${typeClass.micro} font-semibold ${toneTextClass(act().attentionTone)}`}
                                  style={{...tabular,numberOfLines:1}}>
                                  {act().attention+' 待办'}
                                </Text>
                              </View>
                            </If>
                            <If when={act().running>0 && (act().attention===0 || showBothCollapsedBadges())}>
                              <View class="flex-row items-center justify-center gap-1 px-2 rounded-full"
                                style={{...discussionBadgeSurface('primary'),minHeight:20}}>
                                <If when={act().runningActivity==='running'}>
                                  <View accessible={false} class="shrink-0"><StatusDot tone="primary" activity="running"/></View>
                                </If>
                                <Text class={`${typeClass.micro} font-semibold text-primary`}
                                  style={{...tabular,numberOfLines:1}}>
                                  {act().running+' 运行'}
                                </Text>
                              </View>
                            </If>
                          </View>}
                        </If>
                      </>;
                      return <If when={repo().reqs.length>0} else={
                        <View class="p-2" style={mobileMinimalCardSurface({radius:20})}>
                          <View class="flex-row items-center gap-2">
                            <Button accessibilityLabel={repoLabel()+(r().repoFor(root)?'，新建会话':'，打开仓库')}
                              busy={reading()} onPress={()=>void openMobileRepo(root)}
                              class={sidebarListRowClass('empty-repo',{mobile:isMobile,compact:true})}
                              style={{minWidth:0,minHeight:platform.desktop?44:36,...pressTransition()}}>
                              {repoMeta()}
                            </Button>
                            <IconButton touch size="md" round icon="plus" label={'在 '+name()+' 新建会话'} onPress={()=>void openMobileRepo(root,true)}/>
                          </View>
                        </View>
                      }>
                        <AccordionItem value={root}>
                          <View class="p-2" style={mobileMinimalCardSurface({radius:20})}>
                            <AccordionHeader class="flex-row items-center gap-2">
                              <AccordionTrigger accessibilityLabel={repoLabel()}
                                class={sidebarListRowClass('repo-trigger',{mobile:isMobile,compact:true})}
                                style={{minWidth:0,minHeight:platform.desktop?44:36,...pressTransition()}}>
                                {repoMeta()}
                              </AccordionTrigger>
                              <IconButton touch size="md" round icon="plus" label={'在 '+name()+' 新建会话'} onPress={()=>openNewReq(root)}/>
                            </AccordionHeader>
                            <AccordionPanel reveal={revealAccordion()} revealSpring={spring.fluid} accessibilityLabel={name()}>
                              <View class="pt-2" style={{minWidth:0}}>
                                <View class="pt-2 border-t border-border/60" style={{minWidth:0}}>
                                  {renderRepoSessionItems(
                                    ()=>repo().reqs,
                                    'w-full',
                                    ()=>sessionEstimatedHeight('phone'),
                                    item=>{
                                      const hit=()=>localSearchHits()?.get(root+'\0'+item().id);
                                      return renderPhoneSessionMenu(()=>root,item,hit);
                                    }
                                  )}
                                </View>
                              </View>
                            </AccordionPanel>
                          </View>
                        </AccordionItem>
                      </If>;
                    }}
                  </Each>
                </Accordion>
              </View>
            </If>

            {renderAdditionalHits()}
            <If when={!federated() && !!query() && visibleRepos().length===0}>
              {renderEmptySearch()}
            </If>
          </View>
        </AppScroll>
        <If when={isMobile} else={
          <>
            <View class="p-2 pt-3 gap-1">
              <If when={!isMobile}>
                <SidebarQuotaSection quota={p.quota} collapsed={false} compact={p.compact()} mobile={isMobile} visible={()=>!p.railCollapsed()}
                  canLogin={p.quotaCanLogin?.()} onLogin={p.onQuotaLogin} onRemoteSettings={p.onRemoteSettings}/>
              </If>
              <SettingsButton/>
            </View>
          </>
        }>
          <>
            <View testID="sidebar-mobile-floating-header"
              onLayout={e=>{
                const h=e.bounds.size.height;
                if(h<=0)return;
                const key=untracked(phoneTopKey);
                const cur=untracked(measuredTop);
                const cached=cachedSidebarTopHeights.get(key);
                const rendered=cur && cur.key===key ? cur.height : (cached??untracked(estimatedPhoneTopHeight));
                if(cached===undefined || Math.abs(h-cached)>0.5){
                  rememberSidebarHeight(cachedSidebarTopHeights,key,h);
                }
                if(Math.abs(h-rendered)>0.5){
                  measuredTop.set({key,height:h});
                }
              }}
              style={{position:'absolute',top:0,left:0,right:0,zIndex:20,pointerEvents:'box-none'}}>
              <View accessible={false}
                style={{
                  position:'absolute',
                  top:0,
                  left:0,
                  right:0,
                  bottom:-mobileGlassTopFadeTail,
                  pointerEvents:'none',
                  ...mobileGlassEdgeMask('top',{variant:'sidebar'})
                }}/>
              <View class="gap-1"
                style={{
                  paddingTop:safeArea().top+mobileFloatingHeaderPadTop,
                  paddingBottom:mobileFloatingHeaderPadBottom,
                  paddingHorizontal:narrowMobile()?space.xs:space.md,
                  pointerEvents:'box-none',
                  ...(searchOpen() || !phone() || reduceMotion() || !phoneHeaderMotion?{}:{opacity:phoneHeaderMotion.opacity,transform:[{translateY:phoneHeaderMotion.translateY},{scale:phoneHeaderMotion.scale}]})
                }}>
                <If when={searchOpen()} else={<>
                  <View class="flex-row items-center gap-1" style={{pointerEvents:'box-none'}}>
                    <View testID="sidebar-mobile-view-switcher" class="flex-1" style={{minWidth:0}}>
                      <AppTabs variant="segmented" glass align="stretch" accessibilityLabel="侧栏视图切换">
                        <AppTab testID="sidebar-mobile-tab-repos" label="仓库" selected={mobileView()==='repos'}
                          style={{paddingHorizontal:space.xs,flexGrow:1,minWidth:mobileIslandSize()}}
                          onPress={()=>changeMobileView('repos')}/>
                        <AppTab testID="sidebar-mobile-tab-active" label="活跃" selected={mobileView()==='active'}
                          style={{paddingHorizontal:space.xs,flexGrow:1,minWidth:mobileIslandSize()}}
                          accessibilityLabel={activeTabA11yLabel()}
                          trailing={!narrowMobile() && mobileActiveGroups().total>0?<MobileActiveCounts/>:undefined}
                          onPress={()=>changeMobileView('active')}/>
                      </AppTabs>
                    </View>
                    <View class="shrink-0 flex-row items-center rounded-full"
                      style={{minHeight:mobileIslandSize(),...mobileGlassIslandSurface()}}>
                      <IconButton touch round icon="search" label="搜索仓库或会话" onPress={openSidebarSearch}/>
                      <IconButton touch round icon={phone()?'close':'sidebar'} label={phone()?'关闭导航':'收起导航'}
                        onPress={phone()?p.onCloseDrawer:p.onToggleRail}/>
                    </View>
                  </View>
                  <If when={separateCounts()}>
                    <MobileActiveCounts/>
                  </If>
                </>}>
                  <View class="flex-row items-center gap-1">
                    <SearchField/>
                    <Button accessibilityLabel="取消搜索" onPress={closeSidebarSearch}
                      class={`shrink-0 items-center justify-center px-2 rounded-full ${focusRingClass}`}
                      activeStyle={pressScale()}
                      style={{minWidth:mobileIslandSize(),minHeight:mobileIslandSize(),...mobileGlassIslandSurface(),...pressTransition()}}>
                      <Text class={`${typeClass.label} text-primary`}>取消</Text>
                    </Button>
                  </View>
                </If>
              </View>
            </View>

            <If when={hasPhoneBottomDock()}>
              <View testID="sidebar-mobile-floating-bottom"
                onLayout={e=>{
                  const h=e.bounds.size.height;
                  if(h<=0)return;
                  const key=untracked(phoneBottomKey);
                  const cur=untracked(measuredBottom);
                  const cached=cachedSidebarBottomHeights.get(key);
                  const rendered=cur && cur.key===key ? cur.height : (cached??untracked(estimatedPhoneBottomHeight));
                  if(cached===undefined || Math.abs(h-cached)>0.5){
                    rememberSidebarHeight(cachedSidebarBottomHeights,key,h);
                  }
                  if(Math.abs(h-rendered)>0.5){
                    measuredBottom.set({key,height:h});
                  }
                }}
                style={{
                  position:'absolute',
                  left:0,
                  right:0,
                  bottom:0,
                  zIndex:20,
                  pointerEvents:'box-none'
                }}>
                <View accessible={false}
                  style={{
                    position:'absolute',
                    top:-mobileGlassBottomFadeTail,
                    left:0,
                    right:0,
                    bottom:0,
                    pointerEvents:'none',
                    ...mobileGlassEdgeMask('bottom',{variant:'sidebar'})
                  }}/>
                <View class="gap-2"
                  style={{
                    paddingTop:mobileGlassBottomPadTop,
                    paddingBottom:mobileBottomInset()+mobileGlassBottomPadBottom,
                    paddingHorizontal:narrowMobile()?space.sm:space.md,
                    pointerEvents:'box-none'
                  }}>
                  <If when={p.onRemoteSettings ? p.remoteStatus?.() : undefined} else={<SettingsButton/>}>
                    {remote=><View class="flex-row items-center gap-2" style={{pointerEvents:'box-none'}}>
                      <Button accessibilityLabel={'切换 PC，'+remote().name+'，'+remote().status} onPress={p.onRemoteSettings}
                        class={`flex-1 flex-row items-center ${layoutSpace.inlineGap} ${narrowMobile()?'px-3':'px-4'} overflow-hidden ${focusRingClass}`}
                        activeStyle={{opacity:0.78}}
                        style={{minWidth:0,minHeight:mobileIslandSize(),paddingVertical:space.xs,borderRadius:radius.composerPill,...mobileGlassIslandSurface(),...pressTransition()}}>
                        <View class="shrink-0"><StatusDot tone={remote().tone} pulse={remote().tone==='warning'}/></View>
                        <View class="flex-1" style={{minWidth:0}}>
                          <Text class="text-foreground" style={{...chatType.role,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
                            {remote().name}
                          </Text>
                          <Text class={`${typeClass.micro} ${remote().tone==='danger'?'text-destructive':remote().tone==='warning'?'text-warning':'text-muted-foreground'}`}
                            style={{minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
                            {remote().status}
                          </Text>
                        </View>
                        <View class="shrink-0"><Glyph name="chevronRight" size={12} tone="muted"/></View>
                      </Button>
                      <View class="shrink-0"><SettingsButton/></View>
                    </View>}
                  </If>
                </View>
              </View>
            </If>
          </>
        </If>
        </View>
      </MotionScope>
    </If>
    <If when={isMobile && !phone() && p.railCollapsed()}>
      <AppScroll class="flex-1 w-full" style={{minHeight:0}}
        contentStyle={{flexGrow:1,alignItems:'center',paddingTop:safeArea().top+space.sm,paddingBottom:mobileBottomInset()+space.sm,gap:space.xs}}>
        <IconButton touch icon="sidebar" label="展开导航" onPress={p.onToggleRail}/>
        <IconButton touch icon="search" label="搜索仓库或会话" onPress={()=>{p.onToggleRail();openSidebarSearch();}}/>
        <If when={r().repos().length>0}>
          <IconButton touch icon="compose" label="新建会话" onPress={startPrimaryNewReq}/>
        </If>
        <Button accessibilityLabel={'仓库，'+(r().activeRepo() || '尚未选择')} class={`items-center justify-center rounded-lg active:bg-accent ${focusRingClass}`}
          style={{minWidth:mobileIslandSize(),minHeight:mobileIslandSize(),maxWidth:'100%'}}
          onPress={()=>{changeMobileView('repos');p.onToggleRail();}}>
          <If when={r().activeRepo()} else={<Glyph name="folder" size={18} tone="muted"/>}>
            {root=><Text class={`${typeClass.label} font-semibold text-primary`} style={{numberOfLines:1}}>
              {Array.from(repoBasename(root())).slice(0,2).join('')}
            </Text>}
          </If>
        </Button>
        <Button accessibilityLabel={activeTabA11yLabel()} class={`items-center justify-center rounded-lg active:bg-accent ${focusRingClass}`}
          style={{minWidth:mobileIslandSize(),minHeight:mobileIslandSize(),maxWidth:'100%'}}
          onPress={()=>{changeMobileView('active');p.onToggleRail();}}>
          <If when={mobileActiveGroups().total>0} else={<Text class={`${typeClass.label} text-foreground`}>活跃</Text>}>
            <MobileActiveCounts collapsed/>
          </If>
        </Button>
        <View class="flex-1"/>
        <If when={p.onRemoteSettings?p.remoteStatus?.():undefined}>
          {remote=><IconButton touch icon="system" label={'切换 PC，'+remote().name+'，'+remote().status}
            onPress={p.onRemoteSettings}/>}
        </If>
        <SettingsButton/>
      </AppScroll>
    </If>
    <If when={!isMobile && collapsedMounted()}>
      <MotionScope active={()=>p.railCollapsed()}>
        <View class="flex-1 flex-col w-full items-center"
          importantForAccessibility={p.railCollapsed()?'auto':'no-hide-descendants'}
          accessibilityElementsHidden={!p.railCollapsed()}
          style={{
            display:p.railCollapsed()?'flex':'none',
            pointerEvents:p.railCollapsed()?'auto':'none',
            ...(reduceMotion()?{}:{opacity:collapsedOpacity,transform:[{translateX:collapsedShift}]})
          }}>
          <View class="w-full items-center justify-center" style={{minHeight:chatLayout.toolbar}}>
            <IconButton icon="sidebar" label="展开导航" hint={'展开导航 ('+keymap.label('mod+b')+')'} onPress={p.onToggleRail}/>
          </View>
          <CollapsedNavigation/>
          <View class="w-full items-center justify-center gap-2 py-3">
            <If when={!isMobile}>
              <SidebarQuotaSection quota={p.quota} collapsed compact={false} mobile={isMobile} visible={p.railCollapsed}
                canLogin={p.quotaCanLogin?.()} onLogin={p.onQuotaLogin} onRemoteSettings={p.onRemoteSettings}/>
            </If>
            <SettingsButton/>
          </View>
        </View>
      </MotionScope>
    </If>
  </View>;
}
