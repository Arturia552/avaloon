import {batch,computed,signal,type Signal} from 'nsh';
import {formatAccessError,type RequestFn} from '../../../shared/request';
import type {DeliveryError,DiffSide,RepoInspectorItem,RepoSnapshot} from '../repoTypes';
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
  getConnectionGen:()=>number;
  isStaleMobileDisconnect:(gen:number,error:unknown,message:string)=>boolean;
  canInspectTasks:()=>boolean;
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

export function createNavigationController(deps:NavigationDeps){
  const {
    request,mobile,isRemotePeer,isClosed,repos,expandedRepos,activeRepo,snapshots,
    requirement,workspacesRepo,setStatus,deliveryError,disconnected,networkOffline,
    getConnectionGen,isStaleMobileDisconnect,canInspectTasks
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

  function resetInspectorForRepoSwitch(){
    diffExpanded.set(false);
    diffFilePickerOpen.set(false);
    inspectorStack.set([]);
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
    if(!canInspectTasks() && item.kind!=='source' && !(item.kind==='canvas' && !!requirement()))return;
    batch(()=>{
      diffFilePickerOpen.set(false);
      inspectorAnimatedSeq.update(n=>n+1);
      inspectorStack.update(stack=>{
        if(options?.push && stack.length){
          const top=stack.at(-1)!;
          if(top.kind===item.kind && top.task===item.task && top.file===item.file && top.line===item.line && (top.side??'new')===(item.side??'new') && top.postId===item.postId && top.canvasId===item.canvasId)return stack;
          return [...stack,item];
        }
        if(options?.replace && stack.length){
          return [...stack.slice(0,-1),item];
        }
        return [item];
      });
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

  function closeNonSourceInspector(){
    const current=activeInspector();
    if(current && current.kind!=='source' && !(current.kind==='canvas' && !!requirement()))closeInspector();
  }

  function openWideDiff(file?:string,task?:string,location?:{line?:number;side?:DiffSide}){
    if(!canInspectTasks())return;
    diffExpanded.set(true);
    openInspector({
      kind:'diff',
      file,
      task,
      ...(location?.line!==undefined?{line:location.line}:{}),
      ...(location?.side!==undefined?{side:location.side}:{})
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
    if(!canInspectTasks())return;
    if(activeInspector())closeInspector();
    else openInspector({kind:'tasks'});
  }

  function openBoardInspector(postId?:number){
    if(!canInspectTasks())return;
    openInspector(postId!==undefined?{kind:'board',postId}:{kind:'board'});
  }

  function openCanvasInspector(canvasId?:string){
    if(!requirement())return;
    openInspector(canvasId?{kind:'canvas',canvasId}:{kind:'canvas'});
  }

  function toggleSourceInspector(file?:string){
    if(file){
      openInspector({kind:'source',file});
      return;
    }
    if(activeInspector()?.kind==='source')closeInspector();
    else openInspector({kind:'source'});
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
    openInspector,
    closeInspector,
    closeNonSourceInspector,
    openWideDiff,
    closeWideDiff,
    stepBackInspector,
    toggleTasksInspector,
    openBoardInspector,
    openCanvasInspector,
    toggleSourceInspector
  };
}
