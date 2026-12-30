import {batch,cleanup,computed,effect,keymap,linkedSignal,platform,reduceMotion,signal,Text,untracked,View,windowSize,type JSX,type ViewRef} from 'nsh';
import {Menu as DesktopMenu,isAvailable as desktopAvailable} from 'nsh/desktop';
import {authAccountFingerprint,isAuthLoginActive,type AuthLoginMethod,type AuthProviderId,type AuthStatusSnapshot,type ProviderAuthStatus} from '../shared/auth';
import {supportsViewportSwitch} from '../shared/canvas';
import type {NotificationLink,RemotePeerSummary} from '../shared/remote-protocol';
import type {RequestFn} from '../shared/request';
import {
  APP_SHEET_DETENTS,AppDialog,AppScroll,AppSheet,AppSheetHeader,AppTab,AppTabs,AppToaster,ConfirmDialogHost,FontScaleSettings,IconButton,MobileEdgeDrawer,ResizablePanel,SplitGroup,
  chatLayout,chatType,confirmAlert,confirmAlertOpen,createMobileEdgeOpenResponder,createMobileStageDepth,createRetainedValue,dialogStyles,
  layoutSpace,pushToast,space,textScale,type SemanticTone
} from '../shared/ui';
import {SystemPanel,type RuntimeMachineOption} from './SystemPanel';
import {WindowsUpdateSettings,type UpdateStatusDot,type WindowsUpdate} from './windowsUpdate';
import {RepositoryWorkbench,TERMINAL_HEIGHT_STORAGE_KEY,parseStoredTerminalHeight,type MobileSessionActions} from './RepositoryWorkbench';
import {AuthLoginModal} from './components/AuthLoginModal';
import {ComposerPredictSettings} from './components/ComposerPredictSettings';
import {PetInteractionSheet,feedPetFromClipboard} from './components/PetInteractionSheet';
import {PetSettings} from './components/PetSettings';
import {PetStageOverlay} from './components/PetStageOverlay';
import {MOBILE_SIDEBAR_VIEW_STORAGE_KEY,parseStoredMobileSidebarView,RepoSidebar,type MobileSidebarView} from './components/RepoSidebar';
import {RepoDialogs} from './components/RepoDialogs';
import {RepoMemoryDialog,type RepoMemoryDialogRequest,type RepoMemorySourceTarget} from './components/RepoMemoryDialog';
import {CommandPaletteDialog,type PaletteAction} from './components/CommandPaletteDialog';
import {RetrospectiveDialog,type RetroTarget} from './components/RetrospectiveDialog';
import {createAuthStore,type AuthTarget} from './store/authStore';
import {createPetStore,type PetStore} from './store/petStore';
import {petFocusModeLabel} from '../shared/pet';
import type {RepoMemoryTab} from './store/repoMemoryStore';
import {boardAuthorLabel,createRepoStore,isRequirementActive,type BoardPost,type LayoutStorage,type RepoInfo,type RepoStore,type Requirement} from './store/repoStore';
import {createPeerStore,type PeerStore} from './store/peerStore';
import {createQuotaStore,type QuotaStore,type QuotaTarget} from './store/quotaStore';

export type {LayoutStorage};
export type SettingsTab='runtime'|'remote';
export type OpenAuthLoginOptions={
  provider:AuthProviderId;
  machineId?:string;
  switchAccount?:boolean;
  initialMethod?:AuthLoginMethod;
};
export type WorkbenchNavigation={
  back:()=>boolean;
  openSessions:()=>void;
  open:(link:NotificationLink,current:()=>boolean)=>Promise<void>;
  openSettings:(tab?:SettingsTab)=>void;
  openAuthLogin:(options:OpenAuthLoginOptions)=>void;
  sessionVisible:()=>boolean;
  terminalOpen:()=>boolean;
};

export type DesktopTrayConfig={
  tooltip:string;
  onClick:()=>void;
  menu:Array<{label:string;onSelect:()=>void}>;
};

export type DesktopActivity={
  active:number;
  completed:number;
  total:number;
  failed:boolean;
};

export type DesktopProgress={state:'error';value:number}|{state:'normal';value:number}|{state:'indeterminate'}|null;

export type DesktopRemoteStatus={
  enabled:boolean;
  online:boolean;
  directEndpoints?:string[];
  onlineDevices:readonly unknown[];
  peers?:RemotePeerSummary[];
};

export const DOCK_SPLIT_HANDLES_WIDTH=16;

function storedWidth(raw:string|null,min:number,max:number){
  const value=Number(raw);
  return value>=min && value<=max?Math.round(value):null;
}

function panelPreference(storage:LayoutStorage|undefined,key:string,parse:(raw:string|null)=>number|null){
  const value=signal<number|null>(null);
  let disposed=false,edited=false;
  let timer:ReturnType<typeof setTimeout>|undefined;
  void storage?.read(key).then(raw=>{
    if(!disposed && !edited)value.set(parse(raw));
  }).catch(()=>{});
  function save(){
    timer=undefined;
    void storage?.write(key,String(untracked(value)??'')).catch(()=>{});
  }
  cleanup(()=>{
    disposed=true;
    if(timer!==undefined){clearTimeout(timer);save();}
  });
  function set(size:number|null){
    edited=true;
    value.set(size===null?null:Math.round(size));
    if(!storage)return;
    if(timer!==undefined)clearTimeout(timer);
    if(size===null)save();
    else timer=setTimeout(save,150);
  }
  return {value,set};
}

export function resolveInspectorDockWidth(inspectorPref:number|null|undefined,scale=1):number{
  const s=Math.max(1,scale);
  const minW=Math.round(320*s);
  const maxW=Math.round(620*s);
  const fallback=Math.round(440*s);
  const desired=typeof inspectorPref==='number' && Number.isFinite(inspectorPref)?inspectorPref:fallback;
  return Math.min(maxW,Math.max(minW,desired));
}

export function canDockInspector(params:{
  mobile:boolean;
  compact:boolean;
  viewportWidth:number;
  railWidth:number;
  inspectorPref:number|null|undefined;
  threadMinWidth:number;
  scale?:number;
}):boolean{
  if(params.mobile || params.compact)return false;
  const scale=Math.max(1,params.scale??1);
  const inspectorW=resolveInspectorDockWidth(params.inspectorPref,scale);
  const remaining=params.viewportWidth-params.railWidth-inspectorW-DOCK_SPLIT_HANDLES_WIDTH;
  const minMiddle=Math.max(params.threadMinWidth,Math.round(420*scale));
  return remaining>=minMiddle;
}

export function formatDesktopTrayTooltip(state:{
  remoteEnabled:boolean;
  remoteOnline:boolean;
  onlineCount:number;
  connectedPeers:number;
  activeTasks:number;
  activeTerminals:number;
}):string{
  const remote=state.remoteEnabled?(state.remoteOnline?'远程待命 ('+state.onlineCount+' 台设备在线)':'远程访问未就绪'):'';
  const peers=state.connectedPeers>0?'多机联动 ('+state.connectedPeers+' 台 PC 在线)':'';
  const running=[
    state.activeTasks>0?state.activeTasks+' 项任务':'',
    state.activeTerminals>0?state.activeTerminals+' 个终端':''
  ].filter(Boolean);
  const status=running.length?'后台运行中 '+running.join('、'):'Avaloon';
  return [remote,peers,status].filter(Boolean).join(' - ');
}

export function createDesktopTrayController(deps:{
  initialVisible:boolean;
  activeTasks:()=>number;
  activeTerminals:()=>number;
  activity:()=>Promise<DesktopActivity>;
  fetchRemoteStatus:()=>Promise<DesktopRemoteStatus>;
  fetchPeers:()=>Promise<RemotePeerSummary[]|{peers?:RemotePeerSummary[]}>;
  setTray:(config:DesktopTrayConfig|null)=>void;
  quit:()=>void;
  onHideWindow?:()=>void;
  beforeClose?:()=>Promise<boolean>;
  onReopenWindow?:()=>void;
  onWindowProgress?:(progress:DesktopProgress)=>void;
}){
  const visible=signal(deps.initialVisible);
  let closing=0,remoteEnabled=false,remoteOnline=false,onlineCount=0,connectedPeers=0;
  let pending=false,refreshing=false,closed=false,remoteVersion=0;
  const peerNames=new Map<string,string>();

  function tray(active=deps.activeTasks(),terminals=deps.activeTerminals()){
    deps.setTray({
      tooltip:formatDesktopTrayTooltip({
        remoteEnabled,
        remoteOnline,
        onlineCount,
        connectedPeers,
        activeTasks:active,
        activeTerminals:terminals
      }),
      onClick:reopen,
      menu:[
        {label:'打开工作台',onSelect:reopen},
        {label:'退出',onSelect:quit}
      ]
    });
  }

  function reopen(){
    closing++;
    visible.set(true);
    deps.onReopenWindow?.();
  }

  async function refreshRemote(){
    const version=++remoteVersion;
    const status=await deps.fetchRemoteStatus();
    const peerList=status.peers!==undefined
      ? status.peers
      : await deps.fetchPeers().catch(()=>[] as RemotePeerSummary[]);
    if(version===remoteVersion){
      const items=Array.isArray(peerList)?peerList:(Array.isArray(peerList?.peers)?peerList.peers:[]);
      peerNames.clear();
      for(const p of items)if(p?.pcId)peerNames.set(p.pcId,p.name || p.pcId);
      connectedPeers=items.filter(p=>p?.online).length;
      remoteEnabled=status.enabled;
      remoteOnline=status.online || !!status.directEndpoints?.length;
      onlineCount=status.onlineDevices.length;
      if(!visible())tray();
    }
    return status.enabled || connectedPeers>0;
  }

  function quit(){return closeOrQuit(true);}

  async function closeOrQuit(quitApp:boolean){
    const attempt=++closing;
    const enabled=!quitApp && await refreshRemote().catch(()=>true);
    if(closed || attempt!==closing)return;
    if(deps.beforeClose && !await deps.beforeClose())return;
    if(closed || attempt!==closing)return;
    if(quitApp){deps.quit();return;}
    const active=deps.activeTasks();
    const terminals=deps.activeTerminals();
    if(!active && !terminals && !enabled){deps.quit();return;}
    deps.onHideWindow?.();
    visible.set(false);
    tray(active,terminals);
  }

  async function updateProgress(){
    pending=true;
    if(refreshing)return;
    refreshing=true;
    try{
      while(pending && !closed){
        pending=false;
        const work=await deps.activity();
        if(closed)return;
        if(!visible())tray(work.active,deps.activeTerminals());
        deps.onWindowProgress?.(
          work.failed?{state:'error',value:1}
            : work.total?{state:'normal',value:work.completed/work.total}
              : work.active?{state:'indeterminate'}:null
        );
      }
    }finally{refreshing=false;}
  }

  function onTerminalLifecycleEvent(){
    if(!closed && !visible())tray();
  }

  function dispose(){
    closed=true;
    deps.setTray(null);
  }

  if(!visible())tray();

  return {
    visible,
    peerNames,
    tray,
    reopen,
    refreshRemote,
    close:()=>closeOrQuit(false),
    quit,
    updateProgress,
    onTerminalLifecycleEvent,
    dispose
  };
}

