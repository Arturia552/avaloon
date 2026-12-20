import {Animated,batch,cleanup,computed,createAnimatedValue,effect,keyboardFrame,keymap,lifecycle,linkedSignal,platform,reduceMotion,safeArea,signal,Text,untracked,View,type CompositeAnimation,type GestureResponderEvent,type PressEvent} from 'nsh';
import {Accordion,AccordionHeader,AccordionItem,AccordionPanel,AccordionTrigger,Button} from 'nsh/base';
import {
  AppContextMenu,AppInput,AppMenuItem,AppMenuSeparator,AppScroll,Collapsible,Glyph,IconButton,MotionScope,StatusDot,
  captionClass,chatLayout,chatType,color,easeOutCurve,focusRingClass,fontScalePercent,hapticSelection,layoutSpace,
  mobileFloatingHeaderPadBottom,mobileFloatingHeaderPadTop,mobileGlassBottomFadeTail,mobileGlassBottomOffset,
  mobileGlassBottomPadBottom,mobileGlassBottomPadTop,mobileGlassCardSurface,mobileGlassEdgeMask,mobileGlassIslandSurface,
  mobileGlassTopFadeTail,mobileGlassTopOffset,mobileMinimalCardSurface,mobileTouchSize,motion,pressScale,pressTransition,space,spring,tabular,textScale,tooltip,typeClass,typeScale,type SemanticTone
} from '../../shared/ui';
import {
  isRequirementActive,isRequirementHandedOff,repoBasename,requirementGroup,requirementStateLabel,
  type RepoStore,type Requirement
} from '../store/repoStore';
import type {PeerStore} from '../store/peerStore';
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

const RECENT_VISIBLE_LIMIT=3;

