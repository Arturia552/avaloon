import {batch,cleanup,computed,signal,untracked,type Signal} from 'nsh';
import {
  createCanvasStageEngine,
  deriveCanvasStageStatus as deriveCanvasStageStatusShared,
  type BridgeDispatchPlan,
  type BridgeMessageEvalInput,
  type CanvasAutoPresentCanvas,
  type CanvasAutoPresentDecision,
  type CanvasAutoPresentInput,
  type CanvasStageEngineHandle,
  type CanvasStageStatusInput,
  type CanvasStageStatusModel,
  type CanvasStageViewState,
  type CanvasSummary
} from '../../../shared/canvas';
import {formatAccessError,type RequestFn} from '../../../shared/request';
import type {DeliveryError,DiffSide,FilePreviewTarget,GitInspectorSection,MainViewMode,RepoInspectorItem,RepoSnapshot} from '../repoTypes';
import {isRequirementActive} from '../repoSelectors';
import {isDisconnectError} from './snapshotSync';

export type NavigationDeps={
  request:RequestFn;
  mobile:boolean;
  isRemotePeer:boolean;
  isClosed:()=>boolean;
  onActivate?:()=>void;
  repos:Signal<string[]>;
  expandedRepos:Signal<Record<string,boolean>>;
  activeRepo:Signal<string>;
  snapshots:Signal<Record<string,RepoSnapshot>>;
  requirement:Signal<string>;
  workspacesRepo:Signal<string>;
  setStatus:(v:string)=>void;
  deliveryError:Signal<DeliveryError|null>;
  disconnected:Signal<boolean>;
  networkOffline:()=>boolean;
  readOnly?:()=>boolean;
  isSnapshotReady?:(root:string)=>boolean;
  getSessionCanvases?:(root:string,rid:string)=>readonly CanvasSummary[];
  getAutoPresentBlockers?:()=>{hasPendingQuestion:boolean;hasPendingDiscussion:boolean;hasPendingPlan:boolean};
  getConnectionGen:()=>number;
  isStaleMobileDisconnect:(gen:number,error:unknown,message:string)=>boolean;
  getRestoreRepos:()=>Promise<void>;
  getRefreshing:()=>Map<string,Promise<void>>;
  getMobileSynced:()=>Set<string>;
  hasRepoRead:(root:string)=>boolean;
  loadRepoMeta:(dir:string,listedOnly?:boolean)=>Promise<RepoSnapshot>;
  updateRepoList:(nextList:string[],initializePrimary?:boolean)=>void;
  persistLastRepo:(current:string)=>Promise<void>;
  clearScopedMessagePreviews:()=>void;
  bumpNewRequirementSeq:()=>void;
};

function sameInspectorItem(a:RepoInspectorItem,b:RepoInspectorItem):boolean{
  return a.kind===b.kind
    && a.task===b.task
    && a.file===b.file
    && a.line===b.line
    && (a.side??'new')===(b.side??'new')
    && a.postId===b.postId
    && a.canvasId===b.canvasId
    && a.gitSection===b.gitSection;
}

function toActiveCanvasIds(canvases:readonly (CanvasSummary|string)[]):string[]{
  const out:string[]=[];
  for(const item of canvases){
    if(typeof item==='string'){
      const id=item.trim();
      if(id)out.push(id);
    }else if(item && !item.archived && item.id){
      out.push(item.id);
    }
  }
  return out;
}