export type MobileComposerSheetsRepo={
  repo:()=>RepoInfo|null|undefined;
  activeRepo:()=>string;
  requirement:()=>string;
  newRequirementSeq:()=>number;
  selectedRequirement:()=>Requirement|null|undefined;
  editAgentOptions:()=>boolean;
};

export function createMobileComposerSheetsState(options:{
  mobile:boolean;
  activeStore:()=>MobileComposerSheetsRepo;
  terminalOpen:()=>boolean;
}){
  const showAgentSettings=computed(()=>{
    const cur=options.activeStore();
    return !options.terminalOpen() && !!cur.repo() && cur.editAgentOptions();
  });
  const agentSheetOpen=linkedSignal(()=>{
    if(!options.mobile)return false;
    const cur=options.activeStore();
    void cur.activeRepo();void cur.requirement();void cur.newRequirementSeq();
    if(!showAgentSettings())return false;
    return false;
  });
  const showExecutionOptions=computed(()=>{
    const cur=options.activeStore();
    const req=cur.selectedRequirement();
    const execution=req?.executionState??req?.state;
    return !options.terminalOpen() && !!cur.repo() && execution!=='merged' && execution!=='applied';
  });
  const optionsSheetOpen=linkedSignal(()=>{
    if(!options.mobile)return false;
    const cur=options.activeStore();
    void cur.activeRepo();void cur.requirement();void cur.newRequirementSeq();
    if(!showExecutionOptions())return false;
    return false;
  });
  return {
    showAgentSettings,
    showExecutionOptions,
    agentSheetOpen,
    optionsSheetOpen,
    anyOpen:()=>agentSheetOpen() || optionsSheetOpen(),
    closeTop:()=>{
      if(agentSheetOpen()){agentSheetOpen.set(false);return true;}
      if(optionsSheetOpen()){optionsSheetOpen.set(false);return true;}
      return false;
    },
    closeAll:()=>{
      agentSheetOpen.set(false);
      optionsSheetOpen.set(false);
    }
  };
}

