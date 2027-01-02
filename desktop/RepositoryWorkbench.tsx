import {Animated,batch,cleanup,computed,createAnimatedValue,effect,ErrorBoundary,keyboardFrame,keymap,linkedSignal,platform,reduceMotion,safeArea,signal,Text,untracked,View,windowSize,type CompositeAnimation,type JSX,type Signal} from 'nsh';
import {Button} from 'nsh/base';
import {
  Action,AppMenu,AppMenuItem,AppMenuSeparator,AppPopover,AppScroll,AppSheet,AppTab,AppTabs,Glyph,IconButton,MobileEdgeDrawer,MobileStageDepth,MotionScope,RemoteStatusPill,ResizablePanel,Spinner,SplitGroup,StatusDot,StatusHint,Toolbar,TopProgressBar,
  captionClass,chatLayout,chatType,codeFont,color,createMobileEdgeOpenResponder,createMobileStageDepth,focusRingClass,hapticSelection,headingClass,layoutSpace,
  mobileFloatingHeaderFadeTail,mobileFloatingHeaderOffset,mobileFloatingHeaderPadBottom,mobileFloatingHeaderPadTop,mobileHeaderBackdropSurface,mobileHeaderIslandSurface,mobileMinimalCardSurface,mobileTouchSize,
  pressScale,pressTransition,radius,softShadow,space,spring,springLayout,syncLayoutHeight,tabular,textScale,tooltip,typeClass,typeScale,type MobileStageDepthController,type SemanticTone,type SymbolName
} from '../shared/ui';
import {CoordinatorPanel,createComposerDrop,requirementStateTone,requirementStatusLabel} from './CoordinatorPanel';
import {CanvasStageStatusBar} from './components/CanvasStageStatusBar';
import {RepoComposer} from './components/RepoComposer';
import {AttachmentPreviewDialog} from './components/AttachmentPreviewDialog';
import {createWorkbenchPreviewState} from './store/mediaPlayback';
import {RepoInspector} from './components/RepoInspector';
import {RepoInspectorCanvas,type CanvasRequestedFile} from './components/RepoInspectorCanvas';
import {requirementActivity} from './components/inspectorShared';
import {RepoTerminal} from './components/RepoTerminal';
import {ToolbarTitle} from './components/ToolbarTitle';
import {RepositoryWelcomeFolder} from './components/RepositoryWelcomeFolder';
import {RepositoryLoadState} from './components/RepositoryLoadState';
import {
  DELIVERY_CONFLICT_CODE,hasCandidateConflict,isDisconnectErrorMessage,isRequirementActive,parseWorkspaceChanges,repoBasename,requirementStateLabel,selectCanvasBuildView,
  type BoardPost,type MainViewMode,type PeerRole,type RepoInfo,type RepoInspectorItem,type RepoInspectorTab,type RepoSnapshot,type RepoStore,type Requirement,type SessionBoardAttention
} from './store/repoStore';
import type {RepoMemoryTab} from './store/repoMemoryStore';

export const TERMINAL_HEIGHT_STORAGE_KEY='terminal-height';
export const TERMINAL_HEIGHT_MIN=160;
export const TERMINAL_HEIGHT_MAX=800;
export const TERMINAL_WORKSPACE_MIN_HEIGHT=180;
const TERMINAL_COMPACT_MIN=120;
const EMPTY_PENDING_PATHS:string[]=[];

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