export function createNavigationController(deps:NavigationDeps){
  const {
    request,mobile,isRemotePeer,isClosed,repos,expandedRepos,activeRepo,snapshots,
    requirement,workspacesRepo,setStatus,deliveryError,disconnected,networkOffline,
    getConnectionGen,isStaleMobileDisconnect
  }=deps;

  let navigation=0;
  const messageSearch=signal<string[]>([]);
  const workspacesError=signal('');
  const inspectorStack=signal<RepoInspectorItem[]>([]);
  const activeInspector=computed(()=>inspectorStack().at(-1)??null);
  const previousInspector=computed(()=>inspectorStack().length>1?inspectorStack().at(-2)!:null);
  const inspectorAnimatedSeq=signal(0);
  let canDockInspector=()=>!mobile;
  const diffExpanded=signal(false);
  const diffFilePickerOpen=signal(false);
  const filePreview=signal<FilePreviewTarget|null>(null);

  let stageEngine:CanvasStageEngineHandle|null=createCanvasStageEngine();
  let syncedStageSessionKey='';
  const mainViewState=signal<MainViewMode>('chat');
  const stageCanvasIdState=signal<string|null>(null);
  const mainView=computed(()=>mainViewState());
  const stageCanvasId=computed(()=>stageCanvasIdState());

  function ensureStageEngine():CanvasStageEngineHandle|null{
    if(isClosed())return null;
    if(!stageEngine)stageEngine=createCanvasStageEngine();
    return stageEngine;
  }

  function dispose(){
    if(stageEngine){
      stageEngine.dispose();
      stageEngine=null;
    }
    syncedStageSessionKey='';
  }
  cleanup(dispose);

  function currentStageViewState():CanvasStageViewState{
    return {
      mainView:untracked(mainViewState),
      stageCanvasId:untracked(stageCanvasIdState),
      shouldCloseCanvasInspector:untracked(mainViewState)==='canvas',
      changed:false
    };
  }

  function activeCanvasIdsFor(root:string,rid:string):string[]|null{
    if(!root || !rid)return null;
    const ready=deps.isSnapshotReady?deps.isSnapshotReady(root):!!untracked(snapshots)[root];
    if(!ready)return null;
    const list=deps.getSessionCanvases
      ? deps.getSessionCanvases(root,rid)
      : (untracked(snapshots)[root]?.canvases??[]).filter(item=>item.requirement===rid);
    return toActiveCanvasIds(list);
  }

  function applyStageTransition(state:CanvasStageViewState):CanvasStageViewState{
    const nextId=state.stageCanvasId??null;
    batch(()=>{
      mainViewState.set(state.mainView);
      stageCanvasIdState.set(nextId);
      if(state.shouldCloseCanvasInspector){
        const stack=untracked(inspectorStack);
        const filtered=stack.filter(item=>item.kind!=='canvas');
        if(filtered.length!==stack.length){
          inspectorAnimatedSeq.update(n=>n+1);
          inspectorStack.set(filtered);
          if(filtered.at(-1)?.kind!=='diff'){
            diffExpanded.set(false);
            diffFilePickerOpen.set(false);
          }
        }
      }
      if(state.mainView==='canvas' && untracked(diffExpanded)){
        diffExpanded.set(false);
        diffFilePickerOpen.set(false);
      }
    });
    return {
      mainView:state.mainView,
      stageCanvasId:nextId,
      shouldCloseCanvasInspector:state.shouldCloseCanvasInspector,
      changed:state.changed
    };
  }

  function syncStageSession(
    root:string,
    rid:string,
    canvases:readonly (CanvasSummary|string)[]|null
  ):CanvasStageViewState{
    const nextKey=root && rid?`${root}\0${rid}`:'';
    const engine=ensureStageEngine();
    if(!engine){
      syncedStageSessionKey=nextKey;
      if(!nextKey){
        batch(()=>{
          mainViewState.set('chat');
          stageCanvasIdState.set(null);
        });
      }
      return currentStageViewState();
    }
    const ids=canvases===null?null:toActiveCanvasIds(canvases);
    if(nextKey!==syncedStageSessionKey){
      syncedStageSessionKey=nextKey;
      return applyStageTransition(engine.activateSession(root,rid,ids));
    }
    if(!nextKey){
      return currentStageViewState();
    }
    if(ids!==null){
      return applyStageTransition(engine.syncCanvases(ids));
    }
    return currentStageViewState();
  }

  function ensureActiveSessionSynced(){
    const root=untracked(activeRepo),rid=untracked(requirement);
    const key=root && rid?`${root}\0${rid}`:'';
    if(key===syncedStageSessionKey)return;
    syncStageSession(root,rid,activeCanvasIdsFor(root,rid));
  }

  function enterCanvasStage(canvasId?:string):CanvasStageViewState{
    if(!untracked(requirement))return currentStageViewState();
    const engine=ensureStageEngine();
    if(!engine)return currentStageViewState();
    ensureActiveSessionSynced();
    return applyStageTransition(engine.enterStage(canvasId??null));
  }

  function exitCanvasStage(opts?:boolean|{manual?:boolean}):CanvasStageViewState{
    const engine=ensureStageEngine();
    if(!engine)return currentStageViewState();
    ensureActiveSessionSynced();
    const manual=typeof opts==='boolean'?opts:(opts?.manual??true);
    return applyStageTransition(engine.exitStage(manual));
  }

  function toggleCanvasStage(canvasId?:string):CanvasStageViewState{
    if(!untracked(requirement))return currentStageViewState();
    const engine=ensureStageEngine();
    if(!engine)return currentStageViewState();
    ensureActiveSessionSynced();
    return applyStageTransition(engine.toggleStage(canvasId??null));
  }

  function setStageCanvasId(canvasId:string):CanvasStageViewState{
    const trimmed=canvasId.trim();
    if(!untracked(requirement) || !trimmed)return currentStageViewState();
    const engine=ensureStageEngine();
    if(!engine)return currentStageViewState();
    ensureActiveSessionSynced();
    return applyStageTransition(engine.setStageCanvas(trimmed));
  }

  function syncStageCanvases(canvases:readonly (CanvasSummary|string)[]):CanvasStageViewState{
    const engine=ensureStageEngine();
    if(!engine)return currentStageViewState();
    ensureActiveSessionSynced();
    return applyStageTransition(engine.syncCanvases(toActiveCanvasIds(canvases)));
  }

  function evaluateCanvasAutoPresent(input:Partial<CanvasAutoPresentInput>={}):CanvasAutoPresentDecision{
    const engine=ensureStageEngine();
    const curMain=untracked(mainViewState);
    const curStageId=untracked(stageCanvasIdState);
    if(!engine){
      return {
        action:'none',
        canvasId:null,
        mainView:curMain,
        stageCanvasId:curStageId,
        shouldCloseCanvasInspector:curMain==='canvas'
      };
    }
    ensureActiveSessionSynced();
    const activeRoot=untracked(activeRepo);
    const activeRid=untracked(requirement);
    const root=input.root??activeRoot;
    const rid=input.requirement??activeRid;
    const curInspector=untracked(activeInspector);
    const blockers=deps.getAutoPresentBlockers?.()??{
      hasPendingQuestion:false,
      hasPendingDiscussion:false,
      hasPendingPlan:false
    };
    const snapshotReady=input.snapshotReady??(deps.isSnapshotReady?deps.isSnapshotReady(root):!!untracked(snapshots)[root]);
    let canvases:CanvasAutoPresentCanvas[];
    if(input.canvases!==undefined){
      canvases=input.canvases;
    }else{
      const list=deps.getSessionCanvases
        ? deps.getSessionCanvases(root,rid)
        : (untracked(snapshots)[root]?.canvases??[]).filter(item=>item.requirement===rid);
      canvases=list.map(item=>({
        id:item.id,
        kind:item.kind,
        currentVersion:item.currentVersion,
        archived:item.archived,
        createdByKind:item.createdByKind,
        updatedAt:item.updatedAt
      }));
    }
    const hasPendingQuestion=input.hasPendingQuestion??blockers.hasPendingQuestion;
    const hasPendingDiscussion=input.hasPendingDiscussion??blockers.hasPendingDiscussion;
    const hasPendingPlan=input.hasPendingPlan??blockers.hasPendingPlan;
    const decision=engine.evaluateAutoPresent({
      root,
      requirement:rid,
      snapshotReady,
      isMobile:input.isMobile??mobile,
      hasPendingQuestion,
      hasPendingDiscussion,
      hasPendingPlan,
      inspectorOpen:input.inspectorOpen??!!curInspector,
      inspectorIsCanvas:input.inspectorIsCanvas??(curInspector?.kind==='canvas'),
      inspectorCanvasId:input.inspectorCanvasId!==undefined
        ? input.inspectorCanvasId
        : (curInspector?.kind==='canvas'?(curInspector.canvasId??null):null),
      canvases
    });
    const nextStageId=decision.stageCanvasId??null;
    const isActiveSession=root===activeRoot && rid===activeRid;
    const hasBlocking=hasPendingQuestion || hasPendingDiscussion || hasPendingPlan;
    if(
      isActiveSession
      && snapshotReady
      && decision.action!=='enterStage'
      && curMain!=='canvas'
      && !hasBlocking
      && !untracked(diffExpanded)
      && curInspector?.kind!=='canvas'
      && !engine.isCanvasStageDismissed()
    ){
      const req=untracked(snapshots)[root]?.requirements.find(item=>item.id===rid);
      const views=req?.canvasBuildViews;
      if(views?.length){
        const activeIds=new Set(canvases.filter(item=>!item.archived && item.id).map(item=>item.id));
        const activeBuild=views.find(view=>
          view.canvasId!==null
          && activeIds.has(view.canvasId)
          && (
            !!view.activeLabel
            || (isRequirementActive(req?.executionState??req?.state) && view.totalModules>0 && view.doneModules<view.totalModules)
          )
        );
        if(activeBuild?.canvasId){
          const entered=applyStageTransition(engine.enterStage(activeBuild.canvasId));
          return {
            action:'enterStage',
            canvasId:entered.stageCanvasId??activeBuild.canvasId,
            mainView:entered.mainView,
            stageCanvasId:entered.stageCanvasId??null,
            shouldCloseCanvasInspector:entered.shouldCloseCanvasInspector
          };
        }
      }
    }
    if(
      isActiveSession
      && (
        decision.action==='enterStage'
        || decision.shouldCloseCanvasInspector
        || decision.mainView!==curMain
        || nextStageId!==curStageId
      )
    ){
      applyStageTransition({
        mainView:decision.mainView,
        stageCanvasId:nextStageId,
        shouldCloseCanvasInspector:decision.shouldCloseCanvasInspector,
        changed:decision.mainView!==curMain || nextStageId!==curStageId
      });
    }
    if(isActiveSession && decision.action==='openInspector' && decision.canvasId){
      openCanvasInspector(decision.canvasId);
    }
    return {
      ...decision,
      canvasId:decision.canvasId??null,
      stageCanvasId:nextStageId
    };
  }

  function evaluateCanvasBridgeMessage(input:BridgeMessageEvalInput):BridgeDispatchPlan{
    const engine=ensureStageEngine();
    if(!engine)return {action:'ignore'};
    return engine.evaluateBridgeMessage({
      ...input,
      root:input.root??untracked(activeRepo),
      requirement:input.requirement??untracked(requirement),
      readOnly:input.readOnly??(deps.readOnly?untracked(deps.readOnly):false),
      offline:input.offline??(untracked(networkOffline) || untracked(disconnected))
    });
  }

  function deriveCanvasStageStatus(input:CanvasStageStatusInput):CanvasStageStatusModel{
    const engine=ensureStageEngine();
    return engine?engine.deriveStageStatus(input):deriveCanvasStageStatusShared(input);
  }

  function isCanvasStageDismissed():boolean{
    const engine=ensureStageEngine();
    if(!engine)return false;
    ensureActiveSessionSynced();
    return engine.isCanvasStageDismissed();
  }

  function resetInspectorForRepoSwitch(){
    diffExpanded.set(false);
    diffFilePickerOpen.set(false);
    inspectorStack.set([]);
    filePreview.set(null);
    const root=untracked(activeRepo),rid=untracked(requirement);
    syncStageSession(root,rid,activeCanvasIdsFor(root,rid));
  }

  async function selectRequirement(root:string,rid:string,tokens?:string[]){
    if(mobile || isRemotePeer){
      await deps.getRestoreRepos();
      if(!repos().includes(root)){setStatus('当前 PC 找不到仓库，可能已移除');return;}
    }
    const cached=mobile && networkOffline() && snapshots()[root];
    const needsLoad=!cached && (deps.hasRepoRead(root) || !snapshots()[root] || activeRepo()!==root);
    return activateRequirement(root,rid,needsLoad,tokens);
  }

  async function activateRequirement(root:string,rid:string,needsLoad:boolean,tokens:string[]=[]){
    const visit=++navigation;
    batch(()=>{
      activeRepo.set(root);
      expandedRepos.set({...expandedRepos(),[root]:true});
      requirement.set(rid);
      deps.clearScopedMessagePreviews();
      messageSearch.set(tokens);
      if(!rid)deps.bumpNewRequirementSeq();
      diffExpanded.set(false);
      diffFilePickerOpen.set(false);
      inspectorStack.set([]);
      filePreview.set(null);
      syncStageSession(root,rid,activeCanvasIdsFor(root,rid));
      setStatus('');
      deliveryError.set(null);
      deps.onActivate?.();
    });
    if(needsLoad){
      try{await deps.loadRepoMeta(root);}
      catch(e){if(visit===navigation && snapshots()[root])setStatus(formatAccessError(e));return;}
    }
    if(isClosed() || visit!==navigation || activeRepo()!==root || requirement()!==rid)return;
    void deps.persistLastRepo(root);
  }

  async function openNotification(root:string,rid:string,current:()=>boolean){
    await deps.getRestoreRepos();
    if(isClosed() || !current())return;
    const offline=mobile && networkOffline();
    const sync=mobile && !offline && deps.getRefreshing().get('*');
    const preview=sync && snapshots()[root]?.requirements.some(item=>item.id===rid)
      ?activateRequirement(root,rid,false):undefined;
    const visit=navigation;
    if(sync)await Promise.all([sync,preview]);
    else if(!offline){
      const list=await request<string[]>('/projects',{});
      if(isClosed() || !current())return;
      deps.updateRepoList(list);
    }
    if(isClosed() || !current())return;
    if(!repos().includes(root))throw Error('当前 PC 找不到仓库，可能已移除');
    const cached=offline || (sync && deps.getMobileSynced().has(root));
    const next=(cached && snapshots()[root]) || await deps.loadRepoMeta(root);
    if(isClosed() || !current())return;
    if(mobile && !repos().includes(root))throw Error('当前 PC 找不到仓库，可能已移除');
    if(!next.requirements.some(item=>item.id===rid)){
      if(preview && visit===navigation && activeRepo()===root && requirement()===rid){
        navigation++;
        batch(()=>{
          requirement.set('');
          closeInspector();
          syncStageSession(root,'',null);
          deliveryError.set(null);
        });
      }
      throw Error('会话不存在或已删除');
    }
    if(preview)return;
    if(mobile)await activateRequirement(root,rid,false);
    else await selectRequirement(root,rid);
  }

  async function startNewRequirement(root:string){
    await selectRequirement(root,'');
  }

  async function openUnloadedSidebarRepo(root:string,create:boolean,current:()=>boolean){
    const visit=navigation;
    const gen=getConnectionGen();
    await deps.loadRepoMeta(root);
    if(isClosed() || visit!==navigation || gen!==getConnectionGen() || !current() || !repos().includes(root))return false;
    const snapshot=snapshots()[root];
    if(!snapshot)return false;
    if(!create && snapshot.requirements.length){
      expandedRepos.set({...expandedRepos(),[root]:true});
      return false;
    }
    await activateRequirement(root,'',false);
    return true;
  }

  function openWorkspaces(root:string){
    workspacesError.set('');
    workspacesRepo.set(root);
    if(!snapshots()[root]){
      void deps.loadRepoMeta(root).catch(e=>{if(workspacesRepo()===root)workspacesError.set(formatAccessError(e));});
    }
  }

  function closeWorkspaces(){
    workspacesError.set('');
    workspacesRepo.set('');
  }

  function openInspector(item:RepoInspectorItem,options?:{push?:boolean;replace?:boolean}){
    if(!requirement() && item.kind!=='git')return;
    batch(()=>{
      if(item.kind==='canvas'){
        const engine=ensureStageEngine();
        if(engine){
          ensureActiveSessionSynced();
          applyStageTransition(engine.onOpenCanvasInspector(item.canvasId??null));
        }else{
          mainViewState.set('chat');
        }
      }
      diffFilePickerOpen.set(false);
      const prevStack=untracked(inspectorStack);
      const unchanged=!options?.push && !options?.replace && prevStack.length===1 && sameInspectorItem(prevStack[0],item);
      if(!unchanged){
        inspectorAnimatedSeq.update(n=>n+1);
        inspectorStack.update(stack=>{
          if(options?.push && stack.length){
            const top=stack.at(-1)!;
            if(sameInspectorItem(top,item))return stack;
            return [...stack,item];
          }
          if(options?.replace && stack.length){
            return [...stack.slice(0,-1),item];
          }
          return [item];
        });
      }
      if(item.kind!=='diff')diffExpanded.set(false);
    });
    if(item.kind==='diff'){
      const root=activeRepo();
      if(root && !(mobile && networkOffline() && snapshots()[root])){
        const gen=getConnectionGen();
        void deps.loadRepoMeta(root).catch(e=>{
          if(isClosed() || activeRepo()!==root)return;
          const message=formatAccessError(e);
          if(isStaleMobileDisconnect(gen,e,message))return;
          if((mobile || isRemotePeer) && (networkOffline() || isDisconnectError(e,message))){
            disconnected.set(true);
            return;
          }
          setStatus(message);
        });
      }
    }
  }

  function closeInspector(){
    batch(()=>{
      diffFilePickerOpen.set(false);
      diffExpanded.set(false);
      inspectorAnimatedSeq.update(n=>n+1);
      inspectorStack.set([]);
    });
  }

  function openWideDiff(file?:string,task?:string,location?:{line?:number;side?:DiffSide}){
    if(!requirement())return;
    batch(()=>{
      const engine=ensureStageEngine();
      if(engine){
        ensureActiveSessionSynced();
        applyStageTransition(engine.onOpenWideDiff());
      }else{
        mainViewState.set('chat');
      }
      diffExpanded.set(true);
      const current=activeInspector();
      if(current?.kind==='diff' && current.task===task && current.file===file && !location){
        diffFilePickerOpen.set(false);
        return;
      }
      openInspector({
        kind:'diff',
        file,
        task,
        ...(location?.line!==undefined?{line:location.line}:{}),
        ...(location?.side!==undefined?{side:location.side}:{})
      },{push:current?.kind==='tasks' && task!==undefined && task===current.task});
    });
  }

  function closeWideDiff(){
    batch(()=>{
      diffFilePickerOpen.set(false);
      diffExpanded.set(false);
    });
  }

  function stepBackInspector():boolean{
    if(diffFilePickerOpen()){
      diffFilePickerOpen.set(false);
      return true;
    }
    const stack=inspectorStack();
    const item=stack.at(-1);
    if(!item)return false;
    if(canDockInspector() && diffExpanded() && item.kind==='diff'){
      closeWideDiff();
      return true;
    }
    if(stack.length>1){
      const next=stack.slice(0,-1);
      const top=next.at(-1)!;
      batch(()=>{
        diffFilePickerOpen.set(false);
        inspectorAnimatedSeq.update(n=>n+1);
        inspectorStack.set(next);
        if(top.kind!=='diff')diffExpanded.set(false);
      });
      return true;
    }
    closeInspector();
    return true;
  }

  function toggleTasksInspector(){
    if(activeInspector())closeInspector();
    else if(requirement())openInspector({kind:'tasks'});
  }

  function openBoardInspector(postId?:number){
    if(!requirement())return;
    openInspector(postId!==undefined?{kind:'board',postId}:{kind:'board'});
  }

  function openCanvasInspector(canvasId?:string){
    if(!requirement())return;
    openInspector(canvasId?{kind:'canvas',canvasId}:{kind:'canvas'});
  }

  function openGitInspector(opts?:{section?:GitInspectorSection;file?:string}){
    if(!activeRepo())return;
    openInspector({
      kind:'git',
      ...(opts?.section?{gitSection:opts.section}:{}),
      ...(opts?.file?{file:opts.file}:{})
    });
  }

  function toggleGitInspector(){
    if(activeInspector()?.kind==='git')closeInspector();
    else openGitInspector();
  }

  function openFilePreview(path:string,line?:number,opts?:{workspaceOnly?:boolean}){
    const root=untracked(activeRepo);
    const trimmed=path.trim();
    if(!root || !trimmed)return;
    const validLine=typeof line==='number' && Number.isFinite(line) && line>=1?Math.trunc(line):undefined;
    filePreview.set({
      root,
      path:trimmed,
      ...(validLine!==undefined?{line:validLine}:{}),
      ...(opts?.workspaceOnly?{workspaceOnly:true}:{})
    });
  }

  function closeFilePreview(){
    if(untracked(filePreview)!==null)filePreview.set(null);
  }

  return {
    getNavigation:()=>navigation,
    bumpNavigation:()=>++navigation,
    messageSearch,
    workspacesError,
    openWorkspaces,
    closeWorkspaces,
    inspectorStack,
    activeInspector,
    previousInspector,
    inspectorAnimatedSeq,
    diffExpanded,
    diffFilePickerOpen,
    setDiffFilePickerOpen:(v:boolean)=>diffFilePickerOpen.set(v),
    setCanDock:(fn:()=>boolean)=>{canDockInspector=fn;},
    resetInspectorForRepoSwitch,
    selectRequirement,
    activateRequirement,
    openNotification,
    startNewRequirement,
    openUnloadedSidebarRepo,
    openInspector,
    closeInspector,
    openWideDiff,
    closeWideDiff,
    stepBackInspector,
    toggleTasksInspector,
    openBoardInspector,
    openCanvasInspector,
    openGitInspector,
    toggleGitInspector,
    filePreview,
    openFilePreview,
    closeFilePreview,
    mainView,
    stageCanvasId,
    canvasStageEngine:ensureStageEngine,
    isCanvasStageDismissed,
    syncStageSession,
    enterCanvasStage,
    exitCanvasStage,
    toggleCanvasStage,
    setStageCanvasId,
    syncStageCanvases,
    evaluateCanvasAutoPresent,
    evaluateCanvasBridgeMessage,
    deriveCanvasStageStatus,
    dispose
  };
}