export function WorkbenchApp(p:{
  request:RequestFn;
  repo?:RepoStore;
  peerStore?:PeerStore;
  apkSettings?:()=>JSX.Element;
  windowsUpdate?:WindowsUpdate;
  apkStatusDot?:()=>UpdateStatusDot|undefined;
  remoteSettings?:(close:()=>void)=>JSX.Element;
  remoteStatus?:()=>{name:string;status:string;tone:SemanticTone};
  sessionToolbarAction?:()=>JSX.Element;
  mobileSessionActions?:MobileSessionActions;
  readOnly?:()=>boolean;
  openingRequirement?:()=>boolean;
  onNavigation?:(nav:WorkbenchNavigation)=>void;
  onQuit?:()=>void;
  onTerminalOpenChange?:(open:boolean)=>void;
  layoutStorage?:LayoutStorage;
  petSuspended?:()=>boolean;
  onTogglePetEscape?:()=>void;
  onPetReady?:(store:PetStore|null)=>void;
  mobileKeyboardHeight?:()=>number;
  mobileSafeArea?:()=>{top:number;bottom:number;left:number;right:number};
  mobileOnline?:()=>boolean;
}){
  const mobile=!!p.readOnly;
  const initialWidth=mobile?untracked(windowSize).width:0;
  const width=signal(initialWidth>0?initialWidth:(mobile?390:1100));
  const layout=mobile?undefined:p.layoutStorage;
  const rail=panelPreference(layout,'rail',raw=>storedWidth(raw,180,Math.max(480,Math.round(360*textScale()))));
  const inspector=panelPreference(layout,'inspector',raw=>storedWidth(raw,320,Math.round(620*textScale())));
  const terminal=panelPreference(layout,TERMINAL_HEIGHT_STORAGE_KEY,parseStoredTerminalHeight);
  const folded=signal(false);
  const mobileSidebarView=signal<MobileSidebarView>('repos');
  const searchOpen=signal(false);
  const settingsTab=signal<SettingsTab|null>(null);
  const runtimeMachinePref=signal<string|null>(null);
  const systemRefreshSeq=signal(0);
  const authModal=signal<{
    provider:AuthProviderId;
    machineId:string;
    switchAccount:boolean;
    initialMethod?:AuthLoginMethod;
  }|null>(null);
  const retroTarget=signal<RetroTarget|null>(null);
  const memoryDialog=signal<RepoMemoryDialogRequest|null>(null);

  let closed=false;
  let foldedEdited=false;
  let mobileSidebarViewEdited=false;
  cleanup(()=>{closed=true;});
  void p.layoutStorage?.read('folded').then(raw=>{
    if(!closed && !foldedEdited && raw==='1')folded.set(true);
  }).catch(()=>{});
  if(mobile){
    void p.layoutStorage?.read(MOBILE_SIDEBAR_VIEW_STORAGE_KEY).then(raw=>{
      if(!closed && !mobileSidebarViewEdited)mobileSidebarView.set(parseStoredMobileSidebarView(raw));
    }).catch(()=>{});
  }
  function setMobileSidebarView(next:MobileSidebarView){
    mobileSidebarViewEdited=true;
    mobileSidebarView.set(next);
    if(mobile){
      void p.layoutStorage?.write(MOBILE_SIDEBAR_VIEW_STORAGE_KEY,next).catch(()=>{});
    }
  }

  const railMin=()=>Math.round(224*textScale());
  const threadMin=()=>chatLayout.indent+22*chatType.body.fontSize*textScale()+48;
  const railMax=()=>Math.max(railMin(),Math.min(Math.round(360*textScale()),Math.floor(width()-threadMin())));
  const compact=()=>width()<Math.max(760,railMin()+threadMin()+chatLayout.indent);
  const railCollapsed=():boolean=>!compact() && (wideReview()?!reviewRailOpen():folded());
  const railWidth=()=>Math.min(railMax(),Math.max(railMin(),rail.value()??Math.round(Math.min(304*textScale(),width()*.22))));
  const collapsedRailWidth=()=>Math.round(56*textScale());
  const activeRailWidth=()=>compact()?width():railCollapsed()?collapsedRailWidth():railWidth();
  const available=()=>width()-(!compact()?activeRailWidth():0);
  const gutter=()=>Math.max(space.lg,Math.min(chatLayout.gutter,Math.round(available()*.045)));
  const showRail=()=>compact()?drawer():true;

  const tabs=computed<readonly SettingsTab[]>(()=>{
    const list:SettingsTab[]=['runtime'];
    if(p.remoteSettings)list.push('remote');
    return list;
  });
  const updateStatusDot=computed<UpdateStatusDot|undefined>(()=>
    p.apkStatusDot?.()??p.windowsUpdate?.statusDot()
  );
  const multiTab=()=>tabs().length>=2;
  const settingsOpen=()=>settingsTab()!==null;
  const activeTab=():SettingsTab=>{
    const cur=settingsTab();
    return cur && tabs().includes(cur)?cur:'runtime';
  };
  const retainedTab=createRetainedValue(settingsTab);
  const displayTab=computed<SettingsTab|null>(()=>{
    const cur=retainedTab.value();
    return cur?(tabs().includes(cur)?cur:'runtime'):null;
  });
  const settingsTitle=()=>multiTab()?'设置':'运行环境';
  const shortSettingsTabs=()=>compact() && width()<space.gutter+tabs().length*(32+4*chatType.body.fontSize*textScale());

  const onActivate=()=>{batch(()=>{drawer.set(false);if(mobile)terminalOpen.set(false);});};
  const localRepo:RepoStore=p.repo??createRepoStore({request:p.request,readOnly:p.readOnly,onActivate,notify:pushToast,confirm:confirmAlert});
  const peerStore:PeerStore|undefined=p.peerStore??(!mobile && !p.repo?createPeerStore({
    localRepo,
    request:p.request,
    canDock:():boolean=>canDockRepo(),
    onActivate,
    notify:pushToast,
    confirm:confirmAlert
  }):undefined);
  const activeStore=():RepoStore=>peerStore?peerStore.activeStore():localRepo;
  const pet=createPetStore({
    request:p.request,
    getRequest:()=>activeStore().request,
    repo:activeStore,
    offline:()=>Boolean(p.readOnly?.()) || (p.mobileOnline?!p.mobileOnline():false) || activeStore().disconnected(),
    isMobile:mobile,
    reduceMotion,
    bridge:()=>({
      onJumpToSource:({root,path,line})=>{
        const cur=activeStore();
        const openTarget=()=>{
          cur.openInspector({kind:'source',file:path,...(line!==undefined?{line}:{})});
        };
        if(root && cur.activeRepo()!==root && cur.repos().includes(root)){
          void cur.selectRequirement(root,cur.requirement()).then(()=>{
            if(!closed && cur.activeRepo()===root)openTarget();
          });
        }else{
          openTarget();
        }
      },
      onJumpToCanvas:({root,canvasId,requirement})=>{
        const cur=activeStore();
        const openTarget=()=>{
          const target=canvasId?cur.canvases().find(item=>item.id===canvasId):undefined;
          const interactive=!!target && supportsViewportSwitch(target.kind);
          if(cur.mainView()==='canvas' || mobile || interactive){
            cur.enterCanvasStage(canvasId);
          }else{
            cur.openCanvasInspector(canvasId);
          }
        };
        const needSwitch=(root && cur.activeRepo()!==root && cur.repos().includes(root))
          || (requirement && cur.requirement()!==requirement);
        if(needSwitch){
          const targetRoot=root || cur.activeRepo();
          const targetReq=requirement??cur.requirement();
          if(!targetRoot)return;
          void cur.selectRequirement(targetRoot,targetReq).then(()=>{
            if(!closed && cur.activeRepo()===targetRoot && (!requirement || cur.requirement()===requirement)){
              openTarget();
            }
          });
        }else{
          openTarget();
        }
      },
      onJumpToBoardPost:({root,postId,requirement})=>{
        const cur=activeStore();
        const openTarget=()=>{
          cur.openBoardInspector(postId);
        };
        const needSwitch=(root && cur.activeRepo()!==root && cur.repos().includes(root))
          || (requirement && cur.requirement()!==requirement);
        if(needSwitch){
          const targetRoot=root || cur.activeRepo();
          const targetReq=requirement??cur.requirement();
          if(!targetRoot)return;
          void cur.selectRequirement(targetRoot,targetReq).then(()=>{
            if(!closed && cur.activeRepo()===targetRoot && (!requirement || cur.requirement()===requirement)){
              openTarget();
            }
          });
        }else{
          openTarget();
        }
      },
      onOpenRepoMemory:({root,memoryId,prefill})=>{
        const targetRoot=root || activeStore().activeRepo();
        if(!targetRoot)return;
        batch(()=>{
          drawer.set(false);
          memoryDialog.set({
            root:targetRoot,
            initialTab:'active',
            ...(memoryId?{highlightMemoryId:memoryId}:{}),
            ...(prefill?{prefill}:{})
          });
        });
      },
      onInspectTask:({root,requirement,taskId})=>{
        const cur=activeStore();
        const openTarget=()=>{
          cur.openInspector({kind:'tasks',task:taskId});
        };
        const needSwitch=(root && cur.activeRepo()!==root && cur.repos().includes(root))
          || (requirement && cur.requirement()!==requirement);
        if(needSwitch){
          const targetRoot=root || cur.activeRepo();
          const targetReq=requirement??cur.requirement();
          if(!targetRoot)return;
          void cur.selectRequirement(targetRoot,targetReq).then(()=>{
            if(!closed && cur.activeRepo()===targetRoot && (!requirement || cur.requirement()===requirement)){
              openTarget();
            }
          });
        }else{
          openTarget();
        }
      },
      onFillComposerDraft:({text,quoteRef})=>{
        const cur=activeStore();
        if(quoteRef && quoteRef.path){
          const loc=quoteRef.lineStart
            ? (quoteRef.lineEnd && quoteRef.lineEnd!==quoteRef.lineStart
              ? `${quoteRef.path}:L${quoteRef.lineStart}-L${quoteRef.lineEnd}`
              : `${quoteRef.path}:L${quoteRef.lineStart}`)
            : quoteRef.path;
          const refText=quoteRef.text
            ? `引用 \`${loc}\`\n\`\`\`\n${quoteRef.text}\n\`\`\``
            : `引用 \`${loc}\``;
          cur.addCodeRef({
            id:`pet-ref:${loc}:${(quoteRef.label??'').slice(0,24)}`,
            path:quoteRef.path,
            label:quoteRef.label || loc,
            text:refText
          });
        }
        if(text && text.trim()){
          const trimmed=text.trim();
          const prev=cur.draftValue();
          const next=!prev.trim()
            ? trimmed
            : prev.includes(trimmed)
              ? prev
              : prev+'\n\n'+trimmed;
          cur.setDraftValue(next,true);
        }
        cur.focusComposer();
      },
      onOpenSession:({root,requirement})=>{
        const cur=activeStore();
        if(!root)return;
        void cur.selectRequirement(root,requirement??cur.requirement());
      }
    })
  });
  p.onPetReady?.(pet);
  cleanup(()=>{p.onPetReady?.(null);});

  if(mobile && (p.mobileSafeArea || p.mobileKeyboardHeight)){
    effect(()=>{
      const insets=p.mobileSafeArea?.();
      const kb=p.mobileKeyboardHeight?.()??0;
      untracked(()=>{
        pet.configureViewport({
          ...(insets?{safeTop:insets.top,safeBottom:insets.bottom}:{}),
          keyboardHeight:Math.max(0,kb),
          isMobile:true
        });
      });
    });
  }

  let stageRootRef:ViewRef|null=null;
  let sidebarBoxRef:ViewRef|null=null;
  const stageOrigin=signal({x:0,y:0});
  const sidebarLayoutSeq=signal(0);
  let sidebarMeasureTimer:ReturnType<typeof setTimeout>|undefined;
  let sidebarMeasureGen=0;
  cleanup(()=>{
    sidebarMeasureGen++;
    if(sidebarMeasureTimer!==undefined){clearTimeout(sidebarMeasureTimer);sidebarMeasureTimer=undefined;}
    pet.unregisterLandmark('sidebar');
    pet.unregisterAvoidZone('pet-sheet');
    pet.unregisterAvoidZone('modal-active');
  });

  function scheduleStageMetrics(){
    if(closed)return;
    sidebarLayoutSeq.update(n=>n+1);
  }

  effect(()=>{
    const active=pet.visible() && !pet.escaped();
    const isCompact=compact();
    const collapsed=railCollapsed();
    const rw=activeRailWidth();
    const w=width();
    const sheetOpen=pet.interactionOpen();
    void sidebarLayoutSeq();

    if(sidebarMeasureTimer!==undefined){
      clearTimeout(sidebarMeasureTimer);
      sidebarMeasureTimer=undefined;
    }
    if(!active){
      sidebarMeasureGen++;
      untracked(()=>{
        pet.unregisterLandmark('sidebar');
        pet.unregisterAvoidZone('pet-sheet');
      });
      return;
    }
    if(!sheetOpen){
      untracked(()=>{pet.unregisterAvoidZone('pet-sheet');});
    }
    const gen=++sidebarMeasureGen;
    sidebarMeasureTimer=setTimeout(()=>{
      sidebarMeasureTimer=undefined;
      if(closed || gen!==sidebarMeasureGen)return;
      void (async()=>{
        let origin=untracked(stageOrigin);
        if(stageRootRef){
          try{
            const rm=await stageRootRef.measure();
            if(rm){
              origin={x:rm.pagePosition.x,y:rm.pagePosition.y};
              if(Math.abs(origin.x-untracked(stageOrigin).x)>0.5 || Math.abs(origin.y-untracked(stageOrigin).y)>0.5){
                stageOrigin.set(origin);
              }
            }
          }catch{}
        }
        if(closed || gen!==sidebarMeasureGen || untracked(pet.escaped) || !untracked(pet.visible))return;
        if(!isCompact && sidebarBoxRef){
          try{
            const sm=await sidebarBoxRef.measure();
            if(sm && sm.bounds.size.width>0 && sm.bounds.size.height>0){
              pet.registerLandmark({
                id:'sidebar',
                kind:'sidebar',
                x:sm.pagePosition.x-origin.x,
                y:sm.pagePosition.y-origin.y,
                width:sm.bounds.size.width,
                height:sm.bounds.size.height
              });
            }
          }catch{}
        }else if(!isCompact && rw>0){
          pet.registerLandmark({id:'sidebar',kind:'sidebar',x:0,y:0,width:collapsed?collapsedRailWidth():rw,height:Math.max(400,windowSize().height-36)});
        }else{
          pet.unregisterLandmark('sidebar');
        }
        if(sheetOpen && untracked(pet.interactionOpen)){
          const vh=Math.max(400,windowSize().height);
          if(mobile){
            const sheetH=Math.round(vh*0.78);
            pet.registerAvoidZone('pet-sheet',{x:0,y:Math.max(0,vh-sheetH),width:Math.max(320,w),height:sheetH,priority:2.6});
          }else{
            const sheetW=420;
            pet.registerAvoidZone('pet-sheet',{x:Math.max(0,w-sheetW),y:0,width:sheetW,height:vh,priority:2.6});
          }
        }else{
          pet.unregisterAvoidZone('pet-sheet');
        }
      })();
    },60);
  });
  const visibleInspector=computed(()=>{
    const cur=activeStore();
    const item=cur.activeInspector();
    if(!item)return null;
    if(!cur.requirement()){
      return !mobile && item.kind==='source'?item:null;
    }
    return item;
  });
  const hasInspector=computed(()=>!!visibleInspector());
  const drawer=linkedSignal(()=>{
    if(mobile)void hasInspector();
    return false;
  });
  const terminalSupported=computed(()=>{
    const cur=activeStore();
    return platform.os!=='web' && cur.peerRole()==='owner' && (!!cur.repo() || (!!cur.activeRepo() && cur.repoLoading(cur.activeRepo())));
  });
  const terminalOpen=linkedSignal(()=>{
    if(!terminalSupported())return false;
    if(mobile){
      const cur=activeStore();
      void cur.activeRepo();void cur.requirement();void cur.newRequirementSeq();
    }
    return false;
  });
  const canDockRepo=computed<boolean>(()=>canDockInspector({
    mobile,
    compact:compact(),
    viewportWidth:width(),
    railWidth:folded()?collapsedRailWidth():railWidth(),
    inspectorPref:inspector.value(),
    threadMinWidth:threadMin(),
    scale:textScale()
  }));
  const wideReview=computed(()=>canDockRepo() && activeStore().diffExpanded() && visibleInspector()?.kind==='diff');
  const reviewRailOpen=linkedSignal(()=>{void wideReview();return false;});
  localRepo.setCanDock(canDockRepo);
  effect(()=>{activeStore().setCanDock(canDockRepo);});
  const canTerminal=computed(()=>{
    const cur=activeStore();
    return platform.os!=='web' && !!cur.repo() && cur.peerRole()==='owner';
  });
  if(p.onTerminalOpenChange){
    const notifyTerminalOpen=p.onTerminalOpenChange;
    let lastNotifiedTerminalOpen=false;
    let terminalNotifySeq=0;
    effect(()=>{
      const open=terminalOpen();
      const seq=++terminalNotifySeq;
      queueMicrotask(()=>{
        if(closed || seq!==terminalNotifySeq || open===lastNotifiedTerminalOpen)return;
        lastNotifiedTerminalOpen=open;
        notifyTerminalOpen(open);
      });
    });
    cleanup(()=>{
      terminalNotifySeq++;
      if(lastNotifiedTerminalOpen){
        lastNotifiedTerminalOpen=false;
        queueMicrotask(()=>notifyTerminalOpen(false));
      }
    });
  }

  function storeActiveCount(store:RepoStore):number{
    const snaps=store.snapshots();
    let count=0;
    for(const snap of Object.values(snaps)){
      for(const req of snap.requirements){
        if(isRequirementActive(req.state) || isRequirementActive(req.executionState) || req.candidateReview?.status==='running'){
          count++;
        }
      }
    }
    return count;
  }

  const quotaActiveCount=computed(()=>storeActiveCount(activeStore()));

  const runtimeMachines=computed<RuntimeMachineOption[]>(()=>{
    if(mobile || !peerStore)return [];
    const owners=peerStore.onlineOwnerPeers();
    if(!owners.length)return [];
    return [
      {id:'local',name:'本机',remote:false},
      ...owners.map(peer=>({id:peer.pcId,name:peer.name,remote:true}))
    ];
  });

  const runtimeMachineId=computed<string>(()=>{
    if(mobile || !peerStore)return 'local';
    const owners=peerStore.onlineOwnerPeers();
    const pref=runtimeMachinePref();
    if(pref==='local')return 'local';
    if(pref && owners.some(peer=>peer.pcId===pref))return pref;
    const cur=activeStore();
    if(cur.isRemotePeer && owners.some(peer=>peer.pcId===cur.peerId))return cur.peerId;
    return 'local';
  });

  const runtimeMachineName=computed<string>(()=>{
    const id=runtimeMachineId();
    return id==='local'?'':(peerStore?.resolvePeerName(id)??'');
  });

  const runtimeRequest=computed<RequestFn>(()=>{
    const id=runtimeMachineId();
    return id==='local'?p.request:(peerStore?.getStore(id).request??p.request);
  });

  const runtimeStore=computed<RepoStore>(()=>{
    const id=runtimeMachineId();
    return !mobile && peerStore && id!=='local'?peerStore.getStore(id):localRepo;
  });

  const runtimeOffline=computed<boolean>(()=>{
    const id=runtimeMachineId();
    return resolveQuotaTarget(id).offline || runtimeStore().disconnected();
  });

  const runtimeTargetName=computed<string>(()=>
    mobile?(p.remoteStatus?.()?.name??''):runtimeMachineName()
  );

  const runtimeActiveTasks=computed<number>(()=>{
    const id=runtimeMachineId();
    if(!mobile && peerStore){
      return Math.max(storeActiveCount(peerStore.getStore(id)),peerStore.machineRunningCount(id));
    }
    return storeActiveCount(localRepo);
  });

  const activeQuotaKey=computed<string>(()=>activeStore().isRemotePeer?activeStore().peerId:'local');

  function resolveQuotaTarget(machineId:string):QuotaTarget{
    if(!mobile && machineId && machineId!=='local' && peerStore){
      const peer=peerStore.peers().find(item=>item.pcId===machineId);
      const store=peerStore.getStore(machineId);
      const peerOffline=peer?(!peer.online || peer.linkMode==='offline'):store.disconnected();
      return {
        key:machineId,
        request:store.request,
        enabled:true,
        offline:peerOffline,
        machineName:peer?.name || peerStore.resolvePeerName(machineId)
      };
    }
    return {
      key:'local',
      request:localRepo.request,
      enabled:true,
      offline:!!p.readOnly?.(),
      machineName:mobile?(p.remoteStatus?.()?.name??''):''
    };
  }

  function resolveAuthTarget(machineId:string):AuthTarget{
    if(mobile){
      return {...resolveQuotaTarget('local'),remote:true,kind:'mobile'};
    }
    if(machineId && machineId!=='local' && peerStore){
      return {...resolveQuotaTarget(machineId),remote:true,kind:'remote_peer'};
    }
    return {
      key:'local',
      request:p.request,
      enabled:true,
      offline:false,
      remote:false,
      kind:'local',
      machineName:''
    };
  }

  const mobileRailQuotaReady=linkedSignal(()=>{
    if(!mobile || !showRail())return false;
    return reduceMotion() || !compact();
  });
  if(mobile){
    let quotaTimer:ReturnType<typeof setTimeout>|undefined;
    const clearQuotaTimer=()=>{
      if(quotaTimer!==undefined){clearTimeout(quotaTimer);quotaTimer=undefined;}
    };
    cleanup(clearQuotaTimer);
    effect(()=>{
      clearQuotaTimer();
      if(!showRail() || reduceMotion() || !compact())return;
      quotaTimer=setTimeout(()=>{
        quotaTimer=undefined;
        if(!closed && untracked(showRail))mobileRailQuotaReady.set(true);
      },320);
    });
  }

  const quota=createQuotaStore({
    target:()=>resolveQuotaTarget(activeQuotaKey()),
    activeCount:quotaActiveCount,
    ...(mobile?{visible:()=>mobileRailQuotaReady() || (settingsOpen() && activeTab()==='runtime')}:{})
  });

  const remoteRuntimeQuota=!mobile && peerStore
    ? createQuotaStore({
      target:()=>{
        const id=runtimeMachineId();
        if(id===activeQuotaKey())return null;
        return resolveQuotaTarget(id);
      },
      activeCount:runtimeActiveTasks,
      visible:()=>settingsOpen() && activeTab()==='runtime' && runtimeMachineId()!==activeQuotaKey()
    })
    : null;

  const systemPanelQuota=computed<QuotaStore>(()=>
    remoteRuntimeQuota && runtimeMachineId()!==activeQuotaKey()?remoteRuntimeQuota:quota
  );

  let wasRuntimeQuotaVisible=false;
  let lastRuntimeQuotaMachine='';
  effect(()=>{
    const visible=settingsOpen() && activeTab()==='runtime';
    const machine=runtimeMachineId();
    const store=systemPanelQuota();
    if(!visible){
      wasRuntimeQuotaVisible=false;
      lastRuntimeQuotaMachine='';
      return;
    }
    if(!wasRuntimeQuotaVisible || machine!==lastRuntimeQuotaMachine){
      wasRuntimeQuotaVisible=true;
      lastRuntimeQuotaMachine=machine;
      untracked(()=>{store.refreshIfStale();});
    }
  });

  const authTargetMachineId=computed<string>(()=>authModal()?.machineId??runtimeMachineId());
  const authStore=createAuthStore({
    target:()=>resolveAuthTarget(authTargetMachineId()),
    visible:()=>(settingsOpen() && activeTab()==='runtime') || !!authModal(),
    keepActiveWhileLogin:true
  });

  const quotaCanLogin=computed<boolean>(()=>{
    if(quota.offline())return false;
    if(authTargetMachineId()===activeQuotaKey() && authStore.unsupported())return false;
    return true;
  });

  const pendingAuthRefresh=new Set<string>();
  const refreshedAuthSnap=new Map<string,AuthStatusSnapshot>();
  function refreshMachineAfterAuth(machineId:string){
    const key=machineId || 'local';
    if(key===untracked(runtimeMachineId)){
      systemRefreshSeq.update(n=>n+1);
    }
    if(key===untracked(activeQuotaKey)){
      void quota.refresh(true);
    }else if(remoteRuntimeQuota && key===untracked(runtimeMachineId)){
      void remoteRuntimeQuota.refresh(true);
    }
  }
  function scheduleRefreshMachineAfterAuth(machineId:string){
    const key=machineId || 'local';
    if(pendingAuthRefresh.has(key))return;
    pendingAuthRefresh.add(key);
    queueMicrotask(()=>{
      pendingAuthRefresh.delete(key);
      if(!closed)refreshMachineAfterAuth(key);
    });
  }

  const observedAuth=new Map<string,{authenticated:boolean;active:boolean;fingerprint:string}>();
  function markObservedAuth(key:string,item:ProviderAuthStatus){
    observedAuth.set(`${key}\0${item.provider}`,{
      authenticated:item.authenticated,
      active:isAuthLoginActive(item.login),
      fingerprint:authAccountFingerprint(item)
    });
  }

  effect(()=>{
    const snap=authStore.snapshot();
    const key=authTargetMachineId();
    if(!snap || !key)return;
    let shouldRefresh=false;
    for(const item of snap.providers){
      const mapKey=`${key}\0${item.provider}`;
      const prev=observedAuth.get(mapKey);
      const active=isAuthLoginActive(item.login);
      const fp=authAccountFingerprint(item);
      if(prev){
        const becameAuthenticated=!prev.authenticated && item.authenticated;
        const finishedSwitch=prev.active && !active && item.authenticated;
        const changedAccount=prev.authenticated && item.authenticated && fp!==prev.fingerprint;
        const becameLoggedOut=prev.authenticated && !item.authenticated;
        if(becameAuthenticated || finishedSwitch || changedAccount || becameLoggedOut){
          shouldRefresh=true;
        }
      }
      observedAuth.set(mapKey,{authenticated:item.authenticated,active,fingerprint:fp});
    }
    if(shouldRefresh){
      refreshedAuthSnap.set(key,snap);
      scheduleRefreshMachineAfterAuth(key);
    }
  });

  function openAuthLogin(options:OpenAuthLoginOptions){
    const machineId=options.machineId || runtimeMachineId();
    const target=resolveAuthTarget(machineId);
    if(!target.enabled)return;
    if(!mobile && compact() && drawer())drawer.set(false);
    authModal.set({
      provider:options.provider,
      machineId:target.key,
      switchAccount:!!options.switchAccount,
      ...(options.initialMethod?{initialMethod:options.initialMethod}:{})
    });
  }

  function closeAuthLogin(){
    authModal.set(null);
  }

  function notifyAuthTransition(key:string,status?:ProviderAuthStatus|null){
    if(status)markObservedAuth(key,status);
    const snap=untracked(authTargetMachineId)===key?untracked(()=>authStore.snapshot()):null;
    if(snap && refreshedAuthSnap.get(key)===snap){
      refreshedAuthSnap.delete(key);
      return;
    }
    refreshedAuthSnap.delete(key);
    scheduleRefreshMachineAfterAuth(key);
  }

  function handleAuthLoginSuccess(status:ProviderAuthStatus){
    const modal=untracked(authModal);
    const key=modal?.machineId || untracked(runtimeMachineId);
    notifyAuthTransition(key,status);
  }

  function handleSystemAuthMutated(providerId:AuthProviderId){
    const key=untracked(runtimeMachineId);
    notifyAuthTransition(key,untracked(()=>authStore.provider(providerId)));
  }

  function openSettings(tab:SettingsTab='runtime'){
    batch(()=>{drawer.set(false);settingsTab.set(tab);});
  }
  function openSidebarSettings(tab:SettingsTab){
    if(mobile && compact())settingsTab.set(tab);
    else openSettings(tab);
  }
  function closeSettings(){
    batch(()=>{
      settingsTab.set(null);
      runtimeMachinePref.set(null);
    });
  }

  const openRemote=p.remoteSettings?()=>openSettings('remote'):undefined;
  const mobileDrawerOpen=mobile?computed(()=>compact() && drawer()):undefined;
  const leftDrawerProgress=signal(0);
  const mobilePreviewOpen=linkedSignal(()=>{
    const cur=activeStore();
    void cur.activeRepo();void cur.requirement();
    return false;
  });
  const mobileComposerSheets=createMobileComposerSheetsState({mobile,activeStore,terminalOpen});
  const mobileAgentSheetOpen=mobileComposerSheets.agentSheetOpen;
  const mobileOptionsSheetOpen=mobileComposerSheets.optionsSheetOpen;
  const mobileStageDepth=mobile?createMobileStageDepth():undefined;
  const otherModalOpen=()=>confirmAlertOpen() || !!authModal() || searchOpen() || !!settingsTab() || !!retroTarget() || !!memoryDialog() || pet.interactionOpen() || mobileComposerSheets.anyOpen() || activeStore().addRepoOpen() || !!activeStore().workspacesRepo() || !!activeStore().commitWorkspaceDialog() || !!peerStore?.handoffDialog();
  // The handoff item uses session visibility even while its menu is open.
  const sessionVisible=computed(()=>!otherModalOpen() && !(drawer() && compact()) && !terminalOpen());
  const mobileMoreOpen=linkedSignal(()=>{
    if(!mobile)return false;
    const cur=activeStore();
    void cur.activeRepo();void cur.requirement();void cur.newRequirementSeq();
    void sessionVisible();void mobilePreviewOpen();void hasInspector();
    return false;
  });
  const anyModalOpen=()=>mobileMoreOpen() || otherModalOpen();
  effect(()=>{
    const active=pet.visible() && !pet.escaped();
    const blocked=anyModalOpen() && !pet.interactionOpen();
    const w=width();
    if(active && blocked){
      const vh=Math.max(400,windowSize().height);
      const modalW=Math.min(640,Math.max(300,w-space.gutter*2));
      const modalH=Math.min(640,Math.max(260,vh-96));
      pet.registerAvoidZone('modal-active',{
        x:Math.max(0,(w-modalW)*0.5),
        y:Math.max(0,(vh-modalH)*0.5),
        width:modalW,
        height:modalH,
        priority:2.5
      });
    }else{
      pet.unregisterAvoidZone('modal-active');
    }
  });
  const autoFocusBlocked=()=>mobileMoreOpen() || !sessionVisible() || (!canDockRepo() && !!visibleInspector());
  const leftEdgePan=mobile && mobileStageDepth?createMobileEdgeOpenResponder({
    side:'left',
    stageDepth:mobileStageDepth,
    enabled:()=>compact() && !anyModalOpen() && !mobilePreviewOpen() && !drawer() && !terminalOpen() && !visibleInspector()
  }):undefined;

  function setDrawer(next:boolean){
    batch(()=>{
      if(mobile && next)activeStore().closeInspector();
      drawer.set(next);
    });
  }

  function toggleRail(){
    settingsTab.set(null);
    if(compact()){
      setDrawer(!drawer());
    }else if(wideReview()){
      reviewRailOpen.set(!reviewRailOpen());
    }else{
      const next=!folded();
      folded.set(next);
      foldedEdited=true;
      void p.layoutStorage?.write('folded',next?'1':'0').catch(()=>{});
    }
  }

  function newRequirement(){
    if(anyModalOpen())return;
    batch(()=>{drawer.set(false);if(mobile)terminalOpen.set(false);});
    const cur=activeStore();
    const root=cur.activeRepo() || cur.repos()[0];
    if(root)void cur.startNewRequirement(root);
    else if(!cur.mobile && !cur.isRemotePeer)cur.openAddRepoDialog();
  }

  function toggleTerminal(){
    if(mobile || anyModalOpen())return;
    if(terminalOpen()){
      terminalOpen.set(false);
      return;
    }
    if(!canTerminal())return;
    terminalOpen.set(true);
  }

  const sessionEditDisabled=()=>activeStore().readOnly() || !activeStore().activeRepo() || !activeStore().requirement() || activeStore().busy();
  const commands={
    openSearch:{
      label:'搜索与命令…',
      shortcut:'mod+k',
      run:()=>{
        if(mobile)return;
        if(searchOpen()){searchOpen.set(false);return;}
        if(!anyModalOpen())searchOpen.set(true);
      }
    },
    newRequirement:{
      label:'新建会话',
      shortcut:'mod+n',
      run:newRequirement
    },
    addRepo:{
      label:'添加本地仓库…',
      run:()=>{
        if(anyModalOpen() || localRepo.mobile)return;
        drawer.set(false);
        if(peerStore)peerStore.selectLocalMachine();
        localRepo.openAddRepoDialog();
      }
    },
    renameSession:{
      label:'重命名会话…',
      disabled:sessionEditDisabled,
      run:()=>{
        const cur=activeStore();
        const root=cur.activeRepo(),id=cur.requirement();
        if(root && id && !cur.readOnly() && !cur.busy())void cur.manage(root,id,'rename');
      }
    },
    deleteSession:{
      label:'删除会话…',
      disabled:sessionEditDisabled,
      run:()=>{
        const cur=activeStore();
        const root=cur.activeRepo(),id=cur.requirement();
        if(root && id && !cur.readOnly() && !cur.busy())void cur.manage(root,id,'delete');
      }
    },
    toggleRail:{
      label:()=>railCollapsed()?'展开导航':'收起导航',
      shortcut:'mod+b',
      run:()=>{if(!anyModalOpen())toggleRail();}
    },
    toggleTerminal:{
      label:()=>terminalOpen()?'收起终端':'展开终端',
      shortcut:'ctrl+`',
      disabled:()=>mobile || (!terminalOpen() && !canTerminal()),
      run:toggleTerminal
    },
    toggleCanvasStage:{
      label:()=>activeStore().mainView()==='canvas'?'切回对话视图':'切换画布主视图',
      shortcut:'mod+shift+a',
      disabled:()=>{
        const cur=activeStore();
        return !cur.requirement() || (!cur.hasSessionCanvases() && cur.mainView()!=='canvas');
      },
      run:()=>{
        if(anyModalOpen())return;
        const cur=activeStore();
        if(!cur.requirement())return;
        if(!cur.hasSessionCanvases() && cur.mainView()!=='canvas')return;
        if(mobile && terminalOpen())terminalOpen.set(false);
        cur.toggleCanvasStage();
      }
    },
    openRuntime:{
      label:()=>multiTab()?'设置…':'运行环境',
      shortcut:'mod+,',
      run:()=>{if((!mobileMoreOpen() && !otherModalOpen()) || (!!settingsTab() && !confirmAlertOpen() && !authModal()))openSettings('runtime');}
    }
  };

  const navigation:WorkbenchNavigation={
    openSessions:()=>{if(compact())setDrawer(true);else if(wideReview())reviewRailOpen.set(true);else folded.set(false);},
    back(){
      const cur=activeStore();
      if(authModal())closeAuthLogin();
      else if(mobileComposerSheets.closeTop())return true;
      else if(mobileMoreOpen())mobileMoreOpen.set(false);
      else if(searchOpen())searchOpen.set(false);
      else if(memoryDialog())memoryDialog.set(null);
      else if(pet.interactionOpen())pet.closeInteraction();
      else if(retroTarget())retroTarget.set(null);
      else if(peerStore?.handoffDialog())peerStore.closeHandoffDialog();
      else if(cur.addRepoOpen())cur.setAddRepoOpen(false);
      else if(cur.workspacesRepo())cur.closeWorkspaces();
      else if(cur.commitWorkspaceDialog())cur.closeCommitWorkspaceDialog();
      else if(settingsTab())closeSettings();
      else if(drawer())drawer.set(false);
      else if(terminalOpen())terminalOpen.set(false);
      else if(visibleInspector() && cur.stepBackInspector())return true;
      else if(mobile && cur.mainView()==='canvas'){cur.exitCanvasStage(true);return true;}
      else if(cur.messageSearch().length)cur.messageSearch.set([]);
      else return false;
      return true;
    },
    async open(link,current){
      if(link.kind==='repo'){
        if(peerStore && link.pc && peerStore.peers().some(peer=>peer.pcId===link.pc)){
          await peerStore.selectMachineRequirement(link.pc,link.root,link.req);
        }else{
          if(peerStore)peerStore.selectLocalMachine();
          await localRepo.openNotification(link.root,link.req,current);
          if(mobile && (localRepo.activeRepo()!==link.root || localRepo.requirement()!==link.req || localRepo.activeInspector()))return;
        }
      }
      if(closed || !current())return;
      const cur=activeStore();
      batch(()=>{
        closeAuthLogin();
        mobileComposerSheets.closeAll();
        mobileMoreOpen.set(false);
        drawer.set(false);
        terminalOpen.set(false);
        searchOpen.set(false);
        closeSettings();
        retroTarget.set(null);
        memoryDialog.set(null);
        pet.closeInteraction();
        peerStore?.closeHandoffDialog();
        cur.setAddRepoOpen(false);
        cur.closeWorkspaces();
        cur.closeCommitWorkspaceDialog();
        cur.closeInspector();
      });
    },
    openSettings,
    openAuthLogin,
    sessionVisible,
    terminalOpen:()=>terminalOpen()
  };
  p.onNavigation?.(navigation);

  effect(()=>{
    if(!desktopAvailable)return;
    const composing=activeStore().composerComposing();
    DesktopMenu.setApplicationMenu([
      {
        label:'Avaloon',
        submenu:[
          {role:'about'},
          {type:'separator'},
          {label:commands.openRuntime.label(),shortcut:composing?undefined:commands.openRuntime.shortcut,onSelect:commands.openRuntime.run},
          {type:'separator'},
          {role:'hide'},
          {role:'hideOthers'},
          {role:'showAll'},
          {type:'separator'},
          {role:'quit'}
        ]
      },
      {
        label:'文件',
        submenu:[
          {label:commands.newRequirement.label,shortcut:composing?undefined:commands.newRequirement.shortcut,onSelect:commands.newRequirement.run},
          {label:commands.addRepo.label,onSelect:commands.addRepo.run},
          {type:'separator'},
          {label:commands.renameSession.label,disabled:commands.renameSession.disabled(),onSelect:commands.renameSession.run},
          {label:commands.deleteSession.label,disabled:commands.deleteSession.disabled(),destructive:true,onSelect:commands.deleteSession.run},
          {type:'separator'},
          {role:'close'}
        ]
      },
      {
        label:'编辑',
        submenu:[
          {role:'undo'},
          {role:'redo'},
          {type:'separator'},
          {role:'cut'},
          {role:'copy'},
          {role:'paste'},
          {role:'selectAll'}
        ]
      },
      {
        label:'视图',
        submenu:[
          {label:commands.openSearch.label,shortcut:composing?undefined:commands.openSearch.shortcut,onSelect:commands.openSearch.run},
          {label:commands.toggleRail.label(),shortcut:composing?undefined:commands.toggleRail.shortcut,onSelect:commands.toggleRail.run},
          {label:commands.toggleTerminal.label(),shortcut:composing?undefined:commands.toggleTerminal.shortcut,disabled:commands.toggleTerminal.disabled(),onSelect:commands.toggleTerminal.run},
          {label:commands.toggleCanvasStage.label(),shortcut:composing?undefined:commands.toggleCanvasStage.shortcut,disabled:commands.toggleCanvasStage.disabled(),onSelect:commands.toggleCanvasStage.run},
          {type:'separator'},
          {role:'toggleFullScreen'}
        ]
      },
      {
        label:'窗口',
        submenu:[
          {role:'minimize'},
          {role:'zoom'}
        ]
      }
    ]);
  });
  cleanup(()=>{if(desktopAvailable)DesktopMenu.setApplicationMenu(null);});

  const PET_WHISPER_SHORTCUT='alt+shift+w';
  const PET_FEED_CLIPBOARD_SHORTCUT='alt+shift+f';

  function togglePetWhisper(){
    if(!untracked(pet.enabled))return;
    if(untracked(pet.interactionOpen) && untracked(pet.interactionTab)==='whisper'){
      pet.closeInteraction();
      return;
    }
    if(untracked(pet.interactionOpen) || !otherModalOpen()){
      pet.openInteraction('whisper');
    }
  }

  function feedPetClipboard(){
    if(!untracked(pet.enabled))return;
    void feedPetFromClipboard(pet);
  }

  effect(()=>{
    if(mobile || activeStore().composerComposing() || !pet.enabled())return;
    return keymap.bind({
      [PET_WHISPER_SHORTCUT]:togglePetWhisper,
      [PET_FEED_CLIPBOARD_SHORTCUT]:feedPetClipboard
    },{when:'always',overFocused:true});
  });

  effect(()=>{
    if(desktopAvailable || activeStore().composerComposing())return;
    const stopApp=keymap.bind({
      [commands.openSearch.shortcut]:commands.openSearch.run,
      [commands.newRequirement.shortcut]:commands.newRequirement.run,
      [commands.toggleRail.shortcut]:commands.toggleRail.run,
      [commands.toggleCanvasStage.shortcut]:commands.toggleCanvasStage.run,
      [commands.openRuntime.shortcut]:commands.openRuntime.run
    },{when:'always'});
    const stopTerminal=mobile
      ? undefined
      : keymap.bind(commands.toggleTerminal.shortcut,commands.toggleTerminal.run,{when:'always',overFocused:true});
    return ()=>{
      stopApp();
      stopTerminal?.();
    };
  });

  effect(()=>{
    const cur=activeStore();
    if(cur.composerComposing())return;
    if(cur.composerEditing()){
      if(anyModalOpen() || (drawer() && compact()) || (mobile && terminalOpen()))return;
      return keymap.bind('mod+enter',()=>cur.insertComposerNewline(),{when:'always'});
    }
    if(autoFocusBlocked())return;
    return keymap.bind('/',()=>cur.focusComposer(),{when:'notEditing'});
  });

  effect(()=>{
    const cur=activeStore();
    if(mobile || anyModalOpen() || terminalOpen() || cur.composerEditing() || cur.composerComposing() || cur.diffFilePickerOpen())return;
    if(visibleInspector())return keymap.bind('escape',()=>{cur.stepBackInspector();});
    if(cur.messageSearch().length)return keymap.bind('escape',()=>cur.messageSearch.set([]));
  });

  const settingsContent=(dialog=false,inSheet=false)=>{
    const mobileSheet=inSheet && mobile;
    return <>
      <If when={inSheet} else={
        <View class={dialog?undefined:'flex-row items-center justify-between px-4'}
          style={dialog?dialogStyles.header:{minHeight:chatLayout.toolbar}}>
          <Text role="header" accessibilityLevel={2} class="text-foreground" style={dialogStyles.title}>{settingsTitle()}</Text>
          <IconButton size="md" touch={compact()} icon="close" label={'关闭'+settingsTitle()} onPress={closeSettings}/>
        </View>
      }>
        <AppSheetHeader title={settingsTitle()} closeLabel={'关闭'+settingsTitle()} onClose={closeSettings}/>
      </If>
      <If when={multiTab()}>
        <View class={dialog?'pb-2':'px-4 pb-2'} style={dialog?dialogStyles.body:undefined}>
          <AppTabs variant="segmented" orientation="horizontal" accessibilityLabel="设置分类"
            align={mobileSheet?'stretch':undefined} equal={mobileSheet}>
            <AppTab label={shortSettingsTabs()?'环境':'运行环境'} accessibilityLabel="运行环境" selected={displayTab()==='runtime'}
              dot={updateStatusDot()?.tone} dotActivity={updateStatusDot()?.activity} dotPulse={updateStatusDot()?.pulse}
              onPress={()=>settingsTab.set('runtime')}/>
            <If when={!!p.remoteSettings}>
              <AppTab label={shortSettingsTabs()?'远程':'远程访问'} accessibilityLabel="远程访问" selected={displayTab()==='remote'} onPress={()=>settingsTab.set('remote')}/>
            </If>
          </AppTabs>
        </View>
      </If>
      <AppScroll style={{flexGrow:1,flexShrink:1,minHeight:0}}>
        <View class={dialog?(multiTab()?'pt-1 pb-5':'pt-3 pb-5'):mobileSheet?(multiTab()?'px-4 pt-2 pb-5':'px-4 pt-1 pb-5'):(multiTab()?'pt-2 '+layoutSpace.sheetPad:layoutSpace.cardPadMobile)}
          style={dialog?dialogStyles.body:undefined}>
          <If when={displayTab()!==null}>
            <>
              <If when={displayTab()==='runtime'}>
                <View class={layoutSpace.sectionGap}>
                  <If when={platform.os!=='web'}><FontScaleSettings/></If>
                  <If when={p.windowsUpdate}>{update=><WindowsUpdateSettings update={update()} compact={compact()}/>}</If>
                  {p.apkSettings?.()}
                  <SystemPanel
                    root={()=>runtimeMachineId()==='local'?localRepo.activeRepo():(peerStore?.getStore(runtimeMachineId()).activeRepo()??'')}
                    targetKey={runtimeMachineId}
                    request={runtimeRequest()}
                    remote={mobile}
                    remoteMachineName={runtimeMachineName()}
                    hideAppVersion={!!p.windowsUpdate}
                    quota={systemPanelQuota()}
                    auth={authStore}
                    activeTasks={runtimeActiveTasks}
                    refreshSeq={systemRefreshSeq}
                    machines={runtimeMachines()}
                    selectedMachine={runtimeMachineId()}
                    onSelectMachine={id=>runtimeMachinePref.set(id)}
                    loginModalOpenFor={id=>{
                      const modal=authModal();
                      return !!modal && modal.provider===id && modal.machineId===runtimeMachineId();
                    }}
                    onOpenLogin={(id,opts)=>openAuthLogin({provider:id,machineId:runtimeMachineId(),switchAccount:opts?.switchAccount})}
                    onAuthMutated={handleSystemAuthMutated}/>
                  <ComposerPredictSettings
                    repo={runtimeStore()}
                    open={settingsOpen() && activeTab()==='runtime'}
                    inSheet={mobileSheet}
                    remote={mobile}
                    compact={compact()}
                    offline={runtimeOffline()}
                    machineName={runtimeTargetName()}
                    refreshSeq={systemRefreshSeq}/>
                  <PetSettings
                    pet={pet}
                    repo={runtimeStore()}
                    open={settingsOpen() && activeTab()==='runtime'}
                    inSheet={mobileSheet}
                    remote={mobile}
                    compact={compact()}
                    offline={runtimeOffline()}
                    machineName={runtimeTargetName()}
                    refreshSeq={systemRefreshSeq}/>
                </View>
              </If>
              <If when={displayTab()==='remote'}>
                {p.remoteSettings?.(closeSettings)}
              </If>
            </>
          </If>
        </View>
      </AppScroll>
    </>;
  };

  function openRepoMemory(store:RepoStore,opts?:{tab?:RepoMemoryTab;promotePost?:BoardPost}){
    const root=store.activeRepo();
    if(!root)return;
    const pending=Math.max(0,Math.trunc(store.snapshot()?.pendingMemoryCount??0));
    const tab=opts?.tab??(pending>0?'proposed':'active');
    const promote=opts?.promotePost
      ? {
        requirement:opts.promotePost.requirement || store.requirement(),
        post:opts.promotePost,
        authorName:boardAuthorLabel(opts.promotePost,store.snapshot()?.tasks)
      }
      : undefined;
    batch(()=>{
      drawer.set(false);
      memoryDialog.set({root,initialTab:tab,...(promote?{promotePost:promote}:{})});
    });
  }

  function openMemorySource(target:RepoMemorySourceTarget){
    const cur=activeStore();
    memoryDialog.set(null);
    if(!target.root || !target.sessionId)return;
    void cur.selectRequirement(target.root,target.sessionId).then(()=>{
      if(closed)return;
      if(target.postId!=null && cur.activeRepo()===target.root && cur.requirement()===target.sessionId){
        cur.openBoardInspector(target.postId);
      }
    });
  }

  const paletteActions=computed<PaletteAction[]>(()=>{
    const cur=activeStore();
    const req=cur.selectedRequirement();
    const rid=cur.requirement();
    const root=cur.activeRepo();
    const snap=cur.snapshot();
    const hasInspector=!!visibleInspector();
    const inWideDiff=wideReview();
    const canRetro=!!req && !isRequirementActive(req.state) && !isRequirementActive(req.executionState)
      && ((snap?.tasks??[]).some(t=>t.requirement===rid) || (snap?.messages??[]).some(m=>m.requirement===rid));
    const list:PaletteAction[]=[
      {
        id:'new-req',
        label:commands.newRequirement.label,
        description:'在当前仓库开始对话',
        icon:'compose',
        shortcut:commands.newRequirement.shortcut,
        keywords:['new','create','session','对话','新建'],
        run:commands.newRequirement.run
      },
      {
        id:'toggle-rail',
        label:commands.toggleRail.label(),
        description:'仓库与会话列表',
        icon:'sidebar',
        shortcut:commands.toggleRail.shortcut,
        keywords:['sidebar','rail','nav','侧栏','侧边导航','导航栏'],
        run:toggleRail
      }
    ];
    if(!mobile && (canTerminal() || terminalOpen())){
      list.push({
        id:'toggle-terminal',
        label:terminalOpen()?'收起底部终端':'展开底部终端',
        description:'当前仓库的常驻终端',
        icon:'terminal',
        shortcut:commands.toggleTerminal.shortcut,
        keywords:['terminal','shell','pty','cli','终端','命令行'],
        run:commands.toggleTerminal.run
      });
    }
    if(!mobile && !!cur.repo()){
      const inSource=cur.activeInspector()?.kind==='source';
      list.push({
        id:'browse-source',
        label:inSource?'收起源码':'浏览源码',
        description:'在右侧检查器查看、引用或编辑仓库源码',
        icon:'fileCode',
        keywords:['source','code','reader','file','tree','源码','浏览源码','文件树','编辑'],
        run:()=>{cur.toggleSourceInspector();}
      });
    }
    if(rid && (cur.hasSessionCanvases() || cur.mainView()==='canvas' || cur.activeInspector()?.kind==='canvas')){
      const inStage=cur.mainView()==='canvas';
      list.push({
        id:'toggle-canvas-stage',
        label:inStage?'切回对话视图':'切换画布主视图',
        description:inStage
          ? '退出画布主视图，回到协调员对话时间线'
          : '在主区直面交互当前会话的画布产物（宽屏支持与右侧检查器并排）',
        icon:inStage?'chat':'expand',
        shortcut:commands.toggleCanvasStage.shortcut,
        keywords:['canvas','stage','artifact','chat','view','画布','主视图','交互','对话','切换'],
        run:commands.toggleCanvasStage.run
      });
      if(!inStage){
        const inCanvas=cur.activeInspector()?.kind==='canvas';
        list.push({
          id:'toggle-canvas',
          label:inCanvas?'收起侧栏画布':'在侧栏打开画布',
          description:'在右侧检查器查看当前会话的文档、代码、SVG、图表、Mermaid 与 HTML 画布产物',
          icon:'panelRight',
          keywords:['canvas','artifact','preview','inspector','mermaid','chart','画布','侧栏','检查器','预览'],
          run:()=>{if(inCanvas)cur.closeInspector();else cur.openCanvasInspector();}
        });
      }
    }
    if(rid){
      const inBoard=cur.activeInspector()?.kind==='board';
      list.push({
        id:'toggle-inspector',
        label:hasInspector?'收起检查器':'打开检查器',
        description:'任务记录、公告板、代码改动、画布与源码',
        icon:'panelRight',
        keywords:['inspector','tasks','board','diff','canvas','右侧检查器','任务','公告板','改动','画布'],
        run:()=>{cur.toggleTasksInspector();}
      });
      list.push({
        id:'toggle-board',
        label:inBoard?'收起公告板':'打开公告板',
        description:'查看置顶契约、阻塞告警、交接帖并 @唤醒任务',
        icon:'chat',
        keywords:['board','bulletin','contract','blocker','handoff','wake','公告板','契约','阻塞','交接','唤醒'],
        run:()=>{if(inBoard)cur.closeInspector();else cur.openInspector({kind:'board'});}
      });
      if(canDockRepo()){
        list.push({
          id:'toggle-wide-diff',
          label:inWideDiff?'退出宽屏代码审查':'展开宽屏代码审查',
          description:'并排查看文件列表和代码差异',
          icon:inWideDiff?'contract':'expand',
          keywords:['diff','review','wide','宽屏','审查','差异'],
          run:()=>{inWideDiff?cur.closeWideDiff():cur.openWideDiff(cur.activeInspector()?.file,cur.activeInspector()?.task);}
        });
      }
    }
    if(root && !!cur.repo()){
      const pendingMem=Math.max(0,Math.trunc(snap?.pendingMemoryCount??0));
      list.push({
        id:'repo-memory',
        label:pendingMem>0?`仓库记忆 (${pendingMem} 条待审核)`:'仓库记忆',
        description:'查看、管理仓库长期记忆与审核协调员提议',
        icon:'skill',
        keywords:['memory','repo memory','rule','knowledge','仓库记忆','长期记忆','规则','提议','复盘'],
        run:()=>openRepoMemory(cur)
      });
    }
    if(canRetro){
      list.push({
        id:'retro',
        label:'会话复盘',
        description:'分析耗时瓶颈，给出改进建议',
        icon:'retro',
        keywords:['retro','analysis','会话复盘分析','耗时','瓶颈'],
        run:()=>{if(rid && root)retroTarget.set({kind:'repo',id:rid,root});}
      });
    }
    if(root && !cur.isRemotePeer && !mobile){
      list.push({
        id:'workspaces',
        label:'工作区管理',
        description:'查看或清理隔离工作区',
        icon:'system',
        keywords:['worktree','workspace','工作区','清理'],
        run:()=>cur.openWorkspaces(root)
      });
    }
    if(!mobile){
      list.push({
        id:'add-repo',
        label:'添加本地仓库',
        description:'将 Git 仓库加入侧栏',
        icon:'folderPlus',
        keywords:['repo','git','add','仓库','添加','侧边栏'],
        run:commands.addRepo.run
      });
    }
    list.push({
      id:'pet-interact',
      label:'打开共生猫灵',
      description:'耳语速聊、投喂、叼回纸条与猫灵手账',
      icon:'skill',
      shortcut:PET_WHISPER_SHORTCUT,
      keywords:['pet','cat','whisper','gift','diary','猫灵','宠物','耳语','纸条','手账'],
      run:()=>{pet.openInteraction('whisper');}
    });
    if(pet.enabled()){
      list.push({
        id:'pet-feed-clipboard',
        label:'投喂剪贴板给猫灵',
        description:'显式读取当前剪贴板文本喂给猫灵，触发灵感吐槽或排查草稿',
        icon:'copy',
        shortcut:PET_FEED_CLIPBOARD_SHORTCUT,
        keywords:['pet','feed','clipboard','paste','猫灵','投喂','剪贴板','粘贴'],
        run:feedPetClipboard
      });
    }
    if(root && !pet.offline() && pet.enabled()){
      list.push({
        id:'pet-forage',
        label:'派猫灵去仓库寻宝',
        description:'严格只读扫描 TODO、热点或提交彩蛋并叼回纸条',
        icon:'skill',
        keywords:['pet','forage','gift','todo','猫灵','寻宝','纸条'],
        run:()=>{void pet.forage(true);}
      });
    }
    if(pet.enabled()){
      list.push({
        id:'pet-cycle-focus',
        label:`切换猫灵专注姿态（当前：${petFocusModeLabel(pet.focusMode())}）`,
        description:'在活跃自由、边缘守望与一键隐匿之间切换',
        icon:'focus',
        keywords:['pet','focus','hide','edge','猫灵','隐匿','守望','专注'],
        run:()=>{pet.cycleFocusMode();}
      });
    }
    if(platform.desktop && p.onTogglePetEscape && pet.enabled()){
      list.push({
        id:'pet-escape',
        label:pet.escaped()?'让猫灵回到 Avaloon 窗内':'让猫灵破壁跃出到桌面悬浮',
        description:'切换窗内物理地形与 Windows 透明悬浮桌宠形态',
        icon:'expand',
        keywords:['pet','float','desktop','escape','破壁','悬浮','桌宠'],
        run:()=>{p.onTogglePetEscape?.();}
      });
    }
    const hasWindowsUpdate=!!p.windowsUpdate;
    list.push({
      id:'settings',
      label:settingsTitle(),
      description:p.remoteSettings
        ? (hasWindowsUpdate?'运行环境、检查更新与远程访问':'运行环境与远程访问')
        : (hasWindowsUpdate?'查看引擎版本与检查更新':'查看引擎版本'),
      icon:'settings',
      shortcut:commands.openRuntime.shortcut,
      keywords:[
        'settings','config','runtime','打开设置','运行环境','引擎版本','偏好配置',
        ...(hasWindowsUpdate?['update','upgrade','version','更新','更新版本','检查更新','版本']:[])
      ],
      run:()=>openSettings('runtime')
    });
    return list;
  });

  const sidebar=()=><RepoSidebar
    repo={activeStore()}
    visible={showRail}
    peerStore={peerStore}
    quota={quota}
    quotaCanLogin={quotaCanLogin}
    onQuotaLogin={provider=>openAuthLogin({provider,machineId:activeQuotaKey()})}
    compact={compact}
    railCollapsed={railCollapsed}
    mobileView={mobile?mobileSidebarView:undefined}
    onMobileViewChange={mobile?setMobileSidebarView:undefined}
    settingsOpen={settingsOpen}
    onOpenSettings={()=>openSidebarSettings('runtime')}
    onOpenSearch={!mobile?()=>searchOpen.set(true):undefined}
    onToggleRail={commands.toggleRail.run}
    onCloseDrawer={()=>drawer.set(false)}
    onRemoteSettings={p.remoteSettings?()=>openSidebarSettings('remote'):undefined}
    remoteStatus={p.remoteStatus}
    updateStatusDot={updateStatusDot}/>;

  const renderWorkbench=(store:RepoStore)=><RepositoryWorkbench repo={store} compact={compact} canDock={canDockRepo} showRail={showRail}
    mobileDrawerOpen={mobileDrawerOpen}
    leftDrawerProgress={leftDrawerProgress}
    mobileStageDepth={mobileStageDepth}
    mobileModalOpen={mobile?anyModalOpen:undefined}
    mobileMoreOpen={mobileMoreOpen}
    mobileAgentSheetOpen={mobile?mobileAgentSheetOpen:undefined}
    mobileOptionsSheetOpen={mobile?mobileOptionsSheetOpen:undefined}
    mobileSessionActions={p.mobileSessionActions}
    onMobilePreviewChange={mobile?open=>mobilePreviewOpen.set(open):undefined}
    terminalOpen={terminalOpen}
    onTerminalOpenChange={open=>terminalOpen.set(open)}
    terminalHeight={terminal.value} onTerminalHeightChange={terminal.set}
    inspectorWidth={()=>resolveInspectorDockWidth(inspector.value(),textScale())} onInspectorWidthChange={inspector.set}
    middleMin={()=>Math.ceil(Math.max(threadMin(),Math.round(420*textScale())))+DOCK_SPLIT_HANDLES_WIDTH}
    autoFocusBlocked={()=>autoFocusBlocked() || !!p.openingRequirement?.()}
    onToggleRail={commands.toggleRail.run}
    onOpenRetro={()=>{if(store.requirement())retroTarget.set({kind:'repo',id:store.requirement(),root:store.activeRepo()});}}
    onOpenRepoMemory={opts=>openRepoMemory(store,opts)}
    onPromoteToMemory={post=>openRepoMemory(store,{tab:'active',promotePost:post})}
    repoMemoryOpen={()=>!!memoryDialog() && memoryDialog()!.root===store.activeRepo()}
    remoteStatus={p.remoteStatus} onRemoteSettings={openRemote}
    sessionToolbarAction={p.sessionToolbarAction}
    gutter={gutter}
    pet={pet}
    petStageOrigin={stageOrigin}/>;

  const settingsDialogHeight=()=>{
    const vh=windowSize().height || 780;
    const pad=mobile?space.xxl:space.lg;
    const maxH=Math.max(240,Math.floor((vh-pad*2)*0.85));
    return Math.min(mobile?540:720,Math.max(240,Math.min(vh-96,maxH)));
  };

  const repositoryWorkspace=()=><View class="flex-1"
      importantForAccessibility={mobile && !!mobileDrawerOpen?.()?'no-hide-descendants':'auto'}
      accessibilityElementsHidden={mobile && !!mobileDrawerOpen?.()}
      {...(leftEdgePan?.panHandlers??{})}
      style={{minWidth:0,minHeight:0,flexDirection:'column'}}>
      <SplitGroup axis="horizontal" class="flex-1" subtleHandle disabled={compact() || railCollapsed()} showThumb={!railCollapsed()}
        onReset={()=>rail.set(null)}
        handleAccessibilityLabel="调整侧栏宽度">
        <ResizablePanel fixed visible={!compact()} class="bg-sidebar"
          size={railCollapsed()?collapsedRailWidth():railWidth()}
          minSize={railCollapsed()?collapsedRailWidth():railMin()}
          maxSize={railCollapsed()?collapsedRailWidth():railMax()}
          onResize={e=>{if(!compact() && !railCollapsed()){rail.set(e.size);scheduleStageMetrics();}}}>
          <If when={!compact()}>
            <View ref={v=>{sidebarBoxRef=v;}} onLayout={scheduleStageMetrics} class="flex-1" style={{minHeight:0}}>
              {sidebar()}
            </View>
          </If>
        </ResizablePanel>
        <ResizablePanel class="flex-1" style={{minWidth:0,minHeight:0,flexDirection:'column'}}>
          <Each of={[activeStore()]} key={s=>s.peerId||'local'}>
            {store=>renderWorkbench(store())}
          </Each>
        </ResizablePanel>
      </SplitGroup>
    </View>;

  return <View ref={v=>{stageRootRef=v;}} class="flex-1 bg-background" style={{position:'relative'}}
    onAuxClick={mobile?undefined:e=>{if(e.button==='back' && !confirmAlertOpen())navigation.back();}}
    onMouseMove={mobile?undefined:e=>{
      if(!untracked(pet.visible) || untracked(pet.escaped))return;
      pet.setPointer(e.position.x,e.position.y,true);
    }}
    onMouseLeave={mobile?undefined:()=>{
      if(!untracked(pet.escaped))pet.setPointer(0,0,false);
    }}
    onLayout={e=>{
      if(e.bounds.size.width>0)width.set(e.bounds.size.width);
      scheduleStageMetrics();
    }}>
    {repositoryWorkspace()}

    <If when={mobile} else={
      <AppSheet side="left" fullScreen open={compact() && drawer()} onOpenChange={e=>setDrawer(e.open)} accessibilityLabel="导航">
        {sidebar()}
      </AppSheet>
    }>
      <MobileEdgeDrawer side="left"
        progress={leftDrawerProgress}
        open={compact() && drawer()}
        onOpenChange={e=>setDrawer(e.open)}
        accessibilityLabel="导航"
        stageDepth={mobileStageDepth}
        escapeBlocked={()=>anyModalOpen() || mobilePreviewOpen()}>
        {sidebar()}
      </MobileEdgeDrawer>
    </If>

    <If when={compact()} else={
      <AppDialog open={settingsOpen()} testID="settings-dialog" accessibilityLabel={settingsTitle()} padding={mobile?space.xxl:undefined}
        onOpenChange={e=>{if(!e.open)closeSettings();}}
        onClose={retainedTab.clear}
        cardStyle={{
          width:Math.min(600,Math.max(320,width()-space.gutter)),
          ...(mobile?{minHeight:settingsDialogHeight()}:{height:settingsDialogHeight()}),
          maxHeight:'85%',
          overflow:'hidden',
          flexDirection:'column'
        }}>
        {settingsContent(!mobile)}
      </AppDialog>
    }>
      <AppSheet side="bottom" surface="canvas" open={settingsOpen()} accessibilityLabel={settingsTitle()}
        detents={APP_SHEET_DETENTS.tall}
        onOpenChange={e=>{if(!e.open)closeSettings();}}
        onClose={retainedTab.clear}>
        {settingsContent(false,true)}
      </AppSheet>
    </If>

    <Each of={[activeStore()]} key={s=>s.peerId||'local'}>
      {store=><RepoDialogs repo={store()} peerStore={peerStore} width={width} compact={compact}/>}
    </Each>
    <RetrospectiveDialog target={retroTarget} request={activeStore().request} compact={compact} viewportWidth={width}
      readOnly={()=>activeStore().readOnly() || activeStore().disconnected()}
      onLoaded={d=>{
        const targetRoot=d.root || activeStore().activeRepo();
        if(targetRoot && d.id){
          void pet.recordRetroMilestone({
            root:targetRoot,
            requirement:d.id,
            title:d.title,
            succeededTasks:d.metrics.succeededTasks,
            taskCount:d.metrics.taskCount,
            wallMs:d.metrics.wallMs
          });
        }
      }}
      onMemorySaved={mem=>{void activeStore().refresh(mem.root);}}
      onOpenRepoMemory={(root,tab)=>{
        batch(()=>{
          retroTarget.set(null);
          memoryDialog.set({root,initialTab:tab??'active'});
        });
      }}
      onClose={()=>retroTarget.set(null)}/>
    <RepoMemoryDialog
      request={memoryDialog}
      repo={activeStore}
      compact={compact}
      viewportWidth={width}
      onOpenSource={openMemorySource}
      onMutated={root=>{void activeStore().refresh(root);}}
      onClose={()=>memoryDialog.set(null)}/>
    <If when={!mobile}>
      <CommandPaletteDialog open={searchOpen} onClose={()=>searchOpen.set(false)}
        repo={activeStore} peerStore={peerStore} actions={paletteActions} width={width}/>
    </If>
    <AuthLoginModal
      open={!!authModal()}
      targetProvider={authModal()?.provider??null}
      switchAccount={authModal()?.switchAccount}
      initialMethod={authModal()?.initialMethod}
      store={authStore}
      compact={compact()}
      onClose={closeAuthLogin}
      onSuccess={handleAuthLoginSuccess}/>
    <PetStageOverlay
      store={pet}
      suspended={p.petSuspended}
      keyboardHeight={p.mobileKeyboardHeight}
      onToggleEscape={p.onTogglePetEscape}/>
    <PetInteractionSheet
      store={pet}
      onToggleEscape={p.onTogglePetEscape}/>
    <AppToaster/>
    <If when={platform.desktop}><ConfirmDialogHost/></If>
  </View>;
}
