import {Animated,batch,cleanup,computed,createAnimatedValue,effect,ErrorBoundary,keyboardFrame,keymap,linkedSignal,platform,reduceMotion,safeArea,signal,Text,untracked,View,windowSize,type CompositeAnimation,type JSX,type Signal,type ViewRef} from 'nsh';
import {Button} from 'nsh/base';
import {
  Action,AppMenu,AppMenuItem,AppMenuSeparator,AppPopover,AppScroll,AppSheet,AppTab,AppTabs,Glyph,IconButton,MobileEdgeDrawer,MobileStageDepth,MotionScope,RemoteStatusPill,ResizablePanel,Spinner,SplitGroup,StatusDot,StatusHint,Toolbar,TopProgressBar,
  captionClass,chatLayout,chatType,codeFont,color,createMobileEdgeOpenResponder,createMobileStageDepth,focusRingClass,hapticSelection,headingClass,layoutSpace,
  mobileFloatingHeaderFadeTail,mobileFloatingHeaderOffset,mobileFloatingHeaderPadBottom,mobileFloatingHeaderPadTop,mobileHeaderBackdropSurface,mobileHeaderIslandSurface,mobileMinimalCardSurface,mobileTouchSize,
  pressScale,pressTransition,radius,softShadow,space,spring,springLayout,tabular,textScale,tooltip,typeClass,typeScale,type MobileStageDepthController,type SemanticTone,type SymbolName
} from '../shared/ui';
import {CoordinatorPanel,createComposerDrop,requirementStateTone,requirementStatusLabel} from './CoordinatorPanel';
import {CanvasStageStatusBar} from './components/CanvasStageStatusBar';
import {RepoComposer} from './components/RepoComposer';
import {AttachmentPreviewDialog} from './components/AttachmentPreviewDialog';
import {createWorkbenchPreviewState} from './store/mediaPlayback';
import {RepoInspector} from './components/RepoInspector';
import {RepoInspectorCanvas} from './components/RepoInspectorCanvas';
import {requirementActivity} from './components/inspectorShared';
import {RepoTerminal} from './components/RepoTerminal';
import {ToolbarTitle} from './components/ToolbarTitle';
import {RepositoryWelcomeFolder} from './components/RepositoryWelcomeFolder';
import {RepositoryLoadState} from './components/RepositoryLoadState';
import {
  isDisconnectErrorMessage,isRequirementActive,parseWorkspaceChanges,repoBasename,
  type BoardPost,type MainViewMode,type PeerRole,type RepoInfo,type RepoInspectorItem,type RepoInspectorTab,type RepoSnapshot,type RepoStore,type Requirement,type SessionBoardAttention
} from './store/repoStore';
import type {PetStore} from './store/petStore';
import {petFocusModeLabel} from '../shared/pet';
import type {RepoMemoryTab} from './store/repoMemoryStore';

export const TERMINAL_HEIGHT_STORAGE_KEY='terminal-height';
export const TERMINAL_HEIGHT_MIN=160;
export const TERMINAL_HEIGHT_MAX=800;
export const TERMINAL_WORKSPACE_MIN_HEIGHT=180;
const TERMINAL_COMPACT_MIN=120;

export function parseStoredTerminalHeight(raw:string|null):number|null{
  if(raw===null || !raw.trim())return null;
  const value=Number(raw);
  if(!Number.isFinite(value) || value<TERMINAL_COMPACT_MIN || value>TERMINAL_HEIGHT_MAX)return null;
  return Math.round(value);
}

export function clampTerminalHeight(size:number,containerHeight:number):number{
  const minH=Math.min(TERMINAL_HEIGHT_MIN,Math.max(TERMINAL_COMPACT_MIN,Math.round(containerHeight*0.3)));
  const maxH=Math.max(
    minH,
    Math.min(TERMINAL_HEIGHT_MAX,Math.round(containerHeight*0.75),Math.round(containerHeight-TERMINAL_WORKSPACE_MIN_HEIGHT))
  );
  if(!Number.isFinite(size))return minH;
  return Math.min(maxH,Math.max(minH,Math.round(size)));
}

export function resolveTerminalHeight(pref:number|null,containerHeight:number,scale=1):number{
  const fallback=Math.min(
    Math.round(320*scale),
    Math.max(TERMINAL_HEIGHT_MIN,Math.round(containerHeight*0.36))
  );
  return clampTerminalHeight(pref??fallback,containerHeight);
}

export function bindWorkbenchNavigationReset(
  repo:Pick<RepoStore,'mobile'|'activeRepo'|'requirement'|'newRequirementSeq'>,
  actions:{closeReader:()=>void;closeTerminal:()=>void}
){
  let disposed=false;
  cleanup(()=>{disposed=true;});
  effect(()=>{
    void repo.activeRepo();void repo.requirement();void repo.newRequirementSeq();
    let active=true;
    queueMicrotask(()=>{
      if(!active || disposed)return;
      actions.closeReader();
      if(repo.mobile)actions.closeTerminal();
    });
    return ()=>{active=false;};
  });
}

export function bindCanvasAutoPresent(
  repo:Pick<RepoStore,'activeRepo'|'requirement'|'snapshot'|'canvas'|'evaluateCanvasAutoPresent'>
){
  let disposed=false;
  cleanup(()=>{disposed=true;});
  effect(()=>{
    const root=repo.activeRepo();
    const currentRid=repo.requirement();
    void repo.snapshot();
    void repo.canvas.snapshotCanvases();
    queueMicrotask(()=>{
      if(disposed)return;
      if(untracked(repo.activeRepo)!==root || untracked(repo.requirement)!==currentRid)return;
      repo.evaluateCanvasAutoPresent({root,requirement:currentRid});
    });
  });
}

export function createLastInspectorTab(repo:Pick<RepoStore,'activeRepo'|'requirement'|'activeInspector'>){
  let lastKey='';
  let lastTab:RepoInspectorTab='tasks';
  return linkedSignal<RepoInspectorTab>(()=>{
    const key=repo.activeRepo()+'\0'+repo.requirement();
    if(key!==lastKey){
      lastKey=key;
      lastTab='tasks';
    }
    const kind=repo.activeInspector()?.kind;
    if(kind)lastTab=kind;
    return lastTab;
  });
}

export type MobileSessionActions={
  canHandoff:()=>boolean;
  openHandoff:()=>void;
  isHandedOff:()=>boolean;
};

export type DesktopTopbarItem='repoMemory'|'terminal'|'sessionAction'|'remoteStatus'|'more'|'inspector';
export type DesktopMoreMenuItem='source'|'terminal'|'retro';
export type MobileActionsIslandItem='inspector'|'more';
export type MobileMoreMenuItem='repoMemory'|'terminal'|'handoff';

export type WorkbenchTopbarRepo={
  mobile:boolean;
  repo:()=>RepoInfo|null|undefined;
  selectedRequirement:()=>Requirement|null|undefined;
  requirement:()=>string;
  snapshot:()=>RepoSnapshot|null|undefined;
  peerRole:()=>PeerRole;
  activeInspector:()=>RepoInspectorItem|null;
  mainView?:()=>MainViewMode;
  hasSessionCanvases?:()=>boolean;
  sessionAttention:()=>SessionBoardAttention;
};

export function createWorkbenchTopbarState(options:{
  repo:WorkbenchTopbarRepo;
  compact:()=>boolean;
  terminalOpen:()=>boolean;
  canTerminal?:()=>boolean;
  hasOpenRetro?:()=>boolean;
  hasOpenRepoMemory?:()=>boolean;
  hasRemoteStatus?:()=>boolean;
  hasSessionToolbarAction?:()=>boolean;
  mobileSessionActions?:MobileSessionActions;
}){
  const r=options.repo;
  const repo=()=>r.repo();
  const req=()=>r.selectedRequirement();
  const rid=()=>r.requirement();
  const canTerminal=options.canTerminal??computed(()=>platform.os!=='web' && !!repo() && r.peerRole()==='owner');
  const canRetro=computed(()=>{
    const cur=req();
    if(!cur || isRequirementActive(cur.state) || isRequirementActive(cur.executionState))return false;
    const id=rid();
    const snap=r.snapshot();
    return (snap?.tasks??[]).some(t=>t.requirement===id) || (snap?.messages??[]).some(m=>m.requirement===id);
  });
  const visibleInspector=computed(()=>{
    const item=r.activeInspector();
    if(!item)return null;
    if(!rid()){
      return !r.mobile && item.kind==='source'?item:null;
    }
    return item;
  });
  const pendingMemoryCount=computed(()=>Math.max(0,Math.trunc(r.snapshot()?.pendingMemoryCount??0)));
  const pendingMemoryBadge=computed(()=>{
    const count=pendingMemoryCount();
    if(count<=0)return undefined;
    return count>99?'99+':count;
  });

  const showDesktopRepoMemory=computed(()=>!r.mobile && !!repo() && !!options.hasOpenRepoMemory?.());
  const showDesktopSource=computed(()=>!r.mobile && !!repo());
  const showDesktopMoreTerminal=computed(()=>!r.mobile && options.compact() && canTerminal());
  const showDesktopRetro=computed(()=>!r.mobile && canRetro() && !!options.hasOpenRetro?.());
  const showDesktopMore=computed(()=>showDesktopSource() || showDesktopMoreTerminal() || showDesktopRetro());
  const showDesktopInspector=computed(()=>!r.mobile && !!repo() && !!rid());
  const desktopMoreSelected=computed(()=>(showDesktopMoreTerminal() && options.terminalOpen()) || r.activeInspector()?.kind==='source');
  const inCanvasMainView=computed(()=>r.mainView?.()==='canvas');
  const showMainViewSwitch=computed(()=>
    !!repo()
    && !!rid()
    && !options.terminalOpen()
    && (!!r.hasSessionCanvases?.() || inCanvasMainView())
  );

  const showMobileInspector=computed(()=>!!repo() && !!rid() && !options.terminalOpen());
  const showMobileRepoMemory=computed(()=>!options.terminalOpen() && !!repo() && !!options.hasOpenRepoMemory?.());
  const showMobileTerminal=computed(()=>!options.terminalOpen() && canTerminal());
  const showHandoff=computed(()=>!options.terminalOpen() && !!options.mobileSessionActions?.canHandoff());
  const hasHeavyMobileMenuItems=computed(()=>showMobileTerminal() || showHandoff());
  const showMobileMore=computed(()=>showMobileRepoMemory() || hasHeavyMobileMenuItems());
  const showMobileActionsIsland=computed(()=>showMobileInspector() || showMobileMore());
  const handoffWarning=computed(()=>showHandoff() && !!options.mobileSessionActions?.isHandedOff());

  const inspectorAttentionDot=computed<SemanticTone|undefined>(()=>{
    const att=r.sessionAttention();
    if(!att.hasAttention || !att.tone)return undefined;
    if(visibleInspector()?.kind==='board')return undefined;
    return att.tone;
  });
  const mobileMoreDot=computed<SemanticTone|undefined>(()=>{
    if(handoffWarning() || (showMobileRepoMemory() && pendingMemoryCount()>0))return 'warning';
    return undefined;
  });

  const desktopTopbarItems=computed<DesktopTopbarItem[]>(()=>{
    if(r.mobile)return [];
    const items:DesktopTopbarItem[]=[];
    if(options.compact()){
      if(options.hasRemoteStatus?.())items.push('remoteStatus');
      if(options.hasSessionToolbarAction?.())items.push('sessionAction');
      if(showDesktopRepoMemory())items.push('repoMemory');
      if(showDesktopMore())items.push('more');
      if(showDesktopInspector())items.push('inspector');
    }else{
      if(showDesktopRepoMemory())items.push('repoMemory');
      if(canTerminal())items.push('terminal');
      if(options.hasSessionToolbarAction?.())items.push('sessionAction');
      if(options.hasRemoteStatus?.())items.push('remoteStatus');
      if(showDesktopMore())items.push('more');
      if(showDesktopInspector())items.push('inspector');
    }
    return items;
  });

  const desktopMoreItems=computed<DesktopMoreMenuItem[]>(()=>{
    if(r.mobile)return [];
    const items:DesktopMoreMenuItem[]=[];
    if(showDesktopSource())items.push('source');
    if(showDesktopMoreTerminal())items.push('terminal');
    if(showDesktopRetro())items.push('retro');
    return items;
  });

  const mobileActionsIslandItems=computed<MobileActionsIslandItem[]>(()=>{
    if(!r.mobile)return [];
    const items:MobileActionsIslandItem[]=[];
    if(showMobileInspector())items.push('inspector');
    if(showMobileMore())items.push('more');
    return items;
  });

  const mobileMoreItems=computed<MobileMoreMenuItem[]>(()=>{
    if(!r.mobile)return [];
    const items:MobileMoreMenuItem[]=[];
    if(showMobileRepoMemory())items.push('repoMemory');
    if(showMobileTerminal())items.push('terminal');
    if(showHandoff())items.push('handoff');
    return items;
  });

  return {
    canTerminal,canRetro,visibleInspector,pendingMemoryCount,pendingMemoryBadge,
    showDesktopRepoMemory,showDesktopSource,showDesktopMoreTerminal,showDesktopRetro,showDesktopMore,showDesktopInspector,desktopMoreSelected,
    inCanvasMainView,showMainViewSwitch,
    showMobileInspector,showMobileRepoMemory,showMobileTerminal,showHandoff,hasHeavyMobileMenuItems,showMobileMore,showMobileActionsIsland,handoffWarning,
    inspectorAttentionDot,mobileMoreDot,
    desktopTopbarItems,desktopMoreItems,mobileActionsIslandItems,mobileMoreItems
  };
}

