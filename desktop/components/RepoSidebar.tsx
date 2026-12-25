import {Animated,batch,cleanup,computed,createAnimatedValue,effect,keyboardFrame,keymap,lifecycle,linkedSignal,List,platform,reduceMotion,safeArea,signal,Text,untracked,View,type CompositeAnimation,type GestureResponderEvent,type PressEvent,type ViewStyle} from 'nsh';
import {Button} from 'nsh/base';
import {
  AppContextMenu,AppInput,AppMenuItem,AppMenuSeparator,Glyph,IconButton,MotionScope,Spinner,StatusDot,
  captionClass,chatLayout,chatType,color,easeOutCurve,focusRingClass,fontScalePercent,hapticSelection,layoutSpace,
  mobileFloatingHeaderPadBottom,mobileFloatingHeaderPadTop,mobileGlassBottomFadeTail,mobileGlassBottomOffset,
  mobileGlassBottomPadBottom,mobileGlassBottomPadTop,mobileGlassCardSurface,mobileGlassEdgeMask,mobileGlassIslandSurface,
  mobileGlassTopFadeTail,mobileGlassTopOffset,mobileMinimalCardSurface,mobileTouchSize,motion,pressScale,pressTransition,space,spring,tabular,textScale,tooltip,typeClass,typeScale,type SemanticTone
} from '../../shared/ui';
import {matchRanges} from './matchRanges';
import {
  isRequirementActive,isRequirementHandedOff,repoBasename,requirementGroup,requirementStateLabel,
  type RepoStore,type Requirement,type SessionSearchHit,type SessionSearchMatchSource,type TaskRow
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

export function requirementInlineStatus(item:Pick<Requirement,'state'|'executionState'|'candidateReview'|'readOnly'>):string{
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

function splitSidebarHighlight(text:string,tokens:readonly string[]):Array<{text:string;hit:boolean}>{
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

function SidebarSearchSnippet(p:{hit:SessionSearchHit;tokens:readonly string[];indent?:boolean}){
  const badge=()=>searchMatchSourceMeta(p.hit.matchSource);
  const parts=()=>splitSidebarHighlight(p.hit.subtitle,p.tokens);
  return <If when={!!badge() || !!p.hit.subtitle}>
    <View class={`flex-row items-center gap-1${p.indent?' pl-4':''}`} style={{minWidth:0}}>
      <If when={badge()}>
        {src=><View testID={'sidebar-match-source-'+p.hit.id+'-'+p.hit.matchSource}
          class={`shrink-0 px-1 rounded ${src().bg}`}>
          <Text class={`${typeClass.micro} font-medium ${src().text}`}>{src().label}</Text>
        </View>}
      </If>
      <If when={!!p.hit.subtitle}>
        <Text class={`flex-1 ${captionClass}`} style={{minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
          <Each of={parts()} key="index">
            {part=><If when={part().hit} else={part().text}>
              <Text class="font-semibold text-foreground">{part().text}</Text>
            </If>}
          </Each>
        </Text>
      </If>
    </View>
  </If>;
}

function MobileSessionRow(p:{label:string;hint:string;trailingStatus?:string;tone:SemanticTone;pulse?:boolean;dotTestID?:string;current:boolean;compact:boolean;disabled:boolean;searchHit?:SessionSearchHit;searchTokens?:readonly string[];onPressDown:()=>void;onPress:(e:PressEvent)=>void}){
  const statusClass=()=>p.tone==='danger'?'text-destructive font-medium':p.tone==='warning'?'text-warning font-medium':'text-muted-foreground';
  return <View role="button" accessible focusable accessibilityLabel={sessionButtonLabel(p.label)} accessibilityHint={p.hint}
    accessibilityState={{selected:p.current}} disabled={p.disabled} onPressDown={p.onPressDown} onPress={p.onPress}
    class={sidebarListRowClass('session',{mobile:true,compact:p.compact,nested:true})}
    activeStyle={pressScale()}
    style={{
      minHeight:p.compact?(mobileTouchSize()??44):44,
      ...(p.compact && p.current?{backgroundColor:color.surfaceSubtle,borderRadius:12}:{}),
      ...pressTransition()
    }}>
    <View class="flex-1 gap-1" style={{minWidth:0}}>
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

const EMPTY_REQUIREMENTS:Requirement[]=[];
const EMPTY_STRING_SET:ReadonlySet<string>=new Set();
const EMPTY_TARGETS:readonly {pcId:string;name:string;linkMode:PeerLinkMode}[]=[];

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
    && Boolean(a.readOnly)===Boolean(b.readOnly)
    && a.handoffToPc===b.handoffToPc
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

function sameInboxItem(x:CrossPcAttentionItem,y:CrossPcAttentionItem):boolean{
  return x===y || (
    x.key===y.key && x.pcId===y.pcId && x.pcName===y.pcName && x.isLocal===y.isLocal
    && x.root===y.root && x.repoName===y.repoName && x.requirementId===y.requirementId
    && x.title===y.title && x.badge===y.badge && x.tone===y.tone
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

function sortRequirementsForSidebar(raw:readonly Requirement[]|undefined):Requirement[]{
  if(!raw?.length)return EMPTY_REQUIREMENTS;
  const order=(state:string)=>{
    const g=requirementGroup(state);
    return g==='待你决定'?0:g==='进行中'?1:g==='排队'?2:3;
  };
  return raw.slice().reverse().sort((a,b)=>order(a.state)-order(b.state));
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

function segmentedCardPartStyle(base:ViewStyle,cornerRadius:number,part:'single'|'top'|'middle'|'bottom'):ViewStyle{
  if(part==='single')return base;
  const {borderRadius:_,borderWidth,...rest}=base;
  const edgeBorders=borderWidth===undefined
    ? (part==='top'?{borderBottomWidth:0}:part==='bottom'?{borderTopWidth:0}:{borderTopWidth:0,borderBottomWidth:0})
    : {
        borderLeftWidth:borderWidth,
        borderRightWidth:borderWidth,
        borderTopWidth:part==='top'?borderWidth:0,
        borderBottomWidth:part==='bottom'?borderWidth:0
      };
  const corners=part==='top'
    ? {borderTopLeftRadius:cornerRadius,borderTopRightRadius:cornerRadius,borderBottomLeftRadius:0,borderBottomRightRadius:0}
    : part==='bottom'
      ? {borderTopLeftRadius:0,borderTopRightRadius:0,borderBottomLeftRadius:cornerRadius,borderBottomRightRadius:cornerRadius}
      : {borderRadius:0};
  return {...rest,...edgeBorders,...corners};
}

function phoneCardPartStyle(part:'single'|'top'|'middle'|'bottom'):ViewStyle{
  return segmentedCardPartStyle(mobileMinimalCardSurface({radius:20,shadow:false}),20,part);
}

function inboxCardPartStyle(part:'single'|'top'|'middle'|'bottom'):ViewStyle{
  return segmentedCardPartStyle({borderColor:color.line,borderWidth:1,borderRadius:10},10,part);
}

type StoreRepoEntry={root:string;displayName:string;branch:string;reqs:Requirement[]};
type CachedRootSummary={
  rawReqs:readonly Requirement[]|undefined;
  branch:string;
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
  lastQ:string;
  filtered:StoreRepoEntry[];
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

type SidebarRow=
  | {kind:'inbox-header';key:string;count:number;expanded:boolean}
  | {kind:'inbox-item';key:string;item:CrossPcAttentionItem;first:boolean;last:boolean}
  | {kind:'machine-switcher';key:string}
  | {kind:'machine-header';key:string;machineId:string;name:string;isLocal:boolean;linkMode:PeerLinkMode;online:boolean}
  | {kind:'machine-empty';key:string;machineId:string;text:string}
  | {kind:'fed-repo';key:string;machineId:string;store:RepoStore;root:string;displayName:string;branch:string;isLocal:boolean;online:boolean;hasReqs:boolean;expanded:boolean}
  | {kind:'fed-session';key:string;machineId:string;store:RepoStore;root:string;isLocal:boolean;online:boolean;item:Requirement;searchHit?:SessionSearchHit}
  | {kind:'phone-repo';key:string;root:string;displayName:string;branch:string;hasReqs:boolean;expanded:boolean}
  | {kind:'phone-session';key:string;root:string;item:Requirement;first:boolean;last:boolean;searchHit?:SessionSearchHit}
  | {kind:'repo';key:string;root:string;displayName:string;branch:string;hasReqs:boolean;expanded:boolean}
  | {kind:'session';key:string;root:string;item:Requirement;searchHit?:SessionSearchHit};

function sameSearchHit(a:SessionSearchHit|undefined,b:SessionSearchHit|undefined):boolean{
  if(a===b)return true;
  if(!a || !b)return false;
  return a.root===b.root && a.id===b.id && a.subtitle===b.subtitle
    && a.matchSource===b.matchSource && a.score===b.score && a.rank===b.rank && a.order===b.order;
}

function sameSidebarRow(a:SidebarRow,b:SidebarRow):boolean{
  if(a===b)return true;
  if(a.kind!==b.kind || a.key!==b.key)return false;
  switch(a.kind){
    case 'inbox-header':{
      const o=b as typeof a;
      return a.count===o.count && a.expanded===o.expanded;
    }
    case 'inbox-item':{
      const o=b as typeof a;
      return a.first===o.first && a.last===o.last && sameInboxItem(a.item,o.item);
    }
    case 'machine-switcher':
      return true;
    case 'machine-header':{
      const o=b as typeof a;
      return a.machineId===o.machineId && a.name===o.name && a.isLocal===o.isLocal && a.linkMode===o.linkMode && a.online===o.online;
    }
    case 'machine-empty':{
      const o=b as typeof a;
      return a.machineId===o.machineId && a.text===o.text;
    }
    case 'fed-repo':{
      const o=b as typeof a;
      return a.machineId===o.machineId && a.store===o.store && a.root===o.root && a.displayName===o.displayName
        && a.branch===o.branch && a.isLocal===o.isLocal && a.online===o.online && a.hasReqs===o.hasReqs && a.expanded===o.expanded;
    }
    case 'fed-session':{
      const o=b as typeof a;
      return a.machineId===o.machineId && a.store===o.store && a.root===o.root && a.isLocal===o.isLocal
        && a.online===o.online && a.item===o.item && sameSearchHit(a.searchHit,o.searchHit);
    }
    case 'phone-repo':
    case 'repo':{
      const o=b as typeof a;
      return a.root===o.root && a.displayName===o.displayName && a.branch===o.branch && a.hasReqs===o.hasReqs && a.expanded===o.expanded;
    }
    case 'phone-session':{
      const o=b as typeof a;
      return a.root===o.root && a.item===o.item && a.first===o.first && a.last===o.last && sameSearchHit(a.searchHit,o.searchHit);
    }
    case 'session':{
      const o=b as typeof a;
      return a.root===o.root && a.item===o.item && sameSearchHit(a.searchHit,o.searchHit);
    }
  }
}

function stabilizeSidebarRows(previous:SidebarRow[]|undefined,next:SidebarRow[]):SidebarRow[]{
  if(!previous?.length)return next;
  const prevByKey=new Map<string,SidebarRow>();
  for(const row of previous)prevByKey.set(row.key,row);
  let allSame=previous.length===next.length;
  for(let i=0;i<next.length;i++){
    const prev=prevByKey.get(next[i].key);
    if(prev && sameSidebarRow(prev,next[i]))next[i]=prev;
    if(allSame && previous[i]!==next[i])allSame=false;
  }
  return allSame?previous:next;
}

function narrowSidebarRow<K extends SidebarRow['kind']>(
  row:()=>SidebarRow,
  kind:K
):()=>Extract<SidebarRow,{kind:K}>{
  return computed<Extract<SidebarRow,{kind:K}>>((previous:Extract<SidebarRow,{kind:K}>|undefined)=>{
    const cur=row();
    return cur.kind===kind?(cur as Extract<SidebarRow,{kind:K}>):previous!;
  });
}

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
  const filter=signal('');
  const query=computed(()=>filter().trim().toLowerCase());
  const searchTokens=computed(()=>query().split(/\s+/).filter(Boolean));
  const searchHitsByMachine=signal<Map<string,Map<string,SessionSearchHit>>>(new Map());
  const sidebarSearching=signal(false);
  const focusedReqId=signal<string|null>(null);
  const mobileIslandSize=()=>mobileTouchSize()??44;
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
  const phoneQuotaRowCount=computed(()=>p.quota?.supported()?p.quota.summary().length:-1);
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
    return `${baseInset}:${mobileIslandSize()}:${fontScalePercent()}:${showPhoneControls()?1:0}:${searchOpen()?1:0}:${hasPhoneRemote()?1:0}:${phoneQuotaRowCount()}`;
  });
  const estimatedPhoneBottomHeight=computed(()=>{
    const baseInset=keyboardOpen()?0:safeArea().bottom;
    const island=mobileIslandSize();
    const controls=showPhoneControls();
    const searching=searchOpen();
    let contentHeight=0;
    if(controls){
      const primaryRow=hasPhoneRemote()
        ? Math.max(island,Math.round(12+33*textScale()))+2
        : island+2;
      contentHeight+=primaryRow;
      const quotaRows=phoneQuotaRowCount();
      if(quotaRows>=0){
        const quotaInner=quotaRows>0?12+quotaRows*16+(quotaRows-1)*4:28;
        contentHeight+=8+Math.max(34,Math.round(quotaInner*textScale()))+2;
      }
    }
    if(searching){
      contentHeight+=(controls?8:0)+island+2;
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
  if(phoneHeaderMotion){
    let lastPhone=untracked(phone);
    let lastQuery=untracked(query);
    effect(()=>{
      const isPhone=phone();
      const q=query();
      if(!isPhone){
        lastPhone=false;
        lastQuery=q;
        return;
      }
      const changed=!lastPhone || q!==lastQuery;
      lastPhone=true;
      lastQuery=q;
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

  let touchX=0,touchY=0;
  let sessionTapCancelled=false;
  const sessionsActive=()=>!isMobile || (p.visible() && lifecycle()==='active');
  const railHidden=()=>p.railCollapsed() || !sessionsActive();
  const mobileTap=isMobile?createMobileSessionTap(sessionsActive):undefined;
  function cancelSessionTap(){
    sessionTapCancelled=true;
    mobileTap?.cancel();
  }
  function trackSessionTouch(e:GestureResponderEvent){
    if(e.touches.length>1 || Math.hypot(e.pageX-touchX,e.pageY-touchY)>=8)cancelSessionTap();
  }
  const sessionTouchHandlers=platform.desktop?{}:{
    onTouchStartCapture(e:GestureResponderEvent){
      mobileTap?.cancel();
      touchX=e.pageX;
      touchY=e.pageY;
      // Workaround (upstream longbridge/nsh): a cancelled scroll/pan touch gesture can still dispatch onPress after touch end.
      sessionTapCancelled=e.touches.length>1;
    },
    onTouchMoveCapture:trackSessionTouch,
    onTouchEndCapture:trackSessionTouch,
    onTouchCancelCapture:cancelSessionTap,
    onScrollDragStart:cancelSessionTap
  };

  function sessionPress(select:()=>void){
    return ()=>{
      if(!sessionTapCancelled)select();
    };
  }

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
      onPressDown={sessionPress(()=>mobileTap!.begin(key()))}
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

  const collapsedRepoDot=computed<SemanticTone|undefined>(()=>{
    if(phone() || !p.railCollapsed())return undefined;
    const snaps=r().snapshots();
    let best:SemanticTone|undefined;
    let bestRank=0;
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

  function readStoreSummary(store:RepoStore,q:string):CachedStoreSummary{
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
      const prevRoot=prev?.byRoot.get(root);
      if(prevRoot && prevRoot.rawReqs===rawReqs && prevRoot.branch===branch){
        nextByRoot?.set(root,prevRoot);
        running+=prevRoot.running;
        continue;
      }
      if(prevRoot && sameRequirementList(prevRoot.rawReqs,rawReqs)){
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
      const reqs=sortRequirementsForSidebar(rawReqs);
      const rootRunning=countActiveRequirements(reqs);
      ensureNextByRoot(i).set(root,{rawReqs,branch,reqs,running:rootRunning});
      running+=rootRunning;
    }

    if(!anyRootChanged && prev && prev.running===running){
      if(prev.lastQ!==q){
        prev.lastQ=q;
        prev.filtered=filterRepoEntries(prev.allRepos,q);
      }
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
    const nextFiltered=filterRepoEntries(stableAllRepos,q);
    const stableFiltered=prev && prev.lastQ===q && sameStoreRepoEntries(prev.filtered,nextFiltered)?prev.filtered:nextFiltered;
    const nextEntry:CachedStoreSummary={
      roots,
      names,
      byRoot,
      allRepos:stableAllRepos,
      running,
      lastQ:q,
      filtered:stableFiltered
    };
    storeCache.set(store,nextEntry);
    return nextEntry;
  }

  const machineEntries=computed<MachineEntry[]>((previous:MachineEntry[]|undefined)=>{
    if(!federated() || !ps)return previous?.length===0?previous:[];
    const q=query();
    const hitsMap=q?searchHitsByMachine():undefined;
    const list:MachineEntry[]=[];
    const localSummary=readStoreSummary(ps.localRepo,'');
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
      const pSummary=readStoreSummary(pStore,'');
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

  const stableInbox=computed<CrossPcAttentionItem[]>((previous:CrossPcAttentionItem[]|undefined)=>{
    if(!federated() || !ps)return previous?.length===0?previous:[];
    const next=ps.attentionInbox();
    if(previous && sameInboxList(previous,next))return previous;
    return next;
  });

  const activeMachine=computed(()=>{
    if(!federated() || !ps)return undefined;
    const list=machineEntries();
    return list.find(m=>m.id===ps.selectedMachine())??list[0];
  });

  const visibleRepos=computed<StoreRepoEntry[]>((previous:StoreRepoEntry[]|undefined)=>{
    if(federated())return previous?.length===0?previous:[];
    const q=query();
    const summary=readStoreSummary(r(),'');
    const next=q?filterRepoEntries(summary.allRepos,q,searchHitsByMachine().get('local')):summary.allRepos;
    return previous && sameStoreRepoEntries(previous,next)?previous:next;
  });
  const visibleRepoNames=computed(()=>{
    const q=query();
    if(!q)return null;
    return repoDisplayNames(visibleRepos().map(x=>x.root));
  });

  const sidebarRows=computed<SidebarRow[]>((previous:SidebarRow[]|undefined)=>{
    const q=query();
    const hitsMap=q?searchHitsByMachine():undefined;
    const rows:SidebarRow[]=[];
    if(federated() && ps){
      if(!q){
        const inbox=stableInbox();
        if(inbox.length>0){
          const expanded=ps.inboxExpanded();
          rows.push({kind:'inbox-header',key:'inbox-header',count:inbox.length,expanded});
          if(expanded){
            for(let i=0;i<inbox.length;i++){
              rows.push({
                kind:'inbox-item',
                key:'inbox:'+inbox[i].key,
                item:inbox[i],
                first:i===0,
                last:i===inbox.length-1
              });
            }
          }
        }
        rows.push({kind:'machine-switcher',key:'machine-switcher'});
      }
      const machines=q?machineEntries():(activeMachine()?[activeMachine()!]:[]);
      for(const machine of machines){
        const machineHits=hitsMap?.get(machine.id);
        if(q){
          rows.push({
            kind:'machine-header',
            key:'machine:'+machine.id,
            machineId:machine.id,
            name:machine.name,
            isLocal:machine.isLocal,
            linkMode:machine.linkMode,
            online:machine.online
          });
        }
        if(machine.repos.length===0){
          rows.push({
            kind:'machine-empty',
            key:'machine-empty:'+machine.id,
            machineId:machine.id,
            text:machine.isLocal?'暂无本地仓库':(!machine.online?'离线未缓存仓库':'暂无可访问仓库')
          });
          continue;
        }
        const expandedMap=q?null:machine.store.expandedRepos();
        for(const entry of machine.repos){
          const hasReqs=entry.reqs.length>0;
          const expanded=hasReqs && (!!q || !!expandedMap?.[entry.root]);
          rows.push({
            kind:'fed-repo',
            key:'fed-repo:'+machine.id+'\0'+entry.root,
            machineId:machine.id,
            store:machine.store,
            root:entry.root,
            displayName:entry.displayName,
            branch:entry.branch,
            isLocal:machine.isLocal,
            online:machine.online,
            hasReqs,
            expanded
          });
          if(expanded){
            for(const item of entry.reqs){
              rows.push({
                kind:'fed-session',
                key:'fed-session:'+machine.id+'\0'+entry.root+'\0'+item.id,
                machineId:machine.id,
                store:machine.store,
                root:entry.root,
                isLocal:machine.isLocal,
                online:machine.online,
                item,
                searchHit:machineHits?.get(entry.root+'\0'+item.id)
              });
            }
          }
        }
      }
    }else{
      const repos=visibleRepos();
      const disambiguated=visibleRepoNames();
      const expandedMap=q?null:r().expandedRepos();
      const isPhoneMode=phone();
      const localHits=hitsMap?.get('local');
      for(const entry of repos){
        const displayName=disambiguated?.get(entry.root)??entry.displayName;
        const hasReqs=entry.reqs.length>0;
        const expanded=hasReqs && (!!q || !!expandedMap?.[entry.root]);
        if(isPhoneMode){
          rows.push({
            kind:'phone-repo',
            key:'phone-repo:'+entry.root,
            root:entry.root,
            displayName,
            branch:entry.branch,
            hasReqs,
            expanded
          });
          if(expanded){
            for(let i=0;i<entry.reqs.length;i++){
              rows.push({
                kind:'phone-session',
                key:'phone-session:'+entry.root+'\0'+entry.reqs[i].id,
                root:entry.root,
                item:entry.reqs[i],
                first:i===0,
                last:i===entry.reqs.length-1,
                searchHit:localHits?.get(entry.root+'\0'+entry.reqs[i].id)
              });
            }
          }
        }else{
          rows.push({
            kind:'repo',
            key:'repo:'+entry.root,
            root:entry.root,
            displayName,
            branch:entry.branch,
            hasReqs,
            expanded
          });
          if(expanded){
            for(const item of entry.reqs){
              rows.push({
                kind:'session',
                key:'session:'+entry.root+'\0'+item.id,
                root:entry.root,
                item,
                searchHit:localHits?.get(entry.root+'\0'+item.id)
              });
            }
          }
        }
      }
    }
    return stabilizeSidebarRows(previous,rows);
  });

  function renderInboxHeaderRow(row:()=>Extract<SidebarRow,{kind:'inbox-header'}>){
    return <View class={row().expanded?undefined:'pb-2'}>
      <View testID="cross-pc-inbox" class={`bg-card ${layoutSpace.rowPad}`}
        style={inboxCardPartStyle(row().expanded?'top':'single')}>
        <Button accessibilityLabel="跨机待办" expanded={row().expanded}
          onPress={()=>{if(ps)ps.setInboxExpanded(!ps.inboxExpanded());}}
          class={'w-full flex-row items-center justify-between gap-2 py-1 rounded-md '+focusRingClass}>
          <View class="flex-row items-center gap-2">
            <StatusDot tone="warning"/>
            <Text class={`${typeClass.caption} font-semibold text-foreground`}>跨机待办</Text>
          </View>
          <View class="shrink-0 flex-row items-center gap-2">
            <View class="px-2 rounded-full bg-muted/85">
              <Text class={`${typeClass.micro} font-semibold text-foreground`}>{String(row().count)}</Text>
            </View>
            <View style={chevronStyle(row().expanded)}>
              <Glyph name="chevronRight" size={12} tone="muted"/>
            </View>
          </View>
        </Button>
      </View>
    </View>;
  }

  function renderInboxItemRow(row:()=>Extract<SidebarRow,{kind:'inbox-item'}>){
    const item=()=>row().item;
    return <View class={row().last?'pb-2':undefined}>
      <View class="bg-card px-3"
        style={{
          ...inboxCardPartStyle(row().last?'bottom':'middle'),
          paddingTop:row().first?space.xs:0,
          paddingBottom:row().last?space.sm:space.xs
        }}>
        <Button testID={'inbox-item-'+item().pcId+'-'+item().requirementId}
          accessibilityLabel={item().title+' - '+item().pcName+' - '+item().badge}
          onPress={sessionPress(()=>{
            const cur=item();
            hapticSelection();
            p.onCloseDrawer();
            if(ps)void ps.selectMachineRequirement(cur.pcId,cur.root,cur.requirementId);
          })}
          class={'flex-row items-center gap-2 px-2 py-1 rounded-lg bg-transparent hover:bg-muted/65 active:bg-accent '+focusRingClass}
          activeStyle={pressScale()}
          style={{minWidth:0,...pressTransition()}}>
          <View class="shrink-0"><StatusDot tone={item().tone}/></View>
          <View class="flex-1" style={{minWidth:0}}>
            <Text class={`${typeClass.caption} font-medium text-foreground`} style={{minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
              {item().title}
            </Text>
            <Text class={`${typeClass.micro} text-muted-foreground`} style={{minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
              {item().pcName+' / '+item().repoName}
            </Text>
          </View>
          <View class="shrink-0 px-2 rounded bg-muted/80">
            <Text class={`${typeClass.micro} font-medium text-muted-foreground`}>{item().badge}</Text>
          </View>
        </Button>
      </View>
    </View>;
  }

  function renderMachineSwitcherRow(){
    return <View class="pb-2">
      <View testID="federated-machine-switcher" class="flex-row flex-wrap items-center gap-1">
        <Each of={machineEntries()} key={m=>m.id}>
          {machine=>{
            const selected=()=>activeMachine()?.id===machine().id;
            const linkBadge=()=>peerLinkBadgeMeta(machine().linkMode,machine().online);
            return <Button testID={'machine-tab-'+machine().id}
              accessibilityLabel={'切换至 '+machine().name+(machine().isLocal?'':' - '+linkBadge().label)}
              selected={selected()}
              onPress={()=>{hapticSelection();ps?.setSelectedMachine(machine().id);}}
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
                <View testID={'peer-link-badge-'+machine().id} class={'shrink-0 px-2 rounded '+linkBadge().bg}>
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
    </View>;
  }

  function renderMachineHeaderRow(row:()=>Extract<SidebarRow,{kind:'machine-header'}>){
    const badge=()=>peerLinkBadgeMeta(row().linkMode,row().online);
    return <View testID={'machine-group-'+row().machineId} class="flex-row items-center justify-between gap-2 px-2 pt-1 pb-1">
      <Text class={`${typeClass.caption} font-semibold text-muted-foreground`}
        style={{minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
        {row().name}
      </Text>
      <If when={!row().isLocal}>
        <View testID={'peer-link-badge-'+row().machineId} class={'shrink-0 px-2 rounded '+badge().bg}>
          <Text class={`${typeClass.micro} font-medium ${badge().text}`}>{badge().label}</Text>
        </View>
      </If>
    </View>;
  }

  function renderFedRepoRow(row:()=>Extract<SidebarRow,{kind:'fed-repo'}>){
    const isCurRepo=()=>!!ps && ps.selectedMachine()===row().machineId && row().store.activeRepo()===row().root;
    const isEmptySelected=()=>isCurRepo() && !row().store.requirement();
    const repoLabelContent=()=><>
      <View class="shrink-0"><Glyph name="folder" size={14} tone={isCurRepo()?'default':'muted'}/></View>
      <Text class="flex-1 text-foreground"
        tooltip={tooltip(row().root+(row().branch?' ('+row().branch+')':''))}
        style={{...typeScale.label,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis',fontWeight:isCurRepo()?600:500}}>
        {row().displayName}
      </Text>
      <If when={!!row().branch}>
        <Text class={`shrink-0 ${typeClass.micro} text-muted-foreground`} style={{maxWidth:84,numberOfLines:1,textOverflow:'ellipsis'}}>
          {row().branch}
        </Text>
      </If>
    </>;
    const repoMenuContent=()=><>
      <If when={row().online}>
        <AppMenuItem size="sm" icon="plus" label="新建会话"
          onSelect={()=>{
            const cur=row();
            p.onCloseDrawer();
            if(ps)void ps.startMachineNewRequirement(cur.machineId,cur.root);
          }}/>
      </If>
      <If when={row().isLocal}>
        <>
          <AppMenuItem size="sm" icon="system" label="工作区管理"
            onSelect={()=>{const cur=row();p.onCloseDrawer();cur.store.openWorkspaces(cur.root);}}/>
          <AppMenuSeparator/>
          <AppMenuItem size="sm" icon="minus" disabled={row().store.busy(row().root,'')} label="从列表移除" danger
            onSelect={()=>{const cur=row();void cur.store.removeRepo(cur.root);}}/>
        </>
      </If>
    </>;
    return <View class="pb-1">
      <AppContextMenu minWidth={176} trigger={
        <View class="flex-row items-center gap-1">
          <If when={row().hasReqs} else={
            <Button accessibilityLabel={row().displayName}
              selected={isEmptySelected()}
              onPress={()=>{
                const cur=row();
                if(cur.online && ps){p.onCloseDrawer();void ps.startMachineNewRequirement(cur.machineId,cur.root);}
              }}
              class={'flex-1 flex-row items-center gap-2 px-2 py-1 rounded-lg hover:bg-muted/80 active:bg-accent selected:bg-accent '+focusRingClass}
              activeStyle={pressScale()}
              style={{minWidth:0,minHeight:32,...pressTransition()}}>
              {repoLabelContent()}
            </Button>
          }>
            <Button accessibilityLabel={row().displayName}
              expanded={row().expanded}
              onPress={()=>{
                if(!query()){
                  const cur=row();
                  cur.store.toggleRepoExpanded(cur.root);
                }
              }}
              class={'flex-1 flex-row items-center gap-2 px-2 py-1 rounded-lg hover:bg-muted/80 active:bg-accent '+focusRingClass}
              classList={{'bg-accent':isEmptySelected()}}
              style={{minWidth:0,minHeight:32,...pressTransition()}}>
              <View style={chevronStyle(row().expanded)}><Glyph name="chevronRight" size={12} tone="muted"/></View>
              {repoLabelContent()}
            </Button>
          </If>
          <If when={row().online}>
            <IconButton size="sm" icon="plus"
              label={'在 '+row().displayName+' 新建会话'}
              onPress={()=>{
                const cur=row();
                p.onCloseDrawer();
                if(ps)void ps.startMachineNewRequirement(cur.machineId,cur.root);
              }}/>
          </If>
        </View>
      }>
        {repoMenuContent()}
      </AppContextMenu>
    </View>;
  }

  function renderFedSessionRow(row:()=>Extract<SidebarRow,{kind:'fed-session'}>){
    const item=()=>row().item;
    const title=()=>item().goal?.trim()||'未命名会话';
    const tone=()=>reqStatusTone(item().state);
    const pulse=()=>isRequirementPulsing(item().state);
    const selected=()=>!!ps && ps.selectedMachine()===row().machineId && row().store.activeRepo()===row().root && row().store.requirement()===item().id;
    const inline=()=>requirementInlineStatus(item());
    const handedOff=()=>isRequirementHandedOff(item());
    const targets=computed(()=>ps?ps.handoffTargetsFor(row().machineId):EMPTY_TARGETS);
    const canPatch=computed(()=>{
      const cur=row();
      return !!cur.item.candidate || readPatchableReqs(cur.store,cur.root).has(cur.item.id);
    });
    const trigger=()=><Button testID={'fed-req-'+row().machineId+'-'+item().id}
      accessibilityLabel={title()}
      selected={selected()}
      onPress={sessionPress(()=>{
        const cur=row();
        hapticSelection();
        p.onCloseDrawer();
        const terms=platform.desktop && searchTokens().length?searchTokens():undefined;
        if(ps)void ps.selectMachineRequirement(cur.machineId,cur.root,cur.item.id,terms);
      })}
      class={'flex-row items-center gap-2 px-2 py-1 rounded-lg hover:bg-muted/80 active:bg-accent selected:bg-accent '+focusRingClass}
      activeStyle={pressScale()}
      style={{minWidth:0,minHeight:34,...pressTransition()}}>
      <View class="flex-1 gap-1" style={{minWidth:0}}>
        <View class="flex-row items-center gap-2" style={{minWidth:0}}>
          <View class="shrink-0"><StatusDot tone={tone()} pulse={pulse()}/></View>
          <Text class="flex-1 text-foreground"
            style={{...typeScale.label,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis',fontWeight:selected()?600:500}}>
            {title()}
          </Text>
          <If when={inline()}>
            {st=><Text class="shrink-0 text-muted-foreground" style={{...chatType.meta,numberOfLines:1}}>{st()}</Text>}
          </If>
        </View>
        <If when={row().searchHit}>
          {hit=><SidebarSearchSnippet hit={hit()} tokens={searchTokens()} indent/>}
        </If>
      </View>
    </Button>;
    return <View class="pl-3 pb-1">
      <AppContextMenu minWidth={196} trigger={trigger()}>
        <AppMenuItem size="sm" icon="chat" label="打开会话"
          onSelect={()=>{
            const cur=row();
            p.onCloseDrawer();
            if(ps)void ps.selectMachineRequirement(cur.machineId,cur.root,cur.item.id);
          }}/>
        <If when={row().online && targets().length>0 && !handedOff()}>
          <>
            <AppMenuSeparator/>
            <AppMenuItem size="sm" icon="remote" label="迁移会话"
              onSelect={()=>{
                const cur=row();
                ps?.openHandoffDialog({mode:'transfer',sourcePcId:cur.machineId,root:cur.root,requirement:cur.item.id,candidate:cur.item.candidate});
              }}/>
            <If when={!item().readOnly}>
              <AppMenuItem size="sm" icon="branch" disabled={!canPatch()} label="仅投递补丁"
                onSelect={()=>{
                  const cur=row();
                  ps?.openHandoffDialog({mode:'patch',sourcePcId:cur.machineId,root:cur.root,requirement:cur.item.id,candidate:cur.item.candidate});
                }}/>
            </If>
          </>
        </If>
        <If when={handedOff() && row().online}>
          <>
            <AppMenuSeparator/>
            <AppMenuItem size="sm" icon="reuse" label={row().isLocal?'迁回本机':'迁回当前 PC'}
              onSelect={()=>{const cur=row();void cur.store.reclaimSession(cur.root,cur.item.id);}}/>
          </>
        </If>
        <If when={!row().store.readOnly() && !handedOff()}>
          <>
            <AppMenuSeparator/>
            <AppMenuItem disabled={row().store.busy(row().root,item().id)} size="sm" icon="edit" label="重命名会话"
              onSelect={()=>{const cur=row();void cur.store.manage(cur.root,cur.item.id,'rename');}}/>
            <AppMenuSeparator/>
            <AppMenuItem disabled={row().store.busy(row().root,item().id)} size="sm" icon="trash" label="删除会话" danger
              onSelect={()=>{const cur=row();void cur.store.manage(cur.root,cur.item.id,'delete');}}/>
          </>
        </If>
      </AppContextMenu>
    </View>;
  }

  function renderPhoneRepoRow(row:()=>Extract<SidebarRow,{kind:'phone-repo'}>){
    const repoMeta=()=><>
      <Text class="flex-1 text-foreground" style={{...chatType.role,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
        {row().displayName}
      </Text>
      <If when={repoTransientStatus(row().root)}>
        {status=><Text class={`shrink-0 ${captionClass}`} style={{numberOfLines:1}}>{status()}</Text>}
      </If>
    </>;
    return <View class={row().expanded?undefined:'pb-3'}>
      <View class="flex-row items-center gap-1 px-2 py-1" style={phoneCardPartStyle(row().expanded?'top':'single')}>
        <If when={row().hasReqs} else={
          <Button accessibilityLabel={row().displayName} accessibilityHint={row().branch || undefined}
            onPress={()=>openNewReq(row().root)}
            class={sidebarListRowClass('empty-repo',{mobile:isMobile,compact:true})}
            activeStyle={pressScale()}
            style={{minWidth:0,minHeight:44,...pressTransition()}}>
            <View accessible={false} class="shrink-0 w-4 items-center justify-center">
              <Glyph name="folder" size={14} tone="muted"/>
            </View>
            {repoMeta()}
          </Button>
        }>
          <Button accessibilityLabel={row().displayName} expanded={row().expanded}
            onPress={()=>{if(!query())r().toggleRepoExpanded(row().root);}}
            class={sidebarListRowClass('repo-trigger',{mobile:isMobile,compact:true})}
            style={{minWidth:0,minHeight:44,...pressTransition()}}>
            <View accessible={false} class="w-4 items-center justify-center" style={chevronStyle(row().expanded)}>
              <Glyph name="chevronRight" size={12} tone="muted"/>
            </View>
            {repoMeta()}
          </Button>
        </If>
        <IconButton size="sm" touch icon="plus" label={'在 '+row().displayName+' 新建会话'} onPress={()=>openNewReq(row().root)}/>
      </View>
    </View>;
  }

  function renderPhoneSessionRow(row:()=>Extract<SidebarRow,{kind:'phone-session'}>){
    const root=()=>row().root;
    const item=()=>row().item;
    const title=()=>item().goal?.trim()||'未命名会话';
    const status=()=>requirementStatus(root(),item());
    const tone=()=>reqStatusTone(item().state);
    const trigger=()=>mobileSessionRow(root,item,()=>requirementBusyStatus(root(),item()) || requirementInlineStatus(item()),()=>row().searchHit);
    return <View class={row().last?'pb-3':undefined}>
      <View class="px-2" style={{
        ...phoneCardPartStyle(row().last?'bottom':'middle'),
        paddingTop:row().first?space.xs:0,
        paddingBottom:row().last?space.sm:space.xs
      }}>
        <View class="ml-4 pl-2">
          <AppContextMenu trigger={trigger()}>
            <>
              <View class={`${layoutSpace.rowPad} ${layoutSpace.tightGap}`}>
                <Text class={`${typeClass.heading} text-foreground`}>{title()}</Text>
                <View class="flex-row items-center gap-2">
                  <View class="shrink-0"><StatusDot tone={tone()} pulse={isRequirementPulsing(item().state)}/></View>
                  <Text class={`${typeClass.label} text-muted-foreground`}>{status()}</Text>
                </View>
              </View>
              <AppMenuSeparator/>
              <AppMenuItem size="sm" icon="chat" label="打开会话" onSelect={()=>openRepoReq(root(),item().id)}/>
              <If when={!r().readOnly()}>
                <>
                  <AppMenuSeparator/>
                  <AppMenuItem disabled={r().busy(root(),item().id)} size="sm" icon="edit" label="重命名会话"
                    onSelect={()=>void r().manage(root(),item().id,'rename')}/>
                  <AppMenuSeparator/>
                  <AppMenuItem disabled={r().busy(root(),item().id)} size="sm" icon="trash" label="删除会话" danger
                    onSelect={()=>void r().manage(root(),item().id,'delete')}/>
                </>
              </If>
            </>
          </AppContextMenu>
        </View>
      </View>
    </View>;
  }

  function renderRepoRow(row:()=>Extract<SidebarRow,{kind:'repo'}>){
    const rowHeight=isMobile?44:36;
    const isCurrent=()=>r().activeRepo()===row().root;
    const repoMenuContent=()=><>
      <AppMenuItem size="sm" icon="plus" label="新建会话" onSelect={()=>openNewReq(row().root)}/>
      <If when={!isMobile}>
        <>
          <AppMenuItem size="sm" icon="system" label="工作区管理" onSelect={()=>{p.onCloseDrawer();r().openWorkspaces(row().root);}}/>
          <AppMenuSeparator/>
          <AppMenuItem size="sm" icon="minus" disabled={r().busy(row().root,'')} label="从列表移除" danger onSelect={()=>r().removeRepo(row().root)}/>
        </>
      </If>
    </>;
    const repoLabelContent=()=><>
      <View class="shrink-0"><Glyph name="folder" size={15} tone={isCurrent()?'default':'muted'}/></View>
      <Text class="flex-1 text-foreground"
        tooltip={tooltip(row().root+(row().branch?' ('+row().branch+')':''))}
        style={{...typeScale.label,flexShrink:1,minWidth:0,numberOfLines:1,textOverflow:'ellipsis',fontWeight:isCurrent()?600:500}}>
        {row().displayName}
      </Text>
      <If when={repoTransientStatus(row().root)}>
        {status=><Text class={`shrink-0 ${captionClass}`} style={{numberOfLines:1}}>{status()}</Text>}
      </If>
    </>;
    return <View class="pb-1">
      <AppContextMenu minWidth={172} trigger={
        <View class="flex-row items-center gap-1">
          <If when={row().hasReqs} else={
            <Button accessibilityLabel={row().displayName} selected={isCurrent() && !r().requirement()}
              onPress={()=>openNewReq(row().root)}
              class={sidebarListRowClass('empty-repo',{mobile:isMobile,compact:false})}
              activeStyle={pressScale()}
              style={{minWidth:0,minHeight:rowHeight,...pressTransition()}}>
              {repoLabelContent()}
            </Button>
          }>
            <Button accessibilityLabel={row().displayName} expanded={row().expanded}
              onPress={()=>{if(!query())r().toggleRepoExpanded(row().root);}}
              class={sidebarListRowClass('repo-trigger',{mobile:isMobile,compact:false})}
              classList={{'bg-accent':sidebarRepoTriggerSelectedBg(isMobile,isCurrent(),r().requirement())}}
              style={{minWidth:0,minHeight:rowHeight,...pressTransition()}}>
              <View style={chevronStyle(row().expanded)}><Glyph name="chevronRight" size={14} tone="muted"/></View>
              {repoLabelContent()}
            </Button>
          </If>
          <IconButton size="sm" icon="plus" label={'在 '+row().displayName+' 新建会话'} hint="新建会话"
            onPress={()=>openNewReq(row().root)}/>
        </View>
      }>
        {repoMenuContent()}
      </AppContextMenu>
    </View>;
  }

  function renderSessionRow(row:()=>Extract<SidebarRow,{kind:'session'}>){
    const rowHeight=isMobile?44:36;
    const root=()=>row().root;
    const item=()=>row().item;
    const rid=()=>item().id;
    const reqTitle=()=>item().goal?.trim()||'未命名会话';
    const fullStatus=()=>requirementStatus(root(),item());
    const a11yLabel=()=>fullStatus()?reqTitle()+' · '+fullStatus():reqTitle();
    const rowKey=()=>root()+'\0'+rid();
    const reqFocused=()=>focusedReqId()===rowKey();
    const reqTrailingStatus=()=>requirementBusyStatus(root(),item()) || (reqFocused()?fullStatus():requirementInlineStatus(item()));
    const isSel=()=>r().activeRepo()===root() && r().requirement()===rid();
    const tone=()=>reqStatusTone(item().state);
    const trigger=()=><View
      onFocusIn={()=>focusedReqId.set(rowKey())}
      onFocusOut={()=>{const k=rowKey();if(focusedReqId()===k)focusedReqId.set(null);}}>
      {isMobile?mobileSessionRow(root,item,reqTrailingStatus,()=>row().searchHit):<Button accessibilityLabel={a11yLabel()} selected={isSel()}
        tooltip={tooltip(a11yLabel())}
        onPress={sessionPress(()=>openRepoReq(root(),rid()))}
        class={sidebarListRowClass('session',{mobile:isMobile,compact:false})}
        activeStyle={pressScale()}
        style={{minWidth:0,minHeight:rowHeight,...pressTransition()}}>
        <View class="flex-1 gap-1" style={{minWidth:0}}>
          <View class={`flex-row items-center ${layoutSpace.inlineGap}`} style={{minWidth:0}}>
            <View testID={'sidebar-req-dot-'+rid()+'-'+tone()} class="shrink-0">
              <StatusDot tone={tone()} pulse={isRequirementPulsing(item().state)}/>
            </View>
            <Text class="flex-1 text-foreground"
              style={{...typeScale.label,flexShrink:1,minWidth:0,numberOfLines:1,textOverflow:'ellipsis',fontWeight:isSel()?600:500}}>
              {reqTitle()}
            </Text>
            <If when={reqTrailingStatus()}>
              {status=><Text class="shrink-0 text-muted-foreground" style={{...chatType.meta,numberOfLines:1}}>{status()}</Text>}
            </If>
          </View>
          <If when={row().searchHit}>
            {hit=><SidebarSearchSnippet hit={hit()} tokens={searchTokens()} indent/>}
          </If>
        </View>
      </Button>}
    </View>;
    return <View class="pb-1">
      <If when={!r().readOnly()} else={trigger()}>
        <AppContextMenu minWidth={platform.desktop?112:172} trigger={trigger()}>
          <AppMenuItem disabled={r().busy(root(),rid())} size="sm" icon="edit" label={platform.desktop?'重命名':'重命名会话'}
            accessibilityLabel="重命名会话" onSelect={()=>void r().manage(root(),rid(),'rename')}/>
          <If when={!platform.desktop}><AppMenuSeparator/></If>
          <AppMenuItem disabled={r().busy(root(),rid())} size="sm" icon="trash" label={platform.desktop?'删除':'删除会话'} danger
            accessibilityLabel="删除会话" onSelect={()=>void r().manage(root(),rid(),'delete')}/>
        </AppContextMenu>
      </If>
    </View>;
  }

  function renderMachineEmptyRow(row:()=>Extract<SidebarRow,{kind:'machine-empty'}>){
    return <View class="pb-1">
      <Text class={`${layoutSpace.rowPad} ${captionClass}`}>{row().text}</Text>
    </View>;
  }

  function renderSidebarRow(row:()=>SidebarRow){
    const kind=computed(()=>row().kind);
    return <>
      <If when={kind()==='inbox-header'}>{renderInboxHeaderRow(narrowSidebarRow(row,'inbox-header'))}</If>
      <If when={kind()==='inbox-item'}>{renderInboxItemRow(narrowSidebarRow(row,'inbox-item'))}</If>
      <If when={kind()==='machine-switcher'}>{renderMachineSwitcherRow()}</If>
      <If when={kind()==='machine-header'}>{renderMachineHeaderRow(narrowSidebarRow(row,'machine-header'))}</If>
      <If when={kind()==='machine-empty'}>{renderMachineEmptyRow(narrowSidebarRow(row,'machine-empty'))}</If>
      <If when={kind()==='fed-repo'}>{renderFedRepoRow(narrowSidebarRow(row,'fed-repo'))}</If>
      <If when={kind()==='fed-session'}>{renderFedSessionRow(narrowSidebarRow(row,'fed-session'))}</If>
      <If when={kind()==='phone-repo'}>{renderPhoneRepoRow(narrowSidebarRow(row,'phone-repo'))}</If>
      <If when={kind()==='phone-session'}>{renderPhoneSessionRow(narrowSidebarRow(row,'phone-session'))}</If>
      <If when={kind()==='repo'}>{renderRepoRow(narrowSidebarRow(row,'repo'))}</If>
      <If when={kind()==='session'}>{renderSessionRow(narrowSidebarRow(row,'session'))}</If>
    </>;
  }

  const listContentStyle=computed(()=>{
    if(phone()){
      return {
        paddingHorizontal:space.md,
        paddingTop:phoneTopOverlayHeight()+space.sm,
        paddingBottom:phoneBottomOverlayHeight()+space.md
      };
    }
    if(p.compact()){
      return {
        paddingHorizontal:space.sm,
        paddingTop:space.xs,
        paddingBottom:48
      };
    }
    return {
      paddingHorizontal:space.md,
      paddingTop:space.xs,
      paddingBottom:space.lg
    };
  });

  const renderEmptyList=()=><If when={!!query()}>
    <View class="py-6 items-center">
      <If when={sidebarSearching()} else={<Text class={captionClass}>无匹配结果</Text>}>
        <View class="flex-row items-center gap-2">
          <Spinner size={14} tone="muted"/>
          <Text class={captionClass}>正在检索...</Text>
        </View>
      </If>
    </View>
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
      <AppInput variant="plain" autoFocus={p.compact()} autoCorrect={false} accessibilityLabel="搜索会话、消息、公告板或记忆" placeholder="搜索会话、消息、公告板或记忆"
        class={p.compact()?`flex-1 bg-transparent ${typeClass.body} text-foreground py-2`:`flex-1 bg-transparent ${typeClass.caption} text-foreground py-1`}
        style={{minWidth:0}} value={filter()} onChange={e=>filter.set(e.value)}/>
      <If when={sidebarSearching()}>
        <View class="shrink-0"><Spinner size={14} tone="muted"/></View>
      </If>
      <If when={!p.compact() && !!filter()}>
        <IconButton size="sm" icon="close" label="清空筛选" onPress={()=>filter.set('')}/>
      </If>
    </View>;
  }

  return <View testID="sidebar-rail" class="flex-1 w-full" classList={{'bg-sidebar':!phone(),'overflow-hidden':!phone()}}>
    <If when={expandedMounted()}>
      <MotionScope active={()=>!p.railCollapsed()}>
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
                <Text class={`flex-1 ${typeClass.title} text-foreground`} style={{minWidth:0,numberOfLines:1}}>Avalonz</Text>
                <AddRepoButton/>
                <IconButton touch icon="search" label="搜索仓库或会话" selected={searchOpen()} onPress={()=>searchOpen.set(true)}/>
                <IconButton touch icon="close" label="关闭导航" onPress={p.onCloseDrawer}/>
              </>
            </If>
          </View>
        </If>
        <View testID={federated()?'federated-machine-groups':undefined} class="flex-1 flex-col" style={{minHeight:0}}>
          <List
            testID={federated() && !query() && activeMachine()?'machine-group-'+activeMachine()!.id:undefined}
            class="flex-1"
            each={sidebarRows()}
            keyExtractor={row=>row.key}
            estimatedItemSize={Math.round((phone() || isMobile?48:38)*textScale())}
            scrollbar={platform.desktop}
            {...sessionTouchHandlers}
            scrollValue={phone() && !reduceMotion()?phoneHeaderMotion?.scrollY:undefined}
            scrollbarInset={phone()?{top:phoneTopOverlayHeight(),bottom:phoneBottomOverlayHeight()}:undefined}
            keyboardShouldPersistTaps={phone()?'handled':undefined}
            style={{minHeight:0}}
            contentStyle={listContentStyle()}
            empty={renderEmptyList}>
            {row=>renderSidebarRow(row)}
          </List>
        </View>
        <If when={phone()} else={
          <>
            <View class="p-2 pt-3 gap-1">
              <SidebarQuotaSection quota={p.quota} collapsed={false} compact={p.compact()} mobile={isMobile} visible={()=>!p.railCollapsed()}
                canLogin={p.quotaCanLogin?.()} onLogin={p.onQuotaLogin}/>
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
                  <Text class={`${typeClass.title} text-foreground`} style={{minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>Avalonz</Text>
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
                      <SidebarQuotaSection quota={p.quota} collapsed={false} compact={p.compact()} mobile={isMobile} glass
                        canLogin={p.quotaCanLogin?.()} onLogin={p.onQuotaLogin}/>
                      <If when={p.onRemoteSettings ? p.remoteStatus?.() : undefined} else={<SettingsButton/>}>
                        {remote=><View class="flex-row items-center gap-2" style={{pointerEvents:'box-none'}}>
                          <Button accessibilityLabel={'切换 PC · '+remote().name} onPress={p.onRemoteSettings}
                            class={`flex-1 flex-row items-center justify-between ${layoutSpace.inlineGap} px-4 py-2 rounded-[20px] overflow-hidden ${focusRingClass}`}
                            activeStyle={pressScale()}
                            style={{minWidth:0,minHeight:mobileIslandSize(),borderRadius:20,...mobileGlassCardSurface(),...pressTransition()}}>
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
            <SidebarQuotaSection quota={p.quota} collapsed compact={false} mobile={isMobile} visible={p.railCollapsed}
              canLogin={p.quotaCanLogin?.()} onLogin={p.onQuotaLogin}/>
            <SettingsButton/>
          </View>
        </View>
      </MotionScope>
    </If>
  </View>;
}