export type DesktopTopbarItem='terminal'|'sessionAction'|'remoteStatus'|'more'|'inspector';
export type DesktopMoreMenuItem='git'|'repoMemory'|'terminal'|'retro';
export type MobileActionsIslandItem='inspector'|'more';
export type MobileMoreMenuItem='git'|'repoMemory'|'terminal'|'handoff';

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
      return item.kind==='git'?item:null;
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
  const showDesktopGit=computed(()=>!r.mobile && !!repo());
  const showDesktopTerminal=computed(()=>!r.mobile && !options.compact() && canTerminal());
  const showDesktopMoreTerminal=computed(()=>!r.mobile && options.compact() && canTerminal());
  const showDesktopRetro=computed(()=>!r.mobile && canRetro() && !!options.hasOpenRetro?.());
  const showDesktopMore=computed(()=>showDesktopGit() || showDesktopRepoMemory() || showDesktopMoreTerminal() || showDesktopRetro());
  const showDesktopInspector=computed(()=>!r.mobile && !!repo() && !!rid());
  const repoRoot=computed(()=>repo()?.root);
  const desktopMoreOpen=linkedSignal(()=>{
    void repoRoot();void rid();void showDesktopMore();void showDesktopMoreTerminal();
    return false;
  });
  const inCanvasMainView=computed(()=>r.mainView?.()==='canvas');
  const showMainViewSwitch=computed(()=>
    !!repo()
    && !!rid()
    && !options.terminalOpen()
    && (!!r.hasSessionCanvases?.() || inCanvasMainView())
  );

  const showMobileInspector=computed(()=>!!repo() && !!rid() && !options.terminalOpen());
  const showMobileGit=computed(()=>!options.terminalOpen() && !!repo());
  const showMobileRepoMemory=computed(()=>!options.terminalOpen() && !!repo() && !!options.hasOpenRepoMemory?.());
  const showMobileTerminal=computed(()=>!options.terminalOpen() && canTerminal());
  const showHandoff=computed(()=>!options.terminalOpen() && !!options.mobileSessionActions?.canHandoff());
  const hasHeavyMobileMenuItems=computed(()=>showMobileTerminal() || showHandoff());
  const showMobileMore=computed(()=>showMobileGit() || showMobileRepoMemory() || hasHeavyMobileMenuItems());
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
    if(showDesktopTerminal())items.push('terminal');
    if(options.hasSessionToolbarAction?.())items.push('sessionAction');
    if(options.hasRemoteStatus?.())items.push('remoteStatus');
    if(showDesktopMore())items.push('more');
    if(showDesktopInspector())items.push('inspector');
    return items;
  });

  const desktopMoreItems=computed<DesktopMoreMenuItem[]>(()=>{
    if(r.mobile)return [];
    const items:DesktopMoreMenuItem[]=[];
    if(showDesktopGit())items.push('git');
    if(showDesktopRepoMemory())items.push('repoMemory');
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
    if(showMobileGit())items.push('git');
    if(showMobileRepoMemory())items.push('repoMemory');
    if(showMobileTerminal())items.push('terminal');
    if(showHandoff())items.push('handoff');
    return items;
  });

  return {
    canTerminal,canRetro,visibleInspector,pendingMemoryCount,pendingMemoryBadge,
    showDesktopRepoMemory,showDesktopGit,showDesktopTerminal,showDesktopMoreTerminal,showDesktopRetro,showDesktopMore,showDesktopInspector,
    desktopMoreOpen,desktopMoreSelected:desktopMoreOpen,
    inCanvasMainView,showMainViewSwitch,
    showMobileInspector,showMobileGit,showMobileRepoMemory,showMobileTerminal,showHandoff,hasHeavyMobileMenuItems,showMobileMore,showMobileActionsIsland,handoffWarning,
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
  onOpenSettings?:()=>void;
  repoMemoryOpen?:()=>boolean;
  remoteStatus?:()=>{name:string;status:string;tone:SemanticTone};
  onRemoteSettings?:()=>void;
  sessionToolbarAction?:()=>JSX.Element;
  gutter?:()=>number;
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
  const columnWidth=signal(0);
  const narrowTopbar=computed(()=>columnWidth()>0?columnWidth()<=560*textScale():p.compact());
  const topbar=createWorkbenchTopbarState({
    repo:r,
    compact:narrowTopbar,
    terminalOpen,
    canTerminal,
    hasOpenRetro:()=>!!p.onOpenRetro,
    hasOpenRepoMemory:()=>!!p.onOpenRepoMemory,
    hasRemoteStatus:()=>!!p.remoteStatus && p.remoteStatus().status!=='已加密连接',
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
  const gutter=()=>{
    if(isWideDiff())return space.md;
    if(!inConversation())return p.compact()?space.lg:(p.gutter?.()??chatLayout.gutter);
    if(r.mobile || p.compact())return space.md;
    return Math.max(space.xl,Math.floor((columnWidth()-936)/2));
  };
  const titleGutter=()=>narrowTopbar()?space.md:gutter();
  const repoName=()=>repoBasename(repo()!.root);
  const branchName=()=>repo()!.branch || '游离 HEAD';
  const branchContext=()=>(r.isRemotePeer?r.resolvePeerName(r.peerId)+' / ':'')+repoName()+' / '+branchName();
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
    if(rid())r.toggleTasksInspector();
    else if(repo())r.openGitInspector();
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
  const showMobileMainViewSwitch=computed(()=>!isWideDiff() && topbar.showMainViewSwitch());
  const sessionStatus=computed<{label:string;tone:SemanticTone;activity:'static'|'running'|'waiting'}>(()=>{
    const current=req();
    if(!current)return {label:'',tone:'muted',activity:'static'};
    const {state,executionState:exec}=current;
    const delivery=r.deliveryError();
    if(state==='delivery_interrupted' || exec==='delivery_interrupted'){
      return {label:'交付中断',tone:'danger',activity:'static'};
    }
    if(exec==='integration_conflict' || hasCandidateConflict(current)){
      return {label:'整合冲突',tone:'danger',activity:'static'};
    }
    if(delivery?.requirement===current.id){
      const conflict=delivery.code===DELIVERY_CONFLICT_CODE || !!delivery.conflicts?.length;
      return {label:conflict?'交付冲突':'交付失败',tone:'danger',activity:'static'};
    }
    const tone=requirementStateTone(state);
    if(tone==='danger' || requirementStateTone(exec)==='danger'){
      return {label:state==='inspect' || exec==='inspect'?'需处理':'执行失败',tone:'danger',activity:'static'};
    }
    const question=r.activeQuestion();
    if(question)return {label:question.mergeCandidate?'待确认合并':'待回答',tone:'warning',activity:'waiting'};
    if(state==='paused' || exec==='paused')return {label:'已暂停',tone:'warning',activity:'static'};
    if(current.error)return {label:'需处理',tone:'danger',activity:'static'};
    const discussion=currentDiscussion();
    const label=requirementStatusLabel(current,discussion);
    if(state==='draft' && discussion && discussion.status!=='confirmed'){
      return {label,tone:'warning',activity:'waiting'};
    }
    const activity=requirementActivity(state)??'static';
    if(activity!=='static')return {label,tone,activity};
    if(exec && requirementActivity(exec)==='running'){
      return {label:requirementStateLabel({state:exec}),tone:requirementStateTone(exec),activity:'running'};
    }
    if(r.discussing() || r.interrupting() || current.nativeLive || r.liveStream()?.text.trim()){
      return {label:r.interrupting()?'正在中断':'处理中',tone:'primary',activity:'running'};
    }
    if(exec==='artifact_ready' || state==='artifact_ready'){
      if(current.candidateReview?.status==='running')return {label:'审查中',tone:'primary',activity:'running'};
      return {label:'候选就绪',tone:'success',activity:'static'};
    }
    return {label,tone,activity};
  });
  const sessionActivity=()=>r.disconnected() || r.snapshot()?.cached?'static':sessionStatus().activity;
  const showSessionStatus=computed(()=>sessionStatus().tone!=='muted');
  const chatTabDot=()=>showSessionStatus()?sessionStatus().tone:undefined;

  const mobileSessionStatus=computed(()=>requirementStatusLabel(req(),currentDiscussion()));
  const waitingOnUserPrompt=computed(()=>{
    const state=req()?.state;
    const discussion=currentDiscussion();
    return (state==='draft' && !!discussion && discussion.status!=='confirmed') || !!r.activeQuestion();
  });
  const mobileSessionActivity=computed(()=>{
    if(waitingOnUserPrompt())return 'waiting';
    return requirementActivity(req()?.state);
  });
  const mobileSessionTone=computed<SemanticTone>(()=>{
    const base=requirementStateTone(req()?.state);
    if(base==='danger')return 'danger';
    if(waitingOnUserPrompt())return 'warning';
    return base;
  });
  const mobileChatTabDot=computed<{tone:SemanticTone;activity:'static'|'running'|'waiting'}|undefined>(()=>{
    const current=req();
    if(!current)return undefined;
    const exec=current.executionState??current.state;
    if(mobileSessionTone()==='danger' || !!current.error || !!r.deliveryError()){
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
      || mobileSessionActivity()==='running'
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
  const desktopMoreOpen=topbar.desktopMoreOpen;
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

  function MobileMenuItem(item:{icon:SymbolName;label:string;detail?:string;hint:string;disabled?:boolean;warning?:boolean;onPress:()=>void}){
    const itemRadius=()=>Math.max(radius.md,mobileIslandSize()/2-space.sm);
    const a11yLabel=()=>item.detail?`${item.label}，${item.detail}`:item.label;
    return <Button disabled={item.disabled} accessibilityLabel={a11yLabel()} accessibilityHint={item.hint}
      class={`flex-row items-center ${layoutSpace.cardGap} ${layoutSpace.rowPad} hover:bg-muted active:bg-muted/80 disabled:opacity-45 ${focusRingClass}`}
      style={{minHeight:mobileIslandSize(),borderRadius:itemRadius(),...pressTransition()}} activeStyle={{opacity:0.78}}
      onPress={()=>{hapticSelection();batch(()=>{moreOpen.set(false);item.onPress();});}}>
      <View style={{flexShrink:0}}><Glyph name={item.icon} size={18}/></View>
      <Text class="text-foreground" style={{...typeScale.heading,fontWeight:500,minWidth:0,flexShrink:1}}>{item.label}</Text>
      <If when={item.detail}>
        {detail=><Text class={captionClass} style={{...tabular,marginLeft:'auto',flexShrink:1,minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>{detail()}</Text>}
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
      trigger={<Action variant="ghost" size="lg" centered touch icon="more" label="更多" hasPopup expanded={showMore() && moreOpen()}
        dot={mobileMoreDot()} dotTestID="mobile-header-more-dot"/>}>
      <AppScroll style={{minHeight:0,maxHeight:maxHeight(),flexShrink:1}}>
        <View testID="mobile-more-menu" class="p-2">
          <If when={showMobileMainViewSwitch()}>
            <View class="px-3 py-2 gap-1">
              <Text class={`${typeClass.label} font-semibold text-foreground`}
                style={{numberOfLines:2,textOverflow:'ellipsis'}}>{mobileHeaderTitle()}</Text>
              <RemoteStatusPill remote={p.remoteStatus} onPress={p.onRemoteSettings}/>
            </View>
          </If>
          <If when={topbar.showMobileGit()}>
            <MobileMenuItem icon="branch" label="Git 管理"
              detail={localChangeCount()>0?`${localChangeCount()} 项改动`:(repo()?.branch || undefined)}
              hint="查看分支、改动与 GitHub"
              onPress={()=>r.openGitInspector()}/>
          </If>
          <If when={topbar.showMobileRepoMemory()}>
            <MobileMenuItem icon="skill" label="仓库记忆"
              detail={pendingMemoryCount()>0?`${pendingMemoryCount()} 条待审`:undefined}
              warning={pendingMemoryCount()>0}
              hint="管理仓库长期记忆与待审提议"
              onPress={openRepoMemoryAuto}/>
          </If>
          <If when={(topbar.showMobileGit() || topbar.showMobileRepoMemory()) && topbar.hasHeavyMobileMenuItems()}>
            <View accessible={false} class="my-1 mx-3 border-t border-border"/>
          </If>
          <If when={topbar.showMobileTerminal()}>
            <MobileMenuItem icon="terminal" label="终端" hint="打开仓库终端" onPress={openTerminal}/>
          </If>
          <If when={topbar.showHandoff()}>
            <MobileMenuItem icon="remote" label="跨机迁移 / 投递"
              detail={topbar.handoffWarning()?'已迁出':undefined}
              hint="向其他 PC 迁移会话或投递补丁"
              warning={topbar.handoffWarning()} onPress={mobileActions!.openHandoff}/>
          </If>
        </View>
      </AppScroll>
    </AppPopover>;
  }

  function DesktopMoreMenu(){
    const pending=()=>topbar.showDesktopRepoMemory()?pendingMemoryCount():0;
    return <AppMenu open={desktopMoreOpen()} onOpenChange={e=>desktopMoreOpen.set(e.open)}
      placement="bottom" align="end" minWidth={204}
      header={<If when={req()?.handoffFromPc}>
        {fromPc=><Text class={`${captionClass} px-3 py-2`} style={{maxWidth:240}}>
          {'迁移自 '+r.resolvePeerName(fromPc())}
        </Text>}
      </If>}
      trigger={<IconButton size="md" icon="more" hasPopup
        label={pending()?`更多操作，仓库记忆 ${pending()} 条待审`:'更多操作'}
        badge={pending()?pendingMemoryBadge():undefined}
        expanded={desktopMoreOpen()} selected={topbar.desktopMoreSelected()}/>}>
      <>
        <If when={topbar.showDesktopGit()}>
          <AppMenuItem size="sm" icon="branch"
            label={r.activeInspector()?.kind==='git'?'收起 Git 管理':'Git 管理'}
            onSelect={()=>{desktopMoreOpen.set(false);r.toggleGitInspector();}}/>
        </If>
        <If when={topbar.showDesktopRepoMemory()}>
          <AppMenuItem size="sm" icon="skill" label={pending()?`仓库记忆 (${pending()} 条待审)`:'仓库记忆'}
            onSelect={()=>{desktopMoreOpen.set(false);openRepoMemoryAuto();}}/>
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
        <RepositoryWelcomeFolder mobile={r.mobile} addFeedback={addFeedback}/>
        <View class="items-center gap-2" style={{width:'100%'}}>
          <Text role="header" accessibilityLevel={2} class={`text-center ${typeClass.display} text-foreground`}>
            {r.mobile?'尚未添加仓库':'从 Git 仓库开始'}
          </Text>
          <Text class="text-center text-muted-foreground" style={chatType.body}>
            {r.mobile?'在 PC 侧栏添加本地 Git 仓库。':'添加本地仓库，开始协作与审查改动。'}
          </Text>
        </View>
        <If when={!r.mobile}>
          <View style={{width:'100%',maxWidth:280}}>
            <Action variant="primary" size="lg" centered fullWidth={p.compact()}
              leadingIcon="plus" label="添加本地仓库" onPress={addRepository}/>
          </View>
        </If>
      </View>
    </AppScroll>;
  }

  function MainViewSwitcher(opt:{glass?:boolean}){
    const tabStyle=()=>opt.glass?{minWidth:mobileIslandSize(),paddingHorizontal:space.sm}:undefined;
    const hasActiveCanvasBuild=computed(()=>(req()?.canvasBuildViews??[]).some(view=>!!view.activeLabel));
    const canvasTabDot=()=>r.mainView()!=='canvas' && hasActiveCanvasBuild()?'primary' as const:undefined;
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
        accessibilityLabel={!r.mobile && chatTabDot()?'对话，'+sessionStatus().label:'对话'}
        style={tabStyle()}
        selected={r.mainView()!=='canvas'}
        dot={r.mobile?mobileChatTabDot()?.tone:chatTabDot()}
        dotActivity={r.mobile?mobileChatTabDot()?.activity:sessionActivity()}
        onPress={()=>{
          hapticSelection();
          if(r.mainView()==='canvas')r.exitCanvasStage(true);
        }}/>
      <AppTab
        testID="main-view-tab-canvas"
        label="画布"
        accessibilityLabel={canvasTabDot()?'画布，构建中':'画布'}
        style={tabStyle()}
        selected={r.mainView()==='canvas'}
        dot={canvasTabDot()}
        dotActivity={canvasTabDot()?'running':'static'}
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
    effect(()=>{
      if(!activeQuestion() && untracked(stagePicked).options.length){
        stagePicked.set({key:'',options:[]});
      }
    });
    const activeStageCanvas=computed(()=>{
      const list=r.canvases();
      const explicit=r.stageCanvasId()??'';
      if(explicit){
        const matched=list.find(item=>item.id===explicit);
        if(matched)return matched;
      }
      return list.find(item=>!item.archived)??list[0]??null;
    });
    const activeBuildView=computed(()=>selectCanvasBuildView(req(),{
      canvasId:activeStageCanvas()?.id??r.stageCanvasId(),
      canvasSlug:activeStageCanvas()?.slug
    }));
    const stagePendingPaths=computed<string[]>(()=>activeBuildView()?.pendingPaths??EMPTY_PENDING_PATHS);
    let requestedFileSeq=0;
    const requestedFile=linkedSignal<CanvasRequestedFile|null>(()=>{
      void r.activeRepo();
      void rid();
      return null;
    });
    const handleSelectBuildFile=(target:{canvasId:string;path:string})=>{
      const path=target.path.trim();
      if(!path)return;
      const canvasId=target.canvasId.trim() || untracked(activeStageCanvas)?.id || untracked(r.stageCanvasId) || '';
      if(!canvasId)return;
      requestedFile.set({canvasId,path,seq:++requestedFileSeq});
    };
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
        buildView={activeBuildView}
        selected={stageSelected}
        onToggleOption={toggleStageOption}
        onSelectFile={handleSelectBuildFile}
        onBackToChat={()=>r.exitCanvasStage(true)}/>
      <View {...drop.refs}>
        <RepoComposer review repo={r} compact={p.compact} gutter={gutter}
          bottomInset={stageBottomInset}
          agentSheetOpen={mobileAgentSheetOpen}
          optionsSheetOpen={mobileOptionsSheetOpen}
          onPreview={openPreview}
          dragOver={drop.dragOver}
          selectedOptions={stageSelectedOptions}
          onRestoreOptions={selection=>stagePicked.set(selection)}
          onRemoveOption={removeStageOption}
          onClearOptions={clearStageOptions}
          autoFocusBlocked={()=>!!previewRequest() || !!p.autoFocusBlocked?.()}/>
      </View>
    </View>;

    return <View testID="canvas-stage-panel" class="flex-1 bg-background"
      style={{minWidth:0,minHeight:0,flexDirection:'column',paddingTop:headerHeight()}}
      {...drop.files}>
      <MotionScope active={baseMotionActive}>
        <View class="flex-1" style={{minWidth:0,minHeight:0,flexDirection:'column'}}>
          <RepoInspectorCanvas
            repo={r}
            variant="stage"
            compact={p.compact() || r.mobile}
            pendingPaths={stagePendingPaths}
            requestedFile={requestedFile}/>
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
        ? mobileMinimalCardSurface({level:'inset',tone:'danger',radius:16})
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
            <Action variant="text" size={r.mobile?'md':'sm'} compact={!r.mobile} touch={r.mobile}
              label={statusDetailOpen()?'收起详情':'查看详情'}
              expanded={statusDetailOpen()}
              onPress={()=>statusDetailOpen.set(!statusDetailOpen())}/>
          </If>
          <IconButton size={r.mobile?'md':'sm'} compact={!r.mobile} touch={r.mobile} round icon="close" label="关闭提示" onPress={()=>r.setStatus('')}/>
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

    const renderSessionStatus=()=><StatusHint label={sessionStatus().label} description={req()?.goal} placement="bottom"
      style={{minWidth:0,maxWidth:'100%',flexShrink:0}}
      trigger={<View class="flex-row items-center gap-1"
        style={{minWidth:0,minHeight:20}}>
        <StatusDot tone={sessionStatus().tone} activity={sessionActivity()}/>
        <Text class={`${typeClass.caption} font-medium text-foreground`} style={{minWidth:0,flexShrink:1}}>
          {sessionStatus().label}
        </Text>
      </View>}/>;

    const renderMobileSessionStatus=()=><StatusHint label={mobileSessionStatus()} description={req()?.goal} placement="bottom"
      style={{minWidth:0,maxWidth:'100%',flexShrink:0}}
      trigger={<View class="flex-row items-center gap-1" style={{minWidth:0}}>
        <View style={{flexShrink:0}}>
          <StatusDot tone={mobileSessionTone()} activity={mobileSessionActivity()}/>
        </View>
        <Text class={`${typeClass.caption} font-medium text-muted-foreground`}
          style={{minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
          {mobileSessionStatus()}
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

    const mobileRemoteHitSlop=()=>{
      const padY=Math.max(space.sm,Math.ceil((mobileIslandSize()-typeScale.caption.lineHeight)/2));
      return {top:padY,bottom:padY,left:1,right:space.sm};
    };

    return <View class="flex-1" style={{minWidth:0,minHeight:0,flexDirection:'column',position:'relative'}}>
      <If when={!r.mobile} else={
        <If when={!mobileTerminalOpen()}>
          <MotionScope active={baseMotionActive}>
            <View testID="mobile-floating-header"
            onLayout={syncLayoutHeight(measuredHeaderHeight)}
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
                <Action variant="ghost" size="lg" centered touch icon="sidebar" label="展开导航" onPress={p.onToggleRail}/>
              </View>
            </If>

            <View class="flex-1 justify-center" style={{minWidth:0,paddingLeft:showMobileMainViewSwitch()?0:space.xs,pointerEvents:'box-none'}}>
              <If when={!showMobileMainViewSwitch()} else={<MainViewSwitcher glass/>}>
                <Text testID="mobile-header-title" role="header" accessibilityLevel={1} class={`${typeClass.heading} text-foreground`}
                  style={{minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>
                  {mobileHeaderTitle()}
                </Text>
                <If when={hasMobileSessionMeta()}>
                  <View testID="mobile-header-session-meta" class="justify-center" style={{minWidth:0,pointerEvents:'box-none'}}>
                    <View testID="mobile-header-status" class="flex-row items-center gap-1" style={{minWidth:0}}>
                      {renderMobileSessionStatus()}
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
                            hitSlop={mobileRemoteHitSlop()}
                            onPress={()=>{hapticSelection();p.onRemoteSettings?.();}}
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
                <If when={!showMobileMainViewSwitch() && !hasMobileSessionMeta()}>
                  <RemoteStatusPill remote={p.remoteStatus} onPress={p.onRemoteSettings}/>
                </If>
                <If when={topbar.showMobileActionsIsland()}>
                  <View testID="mobile-header-actions-island" class="flex-row items-center rounded-full overflow-hidden"
                    style={{minHeight:mobileIslandSize(),minWidth:mobileIslandSize(),flexShrink:0,...mobileHeaderIslandSurface()}}>
                    <If when={topbar.showMobileInspector()}>
                      <Action variant="ghost" size="lg" centered touch icon="panelRight" label="检查器"
                        selected={!!visibleInspector()}
                        dot={inspectorAttentionDot()}
                        dotTestID="mobile-header-inspector-dot"
                        hint={visibleInspector()?'收起检查器':r.sessionAttention().hasAttention?r.sessionAttention().badge+' · 打开检查器':'打开检查器'}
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
                <Action variant="ghost" size="lg" centered touch icon="back" label="返回对话" hint="退出代码审查" onPress={r.closeWideDiff}/>
              </View>
            </If>
          </View>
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
            const w=e.bounds.size.width;
            if(w>0 && Math.abs(w-untracked(columnWidth))>0.5)columnWidth.set(w);
            syncLayoutHeight(measuredHeaderHeight)(e);
          }}
          style={{position:'absolute',top:0,left:0,right:0,flexDirection:'column',zIndex:20,pointerEvents:'box-none'}}>
          <View accessible={false} class="bg-background border-b border-border/60"
            style={{position:'absolute',top:0,left:0,right:0,bottom:0,pointerEvents:'none'}}/>
          <View class="flex-row flex-wrap items-center justify-end"
            style={{
              minHeight:chatLayout.toolbar,alignContent:'center',
              columnGap:narrowTopbar()?space.sm:space.md,rowGap:space.xs,
              paddingHorizontal:titleGutter(),paddingVertical:space.xs
            }}>
            <View class="flex-row items-center gap-2" style={{flexGrow:1,flexShrink:1,flexBasis:272*textScale(),minWidth:0}}>
              <If when={!p.showRail()}>
                <IconButton size="md" icon="sidebar" label="展开导航" onPress={p.onToggleRail}/>
              </If>
              <View class="flex-1 justify-center" style={{minWidth:0}}>
                <ToolbarTitle title={repo()?(req()?.goal || '新会话'):r.activeRepo()?repoBasename(r.activeRepo()):'仓库开发'}/>
                <If when={repo()}>
                  <View class="flex-row flex-wrap items-center gap-x-2" style={{minWidth:0,rowGap:space.xs}}>
                    <If when={showSessionStatus()}>
                      <MotionScope active={baseMotionActive}>{renderSessionStatus()}</MotionScope>
                    </If>
                    <If when={r.disconnected() || r.snapshot()?.cached}>
                      <Text accessibilityLiveRegion="polite" class={`${typeClass.caption} font-medium text-destructive shrink-0`}>
                        {r.snapshot()?.cached?'离线缓存':'连接中断'}
                      </Text>
                    </If>
                    <View class="flex-row items-center gap-2"
                      style={{minWidth:0,flexGrow:1,flexShrink:1,flexBasis:(localChangeCount()>0?176:112)*textScale()}}>
                      <Button testID="header-git-branch"
                        accessibilityLabel={'Git 分支 '+branchContext()}
                        accessibilityHint="管理 Git 分支"
                        tooltip={tooltip('管理 Git 分支 '+branchContext())}
                        onPress={()=>{hapticSelection();r.openGitInspector({section:'branches'});}}
                        class={'flex-row items-center gap-1 px-1 rounded-md hover:bg-muted/70 active:bg-muted '+focusRingClass}
                        style={{flexShrink:1,minWidth:0,minHeight:20,...pressTransition()}}>
                        <Glyph name="branch" size={12} tone="muted"/>
                        <If when={r.isRemotePeer}>
                          <Text testID="remote-peer-header-badge" class={`${typeClass.caption} font-medium text-foreground`}
                            style={{minWidth:0,flexShrink:1,maxWidth:'32%',numberOfLines:1,textOverflow:'ellipsis'}}>
                            {r.resolvePeerName(r.peerId)}
                          </Text>
                        </If>
                        <Text class={captionClass} style={{minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
                          {repoName()}
                        </Text>
                        <Text class={captionClass} style={{flexShrink:0}}>/</Text>
                        <Text class={captionClass} style={{minWidth:0,flexShrink:1,numberOfLines:1,textOverflow:'ellipsis'}}>
                          {branchName()}
                        </Text>
                      </Button>
                      <If when={localChangeCount()>0}>
                        <Button testID="header-git-changes"
                          accessibilityLabel={'查看 Git 本地改动（'+localChangeCount()+' 项）'}
                          accessibilityHint="查看本地改动"
                          tooltip={tooltip('查看本地改动')}
                          onPress={()=>{hapticSelection();r.openGitInspector({section:'changes'});}}
                          class={'flex-row items-center px-1 rounded-md hover:bg-muted/70 active:bg-muted '+focusRingClass}
                          style={{flexShrink:0,minHeight:20,...pressTransition()}}>
                          <Text class={captionClass} style={{...tabular,numberOfLines:1}}>
                            {localChangeCount()+' 项改动'}
                          </Text>
                        </Button>
                      </If>
                    </View>
                  </View>
                </If>
              </View>
            </View>
            <If when={isWideDiff()} else={
              <View class="flex-row flex-wrap items-center justify-end gap-2" style={{maxWidth:'100%'}}>
                <If when={topbar.showMainViewSwitch()}>
                  <View style={{minWidth:0,maxWidth:'100%'}}>
                    <MotionScope active={baseMotionActive}><MainViewSwitcher/></MotionScope>
                  </View>
                </If>
                <Toolbar axis="horizontal" accessibilityLabel="仓库操作" class="flex-row flex-wrap items-center justify-end gap-1" style={{maxWidth:'100%'}}>
                  <If when={topbar.showDesktopTerminal()}>
                    <IconButton size="md" icon="terminal"
                      label="终端" hint={(desktopTerminalOpen()?'收起终端':'打开终端')+' ('+keymap.label('ctrl+`')+')'}
                      expanded={desktopTerminalOpen()} selected={desktopTerminalOpen()} onPress={()=>desktopTerminalOpen()?closeTerminalView():openTerminal()}/>
                  </If>
                  {p.sessionToolbarAction?.()}
                  <RemoteStatusPill remote={p.remoteStatus} onPress={p.onRemoteSettings}/>
                  <If when={topbar.showDesktopMore()}>
                    <DesktopMoreMenu/>
                  </If>
                  <If when={topbar.showDesktopInspector()}>
                    <IconButton size="md" icon="panelRight" label="检查器"
                      dot={inspectorAttentionDot()}
                      hint={visibleInspector()?'收起检查器':r.sessionAttention().hasAttention?r.sessionAttention().badge+' · 打开检查器':'打开检查器'}
                      expanded={!!visibleInspector()} selected={!!visibleInspector()} onPress={toggleInspector}/>
                  </If>
                </Toolbar>
              </View>
            }>
              <IconButton size="md" icon="arrowLeft" label="返回对话" hint="退出宽屏审查 (Esc)" onPress={r.closeWideDiff}/>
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
                <View class="flex-1 flex-row" style={{minHeight:0}}>
                  <MotionScope active={baseMotionActive}>
                    <CoordinatorPanel repo={r} compact={p.compact} gutter={gutter}
                      topOverlayOffset={headerHeight}
                      scrollValue={r.mobile?threadScrollY:undefined}
                      mobileAgentSheetOpen={mobileAgentSheetOpen}
                      mobileOptionsSheetOpen={mobileOptionsSheetOpen}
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
                <View class="flex-1" style={{minHeight:0,paddingHorizontal:gutter(),paddingTop:space.sm,paddingBottom:space.xs}}>
                  <RepoInspector repo={r} docked expanded defaultTab={lastInspectorTab} onOpenPreview={openPreview}
                    pendingMemoryCount={pendingMemoryCount} onOpenRepoMemory={openRepoMemoryAuto} onPromoteToMemory={p.onPromoteToMemory}
                    onOpenSettings={p.onOpenSettings}/>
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
    return <View {...drop.files} {...drop.refs}>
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
        <View class="flex-1" style={{minHeight:0,overflow:'hidden',...(reduceMotion()?{}:{opacity:dockOpacity,transform:[{translateX:dockShift}]})}}>
          <View class="flex-1" style={{minHeight:0,minWidth:dockExpanded()?undefined:inspectorWidth()}}>
            <RepoInspector repo={r} docked defaultTab={lastInspectorTab} onOpenPreview={openPreview}
              pendingMemoryCount={pendingMemoryCount} onOpenRepoMemory={openRepoMemoryAuto} onPromoteToMemory={p.onPromoteToMemory}
              onOpenSettings={p.onOpenSettings}/>
          </View>
        </View>
      </If>
    </ResizablePanel>
  </SplitGroup>;

  return <View class="flex-1 bg-background" style={{minWidth:0,minHeight:0,flexDirection:'column'}}
    onLayout={r.mobile?undefined:syncLayoutHeight(workspaceHeight)}>
    <ErrorBoundary fallback={(err,reset)=><View accessibilityLiveRegion="polite" class="flex-1 items-center justify-center p-6 gap-3 bg-background">
      <Text role="header" accessibilityLevel={2} class={`${headingClass} text-center`}>工作区界面出错</Text>
      <Text class={`${captionClass} text-center`}>重新加载不会丢失会话数据。</Text>
      <Text class={captionClass} style={{maxWidth:520,textAlign:'center'}}>{err instanceof Error && err.message ? err.message : String(err)}</Text>
      <Action variant="primary" centered touch={r.mobile} label="重新加载" onPress={reset}/>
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
                  <View testID="repo-terminal-panel" class="flex-1"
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
            if(e.open || !inspectorSheetOpen())return;
            if(e.reason==='cancel')r.stepBackInspector();
            else r.closeInspector();
          }} accessibilityLabel="检查器">
          <RepoInspector repo={r} docked={false} defaultTab={lastInspectorTab} canRetro={canRetro} onOpenRetro={p.onOpenRetro} onOpenPreview={openPreview}
            pendingMemoryCount={pendingMemoryCount} onOpenRepoMemory={openRepoMemoryAuto} onPromoteToMemory={p.onPromoteToMemory}
            onOpenSettings={p.onOpenSettings}/>
        </AppSheet>
      }>
        <MobileEdgeDrawer side="right"
          progress={rightDrawerProgress}
          open={inspectorSheetOpen()}
          onOpenChange={e=>{
            if(e.open){
              if(!!repo() && !terminalOpen()){
                if(!rid()){
                  r.openGitInspector();
                }else{
                  const tab=lastInspectorTab();
                  r.openInspector({kind:r.mainView()==='canvas' && tab==='canvas'?'tasks':tab});
                }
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
            pendingMemoryCount={pendingMemoryCount} onOpenRepoMemory={openRepoMemoryAuto} onPromoteToMemory={p.onPromoteToMemory}
            onOpenSettings={p.onOpenSettings}/>
        </MobileEdgeDrawer>
      </If>
      <AttachmentPreviewDialog repo={r} request={previewRequest} onClose={closePreview}/>
    </ErrorBoundary>
  </View>;
}