export function RepositoryWorkbench(p:{
  repo:RepoStore;
  compact:()=>boolean;
  canDock:()=>boolean;
  showRail:()=>boolean;
  mobileDrawerOpen?:()=>boolean;
  leftDrawerProgress?:()=>number;
  mobileStageDepth?:MobileStageDepthController;
  mobileModalOpen?:()=>boolean;
  mobileMoreOpen?:Signal<boolean>;
  mobileAgentSheetOpen?:Signal<boolean>;
  mobileOptionsSheetOpen?:Signal<boolean>;
  mobileSessionActions?:MobileSessionActions;
  onMobilePreviewChange?:(open:boolean)=>void;
  reading?:Signal<boolean>;
  terminalOpen?:()=>boolean;
  onTerminalOpenChange?:(open:boolean)=>void;
  terminalHeight:()=>number|null;
  onTerminalHeightChange:(height:number|null)=>void;
  inspectorWidth:()=>number;
  onInspectorWidthChange:(width:number|null)=>void;
  middleMin:()=>number;
  autoFocusBlocked?:()=>boolean;
  onToggleRail:()=>void;
  onOpenRetro?:()=>void;
  onOpenRepoMemory?:(opts?:{tab?:RepoMemoryTab})=>void;
  onPromoteToMemory?:(post:BoardPost)=>void;
  repoMemoryOpen?:()=>boolean;
  remoteStatus?:()=>{name:string;status:string;tone:SemanticTone};
  onRemoteSettings?:()=>void;
  sessionToolbarAction?:()=>JSX.Element;
  gutter?:()=>number;
  pet?:PetStore;
  petStageOrigin?:()=>{x:number;y:number};
}){
  const r=p.repo;
  const repo=()=>r.repo();
  const localChangeCount=computed(()=>parseWorkspaceChanges(repo()).length);
  const req=()=>r.selectedRequirement();
  const rid=()=>r.requirement();
  const canTerminal=computed(()=>platform.os!=='web' && !!repo() && r.peerRole()==='owner');
  const terminalSupported=computed(()=>platform.os!=='web' && r.peerRole()==='owner' && (!!repo() || (!!r.activeRepo() && r.repoLoading(r.activeRepo()))));
  const localTerminalOpen=linkedSignal(()=>{
    if(!terminalSupported())return false;
    if(r.mobile){
      void r.activeRepo();void rid();void r.newRequirementSeq();
    }
    return false;
  });
  const terminalOpen=()=>p.terminalOpen?p.terminalOpen():localTerminalOpen();
  function setTerminalOpen(open:boolean){
    if(p.onTerminalOpenChange)p.onTerminalOpenChange(open);
    else localTerminalOpen.set(open);
  }
  const terminalActive=computed(()=>canTerminal() && terminalOpen());
  const desktopTerminalOpen=computed(()=>!r.mobile && terminalActive());
  const topbar=createWorkbenchTopbarState({
    repo:r,
    compact:p.compact,
    terminalOpen,
    canTerminal,
    hasOpenRetro:()=>!!p.onOpenRetro,
    hasOpenRepoMemory:()=>!!p.onOpenRepoMemory,
    hasRemoteStatus:()=>!!p.remoteStatus?.(),
    hasSessionToolbarAction:()=>!!p.sessionToolbarAction,
    mobileSessionActions:p.mobileSessionActions
  });
  const visibleInspector=topbar.visibleInspector;
  const canRetro=topbar.canRetro;
  const pendingMemoryCount=topbar.pendingMemoryCount;
  const pendingMemoryBadge=topbar.pendingMemoryBadge;
  const inspectorAttentionDot=topbar.inspectorAttentionDot;
  const mobileMoreDot=topbar.mobileMoreDot;
  const showMore=topbar.showMobileMore;
  const mobileAgentSheetOpen=r.mobile?p.mobileAgentSheetOpen:undefined;
  const mobileOptionsSheetOpen=r.mobile?p.mobileOptionsSheetOpen:undefined;
  let prevHasInspector=untracked(()=>!!visibleInspector());
  let prevDiffExpanded=untracked(()=>r.diffExpanded());
  const inspectorOpenSeq=computed<number>((prev:number|undefined)=>{
    const current=prev??0;
    const hasInspector=!!visibleInspector();
    const diffExpanded=r.diffExpanded();
    const opened=(!prevHasInspector && hasInspector) || (!prevDiffExpanded && diffExpanded);
    prevHasInspector=hasInspector;
    prevDiffExpanded=diffExpanded;
    return !r.mobile && opened?current+1:current;
  });
  const terminalMaximized=linkedSignal(()=>{
    void desktopTerminalOpen();
    void inspectorOpenSeq();
    return false;
  });
  const desktopTerminalMaximized=computed(()=>desktopTerminalOpen() && terminalMaximized());
  const desktopTerminalDrawer=computed(()=>desktopTerminalOpen() && !terminalMaximized());
  const mobileTerminalOpen=computed(()=>r.mobile && terminalActive());
  const terminalMounted=computed<boolean>((prev:boolean|undefined)=>Boolean(prev || terminalActive()));
  const workspaceHeight=signal(0);
  const containerHeight=()=>workspaceHeight() || Math.max(360,windowSize().height);
  const terminalMinHeight=()=>clampTerminalHeight(0,containerHeight());
  const terminalMaxHeight=()=>clampTerminalHeight(TERMINAL_HEIGHT_MAX,containerHeight());
  const resolvedTerminalHeight=()=>resolveTerminalHeight(p.terminalHeight(),containerHeight(),textScale());
  function openTerminal(){
    if(!canTerminal())return;
    batch(()=>{
      if(r.mobile)r.closeInspector();
      setTerminalOpen(true);
    });
  }
  function closeTerminalView(){
    batch(()=>{
      terminalMaximized.set(false);
      setTerminalOpen(false);
    });
  }
  const canDock=p.canDock;
  const isWideDiff=()=>!mobileTerminalOpen() && canDock() && r.diffExpanded() && visibleInspector()?.kind==='diff';
  const inCanvasStage=computed(()=>!!repo() && !!rid() && !mobileTerminalOpen() && !isWideDiff() && r.mainView()==='canvas');
  const inspectorSheetOpen=computed(()=>!!repo() && !mobileTerminalOpen() && !desktopTerminalMaximized() && !isWideDiff() && !canDock() && !!visibleInspector());
  const lastInspectorTab=createLastInspectorTab(r);
  bindCanvasAutoPresent(r);
  const baseMotionActive=()=>(canDock() || !visibleInspector()) && !(r.mobile && !!p.mobileDrawerOpen?.()) && !mobileTerminalOpen() && !desktopTerminalMaximized();
  const dockEligible=computed(()=>!!repo() && !mobileTerminalOpen() && canDock() && !isWideDiff());
  const showDock=computed(()=>dockEligible() && !!visibleInspector());
  const inspectorWidth=p.inspectorWidth;
  const dockPanelVisible=signal(untracked(showDock));
  const dockExpanded=signal(untracked(showDock));
  const dockContentMounted=signal(untracked(showDock));
  const dockOpacity=createAnimatedValue(untracked(showDock)?1:0);
  const dockShift=createAnimatedValue(0);
  let dockOpenTimer:ReturnType<typeof setTimeout>|undefined;
  let dockCloseTimer:ReturnType<typeof setTimeout>|undefined;
  let dockAnim:CompositeAnimation|undefined;
  let lastDockOpen=untracked(showDock);
  let lastDockSession=untracked(()=>r.activeRepo()+'\0'+rid());
  let lastDockAnimSeq=untracked(()=>r.inspectorAnimatedSeq());
  function clearDockTimers(){
    if(dockOpenTimer!==undefined){clearTimeout(dockOpenTimer);dockOpenTimer=undefined;}
    if(dockCloseTimer!==undefined){clearTimeout(dockCloseTimer);dockCloseTimer=undefined;}
    dockAnim?.stop();
    dockAnim=undefined;
  }
  let dockDisposed=false;
  let dockSyncSeq=0;
  cleanup(()=>{dockDisposed=true;dockSyncSeq++;clearDockTimers();});
  effect(()=>{
    const open=showDock();
    const eligible=dockEligible();
    const session=r.activeRepo()+'\0'+rid();
    const animSeq=r.inspectorAnimatedSeq();
    const reduced=reduceMotion();
    const seq=++dockSyncSeq;
    queueMicrotask(()=>{
      if(dockDisposed || seq!==dockSyncSeq)return;
      const sessionSwitched=session!==lastDockSession;
      const explicitToggle=animSeq!==lastDockAnimSeq;
      lastDockSession=session;
      lastDockAnimSeq=animSeq;
      if(open===lastDockOpen && (open || !untracked(dockPanelVisible)))return;
      lastDockOpen=open;
      clearDockTimers();
      if(reduced || !eligible || sessionSwitched || !explicitToggle){
        batch(()=>{
          dockExpanded.set(open);
          dockPanelVisible.set(open);
          dockContentMounted.set(open);
        });
        dockOpacity.set(open?1:0);
        dockShift.set(0);
        return;
      }
      if(open){
        if(untracked(dockPanelVisible)){
          springLayout('fluid');
          batch(()=>{dockContentMounted.set(true);dockExpanded.set(true);});
          dockAnim=Animated.parallel([
            Animated.timing(dockOpacity,{toValue:1,duration:160,easing:'easeOut'}),
            Animated.spring(dockShift,{toValue:0,...spring.fluid})
          ]);
          void dockAnim.start();
        }else{
          dockOpacity.set(0);
          dockShift.set(20);
          batch(()=>{
            dockPanelVisible.set(true);
            dockContentMounted.set(true);
            dockExpanded.set(false);
          });
          dockOpenTimer=setTimeout(()=>{
            dockOpenTimer=undefined;
            if(dockDisposed || !untracked(showDock))return;
            springLayout('fluid');
            dockExpanded.set(true);
            dockAnim=Animated.parallel([
              Animated.timing(dockOpacity,{toValue:1,duration:160,easing:'easeOut'}),
              Animated.spring(dockShift,{toValue:0,...spring.fluid})
            ]);
            void dockAnim.start();
          },16);
        }
      }else{
        springLayout('fluid');
        dockExpanded.set(false);
        dockAnim=Animated.parallel([
          Animated.timing(dockOpacity,{toValue:0,duration:160,easing:'easeOut'}),
          Animated.spring(dockShift,{toValue:20,...spring.fluid})
        ]);
        void dockAnim.start();
        dockCloseTimer=setTimeout(()=>{
          dockCloseTimer=undefined;
          if(dockDisposed || untracked(showDock))return;
          batch(()=>{
            dockPanelVisible.set(false);
            dockContentMounted.set(false);
          });
        },260);
      }
    });
  });
  const inConversation=()=>!!rid() && !mobileTerminalOpen() && !isWideDiff();
  const columnWidth=signal(0);
  const gutter=()=>{
    if(isWideDiff())return space.md;
    if(!inConversation())return p.compact()?space.lg:(p.gutter?.()??chatLayout.gutter);
    if(r.mobile || p.compact())return space.md;
    return Math.max(space.xl,Math.floor((columnWidth()-936)/2));
  };
  const titleGutter=()=>p.compact() && !inConversation()?space.sm:gutter();
  const {request:previewRequest,openPreview,closePreview}=createWorkbenchPreviewState({
    activeRepo:r.activeRepo,
    requirement:rid,
    onMobilePreviewChange:p.onMobilePreviewChange
  });
  const stageDepth=r.mobile?(p.mobileStageDepth??createMobileStageDepth()):undefined;
  const rightDrawerProgress=signal(0);
  function toggleInspector(){
    if(visibleInspector()){
      r.closeInspector();
      return;
    }
    r.toggleTasksInspector();
  }

  const rightEdgePan=r.mobile && stageDepth?createMobileEdgeOpenResponder({
    side:'right',
    stageDepth,
    enabled:()=>!canDock()
      && !p.mobileModalOpen?.()
      && !p.mobileDrawerOpen?.()
      && !previewRequest()
      && !visibleInspector()
      && !!repo()
      && !!rid()
      && !terminalOpen()
  }):undefined;
  const statusDetailOpen=linkedSignal(()=>{void r.status();return false;});
  const statusSummary=computed(()=>{
    const raw=r.status().trim();
    if(!raw)return {first:'',hasDetail:false,raw:''};
    const lines=raw.split(/\r?\n/).map(s=>s.trim()).filter(Boolean);
    return {first:lines[0]||raw,hasDetail:lines.length>1 || raw.length>140,raw};
  });
  const showStatusNotice=computed(()=>{
    const raw=r.status().trim();
    if(!raw)return false;
    if(!repo() && !!r.activeRepo()){
      const openErr=r.repoError(r.activeRepo()).trim();
      if(openErr && raw===openErr)return false;
      if((r.mobile || r.isRemotePeer) && isDisconnectErrorMessage(raw))return false;
    }
    return true;
  });
  const currentDiscussion=computed(()=>r.messages().at(-1)?.discussion);
  const mobileIslandSize=()=>mobileTouchSize()??44;
  const mobileHeaderOffset=()=>mobileFloatingHeaderOffset(safeArea().top);
  const mobileHeaderTitle=()=>req()?.goal || (repo()?'新会话':r.activeRepo()?repoBasename(r.activeRepo()):'仓库开发');
  const sessionStatus=computed(()=>requirementStatusLabel(req(),currentDiscussion()));
  const waitingOnUserPrompt=computed(()=>{
    const state=req()?.state;
    const discussion=currentDiscussion();
    return (state==='draft' && !!discussion && discussion.status!=='confirmed') || !!r.activeQuestion();
  });
  const sessionActivity=computed(()=>{
    if(waitingOnUserPrompt())return 'waiting';
    return requirementActivity(req()?.state);
  });
  const sessionTone=computed<SemanticTone>(()=>{
    const base=requirementStateTone(req()?.state);
    if(base==='danger')return 'danger';
    if(waitingOnUserPrompt())return 'warning';
    return base;
  });
  const chatTabDot=computed<{tone:SemanticTone;activity:'static'|'running'|'waiting'}|undefined>(()=>{
    const current=req();
    if(!current)return undefined;
    const exec=current.executionState??current.state;
    if(sessionTone()==='danger' || !!current.error || !!r.deliveryError()){
      return {tone:'danger',activity:'static'};
    }
    if(waitingOnUserPrompt() || current.state==='ready' || current.state==='paused'){
      return {tone:'warning',activity:'waiting'};
    }
    if(
      r.discussing()
      || r.interrupting()
      || !!current.nativeLive
      || !!r.liveStream()?.text.trim()
      || sessionActivity()==='running'
    ){
      return {tone:'primary',activity:'running'};
    }
    if(exec==='artifact_ready'){
      return {tone:'success',activity:'static'};
    }
    return undefined;
  });
  const hasMobileSessionMeta=()=>!!repo() && !!rid() && !!req();
  const mobileRemoteInfo=()=>p.remoteStatus?.();
  const mobileRemoteVisible=()=>!!mobileRemoteInfo() && mobileRemoteInfo()!.status!=='已加密连接';
  const mobileRemoteConnecting=()=>!!mobileRemoteInfo()?.status.startsWith('正在');
  const mobileActions=p.mobileSessionActions;
  const openRepoMemoryAuto=()=>{
    p.onOpenRepoMemory?.({tab:pendingMemoryCount()>0?'proposed':'active'});
  };
  const moreOpen=p.mobileMoreOpen??linkedSignal(()=>{
    void r.activeRepo();void rid();void r.newRequirementSeq();void showMore();
    return false;
  });
  const desktopMoreOpen=linkedSignal(()=>{
    void r.activeRepo();void rid();void p.compact();void topbar.showDesktopMore();
    return false;
  });
  const threadScrollY=createAnimatedValue(0);
  const headerClamp=threadScrollY.diffClamp(0,28,{snap:true});
  const headerTranslateY=headerClamp.interpolate({inputRange:[0,28],outputRange:[0,-6],extrapolate:'clamp'});
  const headerScale=headerClamp.interpolate({inputRange:[0,28],outputRange:[1,0.97],extrapolate:'clamp'});
  const headerOpacity=headerClamp.interpolate({inputRange:[0,28],outputRange:[1,0.92],extrapolate:'clamp'});
  if(r.mobile){
    let lastScrollKey=untracked(()=>`${r.activeRepo()}\0${rid()}\0${terminalOpen()?1:0}\0${isWideDiff()?1:0}\0${inCanvasStage()?1:0}`);
    effect(()=>{
      const nextKey=`${r.activeRepo()}\0${rid()}\0${terminalOpen()?1:0}\0${isWideDiff()?1:0}\0${inCanvasStage()?1:0}`;
      if(nextKey===lastScrollKey)return;
      lastScrollKey=nextKey;
      let active=true;
      queueMicrotask(()=>{
        if(active && !dockDisposed)threadScrollY.set(0);
      });
      return ()=>{active=false;};
    });
  }
  const measuredHeaderHeight=signal(0);
  const headerHeight=computed(()=>measuredHeaderHeight() || (r.mobile?mobileHeaderOffset():chatLayout.toolbar));
  const petAlert=computed(()=>p.pet?.frame().mood==='alert');

  let convContainerRef:ViewRef|null=null;
  let canvasStageRef:ViewRef|null=null;
  let canvasComposerRef:ViewRef|null=null;
  let dockedInspectorRef:ViewRef|null=null;
  let wideDiffContainerRef:ViewRef|null=null;
  let wideComposerRef:ViewRef|null=null;
  let terminalDrawerRef:ViewRef|null=null;
  const petGeometrySeq=signal(0);
  const bumpPetGeometry=()=>{petGeometrySeq.update(n=>n+1);};
  const inspectorNudgeX=createAnimatedValue(0);
  const inspectorNudgeY=createAnimatedValue(0);

  if(p.pet){
    const petStore=p.pet;
    let lastNudgeSeq=0;
    effect(()=>{
      const target=petStore.nudgeTarget();
      if(!target || target.id!=='inspector' || target.seq===lastNudgeSeq || reduceMotion())return;
      lastNudgeSeq=target.seq;
      let alive=true;
      let anim:CompositeAnimation|null=null;
      queueMicrotask(()=>{
        if(!alive || dockDisposed)return;
        anim=Animated.sequence([
          Animated.parallel([
            Animated.timing(inspectorNudgeX,{toValue:target.dx,duration:50,easing:'easeOut'}),
            Animated.timing(inspectorNudgeY,{toValue:target.dy,duration:50,easing:'easeOut'})
          ]),
          Animated.parallel([
            Animated.spring(inspectorNudgeX,{toValue:0,stiffness:620,damping:34,mass:0.75}),
            Animated.spring(inspectorNudgeY,{toValue:0,stiffness:620,damping:34,mass:0.75})
          ])
        ]);
        void anim.start();
      });
      return ()=>{alive=false;anim?.stop();};
    });

    let petMeasureTimer:ReturnType<typeof setTimeout>|undefined;
    let petMeasureGen=0;
    cleanup(()=>{
      petMeasureGen++;
      if(petMeasureTimer!==undefined){clearTimeout(petMeasureTimer);petMeasureTimer=undefined;}
      petStore.unregisterLandmark('composer');
      petStore.unregisterLandmark('candidate-card');
      petStore.unregisterLandmark('inspector');
      petStore.unregisterAvoidZone('composer-typing');
      petStore.unregisterAvoidZone('canvas-stage');
      petStore.unregisterAvoidZone('inspector-reading');
      petStore.unregisterAvoidZone('terminal-drawer');
    });

    effect(()=>{
      const active=petStore.visible() && !petStore.escaped();
      const editing=r.composerEditing() || r.composerComposing();
      const insp=visibleInspector();
      const wide=isWideDiff();
      const stage=inCanvasStage();
      const dockOpen=dockExpanded();
      const termOpen=desktopTerminalOpen();
      const curReq=req();
      const hasRepo=!!repo();
      const kb=keyboardFrame().height;
      const insetsBottom=safeArea().bottom;
      const g=gutter();
      const origin=p.petStageOrigin?.()??{x:0,y:0};
      void petGeometrySeq();
      void columnWidth();
      void workspaceHeight();
      void headerHeight();

      if(petMeasureTimer!==undefined){
        clearTimeout(petMeasureTimer);
        petMeasureTimer=undefined;
      }
      if(!active){
        petMeasureGen++;
        untracked(()=>{
          petStore.unregisterLandmark('composer');
          petStore.unregisterLandmark('candidate-card');
          petStore.unregisterLandmark('inspector');
          petStore.unregisterAvoidZone('composer-typing');
          petStore.unregisterAvoidZone('canvas-stage');
          petStore.unregisterAvoidZone('inspector-reading');
          petStore.unregisterAvoidZone('terminal-drawer');
        });
        return;
      }

      const gen=++petMeasureGen;
      petMeasureTimer=setTimeout(()=>{
        petMeasureTimer=undefined;
        if(dockDisposed || gen!==petMeasureGen)return;
        void (async()=>{
          const measureLocal=async(node:ViewRef|null)=>{
            if(!node)return null;
            try{
              const m=await node.measure();
              if(!m || m.bounds.size.width<=0 || m.bounds.size.height<=0)return null;
              return {
                x:m.pagePosition.x-origin.x,
                y:m.pagePosition.y-origin.y,
                width:m.bounds.size.width,
                height:m.bounds.size.height
              };
            }catch{
              return null;
            }
          };

          const [convRect,stageRect,stageCompRect,inspRect,wideRect,wideCompRect,termRect]=await Promise.all([
            !wide && !stage && hasRepo?measureLocal(convContainerRef):Promise.resolve(null),
            stage && hasRepo?measureLocal(canvasStageRef):Promise.resolve(null),
            stage && hasRepo?measureLocal(canvasComposerRef):Promise.resolve(null),
            dockOpen && !wide?measureLocal(dockedInspectorRef):Promise.resolve(null),
            wide?measureLocal(wideDiffContainerRef):Promise.resolve(null),
            wide?measureLocal(wideComposerRef):Promise.resolve(null),
            termOpen?measureLocal(terminalDrawerRef):Promise.resolve(null)
          ]);
          if(dockDisposed || gen!==petMeasureGen || untracked(petStore.escaped) || !untracked(petStore.visible))return;

          // 1. Composer landmark + typing avoidance zone
          let composerBox=wideCompRect??stageCompRect;
          if(!composerBox && convRect){
            const padX=r.mobile || untracked(p.compact)?space.md:g;
            const maxW=Math.max(200,convRect.width-padX*2);
            const boxW=untracked(rid)?maxW:Math.min(chatLayout.column,maxW);
            const boxH=84;
            const bottomPad=(r.mobile?space.sm+Math.max(insetsBottom,kb):space.md);
            const boxX=convRect.x+(convRect.width-boxW)*0.5;
            const boxY=untracked(rid)
              ? Math.max(convRect.y+64,convRect.y+convRect.height-bottomPad-boxH)
              : convRect.y+Math.max(96,convRect.height*0.56);
            composerBox={x:boxX,y:boxY,width:boxW,height:boxH};
          }
          if(composerBox){
            petStore.registerLandmark({id:'composer',kind:'composer',...composerBox});
            if(editing){
              petStore.registerAvoidZone('composer-typing',{
                x:Math.max(0,composerBox.x-20),
                y:Math.max(0,composerBox.y-42),
                width:composerBox.width+40,
                height:composerBox.height+56,
                priority:3.0
              });
            }else{
              petStore.unregisterAvoidZone('composer-typing');
            }
          }else{
            petStore.unregisterLandmark('composer');
            petStore.unregisterAvoidZone('composer-typing');
          }

          // 2. Candidate / plan card landmark when active in conversation
          const hasCandidate=Boolean(curReq && (
            curReq.candidate
            || curReq.state==='artifact_ready'
            || curReq.state==='ready'
            || curReq.state==='failed'
          ));
          if(hasCandidate && convRect && composerBox && !wide && !stage && !untracked(mobileTerminalOpen)){
            const cardW=Math.min(chatLayout.column,Math.max(220,composerBox.width));
            const cardH=112;
            const cardX=convRect.x+(convRect.width-cardW)*0.5;
            const cardY=Math.max(convRect.y+72,composerBox.y-cardH-16);
            petStore.registerLandmark({
              id:'candidate-card',
              kind:'candidate-card',
              x:cardX,
              y:cardY,
              width:cardW,
              height:cardH
            });
          }else{
            petStore.unregisterLandmark('candidate-card');
          }

          // 3. Canvas stage avoidance zone
          if(stageRect){
            petStore.registerAvoidZone('canvas-stage',{...stageRect,priority:2.8});
          }else{
            petStore.unregisterAvoidZone('canvas-stage');
          }

          // 4. Inspector / Diff / Source landmark & reading avoidance zone
          const activeInspRect=wide?wideRect:inspRect;
          if(activeInspRect){
            petStore.registerLandmark({id:'inspector',kind:'inspector',...activeInspRect});
            if(wide || insp?.kind==='diff' || insp?.kind==='source' || insp?.kind==='canvas'){
              petStore.registerAvoidZone('inspector-reading',{
                ...activeInspRect,
                priority:wide?2.8:2.4
              });
            }else{
              petStore.unregisterAvoidZone('inspector-reading');
            }
          }else{
            petStore.unregisterLandmark('inspector');
            petStore.unregisterAvoidZone('inspector-reading');
          }

          // 5. Desktop terminal drawer avoidance zone
          if(termRect){
            petStore.registerAvoidZone('terminal-drawer',{...termRect,priority:2.0});
          }else{
            petStore.unregisterAvoidZone('terminal-drawer');
          }
        })();
      },80);
    });
  }

  function MobileMenuItem(item:{icon:SymbolName;label:string;detail?:string;hint:string;disabled?:boolean;warning?:boolean;onPress:()=>void}){
    return <Button disabled={item.disabled} accessibilityLabel={item.label} accessibilityHint={item.hint}
      class={`flex-row items-center ${layoutSpace.cardGap} ${layoutSpace.rowPad} rounded-full hover:bg-muted active:bg-muted/80 disabled:opacity-45 ${focusRingClass}`}
      style={{minHeight:mobileIslandSize(),...pressTransition()}} activeStyle={pressScale()}
      onPress={()=>batch(()=>{moreOpen.set(false);item.onPress();})}>
      <View style={{flexShrink:0}}><Glyph name={item.icon} size={18}/></View>
      <Text class="text-foreground" style={{...typeScale.heading,fontWeight:500,minWidth:0,flexShrink:item.detail?0:1}}>{item.label}</Text>
      <If when={item.detail}>
        {detail=><Text class={captionClass} style={{marginLeft:'auto',flexShrink:1,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>{detail()}</Text>}
      </If>
      <If when={item.warning}>
        <View testID="mobile-more-handoff-dot" accessible={false}><StatusDot tone="warning"/></View>
      </If>
    </Button>;
  }

  function MobileMoreMenu(){
    const margin=space.md;
    const width=()=>Math.min(248*textScale(),Math.max(0,windowSize().width-safeArea().left-safeArea().right-2*margin));
    const maxHeight=()=>Math.max(0,windowSize().height-headerHeight()-Math.max(safeArea().bottom,keyboardFrame().height)-margin);
    return <AppPopover open={showMore() && moreOpen()} onOpenChange={e=>{
      if(e.open && keyboardFrame().height>0)r.blurComposer();
      moreOpen.set(e.open && showMore());
    }}
      placement="bottom" align="end" offset={space.xs} margin={margin} surface="glass" width={width()} padding={0}
      popupStyle={{borderRadius:mobileIslandSize()/2,transformOrigin:'100% 0%'}}
      trigger={<Action variant="ghost" centered touch icon="more" label="更多" expanded={showMore() && moreOpen()}
        dot={mobileMoreDot()} dotTestID="mobile-header-more-dot"/>}>
      <AppScroll style={{minHeight:0,maxHeight:maxHeight(),flexShrink:1}}>
        <View testID="mobile-more-menu" class="p-2">
          <If when={inCanvasStage()}>
            <View class="px-3 py-2 gap-1">
              <Text class={`${typeClass.label} font-semibold text-foreground`}
                style={{numberOfLines:2,textOverflow:'ellipsis'}}>{mobileHeaderTitle()}</Text>
              <RemoteStatusPill remote={p.remoteStatus} onPress={p.onRemoteSettings}/>
            </View>
          </If>
          <If when={topbar.showMobileRepoMemory()}>
            <MobileMenuItem icon="skill" label="仓库记忆"
              detail={pendingMemoryCount()>0?`${pendingMemoryCount()} 条待审`:undefined}
              warning={pendingMemoryCount()>0}
              hint="查看和管理当前仓库的长期记忆与待审提议"
              onPress={openRepoMemoryAuto}/>
          </If>
          <If when={topbar.showMobileRepoMemory() && topbar.hasHeavyMobileMenuItems()}>
            <View accessible={false} class="my-1 mx-3 border-t border-border"/>
          </If>
          <If when={topbar.showMobileTerminal()}>
            <MobileMenuItem icon="terminal" label="终端" hint="打开仓库终端" onPress={openTerminal}/>
          </If>
          <If when={topbar.showHandoff()}>
            <MobileMenuItem icon="remote" label="跨机迁移 / 投递" hint="向其他 PC 迁移会话或投递补丁"
              warning={topbar.handoffWarning()} onPress={mobileActions!.openHandoff}/>
          </If>
          <If when={Boolean(p.pet && p.pet.enabled())}>
            <View accessible={false} class="my-1 mx-3 border-t border-border"/>
            <MobileMenuItem icon="skill" label="共生猫灵"
              detail={p.pet!.unackedGiftCount()>0?`${p.pet!.unackedGiftCount()} 张新纸条`:petFocusModeLabel(p.pet!.focusMode())}
              warning={petAlert()}
              hint="打开猫灵耳语、投喂、纸条与手账"
              onPress={()=>p.pet!.openInteraction('whisper')}/>
          </If>
        </View>
      </AppScroll>
    </AppPopover>;
  }

  function DesktopMoreMenu(opt:{touch?:boolean}){
    return <AppMenu open={desktopMoreOpen()} onOpenChange={e=>desktopMoreOpen.set(e.open)}
      placement="bottom" align="end" minWidth={204}
      trigger={<IconButton size="md" touch={opt.touch} icon="more" label="更多操作"
        expanded={desktopMoreOpen()} selected={topbar.desktopMoreSelected()}/>}>
      <>
        <If when={topbar.showDesktopSource()}>
          <AppMenuItem size="sm" icon="fileCode"
            label={r.activeInspector()?.kind==='source'?'收起源码':'浏览源码'}
            onSelect={()=>{desktopMoreOpen.set(false);r.toggleSourceInspector();}}/>
        </If>
        <If when={topbar.showDesktopMoreTerminal()}>
          <AppMenuItem size="sm" icon="terminal" label={desktopTerminalOpen()?'收起终端':'终端'}
            onSelect={()=>{desktopMoreOpen.set(false);desktopTerminalOpen()?closeTerminalView():openTerminal();}}/>
        </If>
        <If when={topbar.showDesktopRetro()}>
          <AppMenuItem size="sm" icon="retro" label="复盘"
            onSelect={()=>{desktopMoreOpen.set(false);p.onOpenRetro?.();}}/>
        </If>
      </>
    </AppMenu>;
  }

  function RepositoryWelcome(){
    const addFeedback=signal(0);
    function addRepository(){
      addFeedback.update(n=>n+1);
      r.openAddRepoDialog();
    }
    return <AppScroll class="flex-1" style={{minHeight:0,marginTop:headerHeight()}}
      contentStyle={{
        flexGrow:1,justifyContent:'center',alignItems:'center',
        paddingHorizontal:p.compact()?space.lg:space.gutter,paddingTop:space.xxl,paddingBottom:space.xxl+(r.mobile?safeArea().bottom:0)
      }}>
      <View class="items-center" style={{width:'100%',maxWidth:420,flexShrink:0,gap:p.compact()?space.lg:space.xl}}>
        <View accessible={false} style={{pointerEvents:'none'}}>
          <RepositoryWelcomeFolder mobile={r.mobile} addFeedback={addFeedback}/>
        </View>
        <View class="items-center gap-2" style={{width:'100%'}}>
          <Text role="header" accessibilityLevel={2} class={`text-center ${typeClass.display} text-foreground`}>
            {r.mobile?'尚未添加仓库':'从 Git 仓库开始'}
          </Text>
          <Text class="text-center text-muted-foreground" style={chatType.body}>
            {r.mobile?'在 PC 侧栏添加本地 Git 仓库。':'添加本地仓库，与协调员对话、协作与审查改动。'}
          </Text>
        </View>
        <If when={!r.mobile}>
          <View style={{width:'100%',maxWidth:280}}>
            <Action variant="primary" size="lg" centered touch={p.compact()} fullWidth={p.compact()}
              leadingIcon="plus" label="添加本地仓库" onPress={addRepository}/>
          </View>
        </If>
      </View>
    </AppScroll>;
  }

  function MainViewSwitcher(opt:{glass?:boolean}){
    const tabStyle=()=>opt.glass && inCanvasStage()?{minWidth:mobileIslandSize(),paddingHorizontal:space.sm}:undefined;
    return <AppTabs
      testID={opt.glass?'mobile-main-view-switcher':'desktop-main-view-switcher'}
      variant="segmented"
      compact={!opt.glass}
      glass={opt.glass}
      align={opt.glass?'center':undefined}
      orientation="horizontal"
      accessibilityLabel="对话与画布主视图切换">
      <AppTab
        testID="main-view-tab-chat"
        label="对话"
        style={tabStyle()}
        selected={r.mainView()!=='canvas'}
        dot={chatTabDot()?.tone}
        dotActivity={chatTabDot()?.activity}
        onPress={()=>{
          hapticSelection();
          if(r.mainView()==='canvas')r.exitCanvasStage(true);
        }}/>
      <AppTab
        testID="main-view-tab-canvas"
        label="画布"
        style={tabStyle()}
        selected={r.mainView()==='canvas'}
        onPress={()=>{
          hapticSelection();
          if(r.mobile && keyboardFrame().height>0)r.blurComposer();
          if(r.mainView()!=='canvas')r.enterCanvasStage();
        }}/>
    </AppTabs>;
  }

  function CanvasStagePanel(){
    const drop=createComposerDrop(r);
    const stagePicked=signal({key:'',options:[] as number[]});
    const {activeQuestion,questionKey}=r;
    cleanup(()=>{
      canvasStageRef=null;
      canvasComposerRef=null;
    });
    effect(()=>{
      if(!activeQuestion() && untracked(stagePicked).options.length){
        stagePicked.set({key:'',options:[]});
      }
    });
    const stageSelected=()=>activeQuestion() && stagePicked().key===questionKey()?stagePicked().options:[];
    const stageSelectedOptions=()=>{
      const opts=activeQuestion()?.options;
      if(!opts)return [] as {index:number;label:string}[];
      return stageSelected().filter(i=>i>=0 && i<opts.length).map(index=>({index,label:opts[index]}));
    };
    const toggleStageOption=(index:number)=>{
      const q=activeQuestion();
      if(!q)return;
      const old=stageSelected();
      const options=q.mode==='single'?[index]:old.includes(index)?old.filter(v=>v!==index):[...old,index].sort((a,b)=>a-b);
      stagePicked.set({key:questionKey(),options});
    };
    const removeStageOption=(index:number)=>{
      const next=stageSelected().filter(v=>v!==index);
      stagePicked.set(next.length?{key:questionKey(),options:next}:{key:'',options:[]});
    };
    const clearStageOptions=()=>{stagePicked.set({key:'',options:[]});};
    const stageBottomInset=computed(()=>r.mobile && keyboardFrame().height<=0?safeArea().bottom:0);

    const renderFooter=()=><View class="border-t border-border/50 bg-background" style={{minWidth:0}}>
      <CanvasStageStatusBar
        repo={r}
        compact={p.compact}
        gutter={gutter}
        selected={stageSelected}
        onToggleOption={toggleStageOption}
        onBackToChat={()=>r.exitCanvasStage(true)}/>
      <View ref={v=>{canvasComposerRef=v;}} onLayout={bumpPetGeometry} {...drop.refs}>
        <RepoComposer review repo={r} compact={p.compact} gutter={gutter}
          bottomInset={stageBottomInset}
          agentSheetOpen={mobileAgentSheetOpen}
          optionsSheetOpen={mobileOptionsSheetOpen}
          onPreview={openPreview}
          dragOver={drop.dragOver}
          selectedOptions={stageSelectedOptions}
          onRemoveOption={removeStageOption}
          onClearOptions={clearStageOptions}
          autoFocusBlocked={()=>!!previewRequest() || !!p.autoFocusBlocked?.()}/>
      </View>
    </View>;

    return <View testID="canvas-stage-panel" class="flex-1 bg-background"
      style={{minWidth:0,minHeight:0,flexDirection:'column',paddingTop:headerHeight()}}
      {...drop.files}>
      <MotionScope active={baseMotionActive}>
        <View ref={v=>{canvasStageRef=v;}} onLayout={bumpPetGeometry}
          class="flex-1" style={{minWidth:0,minHeight:0,flexDirection:'column'}}>
          <RepoInspectorCanvas repo={r} variant="stage" compact={p.compact() || r.mobile}/>
        </View>
        <If when={r.mobile} else={renderFooter()}>
          <AppScroll style={{flexGrow:0,flexShrink:1,minHeight:0,maxHeight:'65%'}} keyboardShouldPersistTaps="handled">
            {renderFooter()}
          </AppScroll>
        </If>
      </MotionScope>
    </View>;
  }

  function WorkspaceContent(){
    const renderStatusNotice=()=><View accessibilityLiveRegion="polite"
      class={`${layoutSpace.rowPad} ${layoutSpace.inlineGap}`}
      style={r.mobile
        ? mobileMinimalCardSurface({tone:'danger',radius:16})
        : {borderRadius:radius.sheet,backgroundColor:color.tintDanger,borderWidth:1,borderColor:color.tintDangerBorder,boxShadow:softShadow()}}>
      <View class="flex-row items-center justify-between gap-2">
        <View class="flex-row items-center gap-2 flex-1" style={{minWidth:0}}>
          <View style={{flexShrink:0}}><StatusDot tone="danger"/></View>
          <Text class={`flex-1 ${typeClass.label} text-destructive`} style={{minWidth:0,numberOfLines:2,textOverflow:'ellipsis'}}>
            {statusSummary().first}
          </Text>
        </View>
        <View class="flex-row items-center gap-1" style={{flexShrink:0}}>
          <If when={statusSummary().hasDetail}>
            <Button accessibilityLabel={statusDetailOpen()?'收起详情':'查看详情'}
              hitSlop={mobileTouchSize()?{top:6,bottom:6,left:1,right:1}:{top:4,bottom:4,left:1,right:1}}
              onPress={()=>statusDetailOpen.set(!statusDetailOpen())}
              class={'items-center justify-center px-2 rounded-md hover:bg-muted/60 active:bg-muted/80 '+focusRingClass}
              activeStyle={pressScale()}
              style={{minHeight:24,...pressTransition()}}>
              <Text class={`${typeClass.caption} font-medium text-muted-foreground`}>{statusDetailOpen()?'收起详情':'查看详情'}</Text>
            </Button>
          </If>
          <Button accessibilityLabel="关闭提示" tooltip={tooltip('关闭提示')}
            hitSlop={mobileTouchSize()?{top:6,bottom:6,left:1,right:6}:{top:4,bottom:4,left:1,right:4}} onPress={()=>r.setStatus('')}
            class={'items-center justify-center rounded-full hover:bg-muted/60 active:bg-muted/80 '+focusRingClass}
            activeStyle={pressScale(true)}
            style={{width:24,height:24,...pressTransition(true)}}>
            <Glyph name="close" size={14} tone="muted"/>
          </Button>
        </View>
      </View>
      <If when={statusDetailOpen() && statusSummary().hasDetail}>
        <AppScroll class="rounded-md bg-card/90 border border-border/60" style={{maxHeight:140}}>
          <View class="p-2">
            <Text class="text-muted-foreground" style={{...codeFont,...typeScale.caption,userSelect:'text'}}>{statusSummary().raw}</Text>
          </View>
        </AppScroll>
      </If>
    </View>;

    const renderSessionStatus=()=><StatusHint label={sessionStatus()} description={req()?.goal} placement="bottom"
      style={{minWidth:0,maxWidth:'100%',flexShrink:0}}
      trigger={<View class="flex-row items-center gap-1" style={{minWidth:0}}>
        <View style={{flexShrink:0}}>
          <StatusDot tone={sessionTone()} activity={sessionActivity()}/>
        </View>
        <Text class={`${typeClass.caption} font-medium text-muted-foreground`}
          style={{minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
          {sessionStatus()}
        </Text>
      </View>}/>;

    const renderMobileRemoteStatus=()=><View testID="mobile-header-remote-status" accessibilityLiveRegion="polite"
      class="flex-row items-center gap-1" style={{flexShrink:1,minWidth:0}}>
      <Text class={captionClass} style={{flexShrink:0}}>·</Text>
      <View style={{flexShrink:0}}>
        <If when={mobileRemoteConnecting()} else={<StatusDot tone={mobileRemoteInfo()?.tone??'muted'}/>}>
          <Spinner size={11} tone="warning"/>
        </If>
      </View>
      <Text class={`${typeClass.caption} font-medium ${mobileRemoteConnecting()?'text-foreground':'text-muted-foreground'}`}
        style={{...tabular,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
        {mobileRemoteInfo()?.status??''}
      </Text>
    </View>;

    return <View class="flex-1" style={{minWidth:0,minHeight:0,flexDirection:'column',position:'relative'}}>
      <If when={!r.mobile} else={
        <If when={!mobileTerminalOpen()}>
          <MotionScope active={baseMotionActive}>
            <View testID="mobile-floating-header"
            onLayout={e=>{
              const h=e.bounds.size.height;
              if(h>0 && Math.abs(h-measuredHeaderHeight())>0.5)measuredHeaderHeight.set(h);
            }}
            style={{
              position:'absolute',
              top:0,
              left:0,
              right:0,
              zIndex:20,
              pointerEvents:'box-none'
            }}>
          <View accessible={false}
            style={{
              position:'absolute',
              top:0,
              left:0,
              right:0,
              bottom:inCanvasStage()?0:-mobileFloatingHeaderFadeTail,
              pointerEvents:'none',
              ...mobileHeaderBackdropSurface()
            }}/>
          <View class="flex-row items-center"
            style={{
              paddingTop:safeArea().top+mobileFloatingHeaderPadTop,
              paddingBottom:mobileFloatingHeaderPadBottom,
              paddingLeft:space.md,
              paddingRight:space.md,
              gap:space.sm,
              pointerEvents:'box-none',
              ...(reduceMotion()?{}:{opacity:headerOpacity,transform:[{translateY:headerTranslateY},{scale:headerScale}]})
            }}>
            <If when={!p.showRail()}>
              <View testID="mobile-header-nav-island" class="items-center justify-center rounded-full overflow-hidden"
                style={{minWidth:mobileIslandSize(),minHeight:mobileIslandSize(),flexShrink:0,...mobileHeaderIslandSurface()}}>
                <Action variant="ghost" centered touch icon="sidebar" label="展开导航" onPress={p.onToggleRail}/>
              </View>
            </If>

            <View class="flex-1 justify-center" style={{minWidth:0,paddingLeft:inCanvasStage()?0:space.xs,pointerEvents:'box-none'}}>
              <If when={!inCanvasStage()} else={<MainViewSwitcher glass/>}>
                <Text testID="mobile-header-title" role="header" accessibilityLevel={1} class={`${typeClass.heading} text-foreground`}
                  style={{minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
                  {mobileHeaderTitle()}
                </Text>
                <If when={hasMobileSessionMeta()}>
                  <View testID="mobile-header-session-meta" class="justify-center" style={{minWidth:0,pointerEvents:'box-none'}}>
                    <View testID="mobile-header-status" class="flex-row items-center gap-1" style={{minWidth:0}}>
                      {renderSessionStatus()}
                      <If when={req()?.handoffFromPc}>
                        {fromPc=><View testID="mobile-header-handoff" class="flex-row items-center px-2 rounded-full bg-muted/80 border border-border/60 overflow-hidden" style={{flexShrink:2,minWidth:0}}>
                          <Text class={`${typeClass.micro} font-medium text-muted-foreground`}
                            style={{minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
                            {'迁移自 '+r.resolvePeerName(fromPc())}
                          </Text>
                        </View>}
                      </If>
                      <If when={mobileRemoteVisible()}>
                        <If when={!!p.onRemoteSettings} else={renderMobileRemoteStatus()}>
                          <Button
                            accessibilityLabel={(mobileRemoteInfo()?.name?mobileRemoteInfo()!.name+' · ':'')+(mobileRemoteInfo()?.status??'')}
                            accessibilityHint="打开远程访问设置"
                            hitSlop={{top:8,bottom:8,left:1,right:8}}
                            onPress={p.onRemoteSettings}
                            class={'flex-row items-center rounded-full hover:opacity-85 active:opacity-75 '+focusRingClass}
                            activeStyle={pressScale()}
                            style={{flexShrink:1,minWidth:0,...pressTransition()}}>
                            {renderMobileRemoteStatus()}
                          </Button>
                        </If>
                      </If>
                    </View>
                  </View>
                </If>
              </If>
            </View>

            <If when={isWideDiff()} else={
              <Toolbar axis="horizontal" accessibilityLabel="仓库操作" class="flex-row items-center gap-2" style={{flexShrink:0,pointerEvents:'box-none'}}>
                <If when={!inCanvasStage() && !hasMobileSessionMeta()}>
                  <RemoteStatusPill remote={p.remoteStatus} onPress={p.onRemoteSettings}/>
                </If>
                <If when={topbar.showMobileActionsIsland()}>
                  <View testID="mobile-header-actions-island" class="flex-row items-center rounded-full overflow-hidden"
                    style={{minHeight:mobileIslandSize(),minWidth:mobileIslandSize(),flexShrink:0,...mobileHeaderIslandSurface()}}>
                    <If when={topbar.showMobileInspector()}>
                      <Action variant="ghost" centered touch icon="panelRight" label="检查器"
                        selected={!!visibleInspector()}
                        dot={inspectorAttentionDot()}
                        dotTestID="mobile-header-inspector-dot"
                        hint={visibleInspector()?'收起检查器':r.sessionAttention().hasAttention?r.sessionAttention().badge+' · 查看任务与公告板':'打开检查器（任务、公告板、改动与画布）'}
                        onPress={()=>{
                          if(!visibleInspector() && keyboardFrame().height>0)r.blurComposer();
                          batch(()=>{moreOpen.set(false);toggleInspector();});
                        }}/>
                    </If>
                    <If when={showMore()}>
                      <MobileMoreMenu/>
                    </If>
                  </View>
                </If>
              </Toolbar>
            }>
              <View class="items-center justify-center rounded-full overflow-hidden"
                style={{minWidth:mobileIslandSize(),minHeight:mobileIslandSize(),flexShrink:0,...mobileHeaderIslandSurface()}}>
                <Action variant="ghost" size="sm" centered touch icon="back" label="返回对话" hint="退出宽屏代码审查" onPress={r.closeWideDiff}/>
              </View>
            </If>
          </View>
          <If when={!inCanvasStage() && !isWideDiff() && topbar.showMainViewSwitch()}>
            <View class="items-center justify-center"
              style={{
                paddingBottom:mobileFloatingHeaderPadBottom,
                paddingLeft:space.md,
                paddingRight:space.md,
                pointerEvents:'box-none',
                ...(reduceMotion()?{}:{opacity:headerOpacity,transform:[{translateY:headerTranslateY},{scale:headerScale}]})
              }}>
              <MainViewSwitcher glass/>
            </View>
          </If>
          </View>
          </MotionScope>
        </If>
      }>
        <View testID="desktop-floating-header"
          onAuxClick={e=>{
            if(e.button!=='middle')return;
            if(isWideDiff())r.closeWideDiff();
          }}
          onLayout={e=>{
            const h=e.bounds.size.height;
            columnWidth.set(e.bounds.size.width);
            if(h>0 && Math.abs(h-measuredHeaderHeight())>0.5)measuredHeaderHeight.set(h);
          }}
          style={{position:'absolute',top:0,left:0,right:0,flexDirection:'column',zIndex:20,pointerEvents:'box-none'}}>
          <View accessible={false} class="bg-background border-b border-border/60"
            style={{position:'absolute',top:0,left:0,right:0,bottom:0,pointerEvents:'none'}}/>
          <View class="flex-row items-center"
            style={{
              minHeight:chatLayout.toolbar,
              gap:p.compact()?space.sm:space.md,
              paddingLeft:titleGutter(),
              paddingRight:titleGutter()
            }}>
            <If when={!p.showRail()}>
              <Action variant="ghost" centered touch={p.compact()} icon="sidebar" label="展开导航" onPress={p.onToggleRail}/>
            </If>

          <View class="flex-1 justify-center" style={{minWidth:0,paddingVertical:space.xs}}>
            <ToolbarTitle title={repo()?(req()?.goal || '新会话'):r.activeRepo()?repoBasename(r.activeRepo()):'仓库开发'}/>
            <If when={repo()}>
              <View class="flex-row items-center gap-2" style={{minWidth:0,overflow:'hidden'}}>
                <If when={r.isRemotePeer}>
                  <View testID="remote-peer-header-badge" class="px-2 rounded bg-muted/80 border border-border/60" style={{flexShrink:0,maxWidth:160}}>
                    <Text class={`${typeClass.micro} font-medium text-foreground`} style={{numberOfLines:1,textOverflow:'ellipsis'}}>
                      {r.resolvePeerName(r.peerId)+(r.snapshot()?.cached?'（离线缓存）':'')}
                    </Text>
                  </View>
                </If>
                <View class="flex-row items-center gap-1" style={{flexShrink:1,minWidth:0}}>
                  <Glyph name="branch" size={12} tone="muted"/>
                  <Text class={captionClass} style={{...chatType.meta,minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
                    {repoBasename(repo()!.root)+' / '+(repo()!.branch || '游离 HEAD')}
                  </Text>
                </View>
                <If when={req()?.handoffFromPc}>
                  {fromPc=><View class="px-2 rounded bg-muted/80 border border-border/60" style={{flexShrink:1,minWidth:0,maxWidth:160}}>
                    <Text class={`${typeClass.micro} font-medium text-muted-foreground`} style={{numberOfLines:1,textOverflow:'ellipsis'}}>
                      {'迁移自 '+r.resolvePeerName(fromPc())}
                    </Text>
                  </View>}
                </If>
                <If when={localChangeCount()>0}>
                  <If when={!r.readOnly() && !r.disconnected()} else={
                    <Text class={captionClass} style={{...chatType.meta,...tabular,flexShrink:0}}>
                      {'· '+localChangeCount()+(p.compact()?' 项改动':' 项本地改动')}
                    </Text>
                  }>
                    <Button testID="header-commit-workspace"
                      accessibilityLabel={'提交主工作区 '+localChangeCount()+' 项本地改动'}
                      accessibilityHint="打开主工作区提交弹窗"
                      tooltip={tooltip('提交主工作区本地改动')}
                      hitSlop={p.compact()?{top:8,bottom:8,left:4,right:4}:undefined}
                      onPress={()=>r.openCommitWorkspaceDialog()}
                      class={'flex-row items-center gap-1 px-1.5 rounded bg-warning/12 hover:bg-warning/20 active:bg-warning/25 '+focusRingClass}
                      activeStyle={pressScale()}
                      style={{flexShrink:0,minHeight:20,...pressTransition()}}>
                      <StatusDot tone="warning"/>
                      <Text class={`${typeClass.micro} font-medium text-warning`} style={{...tabular,numberOfLines:1}}>
                        {localChangeCount()+(p.compact()?' 项改动':' 项本地改动 · 提交')}
                      </Text>
                    </Button>
                  </If>
                </If>
                <If when={!p.compact()}>
                  <If when={sessionActivity()!=='static' || req()?.state==='paused'}>
                    <MotionScope active={baseMotionActive}>{renderSessionStatus()}</MotionScope>
                  </If>
                  <View class="flex-row items-center gap-1" style={{flexShrink:0}}>
                    <Text class={captionClass} style={chatType.meta}>·</Text>
                    <If when={r.disconnected()}>
                      <StatusDot tone="danger"/>
                    </If>
                    <Text class={captionClass} style={chatType.meta}>{r.disconnected()?'连接中断':'已同步'}</Text>
                  </View>
                </If>
              </View>
            </If>
          </View>

          <If when={!isWideDiff() && topbar.showMainViewSwitch()}>
            <View class="shrink-0">
              <MainViewSwitcher/>
            </View>
          </If>

            <If when={isWideDiff()} else={
              <Toolbar axis="horizontal" accessibilityLabel="仓库操作" class="flex-row items-center gap-1" style={{flexShrink:0}}>
                <If when={p.compact()} else={<>
                  <If when={topbar.showDesktopRepoMemory()}>
                    <View testID="desktop-header-repo-memory">
                      <IconButton size="md" icon="skill"
                        label={pendingMemoryCount()>0?`仓库记忆 (${pendingMemoryCount()} 条待审核)`:'仓库记忆'}
                        hint={pendingMemoryCount()>0?`仓库记忆 · ${pendingMemoryCount()} 条协调员提议待审核`:'查看和管理仓库长期记忆'}
                        badge={pendingMemoryBadge()}
                        tone={pendingMemoryCount()>0?'warning':undefined}
                        selected={!!p.repoMemoryOpen?.()}
                        onPress={openRepoMemoryAuto}/>
                    </View>
                  </If>
                  <If when={canTerminal()}>
                    <IconButton size="md" icon="terminal"
                      label="终端" hint={(desktopTerminalOpen()?'收起终端，后台继续运行':'展开终端')+' ('+keymap.label('ctrl+`')+')'}
                      selected={desktopTerminalOpen()} onPress={()=>desktopTerminalOpen()?closeTerminalView():openTerminal()}/>
                  </If>
                  {p.sessionToolbarAction?.()}
                  <RemoteStatusPill remote={p.remoteStatus} onPress={p.onRemoteSettings}/>
                  <If when={topbar.showDesktopMore()}>
                    <DesktopMoreMenu/>
                  </If>
                  <If when={topbar.showDesktopInspector()}>
                    <IconButton size="md" icon="panelRight" label="检查器"
                      dot={inspectorAttentionDot()}
                      hint={visibleInspector()?'收起检查器':r.sessionAttention().hasAttention?r.sessionAttention().badge+' · 查看任务与公告板':'查看任务、公告板、改动与画布'}
                      selected={!!visibleInspector()} onPress={toggleInspector}/>
                  </If>
                </>}>
                  <>
                    <RemoteStatusPill remote={p.remoteStatus} onPress={p.onRemoteSettings}/>
                    {p.sessionToolbarAction?.()}
                    <If when={topbar.showDesktopRepoMemory()}>
                      <View testID="desktop-compact-header-repo-memory">
                        <IconButton size="md" touch icon="skill"
                          label={pendingMemoryCount()>0?`仓库记忆 (${pendingMemoryCount()} 条待审核)`:'仓库记忆'}
                          hint={pendingMemoryCount()>0?`仓库记忆 · ${pendingMemoryCount()} 条协调员提议待审核`:'查看和管理仓库长期记忆'}
                          badge={pendingMemoryBadge()}
                          tone={pendingMemoryCount()>0?'warning':undefined}
                          selected={!!p.repoMemoryOpen?.()}
                          onPress={openRepoMemoryAuto}/>
                      </View>
                    </If>
                    <If when={topbar.showDesktopMore()}>
                      <DesktopMoreMenu touch/>
                    </If>
                    <If when={topbar.showDesktopInspector()}>
                      <IconButton size="md" touch icon="panelRight" label="检查器"
                        dot={inspectorAttentionDot()}
                        hint={visibleInspector()?'收起检查器':r.sessionAttention().hasAttention?r.sessionAttention().badge+' · 查看任务与公告板':'查看任务、公告板、改动与画布'}
                        selected={!!visibleInspector()} onPress={toggleInspector}/>
                    </If>
                  </>
                </If>
              </Toolbar>
            }>
              <IconButton size="md" touch={p.compact()} icon="arrowLeft" label="返回对话" hint="退出宽屏审查 (Esc)" onPress={r.closeWideDiff}/>
            </If>
          </View>
          <If when={showStatusNotice()}>
            <View style={{marginTop:space.sm,marginHorizontal:gutter()}}>
              {renderStatusNotice()}
            </View>
          </If>
        </View>
      </If>

      <View class="flex-1" style={{minWidth:0,minHeight:0,flexDirection:'column',position:'relative'}}>
        <If when={repo()} else={
          <MotionScope active={baseMotionActive}>
            <View class="flex-1" style={{position:'relative',minHeight:0}}>
              <If when={!!r.activeRepo()} else={<RepositoryWelcome/>}>
                <RepositoryLoadState
                  repo={r}
                  compact={p.compact}
                  showRail={p.showRail}
                  headerHeight={headerHeight}
                  onToggleRail={p.onToggleRail}
                  remoteStatus={p.remoteStatus}
                  onRemoteSettings={p.onRemoteSettings}/>
              </If>
            </View>
          </MotionScope>
        }>

          <View class="flex-1" style={{minHeight:0,flexDirection:'column',position:'relative'}}>
            <If when={!mobileTerminalOpen()}>
              <View style={{position:'absolute',top:headerHeight(),left:0,right:0,zIndex:22,pointerEvents:'none'}}>
                <MotionScope active={baseMotionActive}>
                  <TopProgressBar active={r.repoLoading(r.activeRepo())} accessibilityLabel="正在读取仓库内容"/>
                </MotionScope>
              </View>
            </If>
            <If when={r.mobile && terminalSupported() && terminalMounted() && !!r.activeRepo()}>
              <MotionScope active={()=>mobileTerminalOpen() && !p.mobileDrawerOpen?.()}>
                <View testID="repo-terminal-panel" class="flex-1"
                  importantForAccessibility={mobileTerminalOpen()?'auto':'no-hide-descendants'}
                  accessibilityElementsHidden={!mobileTerminalOpen()}
                  style={{minHeight:0,display:mobileTerminalOpen()?'flex':'none'}}>
                  <RepoTerminal
                    repo={r}
                    root={r.activeRepo()}
                    active={mobileTerminalOpen}
                    layout="fullscreen"
                    onCollapse={closeTerminalView}
                    onCloseView={closeTerminalView}/>
                </View>
              </MotionScope>
            </If>
            <If when={!mobileTerminalOpen() && !isWideDiff()}>
              <If when={inCanvasStage()} else={
                <View ref={v=>{convContainerRef=v;}} onLayout={bumpPetGeometry} class="flex-1 flex-row" style={{minHeight:0}}>
                  <MotionScope active={baseMotionActive}>
                    <CoordinatorPanel repo={r} compact={p.compact} gutter={gutter}
                      topOverlayOffset={headerHeight}
                      scrollValue={r.mobile?threadScrollY:undefined}
                      mobileAgentSheetOpen={mobileAgentSheetOpen}
                      mobileOptionsSheetOpen={mobileOptionsSheetOpen}
                      pet={p.pet}
                      onPreview={openPreview}
                      autoFocusBlocked={()=>!!previewRequest() || !!p.autoFocusBlocked?.()}/>
                  </MotionScope>
                </View>
              }>
                <CanvasStagePanel/>
              </If>
            </If>
            <If when={!mobileTerminalOpen() && isWideDiff()}>
              <View class="flex-1" style={{minHeight:0,flexDirection:'column',paddingTop:headerHeight()}}>
                <View ref={v=>{wideDiffContainerRef=v;}} onLayout={bumpPetGeometry}
                  class="flex-1" style={{minHeight:0,paddingHorizontal:gutter(),paddingTop:space.sm,paddingBottom:space.xs}}>
                  <RepoInspector repo={r} docked expanded defaultTab={lastInspectorTab} onOpenPreview={openPreview}
                    pendingMemoryCount={pendingMemoryCount} onOpenRepoMemory={openRepoMemoryAuto} onPromoteToMemory={p.onPromoteToMemory}/>
                </View>
                <WideDiffComposer/>
              </View>
            </If>
          </View>
        </If>

        <If when={r.mobile && showStatusNotice() && !mobileTerminalOpen()}>
          <View style={{position:'absolute',top:headerHeight()+space.sm,left:gutter(),right:gutter(),zIndex:25,pointerEvents:'box-none'}}>
            {renderStatusNotice()}
          </View>
        </If>
      </View>
    </View>;
  }

  function WideDiffComposer(){
    const drop=createComposerDrop(r);
    return <View ref={v=>{wideComposerRef=v;}} onLayout={bumpPetGeometry} {...drop.files} {...drop.refs}>
      <RepoComposer review repo={r} compact={p.compact} gutter={gutter}
        agentSheetOpen={mobileAgentSheetOpen}
        optionsSheetOpen={mobileOptionsSheetOpen}
        onPreview={openPreview} dragOver={drop.dragOver}/>
    </View>;
  }

  const horizontalWorkspace=()=><SplitGroup axis="horizontal" subtleHandle class="flex-1" disabled={!dockExpanded()} showThumb={dockExpanded()}
    onReset={()=>p.onInspectorWidthChange(null)} handleAccessibilityLabel="调整检查器宽度">
    <ResizablePanel class="flex-1" minSize={dockExpanded()?p.middleMin():0} style={{minWidth:0,minHeight:0,flexDirection:'column'}}>
      {r.mobile && stageDepth
        ? <View class="flex-1" {...(rightEdgePan?.panHandlers??{})} style={{minWidth:0,minHeight:0,flexDirection:'column'}}>
            <MobileStageDepth
              drawerProgress={()=>Math.max(p.leftDrawerProgress?.()??0,rightDrawerProgress())}
              depth={stageDepth.depth}
              active={stageDepth.active}
              covered={stageDepth.covered}
              receded={()=>!!p.mobileDrawerOpen?.() || inspectorSheetOpen()}>
              <WorkspaceContent/>
            </MobileStageDepth>
          </View>
        : <WorkspaceContent/>}
    </ResizablePanel>
    <ResizablePanel fixed visible={dockPanelVisible()} size={dockExpanded()?inspectorWidth():0}
      minSize={dockExpanded()?Math.round(320*textScale()):0} maxSize={dockExpanded()?Math.round(620*textScale()):0}
      onResize={e=>{if(dockExpanded())p.onInspectorWidthChange(e.size);}} style={{minWidth:0,minHeight:0,overflow:'hidden'}}>
      <If when={dockContentMounted()}>
        <View ref={v=>{dockedInspectorRef=v;}} onLayout={bumpPetGeometry}
          class="flex-1" style={{minHeight:0,overflow:'hidden',...(reduceMotion()?{}:{opacity:dockOpacity,transform:[{translateX:dockShift.add(inspectorNudgeX)},{translateY:inspectorNudgeY}]})}}>
          <View class="flex-1" style={{minHeight:0,minWidth:dockExpanded()?undefined:inspectorWidth()}}>
            <RepoInspector repo={r} docked defaultTab={lastInspectorTab} onOpenPreview={openPreview}
              pendingMemoryCount={pendingMemoryCount} onOpenRepoMemory={openRepoMemoryAuto} onPromoteToMemory={p.onPromoteToMemory}/>
          </View>
        </View>
      </If>
    </ResizablePanel>
  </SplitGroup>;

  return <View class="flex-1 bg-background" style={{minWidth:0,minHeight:0,flexDirection:'column'}}
    onLayout={r.mobile?undefined:e=>{
      const h=e.bounds.size.height;
      if(h>0 && Math.abs(h-workspaceHeight())>0.5)workspaceHeight.set(h);
    }}>
    <ErrorBoundary fallback={(err,reset)=><View class="flex-1 items-center justify-center p-6 gap-3 bg-background">
      <Text class={headingClass}>工作区界面出错</Text>
      <Text class={captionClass}>重新加载不会丢失会话数据。</Text>
      <Text class={captionClass} style={{maxWidth:520,textAlign:'center'}}>{err instanceof Error && err.message ? err.message : String(err)}</Text>
      <Action variant="primary" centered label="重新加载" onPress={reset}/>
    </View>}>
      {r.mobile
        ? horizontalWorkspace()
        : <SplitGroup
            axis="vertical"
            subtleHandle={false}
            class="flex-1"
            disabled={!desktopTerminalDrawer()}
            showThumb={false}
            onReset={()=>p.onTerminalHeightChange(null)}
            handleAccessibilityLabel="调整终端高度">
            <ResizablePanel
              class="flex-1"
              visible={!desktopTerminalMaximized()}
              minSize={desktopTerminalDrawer()?TERMINAL_WORKSPACE_MIN_HEIGHT:0}
              style={{minWidth:0,minHeight:0,flexDirection:'column',overflow:'hidden'}}>
              <MotionScope active={()=>!desktopTerminalMaximized()}>
                <View class="flex-1"
                  importantForAccessibility={desktopTerminalMaximized()?'no-hide-descendants':'auto'}
                  accessibilityElementsHidden={desktopTerminalMaximized()}
                  style={{minWidth:0,minHeight:0,flexDirection:'column',display:desktopTerminalMaximized()?'none':'flex'}}>
                  {horizontalWorkspace()}
                </View>
              </MotionScope>
            </ResizablePanel>
            <ResizablePanel
              fixed
              visible={desktopTerminalOpen()}
              size={desktopTerminalOpen()?(desktopTerminalMaximized()?containerHeight():resolvedTerminalHeight()):0}
              minSize={desktopTerminalOpen()?(desktopTerminalMaximized()?0:terminalMinHeight()):0}
              maxSize={desktopTerminalOpen()?(desktopTerminalMaximized()?containerHeight():terminalMaxHeight()):0}
              onResize={e=>{if(desktopTerminalDrawer())p.onTerminalHeightChange(clampTerminalHeight(e.size,containerHeight()));}}
              style={{minWidth:0,minHeight:0,overflow:'hidden',flexDirection:'column'}}>
              <If when={terminalSupported() && terminalMounted() && !!r.activeRepo()}>
                <MotionScope active={desktopTerminalOpen}>
                  <View ref={v=>{terminalDrawerRef=v;}} onLayout={bumpPetGeometry}
                    testID="repo-terminal-panel" class="flex-1"
                    importantForAccessibility={desktopTerminalOpen()?'auto':'no-hide-descendants'}
                    accessibilityElementsHidden={!desktopTerminalOpen()}
                    style={{minWidth:0,minHeight:0,display:desktopTerminalOpen()?'flex':'none',flexDirection:'column'}}>
                    <RepoTerminal
                      repo={r}
                      root={r.activeRepo()}
                      active={desktopTerminalOpen}
                      layout="drawer"
                      maximized={terminalMaximized}
                      onToggleMaximize={()=>terminalMaximized.set(!terminalMaximized())}
                      onCollapse={closeTerminalView}
                      onCloseView={closeTerminalView}/>
                  </View>
                </MotionScope>
              </If>
            </ResizablePanel>
          </SplitGroup>}
      <If when={r.mobile} else={
        <AppSheet side="right" fullScreen={false} surface="card" open={inspectorSheetOpen()}
          popupStyle={{maxWidth:480}}
          onOpenChange={e=>{
            if(e.open)return;
            r.closeInspector();
          }} accessibilityLabel="检查器">
          <View class="flex-1" style={{minHeight:0,...(reduceMotion() || !p.pet?{}:{transform:[{translateX:inspectorNudgeX},{translateY:inspectorNudgeY}]})}}>
            <RepoInspector repo={r} docked={false} defaultTab={lastInspectorTab} canRetro={canRetro} onOpenRetro={p.onOpenRetro} onOpenPreview={openPreview}
              pendingMemoryCount={pendingMemoryCount} onOpenRepoMemory={openRepoMemoryAuto} onPromoteToMemory={p.onPromoteToMemory}/>
          </View>
        </AppSheet>
      }>
        <MobileEdgeDrawer side="right"
          progress={rightDrawerProgress}
          open={inspectorSheetOpen()}
          onOpenChange={e=>{
            if(e.open){
              if(!!repo() && !!rid() && !terminalOpen()){
                const tab=lastInspectorTab();
                r.openInspector({kind:r.mainView()==='canvas' && tab==='canvas'?'tasks':tab});
              }
              return;
            }
            if(e.reason==='cancel')r.stepBackInspector();
            else r.closeInspector();
          }}
          accessibilityLabel="检查器"
          stageDepth={stageDepth}
          closeEdgeOnly
          closeEdgeWidth={36}
          canStepBack={()=>!!r.previousInspector()}
          onStepBack={()=>{r.stepBackInspector();}}
          escapeBlocked={()=>!!p.mobileModalOpen?.() || r.diffFilePickerOpen() || !!previewRequest()}>
          <RepoInspector repo={r} docked={false} defaultTab={lastInspectorTab} canRetro={canRetro} onOpenRetro={p.onOpenRetro} onOpenPreview={openPreview}
            pendingMemoryCount={pendingMemoryCount} onOpenRepoMemory={openRepoMemoryAuto} onPromoteToMemory={p.onPromoteToMemory}/>
        </MobileEdgeDrawer>
      </If>
      <AttachmentPreviewDialog repo={r} request={previewRequest} onClose={closePreview}/>
    </ErrorBoundary>
  </View>;
}
