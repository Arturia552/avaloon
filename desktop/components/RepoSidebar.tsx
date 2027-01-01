import {Animated,batch,cleanup,colorScheme,computed,createAnimatedValue,effect,keyboardFrame,keymap,lifecycle,linkedSignal,List,platform,reduceMotion,safeArea,signal,Text,untracked,View,type CompositeAnimation,type JSX,type PressEvent,type ViewStyle} from 'nsh';
import {Accordion,AccordionHeader,AccordionItem,AccordionPanel,AccordionTrigger,Button,Tab} from 'nsh/base';
import {
  AppContextMenu,AppInput,AppMenuItem,AppMenuSeparator,AppScroll,AppTabs,EmptyState,Glyph,IconButton,MotionScope,Spinner,StatusDot,
  captionClass,chatLayout,chatType,color,createDelayedReveal,discussionBadgeSurface,easeOutCurve,focusRingClass,fontScalePercent,hapticSelection,layoutSpace,
  mobileFloatingHeaderPadBottom,mobileFloatingHeaderPadTop,mobileGlassBottomFadeTail,mobileGlassBottomOffset,
  mobileGlassBottomPadBottom,mobileGlassBottomPadTop,mobileGlassEdgeMask,mobileGlassIslandSurface,
  mobileGlassTopFadeTail,mobileGlassTopOffset,mobileMinimalCardSurface,mobileTouchSize,motion,pressScale,pressTransition,space,spring,tabular,textScale,tooltip,typeClass,typeScale,withAlpha,type SemanticTone,type StatusDotProps
} from '../../shared/ui';
import {matchRanges} from './matchRanges';
import {
  isRequirementActive,isRequirementHandedOff,isTaskComplete,repoBasename,requirementGroup,requirementStateLabel,
  type RepoMessage,type RepoStore,type Requirement,type SessionSearchHit,type SessionSearchMatchSource,type TaskRow
} from '../store/repoStore';
import type {CrossPcAttentionItem,PeerStore} from '../store/peerStore';
import type {QuotaStore} from '../store/quotaStore';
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