export function splitRepoArchive(reqs:readonly Requirement[],searching:boolean):{visible:Requirement[];archived:Requirement[]}{
  if(searching)return {visible:reqs as Requirement[],archived:[]};
  const visible:Requirement[]=[];
  const archived:Requirement[]=[];
  let recentCount=0;
  for(const item of reqs){
    if(requirementGroup(item.state)!=='最近'){
      visible.push(item);
    }else if(recentCount<RECENT_VISIBLE_LIMIT){
      recentCount++;
      visible.push(item);
    }else{
      archived.push(item);
    }
  }
  return {visible,archived};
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

function MobileSessionRow(p:{label:string;hint:string;trailingStatus?:string;tone:SemanticTone;pulse?:boolean;dotTestID?:string;current:boolean;compact:boolean;disabled:boolean;onPressDown:()=>void;onPress:(e:PressEvent)=>void}){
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
    <View testID={p.dotTestID} style={{flexShrink:0}}><StatusDot tone={p.tone} pulse={p.pulse}/></View>
    <Text class="flex-1 text-foreground" style={{...typeScale.label,minWidth:0,flexShrink:1,fontWeight:p.current?600:500,numberOfLines:1,textOverflow:'ellipsis'}}>{p.label}</Text>
    <If when={p.trailingStatus}>
      {status=><Text class={statusClass()} style={{...chatType.meta,flexShrink:0,numberOfLines:1}}>{status()}</Text>}
    </If>
  </View>;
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
  apkStatusDot?:()=>{tone:SemanticTone;pulse?:boolean}|undefined;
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
  const focusedReqId=signal<string|null>(null);
  const archiveState=signal<Record<string,true|`closed:${string}`>>({});
  function isRepoArchiveOpen(archiveKey:string,archived:readonly Requirement[],selectedReqId:string):boolean{
    const st=archiveState()[archiveKey];
    if(st===true)return true;
    const hasSelected=!!selectedReqId && archived.some(item=>item.id===selectedReqId);
    if(!hasSelected)return false;
    return st!==`closed:${selectedReqId}`;
  }
  function toggleRepoArchive(archiveKey:string,currentlyOpen:boolean,archived:readonly Requirement[],selectedReqId:string){
    const next={...archiveState()};
    if(currentlyOpen){
      const hasSelected=!!selectedReqId && archived.some(item=>item.id===selectedReqId);
      if(hasSelected)next[archiveKey]=`closed:${selectedReqId}`;
      else delete next[archiveKey];
    }else{
      next[archiveKey]=true;
    }
    archiveState.set(next);
  }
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
    void r().selectRequirement(root,rid);
  }

  function mobileSessionRow(root:string,item:()=>Requirement,trailingStatus:()=>string){
    const rid=item().id,key=root+'\0'+rid;
    const tone=()=>reqStatusTone(item().state);
    return <MobileSessionRow compact={p.compact()} label={item().goal?.trim()||'未命名会话'}
      hint={requirementStatus(root,item())} trailingStatus={trailingStatus()}
      tone={tone()} pulse={isRequirementPulsing(item().state)}
      dotTestID={'sidebar-req-dot-'+rid+'-'+tone()}
      current={r().activeRepo()===root && r().requirement()===rid}
      disabled={!sessionsActive()}
      onPressDown={sessionPress(()=>mobileTap!.begin(key))}
      onPress={e=>{if(mobileTap!.accept(key,e.clickCount))openRepoReq(root,rid);}}/>;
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
    return <View class={phone()?'relative self-start rounded-full overflow-hidden':p.railCollapsed()?'relative self-center':'relative self-start'}
      style={phone()?{minWidth:mobileIslandSize(),minHeight:mobileIslandSize(),alignItems:'center',justifyContent:'center',...mobileGlassIslandSurface()}:undefined}>
      <IconButton icon="settings" label="设置" round={phone()} touch={isMobile || p.compact()} selected={settingsActive()}
        hint={isMobile?undefined:'设置 ('+keymap.label('mod+,')+')'} onPress={p.onOpenSettings}/>
      <If when={p.apkStatusDot?.()}>
        {dot=><View style={{position:'absolute',top:7,right:7,pointerEvents:'none'}}><StatusDot tone={dot().tone} pulse={dot().pulse}/></View>}
      </If>
    </View>;
  }

  function collapsedRepoDot():SemanticTone|undefined{
    const allReqs=Object.values(r().snapshots()).flatMap(snap=>snap.requirements);
    return collapsedRepoTone(allReqs);
  }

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

  function storeRepoRequirements(store:RepoStore,root:string){
    const snap=store.snapshots()[root];
    if(!snap)return [];
    const order=(state:string)=>{
      const g=requirementGroup(state);
      return g==='待你决定'?0:g==='进行中'?1:g==='排队'?2:3;
    };
    return snap.requirements.slice().reverse().sort((a,b)=>order(a.state)-order(b.state));
  }

  function repoRequirements(root:string){
    return storeRepoRequirements(r(),root);
  }

  function filterStoreRepos(store:RepoStore,q:string){
    const roots=store.repos();
    const names=repoDisplayNames(roots);
    if(!q)return roots.map(root=>({root,displayName:names.get(root)??repoBasename(root),reqs:storeRepoRequirements(store,root)}));
    return roots.map(root=>{
      const meta=store.repoFor(root);
      const displayName=names.get(root)??repoBasename(root);
      const repoMatch=[repoBasename(root),displayName,meta?.branch??''].some(v=>v.toLowerCase().includes(q));
      const reqs=storeRepoRequirements(store,root);
      const matchedReqs=repoMatch?reqs:reqs.filter(item=>(item.goal?.trim()||'未命名会话').toLowerCase().includes(q));
      return repoMatch || matchedReqs.length?{root,displayName,reqs:matchedReqs}:null;
    }).filter((x):x is {root:string;displayName:string;reqs:Requirement[]}=>x!==null);
  }

  type StoreRepoEntry={root:string;displayName:string;reqs:Requirement[]};
  const storeCache=new WeakMap<RepoStore,{
    reposRef:readonly string[];
    snapsRef:Record<string,unknown>;
    allRepos:StoreRepoEntry[];
    running:number;
    lastQ:string;
    filtered:StoreRepoEntry[];
  }>();
  function readStoreSummary(store:RepoStore,q:string){
    const reposRef=store.repos();
    const snapsRef=store.snapshots();
    let entry=storeCache.get(store);
    if(!entry || entry.reposRef!==reposRef || entry.snapsRef!==snapsRef){
      const allRepos=filterStoreRepos(store,'');
      let running=0;
      for(const snap of Object.values(snapsRef)){
        for(const req of snap.requirements){
          if(isRequirementActive(req.state) || isRequirementActive(req.executionState))running++;
        }
      }
      entry={reposRef,snapsRef,allRepos,running,lastQ:'',filtered:allRepos};
      storeCache.set(store,entry);
    }
    if(entry.lastQ!==q){
      entry.lastQ=q;
      entry.filtered=!q
        ? entry.allRepos
        : entry.allRepos.map(({root,displayName,reqs})=>{
            const meta=store.repoFor(root);
            const repoMatch=[repoBasename(root),displayName,meta?.branch??''].some(v=>v.toLowerCase().includes(q));
            const matchedReqs=repoMatch?reqs:reqs.filter(item=>(item.goal?.trim()||'未命名会话').toLowerCase().includes(q));
            return repoMatch || matchedReqs.length?{root,displayName,reqs:matchedReqs}:null;
          }).filter((x):x is StoreRepoEntry=>x!==null);
    }
    return entry;
  }

  const machineEntries=computed(()=>{
    if(!federated() || !ps)return [];
    const q=query();
    const list:Array<{
      id:string;
      name:string;
      isLocal:boolean;
      linkMode:PeerLinkMode;
      online:boolean;
      role:PeerRole;
      running:number;
      store:RepoStore;
      repos:ReturnType<typeof filterStoreRepos>;
    }>=[];
    const localSummary=readStoreSummary(ps.localRepo,q);
    if(!q || localSummary.filtered.length>0){
      list.push({
        id:'local',
        name:'本机',
        isLocal:true,
        linkMode:'direct',
        online:true,
        role:'owner',
        running:localSummary.running,
        store:ps.localRepo,
        repos:localSummary.filtered
      });
    }
    for(const peer of ps.peers()){
      const pStore=ps.getStore(peer.pcId);
      const pSummary=readStoreSummary(pStore,q);
      if(q && !pSummary.filtered.length && !peer.name.toLowerCase().includes(q))continue;
      list.push({
        id:peer.pcId,
        name:peer.name,
        isLocal:false,
        linkMode:peer.linkMode,
        online:peer.online,
        role:peer.role,
        running:Math.max(pSummary.running,peer.activeJobs??0),
        store:pStore,
        repos:q && !pSummary.filtered.length?pSummary.allRepos:pSummary.filtered
      });
    }
    return list;
  });

  const allRepoNames=computed(()=>federated()?new Map<string,string>():repoDisplayNames(r().repos()));
  const visibleRepos=computed(()=>{
    if(federated())return [];
    const cur=r();
    const q=query();
    if(!q)return cur.repos().map(root=>({root,reqs:repoRequirements(root)}));
    const names=allRepoNames();
    return cur.repos().map(root=>{
      const meta=cur.repoFor(root);
      const repoMatch=[repoBasename(root),names.get(root)??'',meta?.branch??''].some(v=>v.toLowerCase().includes(q));
      const reqs=repoRequirements(root);
      const matchedReqs=repoMatch?reqs:reqs.filter(item=>(item.goal?.trim()||'未命名会话').toLowerCase().includes(q));
      return repoMatch || matchedReqs.length?{root,reqs:matchedReqs}:null;
    }).filter((x):x is {root:string;reqs:ReturnType<typeof repoRequirements>}=>x!==null);
  });
  const visibleRepoNames=computed(()=>!query()?allRepoNames():repoDisplayNames(visibleRepos().map(x=>x.root)));
  const repoDisplayName=(root:string)=>visibleRepoNames().get(root)??repoBasename(root);
  const openRepoRoots=()=>visibleRepos()
    .filter(({root,reqs})=>(!!query() || !!r().expandedRepos()[root]) && reqs.length>0)
    .map(({root})=>root);
  function handleRepoAccordionChange(next:string[]){
    if(query())return;
    const cur=r();
    const nextSet=new Set(next);
    batch(()=>{
      for(const {root,reqs} of visibleRepos()){
        if(!reqs.length)continue;
        const want=nextSet.has(root);
        if(!!cur.expandedRepos()[root]!==want)cur.toggleRepoExpanded(root);
      }
    });
  }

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
      <View style={{flexShrink:0}}><Glyph name="search" size={p.compact()?16:14} tone="muted"/></View>
      <AppInput variant="plain" autoFocus={p.compact()} accessibilityLabel="筛选仓库或会话" placeholder="仓库、分支或会话"
        class={p.compact()?`flex-1 bg-transparent ${typeClass.body} text-foreground py-2`:`flex-1 bg-transparent ${typeClass.caption} text-foreground py-1`}
        style={{minWidth:0}} value={filter()} onChange={e=>filter.set(e.value)}/>
      <If when={!p.compact() && !!filter()}>
        <IconButton size="sm" icon="close" label="清空筛选" onPress={()=>filter.set('')}/>
      </If>
    </View>;
  }

  return <View testID="sidebar-rail" class="flex-1 w-full" classList={{'bg-sidebar':!phone()}}
    style={phone()?undefined:{overflow:'hidden'}}>
    <If when={expandedMounted()}>
      <MotionScope active={()=>!p.railCollapsed()}>
        <View class="flex-1"
          importantForAccessibility={railHidden()?'no-hide-descendants':'auto'}
          accessibilityElementsHidden={railHidden()}
          style={{
            minHeight:0,
            flexDirection:'column',
            position:phone()?'relative':undefined,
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
              <View class="flex-row items-center gap-1" style={{flexShrink:0}}>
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
        <AppScroll class="flex-1" {...sessionTouchHandlers}
          scrollValue={phone() && !reduceMotion()?phoneHeaderMotion?.scrollY:undefined}
          scrollbarInset={phone()?{top:phoneTopOverlayHeight(),bottom:phoneBottomOverlayHeight()}:undefined}
          keyboardShouldPersistTaps={phone()?'handled':undefined}
          style={{minHeight:0}}>
          <View class={phone()?'px-3 gap-1':p.compact()?'px-2 pt-1 pb-12 gap-1':'px-3 pt-1 pb-4 gap-1'}
            style={phone()?{paddingTop:phoneTopOverlayHeight()+space.sm,paddingBottom:phoneBottomOverlayHeight()+space.md}:undefined}>
            <If when={federated() ? ps : undefined}>
              {psAcc=>{
                const peerStore=psAcc();
                const inbox=peerStore.attentionInbox;
                const activeMachine=computed(()=>{
                  const list=machineEntries();
                  return list.find(m=>m.id===peerStore.selectedMachine())??list[0];
                });
                const renderedMachines=computed(()=>{
                  if(query())return machineEntries();
                  const cur=activeMachine();
                  return cur?[cur]:[];
                });
                const renderMachineRepos=(machine:()=>ReturnType<typeof machineEntries>[number])=>{
                  const machineId=machine().id;
                  const isActiveMachine=()=>peerStore.selectedMachine()===machineId;
                  const targets=computed(()=>peerStore.handoffTargetsFor(machineId));
                  const openMachineRepoRoots=()=>machine().repos
                    .filter(entry=>(!!query() || !!machine().store.expandedRepos()[entry.root]) && entry.reqs.length>0)
                    .map(entry=>entry.root);
                  function handleMachineRepoAccordionChange(next:string[]){
                    if(query())return;
                    const store=machine().store;
                    const nextSet=new Set(next);
                    batch(()=>{
                      for(const entry of machine().repos){
                        if(!entry.reqs.length)continue;
                        const want=nextSet.has(entry.root);
                        if(!!store.expandedRepos()[entry.root]!==want)store.toggleRepoExpanded(entry.root);
                      }
                    });
                  }
                  return <View testID={'machine-group-'+machineId} class="gap-1">
                    <If when={!!query()}>
                      <View class="flex-row items-center justify-between gap-2 px-2 pt-1">
                        <Text class={`${typeClass.caption} font-semibold text-muted-foreground`}
                          style={{minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
                          {machine().name}
                        </Text>
                        <If when={!machine().isLocal}>
                          <View testID={'peer-link-badge-'+machineId} class={'px-2 rounded '+peerLinkBadgeMeta(machine().linkMode,machine().online).bg} style={{flexShrink:0}}>
                            <Text class={`${typeClass.micro} font-medium ${peerLinkBadgeMeta(machine().linkMode,machine().online).text}`}>
                              {peerLinkBadgeMeta(machine().linkMode,machine().online).label}
                            </Text>
                          </View>
                        </If>
                      </View>
                    </If>
                    <If when={machine().repos.length===0}>
                      <Text class={`${layoutSpace.rowPad} ${captionClass}`}>
                        {machine().isLocal?'暂无本地仓库':(!machine().online?'离线未缓存仓库':'暂无可访问仓库')}
                      </Text>
                    </If>
                    <If when={machine().repos.length>0}>
                      <Accordion multiple value={openMachineRepoRoots()} class="gap-1"
                        onChange={e=>handleMachineRepoAccordionChange(e.value)}>
                        <Each of={machine().repos} key={entry=>entry.root}>
                          {repoEntry=>{
                            const store=()=>machine().store;
                            const root=repoEntry().root;
                            const repoOpen=()=>!!query() || !!store().expandedRepos()[root];
                            const meta=()=>store().repoFor(root);
                            const isCurRepo=()=>isActiveMachine() && store().activeRepo()===root;
                            const canCreate=()=>machine().online;
                            const patchableReqs=computed(()=>{
                              const set=new Set<string>();
                              for(const t of store().snapshots()[root]?.tasks??[]){
                                if(t.artifact || t.dir)set.add(t.requirement);
                              }
                              return set;
                            });
                            const repoLabelContent=()=><>
                              <View style={{flexShrink:0}}><Glyph name="folder" size={14} tone={isCurRepo()?'default':'muted'}/></View>
                              <Text class="flex-1 text-foreground"
                                tooltip={tooltip(root+(meta()?.branch?' ('+meta()!.branch+')':''))}
                                style={{...typeScale.label,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis',fontWeight:isCurRepo()?600:500}}>
                                {repoEntry().displayName}
                              </Text>
                              <If when={meta()?.branch}>
                                {br=><Text class={`${typeClass.micro} text-muted-foreground`} style={{flexShrink:0,maxWidth:84,numberOfLines:1,textOverflow:'ellipsis'}}>{br()}</Text>}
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
                                    <AccordionTrigger accessibilityLabel={repoEntry().displayName}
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
                                <AccordionPanel reveal revealSpring={spring.fluid} accessibilityLabel={repoEntry().displayName}>
                                  {(()=>{
                                    const archiveKey=machineId+'\0'+root;
                                    const splitReqs=computed(()=>splitRepoArchive(repoEntry().reqs,!!query()));
                                    const selectedInRepo=()=>isActiveMachine() && store().activeRepo()===root?store().requirement():'';
                                    const archiveOpen=()=>isRepoArchiveOpen(archiveKey,splitReqs().archived,selectedInRepo());
                                    const renderFedSession=(item:()=>Requirement)=>{
                                      const title=()=>item().goal?.trim()||'未命名会话';
                                      const tone=()=>reqStatusTone(item().state);
                                      const pulse=()=>isRequirementPulsing(item().state);
                                      const selected=()=>isActiveMachine() && store().activeRepo()===root && store().requirement()===item().id;
                                      const inline=()=>requirementInlineStatus(item());
                                      const handedOff=()=>isRequirementHandedOff(item());
                                      const canPatch=()=>!!item().candidate || patchableReqs().has(item().id);
                                      const row=()=><Button testID={'fed-req-'+machineId+'-'+item().id}
                                        accessibilityLabel={title()}
                                        selected={selected()}
                                        onPress={sessionPress(()=>{hapticSelection();p.onCloseDrawer();void peerStore.selectMachineRequirement(machineId,root,item().id);})}
                                        class={'flex-row items-center gap-2 px-2 py-1 rounded-lg hover:bg-muted/80 active:bg-accent selected:bg-accent '+focusRingClass}
                                        activeStyle={pressScale()}
                                        style={{minWidth:0,minHeight:34,...pressTransition()}}>
                                        <View style={{flexShrink:0}}><StatusDot tone={tone()} pulse={pulse()}/></View>
                                        <Text class="flex-1 text-foreground"
                                          style={{...typeScale.label,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis',fontWeight:selected()?600:500}}>
                                          {title()}
                                        </Text>
                                        <If when={inline()}>
                                          {st=><Text class="text-muted-foreground" style={{...chatType.meta,flexShrink:0,numberOfLines:1}}>{st()}</Text>}
                                        </If>
                                      </Button>;
                                      return <AppContextMenu minWidth={196} trigger={row()}>
                                        <AppMenuItem size="sm" icon="chat" label="打开会话"
                                          onSelect={()=>{p.onCloseDrawer();void peerStore.selectMachineRequirement(machineId,root,item().id);}}/>
                                        <If when={machine().online && targets().length>0 && !handedOff()}>
                                          <>
                                            <AppMenuSeparator/>
                                            <AppMenuItem size="sm" icon="remote" label="迁移会话"
                                              onSelect={()=>peerStore.openHandoffDialog({mode:'transfer',sourcePcId:machineId,root,requirement:item().id,candidate:item().candidate})}/>
                                            <If when={!item().readOnly}>
                                              <AppMenuItem size="sm" icon="branch" disabled={!canPatch()} label="仅投递补丁"
                                                onSelect={()=>peerStore.openHandoffDialog({mode:'patch',sourcePcId:machineId,root,requirement:item().id,candidate:item().candidate})}/>
                                            </If>
                                          </>
                                        </If>
                                        <If when={handedOff() && machine().online}>
                                          <>
                                            <AppMenuSeparator/>
                                            <AppMenuItem size="sm" icon="reuse" label={machine().isLocal?'迁回本机':'迁回当前 PC'}
                                              onSelect={()=>void store().reclaimSession(root,item().id)}/>
                                          </>
                                        </If>
                                        <If when={!store().readOnly() && !handedOff()}>
                                          <>
                                            <AppMenuSeparator/>
                                            <AppMenuItem disabled={store().busy(root,item().id)} size="sm" icon="edit" label="重命名会话"
                                              onSelect={()=>void store().manage(root,item().id,'rename')}/>
                                            <AppMenuSeparator/>
                                            <AppMenuItem disabled={store().busy(root,item().id)} size="sm" icon="trash" label="删除会话" danger
                                              onSelect={()=>void store().manage(root,item().id,'delete')}/>
                                          </>
                                        </If>
                                      </AppContextMenu>;
                                    };
                                    return <View class="pl-3 pt-1 gap-1">
                                      <Each of={splitReqs().visible} key={item=>item.id}>
                                        {renderFedSession}
                                      </Each>
                                      <If when={splitReqs().archived.length>0}>
                                        <Button accessibilityLabel={'历史归档 ('+splitReqs().archived.length+')'}
                                          expanded={archiveOpen()}
                                          onPress={sessionPress(()=>{
                                            hapticSelection();
                                            toggleRepoArchive(archiveKey,archiveOpen(),splitReqs().archived,selectedInRepo());
                                          })}
                                          class={'w-full flex-row items-center gap-2 px-2 py-1 rounded-lg bg-transparent hover:bg-muted/80 active:bg-accent '+focusRingClass}
                                          activeStyle={pressScale()}
                                          style={{minWidth:0,minHeight:30,...pressTransition()}}>
                                          <View style={chevronStyle(archiveOpen())}><Glyph name="chevronRight" size={11} tone="muted"/></View>
                                          <Text class={`${typeClass.caption} font-medium text-muted-foreground`}
                                            style={{...tabular,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
                                            {'历史归档 ('+splitReqs().archived.length+')'}
                                          </Text>
                                        </Button>
                                        <Collapsible open={archiveOpen()} reveal={!reduceMotion()} revealSpring={spring.fluid} content={
                                          <View class="gap-1">
                                            <Each of={splitReqs().archived} key={item=>item.id}>
                                              {renderFedSession}
                                            </Each>
                                          </View>
                                        }/>
                                      </If>
                                    </View>;
                                  })()}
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
                  <If when={!query() && inbox().length>0}>
                    <View testID="cross-pc-inbox" class={`rounded-[10px] bg-card ${layoutSpace.rowPad} border border-border`}>
                      <Accordion multiple value={peerStore.inboxExpanded()?['cross-pc-inbox']:[]}
                        onChange={e=>peerStore.setInboxExpanded(e.value.includes('cross-pc-inbox'))}>
                        <AccordionItem value="cross-pc-inbox">
                          <AccordionHeader>
                            <AccordionTrigger accessibilityLabel="跨机待办"
                              class={'w-full flex-row items-center justify-between gap-2 py-1 rounded-md '+focusRingClass}>
                              <View class="flex-row items-center gap-2">
                                <StatusDot tone="warning"/>
                                <Text class={`${typeClass.caption} font-semibold text-foreground`}>跨机待办</Text>
                              </View>
                              <View class="flex-row items-center gap-2">
                                <View class="px-2 rounded-full bg-muted/85">
                                  <Text class={`${typeClass.micro} font-semibold text-foreground`}>{String(inbox().length)}</Text>
                                </View>
                                <View style={chevronStyle(peerStore.inboxExpanded())}>
                                  <Glyph name="chevronRight" size={12} tone="muted"/>
                                </View>
                              </View>
                            </AccordionTrigger>
                          </AccordionHeader>
                          <AccordionPanel reveal revealSpring={spring.fluid} accessibilityLabel="跨机待办">
                            <View class="pt-2 gap-1">
                              <Each of={inbox()} key={item=>item.key}>
                                {item=><Button testID={'inbox-item-'+item().pcId+'-'+item().requirementId}
                                  accessibilityLabel={item().title+' - '+item().pcName+' - '+item().badge}
                                  onPress={sessionPress(()=>{hapticSelection();p.onCloseDrawer();void peerStore.selectMachineRequirement(item().pcId,item().root,item().requirementId);})}
                                  class={'flex-row items-center gap-2 px-2 py-1 rounded-lg bg-transparent hover:bg-muted/65 active:bg-accent '+focusRingClass}
                                  activeStyle={pressScale()}
                                  style={{minWidth:0,...pressTransition()}}>
                                  <View style={{flexShrink:0}}><StatusDot tone={item().tone}/></View>
                                  <View class="flex-1" style={{minWidth:0}}>
                                    <Text class={`${typeClass.caption} font-medium text-foreground`} style={{minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
                                      {item().title}
                                    </Text>
                                    <Text class={`${typeClass.micro} text-muted-foreground`} style={{minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
                                      {item().pcName+' / '+item().repoName}
                                    </Text>
                                  </View>
                                  <View class="px-2 rounded bg-muted/80" style={{flexShrink:0}}>
                                    <Text class={`${typeClass.micro} font-medium text-muted-foreground`}>{item().badge}</Text>
                                  </View>
                                </Button>}
                              </Each>
                            </View>
                          </AccordionPanel>
                        </AccordionItem>
                      </Accordion>
                    </View>
                  </If>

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
                              <View testID={'peer-link-badge-'+machineId} class={'px-2 rounded '+linkBadge().bg} style={{flexShrink:0}}>
                                <Text class={`${typeClass.micro} font-medium ${linkBadge().text}`}>{linkBadge().label}</Text>
                              </View>
                            </If>
                            <If when={machine().running>0}>
                              <Text class={`${typeClass.micro} font-semibold text-primary`} style={{...tabular,flexShrink:0}}>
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
                    <View class="py-6 items-center">
                      <Text class={captionClass}>无匹配结果</Text>
                    </View>
                  </If>
                </View>;
              }}
            </If>

            <If when={phone() && visibleRepos().length>0}>
              <Accordion multiple value={openRepoRoots()} class={layoutSpace.cardGap}
                onChange={e=>handleRepoAccordionChange(e.value)}>
                <Each of={visibleRepos()} key={repo=>repo.root}>
                  {repo=>{
                    const root=repo().root;
                    const name=()=>repoDisplayName(root);
                    const expanded=()=>!!query() || !!r().expandedRepos()[root];
                    const repoMeta=()=><>
                      <Text class="flex-1 text-foreground" style={{...chatType.role,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>{name()}</Text>
                      <If when={repoTransientStatus(root)}>
                        {status=><Text class={captionClass} style={{flexShrink:0,numberOfLines:1}}>{status()}</Text>}
                      </If>
                    </>;
                    return <If when={repo().reqs.length>0} else={
                      <View class="flex-row items-center gap-1 px-2 py-1" style={mobileMinimalCardSurface({radius:20,shadow:false})}>
                        <Button accessibilityLabel={name()} accessibilityHint={r().repoFor(root)?.branch}
                          onPress={()=>openNewReq(root)}
                          class={sidebarListRowClass('empty-repo',{mobile:isMobile,compact:true})}
                          activeStyle={pressScale()}
                          style={{minWidth:0,minHeight:44,...pressTransition()}}>
                          <View accessible={false} class="w-4 items-center justify-center" style={{flexShrink:0}}>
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
                              <View accessible={false} class="w-4 items-center justify-center" style={chevronStyle(expanded())}>
                                <Glyph name="chevronRight" size={12} tone="muted"/>
                              </View>
                              {repoMeta()}
                            </AccordionTrigger>
                            <IconButton size="sm" touch icon="plus" label={'在 '+name()+' 新建会话'} onPress={()=>openNewReq(root)}/>
                          </AccordionHeader>
                          <AccordionPanel reveal revealSpring={spring.fluid} accessibilityLabel={name()}>
                            {(()=>{
                              const archiveKey=()=>(r().peerId || 'local')+'\0'+root;
                              const splitReqs=computed(()=>splitRepoArchive(repo().reqs,!!query()));
                              const selectedInRepo=()=>r().activeRepo()===root?r().requirement():'';
                              const archiveOpen=()=>isRepoArchiveOpen(archiveKey(),splitReqs().archived,selectedInRepo());
                              const renderPhoneSession=(item:()=>Requirement)=>{
                                const title=()=>item().goal?.trim()||'未命名会话';
                                const status=()=>requirementStatus(root,item());
                                const tone=()=>reqStatusTone(item().state);
                                const row=()=>mobileSessionRow(root,item,()=>requirementBusyStatus(root,item()) || requirementInlineStatus(item()));
                                return <AppContextMenu trigger={row()}>
                                  <>
                                    <View class={`${layoutSpace.rowPad} ${layoutSpace.tightGap}`}>
                                      <Text class={`${typeClass.heading} text-foreground`}>{title()}</Text>
                                      <View class="flex-row items-center gap-2">
                                        <View style={{flexShrink:0}}><StatusDot tone={tone()} pulse={isRequirementPulsing(item().state)}/></View>
                                        <Text class={`${typeClass.label} text-muted-foreground`}>{status()}</Text>
                                      </View>
                                    </View>
                                    <AppMenuSeparator/>
                                    <AppMenuItem size="sm" icon="chat" label="打开会话" onSelect={()=>openRepoReq(root,item().id)}/>
                                    <If when={!r().readOnly()}>
                                      <>
                                        <AppMenuSeparator/>
                                        <AppMenuItem disabled={r().busy(root,item().id)} size="sm" icon="edit" label="重命名会话" onSelect={()=>void r().manage(root,item().id,'rename')}/>
                                        <AppMenuSeparator/>
                                        <AppMenuItem disabled={r().busy(root,item().id)} size="sm" icon="trash" label="删除会话" danger onSelect={()=>void r().manage(root,item().id,'delete')}/>
                                      </>
                                    </If>
                                  </>
                                </AppContextMenu>;
                              };
                              return <View class="ml-4 pl-2 py-1 gap-1">
                                <Each of={splitReqs().visible} key={item=>item.id}>
                                  {renderPhoneSession}
                                </Each>
                                <If when={splitReqs().archived.length>0}>
                                  <Button accessibilityLabel={'历史归档 ('+splitReqs().archived.length+')'}
                                    expanded={archiveOpen()}
                                    onPress={sessionPress(()=>{
                                      hapticSelection();
                                      toggleRepoArchive(archiveKey(),archiveOpen(),splitReqs().archived,selectedInRepo());
                                    })}
                                    class={`flex-row items-center ${layoutSpace.inlineGap} px-2 py-2 rounded-[10px] bg-transparent ${focusRingClass}`}
                                    activeStyle={pressScale()}
                                    style={{minWidth:0,minHeight:mobileTouchSize()??44,...pressTransition()}}>
                                    <View style={chevronStyle(archiveOpen())}><Glyph name="chevronRight" size={12} tone="muted"/></View>
                                    <Text class={`${typeClass.caption} font-medium text-muted-foreground`}
                                      style={{...tabular,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
                                      {'历史归档 ('+splitReqs().archived.length+')'}
                                    </Text>
                                  </Button>
                                  <Collapsible open={archiveOpen()} reveal={!reduceMotion()} revealSpring={spring.fluid} content={
                                    <View class="gap-1">
                                      <Each of={splitReqs().archived} key={item=>item.id}>
                                        {renderPhoneSession}
                                      </Each>
                                    </View>
                                  }/>
                                </If>
                              </View>;
                            })()}
                          </AccordionPanel>
                        </View>
                      </AccordionItem>
                    </If>;
                  }}
                </Each>
              </Accordion>
            </If>
            <If when={!federated() && !phone() && visibleRepos().length>0}>
              <Accordion multiple value={openRepoRoots()} class="gap-1"
                onChange={e=>handleRepoAccordionChange(e.value)}>
                <Each of={visibleRepos()} key={repo=>repo.root}>
                  {repo=>{
                    const root=repo().root;
                    const name=()=>repoDisplayName(root);
                    const meta=()=>r().repoFor(root);
                    const isCurrent=()=>r().activeRepo()===root;
                    const expanded=()=>!!query() || !!r().expandedRepos()[root];
                    const rowHeight=isMobile?44:36;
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
                      <View style={{flexShrink:0}}><Glyph name="folder" size={15} tone={isCurrent()?'default':'muted'}/></View>
                      <Text class="flex-1 text-foreground"
                        tooltip={tooltip(root+(meta()?.branch?' ('+meta()!.branch+')':''))}
                        style={{...typeScale.label,flexShrink:1,minWidth:0,numberOfLines:1,textOverflow:'ellipsis',fontWeight:isCurrent()?600:500}}>
                        {name()}
                      </Text>
                      <If when={repoTransientStatus(root)}>
                        {status=><Text class={captionClass} style={{flexShrink:0,numberOfLines:1}}>{status()}</Text>}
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
                            <AccordionTrigger accessibilityLabel={name()}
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
                        <AccordionPanel reveal revealSpring={spring.fluid} accessibilityLabel={name()}>
                          {(()=>{
                            const archiveKey=()=>(r().peerId || 'local')+'\0'+root;
                            const splitReqs=computed(()=>splitRepoArchive(repo().reqs,!!query()));
                            const selectedInRepo=()=>r().activeRepo()===root?r().requirement():'';
                            const archiveOpen=()=>isRepoArchiveOpen(archiveKey(),splitReqs().archived,selectedInRepo());
                            const renderLocalSession=(item:()=>Requirement)=>{
                              const rid=item().id;
                              const reqTitle=()=>item().goal?.trim()||'未命名会话';
                              const fullStatus=()=>requirementStatus(root,item());
                              const a11yLabel=()=>fullStatus()?reqTitle()+' · '+fullStatus():reqTitle();
                              const rowKey=root+'\0'+rid;
                              const reqFocused=()=>focusedReqId()===rowKey;
                              const reqTrailingStatus=()=>requirementBusyStatus(root,item()) || (reqFocused()?fullStatus():requirementInlineStatus(item()));
                              const isSel=()=>r().activeRepo()===root && r().requirement()===rid;
                              const tone=()=>reqStatusTone(item().state);
                              const row=()=><View onFocusIn={()=>focusedReqId.set(rowKey)} onFocusOut={()=>{if(focusedReqId()===rowKey)focusedReqId.set(null);}}>
                                {isMobile?mobileSessionRow(root,item,reqTrailingStatus):<Button accessibilityLabel={a11yLabel()} selected={isSel()}
                                  tooltip={tooltip(a11yLabel())}
                                  onPress={sessionPress(()=>openRepoReq(root,rid))}
                                  class={sidebarListRowClass('session',{mobile:isMobile,compact:false})}
                                  activeStyle={pressScale()}
                                  style={{minWidth:0,minHeight:rowHeight,...pressTransition()}}>
                                  <View testID={'sidebar-req-dot-'+rid+'-'+tone()} style={{flexShrink:0}}>
                                    <StatusDot tone={tone()} pulse={isRequirementPulsing(item().state)}/>
                                  </View>
                                  <Text class="flex-1 text-foreground"
                                    style={{...typeScale.label,flexShrink:1,minWidth:0,numberOfLines:1,textOverflow:'ellipsis',fontWeight:isSel()?600:500}}>
                                    {reqTitle()}
                                  </Text>
                                  <If when={reqTrailingStatus()}>
                                    {status=><Text class="text-muted-foreground" style={{...chatType.meta,flexShrink:0,numberOfLines:1}}>{status()}</Text>}
                                  </If>
                                </Button>}
                              </View>;
                              return <If when={!r().readOnly()} else={row()}>
                                <AppContextMenu minWidth={platform.desktop?112:172} trigger={row()}>
                                  <AppMenuItem disabled={r().busy(root,rid)} size="sm" icon="edit" label={platform.desktop?'重命名':'重命名会话'}
                                    accessibilityLabel="重命名会话" onSelect={()=>void r().manage(root,rid,'rename')}/>
                                  <If when={!platform.desktop}><AppMenuSeparator/></If>
                                  <AppMenuItem disabled={r().busy(root,rid)} size="sm" icon="trash" label={platform.desktop?'删除':'删除会话'} danger
                                    accessibilityLabel="删除会话" onSelect={()=>void r().manage(root,rid,'delete')}/>
                                </AppContextMenu>
                              </If>;
                            };
                            return <View class="py-1 gap-1">
                              <Each of={splitReqs().visible} key={item=>item.id}>
                                {renderLocalSession}
                              </Each>
                              <If when={splitReqs().archived.length>0}>
                                <Button accessibilityLabel={'历史归档 ('+splitReqs().archived.length+')'}
                                  expanded={archiveOpen()}
                                  onPress={sessionPress(()=>{
                                    hapticSelection();
                                    toggleRepoArchive(archiveKey(),archiveOpen(),splitReqs().archived,selectedInRepo());
                                  })}
                                  class={`w-full flex-row items-center ${layoutSpace.inlineGap} pl-5 pr-2 py-1 rounded-lg ${isMobile?'bg-transparent':'hover:bg-muted/80 active:bg-accent'} ${focusRingClass}`}
                                  activeStyle={pressScale()}
                                  style={{minWidth:0,minHeight:isMobile?(mobileTouchSize()??44):30,...pressTransition()}}>
                                  <View style={chevronStyle(archiveOpen())}><Glyph name="chevronRight" size={11} tone="muted"/></View>
                                  <Text class={`${typeClass.caption} font-medium text-muted-foreground`}
                                    style={{...tabular,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
                                    {'历史归档 ('+splitReqs().archived.length+')'}
                                  </Text>
                                </Button>
                                <Collapsible open={archiveOpen()} reveal={!reduceMotion()} revealSpring={spring.fluid} content={
                                  <View class="gap-1">
                                    <Each of={splitReqs().archived} key={item=>item.id}>
                                      {renderLocalSession}
                                    </Each>
                                  </View>
                                }/>
                              </If>
                            </View>;
                          })()}
                        </AccordionPanel>
                      </AccordionItem>
                    </If>;
                  }}
                </Each>
              </Accordion>
            </If>
            <If when={!federated() && !!query() && visibleRepos().length===0}>
              <View class="py-6 items-center">
                <Text class={captionClass}>无匹配结果</Text>
              </View>
            </If>
          </View>
        </AppScroll>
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
                <View class="flex-row items-center rounded-full overflow-hidden"
                  style={{minHeight:mobileIslandSize(),flexShrink:0,...mobileGlassIslandSurface()}}>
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
                                <View style={{flexShrink:0}}><StatusDot tone={remote().tone} pulse={remote().tone==='warning'}/></View>
                                <Text class="flex-1 text-foreground" style={{...chatType.role,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
                                  {remote().name}
                                </Text>
                              </View>
                              <Text class={`${typeClass.micro} pl-4 ${remote().tone==='danger'?'text-destructive':remote().tone==='warning'?'text-warning':'text-muted-foreground'}`}
                                style={{numberOfLines:1,textOverflow:'ellipsis'}}>
                                {remote().status}
                              </Text>
                            </View>
                            <View style={{flexShrink:0}}><Glyph name="chevronRight" size={12} tone="muted"/></View>
                          </Button>
                          <SettingsButton/>
                        </View>}
                      </If>
                    </View>
                  </If>
                  <If when={searchOpen()}>
                    <View class="flex-row items-center gap-2" style={{pointerEvents:'box-none'}}>
                      <SearchField/>
                      <View class="items-center justify-center rounded-full overflow-hidden"
                        style={{minWidth:mobileIslandSize(),minHeight:mobileIslandSize(),flexShrink:0,...mobileGlassIslandSurface()}}>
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
        <View class="flex-1 w-full items-center"
          importantForAccessibility={p.railCollapsed()?'auto':'no-hide-descendants'}
          accessibilityElementsHidden={!p.railCollapsed()}
          style={{
            flexDirection:'column',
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