export function requirementInlineStatus(item:Pick<Requirement,'state'|'executionState'|'candidateReview'>):string{
  switch(item.state){
    case 'merged':
    case 'applied':
    case 'stopped':
      return '';
    case 'draft':return '讨论中';
    case 'ready':return '待确认';
    case 'building':return '处理候选';
    case 'delivering':return '交付中';
    case 'artifact_ready':return item.candidateReview?.status==='running'?'审查中':'待合并';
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
  opts:{mobile:boolean;compact:boolean;nested?:boolean}
):string{
  if(opts.mobile && opts.compact){
    switch(kind){
      case 'empty-repo':
        return `flex-1 flex-row items-center ${layoutSpace.inlineGap} ${layoutSpace.rowPad} rounded-[10px] bg-transparent ${focusRingClass}`;
      case 'repo-trigger':
        return `group flex-1 flex-row items-center ${layoutSpace.inlineGap} ${layoutSpace.rowPad} rounded-[10px] bg-transparent ${focusRingClass}`;
      case 'session':
        return `flex-row items-center ${layoutSpace.inlineGap} py-2 rounded-[10px] bg-transparent ${opts.nested?'px-2':'px-3'} ${focusRingClass}`;
    }
  }
  switch(kind){
    case 'empty-repo':
      return `flex-1 flex-row items-center ${layoutSpace.inlineGap} px-2 py-1 rounded-lg ${opts.mobile?'bg-transparent':'hover:bg-muted/80 active:bg-accent selected:bg-accent'} ${focusRingClass}`;
    case 'repo-trigger':
      return `group flex-1 flex-row items-center ${layoutSpace.inlineGap} px-2 py-1 rounded-lg ${opts.mobile?'bg-transparent':'hover:bg-muted/80 active:bg-accent'} ${focusRingClass}`;
    case 'session':
      return `w-full flex-row items-center ${layoutSpace.inlineGap} pl-5 pr-2 py-1 rounded-lg ${opts.mobile?'bg-transparent':'hover:bg-muted/80 active:bg-accent selected:bg-accent'} ${focusRingClass}`;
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

function MobileSessionRow(p:{label:string;hint:string;trailingStatus?:string;tone:SemanticTone;pulse?:boolean;dotTestID?:string;current:boolean;compact:boolean;disabled:boolean;searchHit?:SessionSearchHit;searchTokens?:readonly string[];onPressDown:()=>void;onPress:(e:PressEvent)=>void}){
  const android=platform.os==='android';
  const statusClass=()=>p.tone==='danger'?'text-destructive font-medium':p.tone==='warning'?'text-warning font-medium':'text-muted-foreground';
  return <View role="button" accessible focusable accessibilityLabel={sessionButtonLabel(p.label)} accessibilityHint={sessionButtonLabel(p.hint)}
    accessibilityState={{selected:p.current}} disabled={p.disabled} onPressDown={p.onPressDown} onPress={p.onPress}
    class={sidebarListRowClass('session',{mobile:true,compact:p.compact,nested:true})}
    activeStyle={pressScale()}
    style={{
      minHeight:p.compact?(mobileTouchSize()??44):44,
      ...(p.compact && p.current?{backgroundColor:color.surfaceSubtle,borderRadius:12}:{}),
      ...pressTransition()
    }}>
    <View
      importantForAccessibility={android?'no-hide-descendants':undefined}
      accessibilityElementsHidden={android||undefined}
      class="flex-1 gap-1"
      style={{minWidth:0}}>
      <View class={`flex-row items-center ${layoutSpace.inlineGap}`} style={{minWidth:0}}>
        <View testID={p.dotTestID} class="shrink-0"><StatusDot tone={p.tone} pulse={p.pulse}/></View>
        <Text class="flex-1 text-foreground" style={{...typeScale.label,minWidth:0,flexShrink:1,fontWeight:p.current?600:500,numberOfLines:1,textOverflow:'ellipsis'}}>{p.label}</Text>
        <If when={p.trailingStatus}>
          {status=><Text class={`shrink-0 ${statusClass()}`} style={{...chatType.meta,numberOfLines:1}}>{status()}</Text>}
        </If>
      </View>
      <If when={p.searchHit}>
        {hit=><SidebarSearchSnippet hit={hit()} tokens={p.searchTokens??[]} indent/>}
      </If>
    </View>
  </View>;
}

function MobileActiveSessionRow(p:{
  testID:string;
  label:string;
  repoName:string;
  detail:string;
  hint:string;
  trailingStatus:string;
  tone:SemanticTone;
  activity:StatusDotProps['activity'];
  dotTestID:string;
  current:boolean;
  disabled:boolean;
  onPressDown:()=>void;
  onPress:(e:PressEvent)=>void;
}){
  const android=platform.os==='android';
  const statusClass=()=>{
    if(p.tone==='danger')return 'text-destructive font-medium';
    if(p.tone==='warning')return 'text-warning font-medium';
    if(p.tone==='primary')return 'text-primary font-medium';
    if(p.tone==='success')return 'text-success font-medium';
    return 'text-muted-foreground';
  };
  return <View testID={p.testID} role="button" accessible focusable
    accessibilityLabel={sessionButtonLabel(p.label)}
    accessibilityHint={sessionButtonLabel(p.repoName+'，'+p.hint)}
    accessibilityState={{selected:p.current}}
    disabled={p.disabled}
    onPressDown={p.onPressDown}
    onPress={p.onPress}
    class={`flex-row items-center px-3 py-2 ${focusRingClass}`}
    activeStyle={pressScale()}
    style={{
      minHeight:Math.max(mobileTouchSize()??44,56),
      borderRadius:14,
      ...(p.current?{backgroundColor:color.selected}:{}),
      ...pressTransition()
    }}>
    <View
      importantForAccessibility={android?'no-hide-descendants':undefined}
      accessibilityElementsHidden={android||undefined}
      class="flex-1 gap-1"
      style={{minWidth:0}}>
      <View class={`flex-row items-center ${layoutSpace.inlineGap}`} style={{minWidth:0}}>
        <View testID={p.dotTestID} class="shrink-0">
          <StatusDot tone={p.tone} activity={p.activity}/>
        </View>
        <Text class="flex-1 text-foreground"
          style={{...typeScale.label,minWidth:0,flexShrink:1,fontWeight:p.current?600:500,numberOfLines:1,textOverflow:'ellipsis'}}>
          {p.label}
        </Text>
        <If when={!!p.trailingStatus}>
          <Text class={`shrink-0 ${statusClass()}`} style={{...chatType.meta,numberOfLines:1}}>
            {p.trailingStatus}
          </Text>
        </If>
      </View>
      <View class="flex-row items-center gap-1 pl-4" style={{minWidth:0}}>
        <View accessible={false} class="shrink-0">
          <Glyph name="folder" size={11} tone="muted" animate={false}/>
        </View>
        <Text class={`${typeClass.caption} font-medium text-muted-foreground`}
          style={{
            flexShrink:p.detail?0:1,
            maxWidth:p.detail?136:undefined,
            minWidth:0,
            numberOfLines:1,
            textOverflow:'ellipsis'
          }}>
          {p.repoName}
        </Text>
        <If when={!!p.detail}>
          <>
            <Text class={captionClass} style={{flexShrink:0}}>·</Text>
            <Text class={`flex-1 ${captionClass}`}
              style={{...tabular,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
              {p.detail}
            </Text>
          </>
        </If>
      </View>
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
  if(req.state==='artifact_ready' && req.candidateReview?.status==='running')return true;
  return !MOBILE_TERMINAL_STATES.has(req.state) && MOBILE_RUNNING_STATES.has(req.executionState??'');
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
  dotTone:SemanticTone|undefined;
  dotActivity:StatusDotProps['activity'];
  attentionTone:SemanticTone;
  attentionActivity:StatusDotProps['activity'];
};

const EMPTY_MOBILE_ACTIVE_GROUPS:MobileActiveGroups={
  running:[],
  attention:[],
  total:0,
  dotTone:undefined,
  dotActivity:'static',
  attentionTone:'warning',
  attentionActivity:'static'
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
const INBOX_ACCORDION_ID='cross-pc-inbox';
const INBOX_ACCORDION_OPEN=[INBOX_ACCORDION_ID];
const INBOX_ACCORDION_CLOSED:string[]=[];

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

function attentionSeverityTone(tone:SemanticTone):AttentionSeverityTone{
  if(tone==='danger')return 'danger';
  if(tone==='warning')return 'warning';
  return 'success';
}

function attentionTimestamp(item:CrossPcAttentionItem):number{
  const ts=item.updatedAt;
  return typeof ts==='number' && Number.isFinite(ts)?ts:0;
}

function attentionTooltipText(item:CrossPcAttentionItem):string{
  const detail=item.detail?.trim();
  return detail?`${item.badge} · ${detail}`:item.badge;
}

function attentionToneTextClass(tone:AttentionSeverityTone):string{
  if(tone==='danger')return 'text-destructive';
  if(tone==='warning')return 'text-warning';
  return 'text-success';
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
  if(!attentionByKey?.size || !reqs.length)return undefined;
  const prefix=root+'\0';
  let count=0;
  let tone:AttentionSeverityTone='success';
  let bestRank=0;
  for(const req of reqs){
    const att=attentionByKey.get(prefix+req.id);
    if(!att)continue;
    count++;
    const nextTone=attentionSeverityTone(att.tone);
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

function estimateAttentionPillClearance(badge:string):number{
  let units=0;
  for(const ch of badge){
    units+=ch.charCodeAt(0)>127?11.2:6.5;
  }
  const pillWidth=Math.min(124,Math.ceil(units)+18);
  return Math.round((pillWidth+4)*textScale());
}

function floatingAttentionPillColors(tone:AttentionSeverityTone){
  const dark=colorScheme()==='dark';
  if(tone==='danger'){
    return {
      bg:withAlpha(color.tintDanger,0.98),
      hoverBg:withAlpha(color.tintDanger,1),
      activeBg:withAlpha(color.tintDanger,1),
      border:color.tintDangerBorder,
      strongBorder:withAlpha(color.error,dark?0.44:0.36),
      dark
    };
  }
  if(tone==='warning'){
    return {
      bg:withAlpha(color.tintWarning,0.98),
      hoverBg:withAlpha(color.tintWarningHover,1),
      activeBg:withAlpha(color.tintWarningActive,1),
      border:color.tintWarningBorder,
      strongBorder:color.tintWarningBorderStrong,
      dark
    };
  }
  return {
    bg:withAlpha(color.tintSuccess,0.98),
    hoverBg:withAlpha(color.tintSuccessHover,1),
    activeBg:withAlpha(color.tintSuccessActive,1),
    border:color.tintSuccessBorder,
    strongBorder:color.tintSuccessBorderStrong,
    dark
  };
}

function floatingAttentionPillSurface(tone:AttentionSeverityTone):ViewStyle{
  const c=floatingAttentionPillColors(tone);
  return {
    backgroundColor:c.bg,
    borderWidth:1,
    borderColor:c.border,
    boxShadow:[
      {x:0,y:1,blur:0,inset:true,color:withAlpha(color.surfaceHighlight,c.dark?0.06:0.70)},
      {x:0,y:2,blur:6,color:withAlpha(color.shadowSoft,c.dark?0.32:0.09)},
      {x:0,y:1,blur:2,color:withAlpha(color.shadowElevatedTight,c.dark?0.22:0.05)}
    ]
  };
}

function floatingAttentionPillHoverSurface(tone:AttentionSeverityTone):ViewStyle{
  const c=floatingAttentionPillColors(tone);
  return {
    backgroundColor:c.hoverBg,
    borderColor:c.strongBorder,
    boxShadow:[
      {x:0,y:1,blur:0,inset:true,color:withAlpha(color.surfaceHighlight,c.dark?0.08:0.78)},
      {x:0,y:3,blur:8,color:withAlpha(color.shadowSoft,c.dark?0.40:0.13)},
      {x:0,y:1,blur:2,color:withAlpha(color.shadowElevatedTight,c.dark?0.26:0.07)}
    ]
  };
}

function floatingAttentionPillActiveSurface(tone:AttentionSeverityTone):ViewStyle{
  const c=floatingAttentionPillColors(tone);
  return {
    backgroundColor:c.activeBg,
    borderColor:c.strongBorder,
    boxShadow:[
      {x:0,y:1,blur:0,inset:true,color:withAlpha(color.surfaceHighlight,c.dark?0.04:0.55)},
      {x:0,y:1,blur:2,color:withAlpha(color.shadowElevatedTight,c.dark?0.20:0.05)}
    ],
    ...pressScale(true)
  };
}

function DesktopSessionAttentionPill(p:{
  rid:string;
  item:CrossPcAttentionItem;
  rowHeight:number;
  hasSnippet:boolean;
  onPress:()=>void;
}){
  const tone=()=>attentionSeverityTone(p.item.tone);
  const tip=()=>attentionTooltipText(p.item);
  return <View
    style={{
      position:'absolute',
      right:6,
      top:0,
      bottom:p.hasSnippet?undefined:0,
      height:p.hasSnippet?Math.round(p.rowHeight*textScale()):undefined,
      justifyContent:'center',
      pointerEvents:'box-none',
      zIndex:2
    }}>
    <Button
      testID={'sidebar-attention-pill-'+p.rid}
      accessibilityLabel={`${p.item.title} · ${tip()}`}
      tooltip={tooltip(tip())}
      hitSlop={{top:4,bottom:4,left:2,right:2}}
      onPress={p.onPress}
      class={'flex-row items-center justify-center rounded-full px-2 '+focusRingClass}
      hoverStyle={floatingAttentionPillHoverSurface(tone())}
      activeStyle={floatingAttentionPillActiveSurface(tone())}
      style={{
        ...floatingAttentionPillSurface(tone()),
        minHeight:22,
        maxWidth:Math.round(124*textScale()),
        ...pressTransition(true)
      }}>
      <Text class={attentionToneTextClass(tone())}
        style={{...typeScale.micro,fontWeight:600,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
        {p.item.badge}
      </Text>
    </Button>
  </View>;
}

function CollapsedRepoAttentionBadge(p:{root:string;summary:RepoAttentionSummary}){
  return <View
    testID={'sidebar-repo-attention-'+p.root}
    class="shrink-0 flex-row items-center gap-1 rounded-full"
    style={{
      ...discussionBadgeSurface(p.summary.tone),
      minHeight:20,
      paddingHorizontal:6
    }}>
    <View accessible={false} class="shrink-0">
      <StatusDot tone={p.summary.tone} activity={p.summary.tone==='warning'?'waiting':'static'}/>
    </View>
    <Text class={`${typeClass.micro} font-semibold ${attentionToneTextClass(p.summary.tone)}`} style={{...tabular,numberOfLines:1}}>
      {String(p.summary.count)}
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

const reqsToneCache=new WeakMap<readonly Requirement[],SemanticTone|undefined>();
function cachedRequirementsTone(reqs:readonly Requirement[]):SemanticTone|undefined{
  if(!reqs.length)return undefined;
  if(reqsToneCache.has(reqs))return reqsToneCache.get(reqs);
  const tone=collapsedRepoTone(reqs);
  reqsToneCache.set(reqs,tone);
  return tone;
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

export function RepoSidebar(p:{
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
  updateStatusDot?:()=>{tone:SemanticTone;activity?:'static'|'running'|'waiting';pulse?:boolean}|undefined;
  apkStatusDot?:()=>{tone:SemanticTone;activity?:'static'|'running'|'waiting';pulse?:boolean}|undefined;
}){
  const r=()=>p.repo;
  const isMobile=p.repo.mobile;
  const ps=p.peerStore;
  const federated=()=>!isMobile && !!ps?.federated();
  const settingsActive=()=>p.settingsOpen();
  const phone=()=>isMobile && p.compact();
  const searchOpen=signal(false);
  const localMobileView=signal<MobileSidebarView>('repos');
  const mobileView=():MobileSidebarView=>p.mobileView?p.mobileView():localMobileView();
  function setMobileView(next:MobileSidebarView){
    if(!p.mobileView)localMobileView.set(next);
    p.onMobileViewChange?.(next);
  }
  const filter=signal('');
  const query=computed(()=>filter().trim().toLowerCase());
  const searchTokens=computed(()=>query().split(/\s+/).filter(Boolean));
  const searchHitsByMachine=signal<Map<string,Map<string,SessionSearchHit>>>(new Map());
  const sidebarSearching=signal(false);
  const focusedReqId=signal<string|null>(null);
  const mobileIslandSize=()=>mobileTouchSize()??44;
  const phoneTabHeight=()=>mobileIslandSize()-8;
  const phoneTabHitSlop=()=>{
    const target=mobileTouchSize();
    if(!target)return undefined;
    const y=Math.ceil((target-phoneTabHeight())/2);
    return {top:y,bottom:y,left:0,right:0};
  };
  const keyboardHeight=()=>keyboardFrame().height;
  const keyboardOpen=computed(()=>keyboardHeight()>0);
  const showPhoneControls=()=>!keyboardOpen();
  const hasPhoneBottomDock=computed(()=>showPhoneControls() || searchOpen());
  const bottomKeyboardOffset=computed(()=>keyboardOpen()?Math.max(safeArea().bottom,keyboardHeight()):0);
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
  const phoneTopKey=computed(()=>`${Math.round(safeArea().top)}:${mobileIslandSize()}:${fontScalePercent()}`);
  const estimatedPhoneTopHeight=computed(()=>mobileGlassTopOffset(safeArea().top,2));
  const phoneTopOverlayHeight=computed(()=>{
    const key=phoneTopKey();
    const measured=measuredTop();
    if(measured && measured.key===key)return measured.height;
    return cachedSidebarTopHeights.get(key)??estimatedPhoneTopHeight();
  });
  const hasPhoneRemote=()=>!!(p.onRemoteSettings && p.remoteStatus?.());
  const phoneBottomKey=computed(()=>{
    const baseInset=keyboardOpen()?0:Math.round(safeArea().bottom);
    return `${baseInset}:${mobileIslandSize()}:${fontScalePercent()}:${showPhoneControls()?1:0}:${searchOpen()?1:0}:${hasPhoneRemote()?1:0}`;
  });
  const estimatedPhoneBottomHeight=computed(()=>{
    const baseInset=keyboardOpen()?0:safeArea().bottom;
    const island=mobileIslandSize();
    const controls=showPhoneControls();
    const searching=searchOpen();
    let contentHeight=0;
    if(controls){
      const switcherRow=island+2;
      const primaryRow=hasPhoneRemote()
        ? Math.max(island,Math.round(12+33*textScale()))+2
        : island+2;
      contentHeight+=switcherRow+space.sm+primaryRow;
    }
    if(searching){
      contentHeight+=(controls?space.sm:0)+island+2;
    }
    if(contentHeight<=0)return mobileGlassBottomOffset(baseInset,true);
    return baseInset+mobileGlassBottomPadTop+mobileGlassBottomPadBottom+contentHeight;
  });
  const phoneBottomOverlayHeight=computed(()=>{
    if(!hasPhoneBottomDock())return Math.max(safeArea().bottom,keyboardHeight());
    const key=phoneBottomKey();
    const measured=measuredBottom();
    const dockHeight=measured && measured.key===key
      ? measured.height
      : (cachedSidebarBottomHeights.get(key)??estimatedPhoneBottomHeight());
    return dockHeight+bottomKeyboardOffset();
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
      const isPhone=phone();
      const next=mobileView();
      const searching=!!query();
      const reduced=reduceMotion();
      if(next===lastMobileView){
        if(reduced && mobileViewAnimDirty){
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
      if(!isPhone || searching || reduced){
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
        if(railDisposed || seq!==mobileViewAnimSeq)return;
        mobileViewAnimDirty=true;
        mobileViewOpacity.set(0.65);
        mobileViewShift.set(initialShift);
        const anim=Animated.parallel([
          Animated.timing(mobileViewOpacity,{toValue:1,duration:150,easing:'easeOut'}),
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
          Animated.timing(collapsedOpacity,{toValue:1,duration:150,easing:'easeOut'}),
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
          Animated.timing(expandedOpacity,{toValue:1,duration:160,easing:'easeOut'}),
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

  const sessionsActive=()=>!isMobile || (p.visible() && lifecycle()==='active');
  const railHidden=()=>p.railCollapsed() || !sessionsActive();
  const mobileTap=isMobile?createMobileSessionTap(sessionsActive):undefined;

  function openRepoReq(root:string,rid:string){
    if(!sessionsActive())return;
    hapticSelection();
    p.onCloseDrawer();
    const terms=platform.desktop && searchTokens().length?searchTokens():undefined;
    void r().selectRequirement(root,rid,terms);
  }

  function mobileSessionRow(root:()=>string,item:()=>Requirement,trailingStatus:()=>string,searchHit?:()=>SessionSearchHit|undefined){
    const rid=()=>item().id;
    const key=()=>root()+'\0'+rid();
    const tone=()=>reqStatusTone(item().state);
    return <MobileSessionRow compact={p.compact()} label={item().goal?.trim()||'未命名会话'}
      hint={requirementStatus(root(),item())} trailingStatus={trailingStatus()}
      tone={tone()} pulse={isRequirementPulsing(item().state)}
      dotTestID={'sidebar-req-dot-'+rid()+'-'+tone()}
      current={r().activeRepo()===root() && r().requirement()===rid()}
      disabled={!sessionsActive()}
      searchHit={searchHit?.()}
      searchTokens={searchTokens()}
      onPressDown={()=>mobileTap!.begin(key())}
      onPress={e=>{if(mobileTap!.accept(key(),e.clickCount))openRepoReq(root(),rid());}}/>;
  }

  function openNewReq(root:string){
    hapticSelection();
    p.onCloseDrawer();
    void r().startNewRequirement(root);
  }

  function startPrimaryNewReq(){
    const cur=r();
    const root=cur.activeRepo() || cur.repos()[0];
    if(root)openNewReq(root);
    else if(!isMobile){p.onCloseDrawer();cur.openAddRepoDialog();}
  }

  function AddRepoButton(){
    return <If when={!isMobile && (federated() || r().repos().length>0 || !query())}>
      <IconButton size={p.compact()?'lg':'md'} touch={p.compact()} icon="folderPlus" label="添加本地仓库"
        onPress={()=>{p.onCloseDrawer();(ps?ps.localRepo:r()).openAddRepoDialog();}}/>
    </If>;
  }

  function SettingsButton(){
    const statusDot=()=>p.updateStatusDot?.()??p.apkStatusDot?.();
    return <View class={phone()?'relative self-start items-center justify-center rounded-full overflow-hidden':p.railCollapsed()?'relative self-center':'relative self-start'}
      style={phone()?{minWidth:mobileIslandSize(),minHeight:mobileIslandSize(),...mobileGlassIslandSurface()}:undefined}>
      <IconButton icon="settings" label="设置" round={phone()} touch={isMobile || p.compact()} selected={settingsActive()}
        hint={isMobile?undefined:'设置 ('+keymap.label('mod+,')+')'} onPress={p.onOpenSettings}/>
      <If when={statusDot()}>
        {dot=><View class="absolute" style={{top:7,right:7,pointerEvents:'none'}}><StatusDot tone={dot().tone} activity={dot().activity} pulse={dot().pulse}/></View>}
      </If>
    </View>;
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

  const collapsedRepoDot=computed<SemanticTone|undefined>(()=>{
    if(phone() || !p.railCollapsed())return undefined;
    let best:SemanticTone|undefined;
    let bestRank=0;
    if(!isMobile){
      for(const item of allDesktopAttention()){
        const rank=collapsedToneRank[item.tone]??0;
        if(rank===5)return 'danger';
        if(rank>bestRank){
          best=item.tone;
          bestRank=rank;
        }
      }
    }
    const snaps=r().snapshots();
    for(const key in snaps){
      const tone=cachedRequirementsTone(snaps[key].requirements);
      if(!tone)continue;
      const rank=collapsedToneRank[tone]??0;
      if(rank===5)return 'danger';
      if(rank>bestRank){
        best=tone;
        bestRank=rank;
      }
    }
    return best;
  });

  const addFirstRepo=()=>!isMobile && !r().repos().length;

  function repoTransientStatus(root:string){
    const cur=r();
    if(cur.actionBusy('remove-repo',root,''))return '正在移除';
    if(cur.repoLoading(root))return '正在读取';
    return '';
  }

  function requirementBusyStatus(root:string,item:Requirement){
    const cur=r();
    if(cur.actionBusy('rename',root,item.id))return '正在重命名';
    if(cur.actionBusy('delete',root,item.id))return '正在删除';
    return '';
  }

  function requirementStatus(root:string,item:Requirement){
    return requirementBusyStatus(root,item) || requirementStateLabel(item);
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

  type SidebarSearchTarget={machineId:string;pcName:string;store:RepoStore;roots:{root:string;branch:string}[]};
  const sidebarSearchTargets=computed<SidebarSearchTarget[]>((previous:SidebarSearchTarget[]|undefined)=>{
    const toks=searchTokens();
    if(!toks.length)return previous?.length===0?previous:[];
    const next:SidebarSearchTarget[]=[];
    if(federated() && ps){
      const localSnaps=ps.localRepo.snapshots();
      next.push({
        machineId:'local',
        pcName:'本机',
        store:ps.localRepo,
        roots:ps.localRepo.repos().map(root=>({root,branch:localSnaps[root]?.repo?.branch??''}))
      });
      for(const peer of ps.peers()){
        const store=ps.getStore(peer.pcId);
        const snaps=store.snapshots();
        next.push({
          machineId:peer.pcId,
          pcName:peer.name,
          store,
          roots:store.repos().map(root=>({root,branch:snaps[root]?.repo?.branch??''}))
        });
      }
    }else{
      const store=r();
      const snaps=store.snapshots();
      next.push({
        machineId:'local',
        pcName:'',
        store,
        roots:store.repos().map(root=>({root,branch:snaps[root]?.repo?.branch??''}))
      });
    }
    if(previous && previous.length===next.length && previous.every((a,i)=>{
      const b=next[i];
      return a.machineId===b.machineId && a.pcName===b.pcName && a.store===b.store
        && a.roots.length===b.roots.length
        && a.roots.every((ra,j)=>ra.root===b.roots[j].root && ra.branch===b.roots[j].branch);
    })){
      return previous;
    }
    return next;
  });

  let sidebarSearchSeq=0;
  let sidebarSearchControllers:AbortController[]=[];
  function abortSidebarSearch(){
    for(const c of sidebarSearchControllers)c.abort();
    sidebarSearchControllers=[];
  }
  cleanup(()=>{sidebarSearchSeq++;abortSidebarSearch();});
  effect(()=>{
    const toks=searchTokens();
    const targets=sidebarSearchTargets();
    const seq=++sidebarSearchSeq;
    abortSidebarSearch();
    if(!toks.length || !targets.length){
      queueMicrotask(()=>{
        if(railDisposed || seq!==sidebarSearchSeq)return;
        batch(()=>{
          if(untracked(sidebarSearching))sidebarSearching.set(false);
          if(untracked(searchHitsByMachine).size>0)searchHitsByMachine.set(new Map());
        });
      });
      return;
    }
    const controllers:AbortController[]=[];
    sidebarSearchControllers=controllers;
    queueMicrotask(()=>{
      if(railDisposed || seq!==sidebarSearchSeq)return;
      sidebarSearching.set(true);
      let pending=targets.length;
      const nextMap=new Map<string,Map<string,SessionSearchHit>>();
      const finish=(machineId:string,hits:SessionSearchHit[])=>{
        if(railDisposed || seq!==sidebarSearchSeq)return;
        if(hits.length){
          const byKey=new Map<string,SessionSearchHit>();
          for(const hit of hits)byKey.set(hit.root+'\0'+hit.id,hit);
          nextMap.set(machineId,byKey);
        }
        pending--;
        batch(()=>{
          searchHitsByMachine.set(new Map(nextMap));
          if(pending<=0)sidebarSearching.set(false);
        });
      };
      for(const target of targets){
        const controller=new AbortController();
        controllers.push(controller);
        if(!target.roots.length){
          finish(target.machineId,[]);
          continue;
        }
        const runOffline=():SessionSearchHit[]=>{
          const nativeStore=ps?.snapshotStore()??(typeof target.store.snapshotStore==='function'?target.store.snapshotStore():null);
          if(nativeStore){
            try{
              return nativeStore.searchMachine(target.machineId,target.roots,target.pcName,toks,40);
            }catch{
              return [];
            }
          }
          return [];
        };
        const offline=target.store.disconnected();
        if((offline && !target.store.mobile) || typeof target.store.searchSessions!=='function'){
          finish(target.machineId,runOffline());
          continue;
        }
        void target.store.searchSessions({roots:target.roots,pcName:target.pcName,tokens:toks,limit:40},controller.signal)
          .then(hits=>{
            if(!controller.signal.aborted)finish(target.machineId,hits);
          })
          .catch(()=>{
            if(!controller.signal.aborted)finish(target.machineId,runOffline());
          });
      }
    });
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
    if(!q || localRepos.length>0){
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

  const activeMachineId=computed(()=>federated() && ps ? (activeMachine()?.id ?? ps.selectedMachine() ?? 'local') : 'local');

  const crossPcInbox=computed<CrossPcAttentionItem[]>((previous:CrossPcAttentionItem[]|undefined)=>{
    if(isMobile || !ps || !federated() || p.railCollapsed() || !!query())return previous===EMPTY_ATTENTION_ITEMS?previous:EMPTY_ATTENTION_ITEMS;
    const currentId=activeMachineId();
    const next=allDesktopAttention().filter(item=>item.pcId!==currentId);
    if(!next.length)return previous===EMPTY_ATTENTION_ITEMS?previous:EMPTY_ATTENTION_ITEMS;
    if(previous && sameInboxList(previous,next))return previous;
    return next;
  });

  const inboxTone=computed<'danger'|'warning'|'success'>(()=>{
    const items=crossPcInbox();
    if(items.some(item=>item.tone==='danger'))return 'danger';
    if(items.some(item=>item.tone==='warning'))return 'warning';
    return 'success';
  });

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
    if(!phone())return previous===EMPTY_MOBILE_ACTIVE_GROUPS?previous:EMPTY_MOBILE_ACTIVE_GROUPS;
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
        if(isMobileRunningRequirement(req)){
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
        const draftPending=MOBILE_ATTENTION_STATES.has(req.state)?null:draftPendingDecisionStatus(req,snap?.messages);
        if(MOBILE_ATTENTION_STATES.has(req.state) || draftPending){
          const isDraft=req.state==='draft';
          const tone:SemanticTone=isDraft?'warning':reqStatusTone(req.state);
          const statusLabel=isDraft?(draftPending==='awaitingAnswer'?'待回答':'待确认'):requirementInlineStatus(req);
          attention.push({
            key:repo.root+'\0'+req.id,
            root:repo.root,
            repoName:repo.displayName,
            req,
            tone,
            activity:tone==='warning'?'waiting':'static',
            statusLabel,
            detail:formatMobileActiveDetail(req,getReqTasks(req.id),repo.branch,statusLabel,draftPending),
            priority:tone==='danger'?0:tone==='warning'?1:2
          });
        }
      }
    }
    running.sort((a,b)=>a.priority-b.priority);
    attention.sort((a,b)=>a.priority-b.priority);
    const total=running.length+attention.length;
    const attentionTone:SemanticTone=attention.some(item=>item.tone==='danger')
      ? 'danger'
      : attention.some(item=>item.tone==='warning')
        ? 'warning'
        : 'success';
    const attentionActivity:StatusDotProps['activity']=attentionTone==='warning'?'waiting':'static';
    let dotTone:SemanticTone|undefined;
    let dotActivity:StatusDotProps['activity']='static';
    if(running.length>0){
      dotTone='primary';
      dotActivity=running.some(item=>item.activity==='running')?'running':'static';
    }else if(attention.length>0){
      dotTone=attentionTone;
      dotActivity=attentionActivity;
    }
    if(previous && previous.total===total
      && previous.dotTone===dotTone
      && previous.dotActivity===dotActivity
      && previous.attentionTone===attentionTone
      && previous.attentionActivity===attentionActivity
      && sameMobileActiveList(previous.running,running)
      && sameMobileActiveList(previous.attention,attention)){
      return previous;
    }
    if(total===0)return EMPTY_MOBILE_ACTIVE_GROUPS;
    return {running,attention,total,dotTone,dotActivity,attentionTone,attentionActivity};
  });

  const activeTabA11yLabel=computed(()=>{
    const groups=mobileActiveGroups();
    if(groups.total===0)return '活跃会话，当前无活跃项';
    const parts:string[]=[];
    if(groups.running.length>0)parts.push(`${groups.running.length} 个正在执行`);
    if(groups.attention.length>0)parts.push(`${groups.attention.length} 个待你决定`);
    return '活跃会话，'+parts.join('，');
  });

  function renderPhoneSessionMenu(
    root:()=>string,
    item:()=>Requirement,
    row:JSX.Element,
    overrides?:{tone?:()=>SemanticTone;activity?:()=>StatusDotProps['activity'];status?:()=>string}
  ){
    const rid=()=>item().id;
    const title=()=>item().goal?.trim()||'未命名会话';
    const tone=()=>overrides?.tone?overrides.tone():reqStatusTone(item().state);
    const activity=()=>overrides?.activity?overrides.activity():(isRequirementPulsing(item().state)?'running':'static');
    const status=()=>overrides?.status?overrides.status():requirementStatus(root(),item());
    return <AppContextMenu trigger={row}>
      <>
        <View class={`${layoutSpace.rowPad} ${layoutSpace.tightGap}`}>
          <Text class={`${typeClass.heading} text-foreground`}>{title()}</Text>
          <View class="flex-row items-center gap-2">
            <View class="shrink-0"><StatusDot tone={tone()} activity={activity()}/></View>
            <Text class={`${typeClass.label} text-muted-foreground`}>{status()}</Text>
          </View>
        </View>
        <AppMenuSeparator/>
        <AppMenuItem size="sm" icon="chat" label="打开会话" onSelect={()=>openRepoReq(root(),rid())}/>
        <If when={!r().readOnly()}>
          <>
            <AppMenuSeparator/>
            <AppMenuItem disabled={r().busy(root(),rid())} size="sm" icon="edit" label="重命名会话" onSelect={()=>void r().manage(root(),rid(),'rename')}/>
            <AppMenuSeparator/>
            <AppMenuItem disabled={r().busy(root(),rid())} size="sm" icon="trash" label="删除会话" danger onSelect={()=>void r().manage(root(),rid(),'delete')}/>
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
    syncExpandedAccordionRepos(visibleRepos(),r().expandedRepos(),next,query(),r().toggleRepoExpanded);
  }

  const localSearchHits=()=>query()?searchHitsByMachine().get('local'):undefined;

  function sessionEstimatedHeight(variant:'phone'|'single'|'federated'):number{
    const base=variant==='phone'
      ? (mobileTouchSize()??44)
      : variant==='federated'
        ? 34
        : (isMobile?44:36);
    return Math.round((base+(query()?14:0))*textScale());
  }

  function renderRepoSessionItems(
    reqs:()=>readonly Requirement[],
    wrapperClass:string,
    estimatedItemSize:()=>number,
    renderItem:(item:()=>Requirement)=>JSX.Element
  ){
    return <If when={shouldVirtualizeSidebarSessions(reqs().length)} else={
      <View class={`${wrapperClass} gap-1`} style={{minWidth:0}}>
        <Each of={reqs()} key={item=>item.id}>
          {item=>renderItem(item)}
        </Each>
      </View>
    }>
      <View class={wrapperClass} style={{minWidth:0}}>
        <List
          viewport="parent"
          each={reqs()}
          keyExtractor={item=>item.id}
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

  const showSidebarSearching=createDelayedReveal(()=>sidebarSearching());

  const renderEmptySearch=()=><If when={sidebarSearching()} else={
    <View class={phone()?'py-2':undefined} style={phone()?mobileMinimalCardSurface({radius:20,shadow:false}):undefined}>
      <EmptyState
        testID="sidebar-search-empty"
        compact
        icon="search"
        title="无匹配结果"
        description="换个关键词，或清空搜索查看全部会话。"
        actionLabel="清空搜索"
        actionVariant={phone()?'tonal':'secondary'}
        onAction={()=>{hapticSelection();filter.set('');}}/>
    </View>
  }>
    <If when={showSidebarSearching()}>
      <View class="py-6 items-center" accessibilityLiveRegion="polite">
        <View class="flex-row items-center gap-2">
          <Spinner size={14} tone="muted"/>
          <Text class={captionClass}>正在检索</Text>
        </View>
      </View>
    </If>
  </If>;

  function SearchField(){
    const focused=signal(false);
    return <View class={'flex-1 flex-row items-center '+(phone()
      ? 'gap-2 px-4 rounded-full overflow-hidden'
      : ('border '+(p.compact()
        ? 'gap-2 px-3 rounded-xl bg-card '+(focused()?'border-ring':'border-input')
        : 'gap-2 pl-3 rounded-lg bg-card '+(focused()?'border-ring ':'border-input ')+(filter()?'pr-1':'pr-3'))))}
      onFocusIn={()=>focused.set(true)} onFocusOut={()=>focused.set(false)}
      style={{
        minWidth:0,
        minHeight:phone()?mobileIslandSize():p.compact()?(mobileTouchSize()??44):32,
        ...(phone()?mobileGlassIslandSurface({elevated:focused()}):{})
      }}>
      <View class="shrink-0"><Glyph name="search" size={p.compact()?16:14} tone="muted"/></View>
      <AppInput variant="plain" autoFocus={p.compact()} autoCorrect={false} accessibilityLabel="搜索仓库或会话" placeholder="搜索仓库或会话"
        class={p.compact()?`flex-1 bg-transparent ${typeClass.body} text-foreground py-2`:`flex-1 bg-transparent ${typeClass.caption} text-foreground py-1`}
        style={{minWidth:0}} value={filter()} onChange={e=>filter.set(e.value)}/>
      <If when={showSidebarSearching()}>
        <View class="shrink-0"><Spinner size={14} tone="muted"/></View>
      </If>
      <If when={!p.compact() && !!filter()}>
        <IconButton size="sm" icon="close" label="清空搜索" onPress={()=>filter.set('')}/>
      </If>
    </View>;
  }

  function renderMobileActiveSection(opt:{
    testID:string;
    title:string;
    items:()=>MobileActiveItem[];
    dotTone:()=>SemanticTone;
    dotActivity:()=>StatusDotProps['activity'];
    countClass:string;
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
          <Text class={`${typeClass.caption} font-semibold ${opt.countClass}`} style={tabular}>
            {String(opt.items().length)}
          </Text>
        </View>
        <View class="p-2 gap-1" style={mobileMinimalCardSurface({radius:20,shadow:false})}>
          <Each of={opt.items()} key={item=>item.key}>
            {entry=>{
              const root=()=>entry().root;
              const req=()=>entry().req;
              const rid=()=>req().id;
              const key=()=>entry().key;
              const trailing=()=>requirementBusyStatus(root(),req()) || entry().statusLabel;
              const row=()=><MobileActiveSessionRow
                testID={'sidebar-active-req-'+rid()}
                label={req().goal?.trim()||'未命名会话'}
                repoName={entry().repoName}
                detail={entry().detail}
                hint={trailing() || requirementStatus(root(),req())}
                trailingStatus={trailing()}
                tone={entry().tone}
                activity={entry().activity}
                dotTestID={'sidebar-active-dot-'+rid()+'-'+entry().tone}
                current={r().activeRepo()===root() && r().requirement()===rid()}
                disabled={!sessionsActive()}
                onPressDown={()=>mobileTap!.begin(key())}
                onPress={e=>{if(mobileTap!.accept(key(),e.clickCount))openRepoReq(root(),rid());}}/>;
              return renderPhoneSessionMenu(root,req,row(),{
                tone:()=>entry().tone,
                activity:()=>entry().activity,
                status:trailing
              });
            }}
          </Each>
        </View>
      </View>
    </If>;
  }

  return <View testID="sidebar-rail" class="flex-1 w-full" classList={{'bg-sidebar':!phone(),'overflow-hidden':!phone()}}>
    <If when={expandedMounted()}>
      <MotionScope active={()=>!p.railCollapsed() && (!isMobile || p.visible())}>
        <View class="flex-1 flex-col"
          classList={{relative:phone()}}
          importantForAccessibility={railHidden()?'no-hide-descendants':'auto'}
          accessibilityElementsHidden={railHidden()}
          style={{
            minHeight:0,
            display:!phone() && p.railCollapsed()?'none':'flex',
            pointerEvents:!phone() && p.railCollapsed()?'none':'auto',
            ...(!phone() && !reduceMotion()?{opacity:expandedOpacity,transform:[{translateX:expandedShift}]}:{})
          }}>
        <If when={!phone()}>
          <View class="flex-row items-center gap-2"
            classList={{'py-1':p.compact(),'justify-between':isMobile,'justify-end':!isMobile}}
            style={{
              minHeight:p.compact()?56:chatLayout.toolbar,
              paddingLeft:p.compact()?space.sm:space.md,
              paddingRight:p.compact()?space.sm:space.md
            }}>
            <If when={p.compact()} else={<>
              <If when={isMobile || federated()}>
                <Text class="flex-1 text-foreground" style={{...chatType.role,minWidth:0,numberOfLines:1}}>
                  {isMobile?'仓库':'工作台'}
                </Text>
              </If>
              <View class="shrink-0 flex-row items-center gap-1">
                <If when={!!p.onOpenSearch}>
                  <>
                    <AddRepoButton/>
                    <IconButton size="md" icon="search" label="搜索与命令" hint={'搜索与命令 ('+keymap.label('mod+k')+')'} onPress={p.onOpenSearch}/>
                  </>
                </If>
                <IconButton size="md" icon="sidebar" label="收起导航" hint={'收起导航 ('+keymap.label('mod+b')+')'} onPress={p.onToggleRail}/>
              </View>
            </>}>
              <>
                <Text class={`flex-1 ${typeClass.title} text-foreground`} style={{minWidth:0,numberOfLines:1}}>Avaloon</Text>
                <AddRepoButton/>
                <IconButton touch icon="search" label="搜索仓库或会话" selected={searchOpen()} onPress={()=>searchOpen.set(true)}/>
                <IconButton touch icon="close" label="关闭导航" onPress={p.onCloseDrawer}/>
              </>
            </If>
          </View>
        </If>
        <AppScroll class="flex-1"
          onScrollDragStart={isMobile?()=>mobileTap?.cancel():undefined}
          scrollValue={phone() && !reduceMotion()?phoneHeaderMotion?.scrollY:undefined}
          scrollbarInset={phone()?{top:phoneTopOverlayHeight(),bottom:phoneBottomOverlayHeight()}:undefined}
          keyboardShouldPersistTaps={phone()?'handled':undefined}
          style={{minHeight:0}}>
          <View class={phone()?'px-3 gap-1':p.compact()?'px-2 pt-1 pb-12 gap-1':'px-3 pt-1 pb-4 gap-1'}
            style={phone()?{paddingTop:phoneTopOverlayHeight()+space.sm,paddingBottom:phoneBottomOverlayHeight()+space.md}:undefined}>
            <If when={!isMobile && federated() && !query() && crossPcInbox().length>0 ? ps : undefined}>
              {psAcc=>{
                const peerStore=psAcc();
                const inboxTitle='跨机待办';
                return <View testID="cross-pc-inbox" class={`mb-1 rounded-[10px] bg-card ${layoutSpace.rowPad} border border-border`}>
                  <Accordion multiple value={peerStore.inboxExpanded()?INBOX_ACCORDION_OPEN:INBOX_ACCORDION_CLOSED}
                    onChange={e=>{
                      const next=e.value.includes(INBOX_ACCORDION_ID);
                      if(peerStore.inboxExpanded()!==next)peerStore.setInboxExpanded(next);
                    }}>
                    <AccordionItem value={INBOX_ACCORDION_ID}>
                      <AccordionHeader>
                        <AccordionTrigger accessibilityLabel={inboxTitle}
                          class={'w-full flex-row items-center justify-between gap-2 py-1 rounded-md '+focusRingClass}>
                          <View class="flex-row items-center gap-2">
                            <StatusDot tone={inboxTone()}/>
                            <Text class={`${typeClass.caption} font-semibold text-foreground`}>{inboxTitle}</Text>
                          </View>
                          <View class="shrink-0 flex-row items-center gap-2">
                            <View class="px-2 rounded-full bg-muted/85">
                              <Text class={`${typeClass.micro} font-semibold text-foreground`}>{String(crossPcInbox().length)}</Text>
                            </View>
                            <View style={chevronStyle(peerStore.inboxExpanded())}>
                              <Glyph name="chevronRight" size={12} tone="muted"/>
                            </View>
                          </View>
                        </AccordionTrigger>
                      </AccordionHeader>
                      <AccordionPanel reveal={revealAccordion()} revealSpring={spring.fluid} accessibilityLabel={inboxTitle}>
                        <View class="pt-2 gap-1">
                          <Each of={crossPcInbox()} key={item=>item.key}>
                            {item=>{
                              const location=()=>item().pcName+' / '+item().repoName;
                              const a11yLabel=()=>{
                                const cur=item();
                                const base=`${cur.title} - ${location()} - ${cur.badge}`;
                                return cur.detail?`${base} - ${cur.detail}`:base;
                              };
                              return <Button testID={'inbox-item-'+item().pcId+'-'+item().requirementId}
                                accessibilityLabel={a11yLabel()}
                                onPress={()=>{
                                  const cur=item();
                                  hapticSelection();
                                  p.onCloseDrawer();
                                  void peerStore.selectMachineRequirement(cur.pcId,cur.root,cur.requirementId);
                                }}
                                class={'w-full flex-row items-center px-2 py-1 rounded-lg bg-transparent hover:bg-muted/65 active:bg-accent '+focusRingClass}
                                activeStyle={pressScale()}
                                style={{minWidth:0,...pressTransition()}}>
                                <View class="flex-1 gap-1" style={{minWidth:0}}>
                                  <View class="flex-row items-center gap-2" style={{minWidth:0}}>
                                    <View class="shrink-0"><StatusDot tone={item().tone}/></View>
                                    <View class="flex-1" style={{minWidth:0}}>
                                      <Text class={`${typeClass.caption} font-medium text-foreground`} style={{minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
                                        {item().title}
                                      </Text>
                                      <Text class={`${typeClass.micro} text-muted-foreground`} style={{minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
                                        {location()}
                                      </Text>
                                    </View>
                                    <View class="shrink-0 px-2 rounded bg-muted/80">
                                      <Text class={`${typeClass.micro} font-medium text-muted-foreground`}>{item().badge}</Text>
                                    </View>
                                  </View>
                                  <If when={item().detail}>
                                    {detail=><Text
                                      class={`pl-4 ${typeClass.micro} ${item().tone==='danger'?'text-destructive':'text-muted-foreground'}`}
                                      style={{minWidth:0,numberOfLines:2,textOverflow:'ellipsis'}}>
                                      {detail()}
                                    </Text>}
                                  </If>
                                </View>
                              </Button>;
                            }}
                          </Each>
                        </View>
                      </AccordionPanel>
                    </AccordionItem>
                  </Accordion>
                </View>;
              }}
            </If>
            <If when={federated() ? ps : undefined}>
              {psAcc=>{
                const peerStore=psAcc();
                const renderedMachines=computed(()=>{
                  if(query())return machineEntries();
                  const cur=activeMachine();
                  return cur?[cur]:[];
                });
                const renderMachineRepos=(machine:()=>MachineEntry)=>{
                  const machineId=machine().id;
                  const isActiveMachine=()=>peerStore.selectedMachine()===machineId;
                  const targets=computed(()=>peerStore.handoffTargetsFor(machineId));
                  const machineHits=()=>query()?searchHitsByMachine().get(machineId):undefined;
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
                    <If when={!!query()}>
                      <View class="flex-row items-center justify-between gap-2 px-2 pt-1">
                        <Text class={`${typeClass.caption} font-semibold text-muted-foreground`}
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
                    <If when={machine().repos.length===0}>
                      <EmptyState
                        compact
                        align="start"
                        icon={machine().isLocal?'folderPlus':'folder'}
                        title={machine().isLocal?'暂无本地仓库':(!machine().online?'离线未缓存仓库':'暂无可访问仓库')}
                        description={machine().isLocal?'添加 Git 仓库后可开始会话。':(!machine().online?'恢复连接后会自动同步仓库列表。':'请先在目标 PC 添加本地仓库。')}
                        actionLabel={machine().isLocal?'添加本地仓库':undefined}
                        actionVariant="secondary"
                        onAction={machine().isLocal?()=>{p.onCloseDrawer();peerStore.localRepo.openAddRepoDialog();}:undefined}/>
                    </If>
                    <If when={machine().repos.length>0}>
                      <Accordion multiple value={openMachineRepoRoots()} class="gap-1"
                        onChange={e=>handleMachineRepoAccordionChange(e.value)}>
                        <Each of={machine().repos} key={entry=>entry.root}>
                          {repoEntry=>{
                            const store=()=>machine().store;
                            const root=repoEntry().root;
                            const repoOpen=()=>!!query() || !!store().expandedRepos()[root];
                            const branch=()=>repoEntry().branch;
                            const isCurRepo=()=>isActiveMachine() && store().activeRepo()===root;
                            const canCreate=()=>machine().online;
                            const repoAttention=computed(()=>summarizeRepoAttention(root,repoEntry().reqs,attentionByMachine().get(machineId)));
                            const showCollapsedAttention=()=>!repoOpen() && !query() && !!repoAttention();
                            const repoA11yLabel=()=>{
                              const att=showCollapsedAttention()?repoAttention():undefined;
                              return att?`${repoEntry().displayName}，${att.count} 项待办`:repoEntry().displayName;
                            };
                            const repoLabelContent=()=><>
                              <View class="shrink-0"><Glyph name="folder" size={14} tone={isCurRepo()?'default':'muted'}/></View>
                              <Text class="flex-1 text-foreground"
                                style={{...typeScale.label,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis',fontWeight:isCurRepo()?600:500}}>
                                {repoEntry().displayName}
                              </Text>
                              <If when={!!branch() && !showCollapsedAttention()}>
                                <Text class={`shrink-0 ${typeClass.micro} text-muted-foreground`} style={{maxWidth:84,numberOfLines:1,textOverflow:'ellipsis'}}>
                                  {branch()}
                                </Text>
                              </If>
                              <If when={showCollapsedAttention()?repoAttention():undefined}>
                                {att=><CollapsedRepoAttentionBadge root={root} summary={att()}/>}
                              </If>
                            </>;
                            const repoMenuContent=()=><>
                              <If when={canCreate()}>
                                <AppMenuItem size="sm" icon="plus" label="新建会话"
                                  onSelect={()=>{p.onCloseDrawer();void peerStore.startMachineNewRequirement(machineId,root);}}/>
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
                            </>;
                            return <If when={repoEntry().reqs.length>0} else={
                              <AppContextMenu minWidth={176} trigger={
                                <View class="flex-row items-center gap-1">
                                  <Button accessibilityLabel={repoEntry().displayName}
                                    selected={isCurRepo() && !store().requirement()}
                                    onPress={()=>{if(canCreate()){p.onCloseDrawer();void peerStore.startMachineNewRequirement(machineId,root);}}}
                                    class={'flex-1 flex-row items-center gap-2 px-2 py-1 rounded-lg hover:bg-muted/80 active:bg-accent selected:bg-accent '+focusRingClass}
                                    activeStyle={pressScale()}
                                    style={{minWidth:0,minHeight:32,...pressTransition()}}>
                                    {repoLabelContent()}
                                  </Button>
                                  <If when={canCreate()}>
                                    <IconButton size="sm" icon="plus"
                                      label={'在 '+repoEntry().displayName+' 新建会话'}
                                      onPress={()=>{p.onCloseDrawer();void peerStore.startMachineNewRequirement(machineId,root);}}/>
                                  </If>
                                </View>
                              }>
                                {repoMenuContent()}
                              </AppContextMenu>
                            }>
                              <AccordionItem value={root}>
                                <AppContextMenu minWidth={176} trigger={
                                  <AccordionHeader class="flex-row items-center gap-1">
                                    <AccordionTrigger accessibilityLabel={repoA11yLabel()}
                                      class={'flex-1 flex-row items-center gap-2 px-2 py-1 rounded-lg hover:bg-muted/80 active:bg-accent '+focusRingClass}
                                      classList={{'bg-accent':isCurRepo() && !store().requirement()}}
                                      style={{minWidth:0,minHeight:32,...pressTransition()}}>
                                      <View style={chevronStyle(repoOpen())}><Glyph name="chevronRight" size={12} tone="muted"/></View>
                                      {repoLabelContent()}
                                    </AccordionTrigger>
                                    <If when={canCreate()}>
                                      <IconButton size="sm" icon="plus"
                                        label={'在 '+repoEntry().displayName+' 新建会话'}
                                        onPress={()=>{p.onCloseDrawer();void peerStore.startMachineNewRequirement(machineId,root);}}/>
                                    </If>
                                  </AccordionHeader>
                                }>
                                  {repoMenuContent()}
                                </AppContextMenu>
                                <AccordionPanel reveal={revealAccordion()} revealSpring={spring.fluid} accessibilityLabel={repoEntry().displayName}>
                                  {renderRepoSessionItems(()=>repoEntry().reqs,'pl-3 pt-1',()=>sessionEstimatedHeight('federated'),item=>{
                                    const rid=()=>item().id;
                                    const title=()=>item().goal?.trim()||'未命名会话';
                                    const rowKey=()=>root+'\0'+rid();
                                    const attention=()=>attentionByMachine().get(machineId)?.get(rowKey());
                                    const dotTone=()=>attention()?.tone??reqStatusTone(item().state);
                                    const dotActivity=()=>desktopSessionDotActivity(item(),attention());
                                    const selected=()=>isActiveMachine() && store().activeRepo()===root && store().requirement()===rid();
                                    const inline=()=>requirementInlineStatus(item());
                                    const handedOff=()=>isRequirementHandedOff(item());
                                    const canPatch=()=>!!item().candidate || readPatchableReqs(store(),root).has(rid());
                                    const hit=()=>machineHits()?.get(rowKey());
                                    const pillClearance=()=>{
                                      const att=attention();
                                      return att?estimateAttentionPillClearance(att.badge):0;
                                    };
                                    const a11yLabel=()=>{
                                      const att=attention();
                                      return att?`${title()} · ${attentionTooltipText(att)}`:title();
                                    };
                                    const openFedReq=()=>{
                                      const cur=item();
                                      hapticSelection();
                                      p.onCloseDrawer();
                                      const terms=platform.desktop && searchTokens().length?searchTokens():undefined;
                                      void peerStore.selectMachineRequirement(machineId,root,cur.id,terms);
                                    };
                                    const row=()=><View class="relative" style={{minWidth:0}}>
                                      <Button testID={'fed-req-'+machineId+'-'+rid()}
                                        accessibilityLabel={a11yLabel()}
                                        selected={selected()}
                                        onPress={openFedReq}
                                        class={'w-full flex-row items-center gap-2 px-2 py-1 rounded-lg hover:bg-muted/80 active:bg-accent selected:bg-accent '+focusRingClass}
                                        activeStyle={pressScale()}
                                        style={{minWidth:0,minHeight:34,...pressTransition()}}>
                                        <View class="flex-1 gap-1" style={{minWidth:0}}>
                                          <View class="flex-row items-center gap-2" style={{minWidth:0,paddingRight:pillClearance()}}>
                                            <View testID={'sidebar-req-dot-'+rid()+'-'+dotTone()} class="shrink-0">
                                              <StatusDot tone={dotTone()} activity={dotActivity()}/>
                                            </View>
                                            <Text class="flex-1 text-foreground"
                                              style={{...typeScale.label,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis',fontWeight:selected()?600:500}}>
                                              {title()}
                                            </Text>
                                            <If when={!attention() && inline()}>
                                              {st=><Text class="shrink-0 text-muted-foreground" style={{...chatType.meta,numberOfLines:1}}>{st()}</Text>}
                                            </If>
                                          </View>
                                          <If when={hit()}>
                                            {h=><SidebarSearchSnippet hit={h()} tokens={searchTokens()} indent/>}
                                          </If>
                                        </View>
                                      </Button>
                                      <If when={attention()}>
                                        {att=><DesktopSessionAttentionPill
                                          rid={rid()}
                                          item={att()}
                                          rowHeight={34}
                                          hasSnippet={!!hit()}
                                          onPress={openFedReq}/>}
                                      </If>
                                    </View>;
                                    return <AppContextMenu minWidth={196} trigger={row()}>
                                      <AppMenuItem size="sm" icon="chat" label="打开会话"
                                        onSelect={()=>{const cur=item();p.onCloseDrawer();void peerStore.selectMachineRequirement(machineId,root,cur.id);}}/>
                                      <If when={machine().online && targets().length>0 && !handedOff()}>
                                        <>
                                          <AppMenuSeparator/>
                                          <AppMenuItem size="sm" icon="remote" label="迁移会话"
                                            onSelect={()=>{
                                              const cur=item();
                                              peerStore.openHandoffDialog({mode:'transfer',sourcePcId:machineId,root,requirement:cur.id,candidate:cur.candidate});
                                            }}/>
                                          <AppMenuItem size="sm" icon="branch" disabled={!canPatch()} label="投递补丁"
                                            onSelect={()=>{
                                              const cur=item();
                                              peerStore.openHandoffDialog({mode:'patch',sourcePcId:machineId,root,requirement:cur.id,candidate:cur.candidate});
                                            }}/>
                                        </>
                                      </If>
                                      <If when={handedOff() && machine().online}>
                                        <>
                                          <AppMenuSeparator/>
                                          <AppMenuItem size="sm" icon="reuse" label={machine().isLocal?'迁回本机':'迁回当前 PC'}
                                            onSelect={()=>void store().reclaimSession(root,rid())}/>
                                        </>
                                      </If>
                                      <If when={!store().readOnly() && !handedOff()}>
                                        <>
                                          <AppMenuSeparator/>
                                          <AppMenuItem disabled={store().busy(root,rid())} size="sm" icon="edit" label="重命名会话"
                                            onSelect={()=>void store().manage(root,rid(),'rename')}/>
                                          <AppMenuSeparator/>
                                          <AppMenuItem disabled={store().busy(root,rid())} size="sm" icon="trash" label="删除会话" danger
                                            onSelect={()=>void store().manage(root,rid(),'delete')}/>
                                        </>
                                      </If>
                                    </AppContextMenu>;
                                  })}
                                </AccordionPanel>
                              </AccordionItem>
                            </If>;
                          }}
                        </Each>
                      </Accordion>
                    </If>
                  </View>;
                };
                return <View class="gap-2 pb-1">
                  <If when={!query()}>
                    <View testID="federated-machine-switcher" class="flex-row flex-wrap items-center gap-1">
                      <Each of={machineEntries()} key={m=>m.id}>
                        {machine=>{
                          const machineId=machine().id;
                          const selected=()=>activeMachine()?.id===machineId;
                          const linkBadge=()=>peerLinkBadgeMeta(machine().linkMode,machine().online);
                          return <Button testID={'machine-tab-'+machineId}
                            accessibilityLabel={'切换至 '+machine().name+(machine().isLocal?'':' - '+linkBadge().label)}
                            selected={selected()}
                            onPress={()=>{hapticSelection();peerStore.setSelectedMachine(machineId);}}
                            class={'flex-row items-center gap-1 px-2 py-1 rounded-lg border '+focusRingClass}
                            classList={{
                              'bg-accent border-border/80':selected(),
                              'bg-card/70 border-border/60 hover:bg-muted/80 active:bg-accent':!selected()
                            }}
                            activeStyle={pressScale()}
                            style={{maxWidth:'100%',minWidth:0,minHeight:28,...pressTransition()}}>
                            <Text class="text-foreground"
                              style={{...typeScale.caption,fontWeight:selected()?600:500,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
                              {machine().name}
                            </Text>
                            <If when={!machine().isLocal}>
                              <View testID={'peer-link-badge-'+machineId} class={'shrink-0 px-2 rounded '+linkBadge().bg}>
                                <Text class={`${typeClass.micro} font-medium ${linkBadge().text}`}>{linkBadge().label}</Text>
                              </View>
                            </If>
                            <If when={machine().running>0}>
                              <Text class={`shrink-0 ${typeClass.micro} font-semibold text-primary`} style={tabular}>
                                {String(machine().running)}
                              </Text>
                            </If>
                          </Button>;
                        }}
                      </Each>
                    </View>
                  </If>

                  <View testID="federated-machine-groups" class="gap-2">
                    <Each of={renderedMachines()} key={m=>m.id}>
                      {machine=>renderMachineRepos(machine)}
                    </Each>
                  </View>
                  <If when={!!query() && machineEntries().length===0}>
                    {renderEmptySearch()}
                  </If>
                </View>;
              }}
            </If>

            <If when={phone() && !query() && mobileView()==='active'}>
              <View testID="sidebar-mobile-active-view" class={layoutSpace.sectionGapMobile}
                style={reduceMotion()?undefined:{opacity:mobileViewOpacity,transform:[{translateX:mobileViewShift}]}}>
                <If when={mobileActiveGroups().total>0} else={
                  <View testID="sidebar-mobile-active-empty"
                    style={mobileMinimalCardSurface({radius:20,shadow:false})}>
                    <EmptyState
                      icon="resolveCheck"
                      title="暂无活跃会话"
                      description="运行中或待你决定的会话将汇总在这里。"
                      actionLabel="查看全部仓库"
                      actionVariant="tonal"
                      onAction={()=>{hapticSelection();setMobileView('repos');}}/>
                  </View>
                }>
                  <>
                    {renderMobileActiveSection({
                      testID:'sidebar-mobile-active-running',
                      title:'正在执行',
                      items:()=>mobileActiveGroups().running,
                      dotTone:()=>'primary',
                      dotActivity:()=>mobileActiveGroups().running.some(item=>item.activity==='running')?'running':'static',
                      countClass:'text-primary'
                    })}
                    {renderMobileActiveSection({
                      testID:'sidebar-mobile-active-attention',
                      title:'待你决定',
                      items:()=>mobileActiveGroups().attention,
                      dotTone:()=>mobileActiveGroups().attentionTone,
                      dotActivity:()=>mobileActiveGroups().attentionActivity,
                      countClass:'text-muted-foreground'
                    })}
                  </>
                </If>
              </View>
            </If>

            <If when={phone() && !query() && mobileView()==='repos' && visibleRepos().length===0}>
              <View testID="sidebar-mobile-repos-empty"
                style={mobileMinimalCardSurface({radius:20,shadow:false})}>
                <EmptyState
                  icon="folder"
                  title="尚未添加仓库"
                  description="在 PC 侧栏添加本地 Git 仓库后将同步到这里。"
                  actionLabel={p.onRemoteSettings?'切换 PC':undefined}
                  actionVariant="tonal"
                  onAction={p.onRemoteSettings}/>
              </View>
            </If>

            <If when={phone() && (!!query() || mobileView()==='repos') && visibleRepos().length>0}>
              <View style={reduceMotion() || !!query()?undefined:{opacity:mobileViewOpacity,transform:[{translateX:mobileViewShift}]}}>
                <Accordion multiple value={openRepoRoots()} class={layoutSpace.cardGap}
                  onChange={e=>handleRepoAccordionChange(e.value)}>
                  <Each of={visibleRepos()} key={repo=>repo.root}>
                    {repo=>{
                      const root=repo().root;
                      const name=()=>visibleRepoNames()?.get(root)??repo().displayName;
                      const expanded=()=>!!query() || !!r().expandedRepos()[root];
                      const repoMeta=()=><>
                        <Text class="flex-1 text-foreground" style={{...chatType.role,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>{name()}</Text>
                        <If when={repoTransientStatus(root)}>
                          {status=><Text class={`shrink-0 ${captionClass}`} style={{numberOfLines:1}}>{status()}</Text>}
                        </If>
                      </>;
                      return <If when={repo().reqs.length>0} else={
                        <View class="flex-row items-center gap-1 px-2 py-1" style={mobileMinimalCardSurface({radius:20,shadow:false})}>
                          <Button accessibilityLabel={name()} accessibilityHint={repo().branch || undefined}
                            onPress={()=>openNewReq(root)}
                            class={sidebarListRowClass('empty-repo',{mobile:isMobile,compact:true})}
                            activeStyle={pressScale()}
                            style={{minWidth:0,minHeight:44,...pressTransition()}}>
                            <View accessible={false} class="shrink-0 w-4 items-center justify-center">
                              <Glyph name="folder" size={14} tone="muted"/>
                            </View>
                            {repoMeta()}
                          </Button>
                          <IconButton size="sm" touch icon="plus" label={'在 '+name()+' 新建会话'} onPress={()=>openNewReq(root)}/>
                        </View>
                      }>
                        <AccordionItem value={root}>
                          <View class="px-2 py-1" style={mobileMinimalCardSurface({radius:20,shadow:false})}>
                            <AccordionHeader class="flex-row items-center gap-1">
                              <AccordionTrigger accessibilityLabel={name()}
                                class={sidebarListRowClass('repo-trigger',{mobile:isMobile,compact:true})}
                                style={{minWidth:0,minHeight:44,...pressTransition()}}>
                                <View accessible={false} class="shrink-0 w-4 items-center justify-center" style={chevronStyle(expanded())}>
                                  <Glyph name="chevronRight" size={12} tone="muted"/>
                                </View>
                                {repoMeta()}
                              </AccordionTrigger>
                              <IconButton size="sm" touch icon="plus" label={'在 '+name()+' 新建会话'} onPress={()=>openNewReq(root)}/>
                            </AccordionHeader>
                            <AccordionPanel reveal={revealAccordion()} revealSpring={spring.fluid} accessibilityLabel={name()}>
                              {renderRepoSessionItems(()=>repo().reqs,'ml-4 pl-2 py-1',()=>sessionEstimatedHeight('phone'),item=>{
                                const rid=()=>item().id;
                                const hit=()=>localSearchHits()?.get(root+'\0'+rid());
                                const row=mobileSessionRow(()=>root,item,()=>requirementBusyStatus(root,item()) || requirementInlineStatus(item()),hit);
                                return renderPhoneSessionMenu(()=>root,item,row);
                              })}
                            </AccordionPanel>
                          </View>
                        </AccordionItem>
                      </If>;
                    }}
                  </Each>
                </Accordion>
              </View>
            </If>

            <If when={!federated() && !phone() && visibleRepos().length>0}>
              <Accordion multiple value={openRepoRoots()} class="gap-1"
                onChange={e=>handleRepoAccordionChange(e.value)}>
                <Each of={visibleRepos()} key={repo=>repo.root}>
                  {repo=>{
                    const root=repo().root;
                    const name=()=>visibleRepoNames()?.get(root)??repo().displayName;
                    const isCurrent=()=>r().activeRepo()===root;
                    const expanded=()=>!!query() || !!r().expandedRepos()[root];
                    const rowHeight=isMobile?44:36;
                    const repoAttention=computed(()=>isMobile?undefined:summarizeRepoAttention(root,repo().reqs,attentionByMachine().get('local')));
                    const showCollapsedAttention=()=>!isMobile && !expanded() && !query() && !!repoAttention();
                    const repoA11yLabel=()=>{
                      const att=showCollapsedAttention()?repoAttention():undefined;
                      return att?`${name()}，${att.count} 项待办`:name();
                    };
                    const repoMenuContent=()=><>
                      <AppMenuItem size="sm" icon="plus" label="新建会话" onSelect={()=>openNewReq(root)}/>
                      <If when={!isMobile}>
                        <>
                          <AppMenuItem size="sm" icon="system" label="工作区管理" onSelect={()=>{p.onCloseDrawer();r().openWorkspaces(root);}}/>
                          <AppMenuSeparator/>
                          <AppMenuItem size="sm" icon="minus" disabled={r().busy(root,'')} label="从列表移除" danger onSelect={()=>r().removeRepo(root)}/>
                        </>
                      </If>
                    </>;
                    const repoLabelContent=()=><>
                      <View class="shrink-0"><Glyph name="folder" size={15} tone={isCurrent()?'default':'muted'}/></View>
                      <Text class="flex-1 text-foreground"
                        style={{...typeScale.label,flexShrink:1,minWidth:0,numberOfLines:1,textOverflow:'ellipsis',fontWeight:isCurrent()?600:500}}>
                        {name()}
                      </Text>
                      <If when={repoTransientStatus(root)}>
                        {status=><Text class={`shrink-0 ${captionClass}`} style={{numberOfLines:1}}>{status()}</Text>}
                      </If>
                      <If when={showCollapsedAttention()?repoAttention():undefined}>
                        {att=><CollapsedRepoAttentionBadge root={root} summary={att()}/>}
                      </If>
                    </>;
                    return <If when={repo().reqs.length>0} else={
                      <AppContextMenu minWidth={172} trigger={
                        <View class="flex-row items-center gap-1">
                          <Button accessibilityLabel={name()} selected={isCurrent() && !r().requirement()}
                            onPress={()=>openNewReq(root)}
                            class={sidebarListRowClass('empty-repo',{mobile:isMobile,compact:false})}
                            activeStyle={pressScale()}
                            style={{minWidth:0,minHeight:rowHeight,...pressTransition()}}>
                            {repoLabelContent()}
                          </Button>
                          <IconButton size="sm" icon="plus" label={'在 '+name()+' 新建会话'} hint="新建会话"
                            onPress={()=>openNewReq(root)}/>
                        </View>
                      }>
                        {repoMenuContent()}
                      </AppContextMenu>
                    }>
                      <AccordionItem value={root}>
                        <AppContextMenu minWidth={172} trigger={
                          <AccordionHeader class="flex-row items-center gap-1">
                            <AccordionTrigger accessibilityLabel={repoA11yLabel()}
                              class={sidebarListRowClass('repo-trigger',{mobile:isMobile,compact:false})}
                              classList={{'bg-accent':sidebarRepoTriggerSelectedBg(isMobile,isCurrent(),r().requirement())}}
                              style={{minWidth:0,minHeight:rowHeight,...pressTransition()}}>
                              <View style={chevronStyle(expanded())}><Glyph name="chevronRight" size={14} tone="muted"/></View>
                              {repoLabelContent()}
                            </AccordionTrigger>
                            <IconButton size="sm" icon="plus" label={'在 '+name()+' 新建会话'} hint="新建会话"
                              onPress={()=>openNewReq(root)}/>
                          </AccordionHeader>
                        }>
                          {repoMenuContent()}
                        </AppContextMenu>
                        <AccordionPanel reveal={revealAccordion()} revealSpring={spring.fluid} accessibilityLabel={name()}>
                          {renderRepoSessionItems(()=>repo().reqs,'py-1',()=>sessionEstimatedHeight('single'),item=>{
                            const rid=()=>item().id;
                            const reqTitle=()=>item().goal?.trim()||'未命名会话';
                            const fullStatus=()=>requirementStatus(root,item());
                            const rowKey=()=>root+'\0'+rid();
                            const attention=()=>isMobile?undefined:attentionByMachine().get('local')?.get(rowKey());
                            const a11yLabel=()=>{
                              const att=attention();
                              if(att)return reqTitle()+' · '+attentionTooltipText(att);
                              return fullStatus()?reqTitle()+' · '+fullStatus():reqTitle();
                            };
                            const reqFocused=()=>focusedReqId()===rowKey();
                            const reqTrailingStatus=()=>requirementBusyStatus(root,item()) || (reqFocused()?fullStatus():requirementInlineStatus(item()));
                            const isSel=()=>r().activeRepo()===root && r().requirement()===rid();
                            const dotTone=()=>attention()?.tone??reqStatusTone(item().state);
                            const dotActivity=()=>desktopSessionDotActivity(item(),attention());
                            const pillClearance=()=>{
                              const att=attention();
                              return att?estimateAttentionPillClearance(att.badge):0;
                            };
                            const hit=()=>localSearchHits()?.get(rowKey());
                            const openLocalReq=()=>openRepoReq(root,rid());
                            const row=()=><View class={isMobile?undefined:'relative'} style={isMobile?undefined:{minWidth:0}}
                              onFocusIn={()=>focusedReqId.set(rowKey())}
                              onFocusOut={()=>{const k=rowKey();if(focusedReqId()===k)focusedReqId.set(null);}}>
                              {isMobile?mobileSessionRow(()=>root,item,reqTrailingStatus,hit):<>
                                <Button accessibilityLabel={a11yLabel()} selected={isSel()}
                                  onPress={openLocalReq}
                                  class={sidebarListRowClass('session',{mobile:false,compact:false})}
                                  activeStyle={pressScale()}
                                  style={{minWidth:0,minHeight:rowHeight,...pressTransition()}}>
                                  <View class="flex-1 gap-1" style={{minWidth:0}}>
                                    <View class={`flex-row items-center ${layoutSpace.inlineGap}`} style={{minWidth:0,paddingRight:pillClearance()}}>
                                      <View testID={'sidebar-req-dot-'+rid()+'-'+dotTone()} class="shrink-0">
                                        <StatusDot tone={dotTone()} activity={dotActivity()}/>
                                      </View>
                                      <Text class="flex-1 text-foreground"
                                        style={{...typeScale.label,flexShrink:1,minWidth:0,numberOfLines:1,textOverflow:'ellipsis',fontWeight:isSel()?600:500}}>
                                        {reqTitle()}
                                      </Text>
                                      <If when={!attention() && reqTrailingStatus()}>
                                        {status=><Text class="shrink-0 text-muted-foreground" style={{...chatType.meta,numberOfLines:1}}>{status()}</Text>}
                                      </If>
                                    </View>
                                    <If when={hit()}>
                                      {h=><SidebarSearchSnippet hit={h()} tokens={searchTokens()} indent/>}
                                    </If>
                                  </View>
                                </Button>
                                <If when={attention()}>
                                  {att=><DesktopSessionAttentionPill
                                    rid={rid()}
                                    item={att()}
                                    rowHeight={rowHeight}
                                    hasSnippet={!!hit()}
                                    onPress={openLocalReq}/>}
                                </If>
                              </>}
                            </View>;
                            return <If when={!r().readOnly()} else={row()}>
                              <AppContextMenu minWidth={platform.desktop?112:172} trigger={row()}>
                                <AppMenuItem disabled={r().busy(root,rid())} size="sm" icon="edit" label={platform.desktop?'重命名':'重命名会话'}
                                  accessibilityLabel="重命名会话" onSelect={()=>void r().manage(root,rid(),'rename')}/>
                                <If when={!platform.desktop}><AppMenuSeparator/></If>
                                <AppMenuItem disabled={r().busy(root,rid())} size="sm" icon="trash" label={platform.desktop?'删除':'删除会话'} danger
                                  accessibilityLabel="删除会话" onSelect={()=>void r().manage(root,rid(),'delete')}/>
                              </AppContextMenu>
                            </If>;
                          })}
                        </AccordionPanel>
                      </AccordionItem>
                    </If>;
                  }}
                </Each>
              </Accordion>
            </If>

            <If when={!federated() && !!query() && visibleRepos().length===0}>
              {renderEmptySearch()}
            </If>
          </View>
        </AppScroll>
        <If when={phone()} else={
          <>
            <View class="p-2 pt-3 gap-1">
              <If when={!isMobile}>
                <SidebarQuotaSection quota={p.quota} collapsed={false} compact={p.compact()} mobile={isMobile} visible={()=>!p.railCollapsed()}
                  canLogin={p.quotaCanLogin?.()} onLogin={p.onQuotaLogin} onRemoteSettings={p.onRemoteSettings}/>
              </If>
              <SettingsButton/>
            </View>
            <If when={p.compact() && searchOpen()}>
              <View class="flex-row items-center gap-2 p-2">
                <SearchField/>
                <IconButton touch icon="close" label="关闭搜索" onPress={()=>{batch(()=>{filter.set('');searchOpen.set(false);});}}/>
              </View>
            </If>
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
              <View class="flex-row items-center justify-between gap-2"
                style={{
                  paddingTop:safeArea().top+mobileFloatingHeaderPadTop,
                  paddingBottom:mobileFloatingHeaderPadBottom,
                  paddingLeft:space.md,
                  paddingRight:space.md,
                  pointerEvents:'box-none',
                  ...(reduceMotion() || !phoneHeaderMotion?{}:{opacity:phoneHeaderMotion.opacity,transform:[{translateY:phoneHeaderMotion.translateY},{scale:phoneHeaderMotion.scale}]})
                }}>
                <View class="flex-row items-center rounded-full overflow-hidden px-4"
                  style={{minHeight:mobileIslandSize(),flexShrink:1,minWidth:0,...mobileGlassIslandSurface()}}>
                  <Text class={`${typeClass.title} text-foreground`} style={{minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>Avaloon</Text>
                </View>
                <View class="shrink-0 flex-row items-center rounded-full overflow-hidden"
                  style={{minHeight:mobileIslandSize(),...mobileGlassIslandSurface()}}>
                  <IconButton touch round icon="search" label="搜索仓库或会话" selected={searchOpen()} onPress={()=>searchOpen.set(true)}/>
                  <IconButton touch round icon="close" label="关闭导航" onPress={p.onCloseDrawer}/>
                </View>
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
                  bottom:bottomKeyboardOffset(),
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
                    paddingBottom:(keyboardOpen()?0:safeArea().bottom)+mobileGlassBottomPadBottom,
                    paddingLeft:space.md,
                    paddingRight:space.md,
                    pointerEvents:'box-none'
                  }}>
                  <If when={showPhoneControls()}>
                    <View class="gap-2" style={{pointerEvents:'box-none'}}>
                      <View testID="sidebar-mobile-view-switcher" style={{pointerEvents:'auto'}}>
                        <AppTabs variant="segmented" glass equal align="stretch" orientation="horizontal" accessibilityLabel="侧栏视图切换">
                          <Tab testID="sidebar-mobile-tab-repos"
                            selected={mobileView()==='repos'}
                            accessibilityLabel="仓库"
                            hitSlop={phoneTabHitSlop()}
                            activeStyle={pressScale()}
                            class={`group flex-1 flex-row items-center justify-center ${layoutSpace.tightGap} px-3 rounded-full bg-transparent ${focusRingClass}`}
                            style={{minHeight:phoneTabHeight(),minWidth:0,flexShrink:1,...pressTransition()}}
                            onPress={()=>{
                              if(mobileView()==='repos')return;
                              hapticSelection();
                              setMobileView('repos');
                            }}>
                            <Text
                              style={{...typeScale.label,fontWeight:mobileView()==='repos'?600:500,numberOfLines:1}}
                              classList={{
                                'text-foreground':mobileView()==='repos',
                                'text-muted-foreground group-hover:text-foreground':mobileView()!=='repos'
                              }}>
                              仓库
                            </Text>
                          </Tab>
                          <Tab testID="sidebar-mobile-tab-active"
                            selected={mobileView()==='active'}
                            accessibilityLabel={activeTabA11yLabel()}
                            hitSlop={phoneTabHitSlop()}
                            activeStyle={pressScale()}
                            class={`group flex-1 flex-row items-center justify-center ${layoutSpace.tightGap} px-3 rounded-full bg-transparent ${focusRingClass}`}
                            style={{minHeight:phoneTabHeight(),minWidth:0,flexShrink:1,...pressTransition()}}
                            onPress={()=>{
                              if(mobileView()==='active')return;
                              hapticSelection();
                              setMobileView('active');
                            }}>
                            <If when={mobileActiveGroups().dotTone}>
                              {tone=><View testID="sidebar-mobile-tab-active-dot" class="shrink-0">
                                <StatusDot tone={tone()} activity={mobileActiveGroups().dotActivity}/>
                              </View>}
                            </If>
                            <Text
                              style={{...typeScale.label,fontWeight:mobileView()==='active'?600:500,numberOfLines:1}}
                              classList={{
                                'text-foreground':mobileView()==='active',
                                'text-muted-foreground group-hover:text-foreground':mobileView()!=='active'
                              }}>
                              活跃
                            </Text>
                            <If when={mobileActiveGroups().total>0}>
                              <View testID="sidebar-mobile-tab-active-count"
                                class="shrink-0 rounded-full items-center justify-center"
                                classList={{
                                  'bg-action-soft':mobileActiveGroups().running.length>0,
                                  'bg-destructive/12':mobileActiveGroups().running.length===0 && mobileActiveGroups().dotTone==='danger',
                                  'bg-warning/15':mobileActiveGroups().running.length===0 && mobileActiveGroups().dotTone==='warning',
                                  'bg-success/12':mobileActiveGroups().running.length===0 && mobileActiveGroups().dotTone==='success'
                                }}
                                style={{minWidth:20,paddingHorizontal:space.xs}}>
                                <Text class={`${typeClass.micro} font-semibold`}
                                  classList={{
                                    'text-action-soft-foreground':mobileActiveGroups().running.length>0,
                                    'text-destructive':mobileActiveGroups().running.length===0 && mobileActiveGroups().dotTone==='danger',
                                    'text-warning':mobileActiveGroups().running.length===0 && mobileActiveGroups().dotTone==='warning',
                                    'text-success':mobileActiveGroups().running.length===0 && mobileActiveGroups().dotTone==='success'
                                  }}
                                  style={tabular}>
                                  {String(mobileActiveGroups().total)}
                                </Text>
                              </View>
                            </If>
                          </Tab>
                        </AppTabs>
                      </View>
                      <If when={p.onRemoteSettings ? p.remoteStatus?.() : undefined} else={<SettingsButton/>}>
                        {remote=><View class="flex-row items-center gap-2" style={{pointerEvents:'box-none'}}>
                          <Button accessibilityLabel={'切换 PC · '+remote().name} onPress={p.onRemoteSettings}
                            class={`flex-1 flex-row items-center justify-between ${layoutSpace.inlineGap} px-4 py-2 rounded-[20px] overflow-hidden ${focusRingClass}`}
                            activeStyle={pressScale()}
                            style={{minWidth:0,minHeight:mobileIslandSize(),borderRadius:20,...mobileGlassIslandSurface(),...pressTransition()}}>
                            <View class="flex-1" style={{minWidth:0}}>
                              <View class="flex-row items-center gap-2" style={{minWidth:0}}>
                                <View class="shrink-0"><StatusDot tone={remote().tone} pulse={remote().tone==='warning'}/></View>
                                <Text class="flex-1 text-foreground" style={{...chatType.role,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
                                  {remote().name}
                                </Text>
                              </View>
                              <Text class={`${typeClass.micro} pl-4 ${remote().tone==='danger'?'text-destructive':remote().tone==='warning'?'text-warning':'text-muted-foreground'}`}
                                style={{numberOfLines:1,textOverflow:'ellipsis'}}>
                                {remote().status}
                              </Text>
                            </View>
                            <View class="shrink-0"><Glyph name="chevronRight" size={12} tone="muted"/></View>
                          </Button>
                          <SettingsButton/>
                        </View>}
                      </If>
                    </View>
                  </If>
                  <If when={searchOpen()}>
                    <View class="flex-row items-center gap-2" style={{pointerEvents:'box-none'}}>
                      <SearchField/>
                      <View class="shrink-0 items-center justify-center rounded-full overflow-hidden"
                        style={{minWidth:mobileIslandSize(),minHeight:mobileIslandSize(),...mobileGlassIslandSurface()}}>
                        <IconButton touch round icon="close" label="关闭搜索" onPress={()=>{batch(()=>{filter.set('');searchOpen.set(false);});}}/>
                      </View>
                    </View>
                  </If>
                </View>
              </View>
            </If>
          </>
        </If>
        </View>
      </MotionScope>
    </If>
    <If when={!phone() && collapsedMounted()}>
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
            <IconButton icon="sidebar" label="展开导航" onPress={p.onToggleRail}/>
          </View>
          <View class="flex-1 items-center gap-2 pt-1">
            <If when={!!p.onOpenSearch}>
              <IconButton icon="search" label="搜索与命令" hint={'搜索与命令 ('+keymap.label('mod+k')+')'} onPress={p.onOpenSearch}/>
            </If>
            <If when={r().repos().length>0}>
              <IconButton icon="compose" label="新建会话" selected={!!r().activeRepo() && !r().requirement()} onPress={startPrimaryNewReq}/>
            </If>
            <IconButton icon={addFirstRepo()?'folderPlus':'folder'} label={addFirstRepo()?'添加本地仓库':'仓库'}
              hint={r().repos().length?'仓库 ('+r().repos().length+')':undefined}
              selected={!!r().activeRepo() && !!r().requirement()} dot={collapsedRepoDot()}
              onPress={()=>addFirstRepo()?r().openAddRepoDialog():p.onToggleRail()}/>
          </View>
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
