import {batch,effect,signal,Storage,untracked,type Signal} from 'nsh';
import {
  getNativeFederationSnapshotStore,
  type NativeFederationSnapshotStore
} from '../../../shared/nativeEngines';
import {errorCode,formatAccessError,type RequestFn} from '../../../shared/request';
import {
  applyIngestedSnapshotDelta,applyRepoSnapshotResponse,boardPostCursor,messageCursor,
  recordBoardPostCursor,recordMessageCursor
} from '../repoSnapshot';
import type {
  DeliveryError,FederationBindings,RepoMessage,RepoSnapshot,
  RepoSnapshotResponse,Requirement,StoreConfirmFn
} from '../repoTypes';

export const optimisticConflictPattern=/会话状态已由其他设备更新|角色配置已由其他设备更新|会话版本已更新|expectedRev|乐观锁/i;

const lightweightSnapshots=new WeakSet<RepoSnapshot>();

function markLightweightSnapshot(snap:RepoSnapshot|null):RepoSnapshot|null{
  if(snap)lightweightSnapshots.add(snap);
  return snap;
}

export function isLightweightSnapshot(snap:RepoSnapshot|undefined):boolean{
  return !!snap && lightweightSnapshots.has(snap);
}

const disconnectErrorCodes=new Set(['ERR_SESSION_CLOSED','ERR_OFFLINE_UNCACHED']);
const disconnectErrorPattern=/连接已断开|连接已切换|离线只读|网络已断开|连接已结束|未缓存，联网后可查看/;
export function isDisconnectErrorMessage(message:string):boolean{
  return disconnectErrorPattern.test(message);
}
/** Checks structured `error.code` first, falling back to legacy disconnect message matching. */
export function isDisconnectError(error:unknown,message?:string):boolean{
  const code=errorCode(error);
  if(code)return disconnectErrorCodes.has(code);
  return isDisconnectErrorMessage(message??formatAccessError(error));
}

export type WorkItem={action:string;root:string;id:string;task?:string};
export const sameWork=(a:WorkItem,b:WorkItem)=>a.action===b.action && a.root===b.root && a.id===b.id && a.task===b.task;

const pushRefreshDelayMs=60;

function awaitingTaskDelivery(m:RepoMessage){
  if(m.correction)return !m.correction.result;
  return !!m.targetTaskId && m.deliveryStatus!=='agentReceived';
}

export type RepoFederationBindings=FederationBindings & {
  snapshotStore?:NativeFederationSnapshotStore;
  onSnapshotChange?:()=>void;
  isStoreDisposed?:()=>boolean;
};

export type SnapshotCursor={
  sinceSeq?:number;
  afterTimeline?:number;
  afterBoardPost?:number;
  afterMessage?:number;
  messageUpdates?:boolean;
  stateHash?:string;
  compact:boolean;
  includeTimeline:boolean;
};

export type SnapshotSyncDeps={
  request:RequestFn;
  storage:Pick<typeof Storage,'getItem'|'setItem'|'removeItem'>;
  mobile:boolean;
  isRemotePeer:boolean;
  machineId:string;
  initialFederation?:RepoFederationBindings;
  isClosed:()=>boolean;
  onActivate?:()=>void;
  confirm?:StoreConfirmFn;
  repos:Signal<string[]>;
  expandedRepos:Signal<Record<string,boolean>>;
  activeRepo:Signal<string>;
  snapshots:Signal<Record<string,RepoSnapshot>>;
  requirement:Signal<string>;
  workspacesRepo:Signal<string>;
  setStatus:(v:string)=>void;
  setDisconnectStatus:(v:string)=>void;
  deliveryError:Signal<DeliveryError|null>;
  disconnected:Signal<boolean>;
  networkOffline:()=>boolean;
  projectsReady:Signal<boolean>;
  readOnly:()=>boolean;
  getConnectionGen:()=>number;
  isStaleMobileDisconnect:(gen:number,error:unknown,message:string)=>boolean;
  clearConnectionStatus:()=>void;
  acceptedStops:Set<string>;
  answeredQuestions:Signal<Record<string,string>>;
  runAction:(item:WorkItem,fn:()=>Promise<void>,onError?:(message:string)=>void)=>Promise<boolean>;
  pruneCandidateUiStates:(removedRequirementIds:Iterable<string>)=>void;
  resetInspectorForRepoSwitch:()=>void;
  getNavigation:()=>number;
  bumpNavigation:()=>number;
  bumpNewRequirementSeq:()=>void;
  restoredDrafts:Promise<void>;
  pruneDrafts:(roots:string[])=>void;
  clearScopedMessagePreviews:()=>void;
  evictScopedMessagePreviewsForRequirements:(root:string,removedReqIds:readonly string[])=>void;
  evictScopedMessagePreviewsForRoots:(removedRoots:readonly string[])=>void;
  updateMessagePreviewPaths:(root:string,previous?:RepoMessage[],messages?:RepoMessage[])=>void;
  pruneMessagePreviews:()=>void;
};

export function createSnapshotSyncController(deps:SnapshotSyncDeps){
  const {
    request,storage,mobile,isRemotePeer,machineId,isClosed,repos,expandedRepos,activeRepo,
    snapshots,requirement,workspacesRepo,setStatus,setDisconnectStatus,deliveryError,disconnected,
    networkOffline,projectsReady,readOnly,getConnectionGen,isStaleMobileDisconnect,
    clearConnectionStatus,acceptedStops,answeredQuestions,runAction
  }=deps;

  let federation:RepoFederationBindings|undefined=deps.initialFederation;
  let ownedSnapshotStore:NativeFederationSnapshotStore|null=null;
  let boundSnapshotStore:NativeFederationSnapshotStore|undefined=deps.initialFederation?.snapshotStore;
  const fullProjectedRoots=new Set<string>();

  function isSnapshotStoreUsable():boolean{
    return !isClosed() && !(federation?.isStoreDisposed?.()??false);
  }
  function currentSnapshotStore():NativeFederationSnapshotStore{
    if(boundSnapshotStore)return boundSnapshotStore;
    if(!ownedSnapshotStore){
      const Ctor=getNativeFederationSnapshotStore();
      if(!Ctor)throw new Error('FederationSnapshotStore 原生模块未注册');
      ownedSnapshotStore=new Ctor();
    }
    return ownedSnapshotStore;
  }
  function needsFullProjection(root:string):boolean{
    if(mobile)return true;
    if(!untracked(()=>federation?.isActiveMachine?.()??true))return false;
    return root===untracked(activeRepo) || root===untracked(workspacesRepo);
  }
  function applyStopFlags(snap:RepoSnapshot){
    for(const r of snap.requirements){
      if(r.candidateRun && acceptedStops.has(r.candidateRun))r.stopping=true;
    }
  }
  function bindFederation(next:RepoFederationBindings|undefined){
    const prevShared=boundSnapshotStore;
    const nextShared=next?.snapshotStore;
    let migrated=false;
    if(nextShared && nextShared!==prevShared){
      const source=ownedSnapshotStore??prevShared;
      if(source && isSnapshotStoreUsable() && !(next?.isStoreDisposed?.()??false)){
        for(const root of untracked(repos)){
          const full=source.snapshot(machineId,root);
          if(full && nextShared.ingestResponse(machineId,root,full).kind==='updated'){
            migrated=true;
          }
        }
      }
      if(ownedSnapshotStore){
        ownedSnapshotStore.dispose();
        ownedSnapshotStore=null;
      }
      boundSnapshotStore=nextShared;
    }
    federation=next;
    if(migrated && next?.onSnapshotChange){
      const onSnapshotChange=next.onSnapshotChange;
      queueMicrotask(()=>{
        if(!isClosed() && federation===next && isSnapshotStoreUsable()){
          onSnapshotChange();
        }
      });
    }
  }

  // Add repository dialog state
  const addRepoOpen=signal(false);
  const addRepoPath=signal('');
  const addRepoError=signal('');
  const adding=signal<'pick'|'open'|null>(null);
  const addRepoLoading=()=>!!adding();

  const refreshing=new Map<string,Promise<void>>();
  const inFlightWrites=new Map<string,number>();
  const skippedInFlightPush=new Set<string>();
  const suppressNextPush=new Map<string,{seq:number;at:number}>();
  const pushTimers=new Map<string,ReturnType<typeof setTimeout>>();

  function clearPushTimer(topic:string):boolean{
    const timer=pushTimers.get(topic);
    if(timer===undefined)return false;
    clearTimeout(timer);
    pushTimers.delete(topic);
    return true;
  }
  function schedulePushRefresh(topic:string){
    if(isClosed() || !repos().includes(topic) || pushTimers.has(topic))return;
    const timer=setTimeout(()=>{
      if(pushTimers.get(topic)!==timer)return;
      pushTimers.delete(topic);
      if(isClosed())return;
      if((inFlightWrites.get(topic)??0)>0){
        skippedInFlightPush.add(topic);
        return;
      }
      void refresh(topic);
    },pushRefreshDelayMs);
    pushTimers.set(topic,timer);
  }

  function snapshotCursor(snap:RepoSnapshot|undefined,root?:string):SnapshotCursor{
    const targetRoot=root || snap?.project?.root || '';
    if(targetRoot && isSnapshotStoreUsable()){
      const cur=currentSnapshotStore().cursor(machineId,targetRoot);
      if(cur){
        return {
          sinceSeq:cur.seq,
          afterTimeline:cur.afterTimeline,
          afterBoardPost:cur.afterBoardPost,
          ...(cur.afterMessage!==null && cur.afterMessage!==undefined?{afterMessage:cur.afterMessage}:{}),
          ...(!mobile?{messageUpdates:true}:{}),
          ...(cur.stateHash?{stateHash:cur.stateHash}:{}),
          compact:mobile,
          includeTimeline:false
        };
      }
    }
    if(!snap)return {compact:mobile,includeTimeline:false};
    const afterTimeline=snap.timeline.reduce((max,item)=>item.id>max?item.id:max,0);
    const afterMessage=messageCursor(snap.messages);
    const afterBoardPost=boardPostCursor(snap.boardPosts);
    return {
      sinceSeq:snap.seq,
      afterTimeline,
      afterBoardPost,
      ...(afterMessage!==null?{afterMessage}:{}),
      ...(!mobile?{messageUpdates:true}:{}),
      ...(snap.stateHash?{stateHash:snap.stateHash}:{}),
      compact:mobile,
      includeTimeline:false
    };
  }

  function ingestRepoSnapshot(
    root:string,
    response:RepoSnapshotResponse,
    base?:RepoSnapshot,
    forceFull=false
  ):RepoSnapshot|undefined{
    if(!isSnapshotStoreUsable())return undefined;
    const store=currentSnapshotStore();
    const prev=snapshots()[root]??base;
    const prevFull=fullProjectedRoots.has(root);
    const projectFull=forceFull || needsFullProjection(root);
    if(typeof response.seq==='number' && (prev?.seq??-1)>response.seq){
      if(!projectFull || prevFull)return prev;
      const full=store.snapshot(machineId,root) as RepoSnapshot|null;
      if(!full)return prev;
      const cur=store.cursor(machineId,root);
      recordMessageCursor(full.messages,cur?.afterMessage??null);
      if(full.boardPosts)recordBoardPostCursor(full.boardPosts,cur?.afterBoardPost??0);
      fullProjectedRoots.add(root);
      return full;
    }
    const ingest=store.ingestResponse(machineId,root,response);
    if(ingest.kind==='updated'){
      federation?.onSnapshotChange?.();
    }
    if(ingest.kind==='ignored')return undefined;
    if(!projectFull){
      if(ingest.kind==='unchanged' && prev)return prev;
      const light=markLightweightSnapshot(store.lightweightSnapshot(machineId,root) as RepoSnapshot|null);
      fullProjectedRoots.delete(root);
      return light??undefined;
    }
    const next=applyIngestedSnapshotDelta(
      prev,
      prevFull,
      response,
      ingest,
      ()=>store.snapshot(machineId,root) as RepoSnapshot|null
    );
    if(next)fullProjectedRoots.add(root);
    return next;
  }

  let saving=Promise.resolve();

  async function requestCoordinatorSnapshot<R extends RepoSnapshotResponse>(
    root:string,
    body:object,
    base?:RepoSnapshot,
    route='/coordinator'
  ):Promise<{response:R;snapshot:RepoSnapshot}>{
    const beforeSeq=snapshots()[root]?.seq??-1;
    inFlightWrites.set(root,(inFlightWrites.get(root)??0)+1);
    skippedInFlightPush.delete(root);
    const hadPendingPush=clearPushTimer(root);
    let ok=false;
    try{
      const response=await request<R>(route,body);
      const merged=ingestRepoSnapshot(root,response,snapshots()[root]??base,true);
      if(!merged)throw new Error('仓库状态不完整，请刷新重试');
      ok=true;
      const missedPush=skippedInFlightPush.delete(root);
      if(merged.messages.some(awaitingTaskDelivery)){
        suppressNextPush.delete(root);
        if(missedPush)void refresh(root);
      }else if(!missedPush && merged.seq>=beforeSeq){
        suppressNextPush.set(root,{seq:merged.seq,at:Date.now()});
      }
      return {response,snapshot:merged};
    }finally{
      const remaining=(inFlightWrites.get(root)??1)-1;
      if(remaining<=0)inFlightWrites.delete(root);else inFlightWrites.set(root,remaining);
      if(!ok && (skippedInFlightPush.delete(root) || hadPendingPush))void refresh(root);
    }
  }

  let savedLastRepo:string|null|undefined;
  const pickPrimaryRepo=(list:string[],last:string|null)=>last && list.includes(last)?last:list[0];

  async function persistLastRepo(current:string){
    savedLastRepo=current||null;
    saving=saving.then(async()=>{
      if(current)await storage.setItem('lastRepository',current);
      else await storage.removeItem('lastRepository');
    }).catch(()=>{});
    await saving;
  }

  const repoErrors=signal<Record<string,string>>({});
  function clearRepoError(root:string){
    const current=untracked(repoErrors);
    if(!(root in current))return;
    const next={...current};
    delete next[root];
    repoErrors.set(next);
  }
  function setRepoError(root:string,message:string){
    if(!root || !message)return;
    const current=untracked(repoErrors);
    if(current[root]===message)return;
    repoErrors.set({...current,[root]:message});
  }

  function storeSnapshot(root:string,next:RepoSnapshot,syncNative=false){
    if(isClosed() || ((mobile || isRemotePeer) && !repos().includes(root)))return;
    const prev=snapshots()[root];
    if(prev===next)return;
    if((prev?.seq??-1)>next.seq)return;
    if(syncNative && fullProjectedRoots.has(root) && isSnapshotStoreUsable()){
      if(currentSnapshotStore().ingestResponse(machineId,root,next).kind==='updated'){
        federation?.onSnapshotChange?.();
      }
    }
    applyStopFlags(next);
    let remainingAnswers:Record<string,string>|undefined;
    let removedReqIds:string[]|undefined;
    if(prev && prev.requirements!==next.requirements && prev.requirements.length){
      const nextById=new Map<string,Requirement>();
      const nextCandidateRuns=acceptedStops.size>0?new Set<string>():undefined;
      for(const row of next.requirements){
        nextById.set(row.id,row);
        if(nextCandidateRuns && row.candidateRun)nextCandidateRuns.add(row.candidateRun);
      }
      for(const r of prev.requirements){
        if(r.candidateRun && nextCandidateRuns && !nextCandidateRuns.has(r.candidateRun))acceptedStops.delete(r.candidateRun);
        const nextRow=nextById.get(r.id);
        if(!nextRow){
          removedReqIds??=[];
          removedReqIds.push(r.id);
        }
        if(!r.question)continue;
        const key=JSON.stringify([root,r.id]);
        if(answeredQuestions()[key] && !nextRow?.question){
          remainingAnswers??={...answeredQuestions()};
          delete remainingAnswers[key];
        }
      }
    }
    batch(()=>{
      snapshots.set({...snapshots(),[root]:next});
      clearRepoError(root);
      if(remainingAnswers)answeredQuestions.set(remainingAnswers);
      if(removedReqIds){
        deps.pruneCandidateUiStates(removedReqIds);
        deps.evictScopedMessagePreviewsForRequirements(root,removedReqIds);
      }
      if(mobile && prev?.messages!==next.messages)deps.updateMessagePreviewPaths(root,prev?.messages,next.messages);
    });
  }

  function patchStoredSnapshot(root:string,patch:(snap:RepoSnapshot)=>RepoSnapshot){
    if(isClosed() || ((mobile || isRemotePeer) && !repos().includes(root)))return;
    const cur=snapshots()[root];
    if(!cur)return;
    if(fullProjectedRoots.has(root)){
      storeSnapshot(root,patch(cur),true);
      return;
    }
    if(isSnapshotStoreUsable()){
      const store=currentSnapshotStore();
      const full=store.snapshot(machineId,root) as RepoSnapshot|null;
      if(full && full.seq>=cur.seq){
        const patchedFull=patch(full);
        if(store.ingestResponse(machineId,root,patchedFull).kind==='updated'){
          federation?.onSnapshotChange?.();
        }
        const light=markLightweightSnapshot(store.lightweightSnapshot(machineId,root) as RepoSnapshot|null);
        if(light){
          storeSnapshot(root,light);
        }else{
          const patched=patch(cur);
          if(isLightweightSnapshot(cur))lightweightSnapshots.add(patched);
          storeSnapshot(root,patched);
        }
        return;
      }
    }
    const patched=patch(cur);
    if(isLightweightSnapshot(cur))lightweightSnapshots.add(patched);
    storeSnapshot(root,patched);
  }

  const repoReads=new Map<string,{gen:number;read:Promise<RepoSnapshot>}>();
  let mobileSynced=new Set<string>();
  const loadingRoots=signal<string[]>([]);
  function loadRepoMeta(dir:string,listedOnly=true){
    if(!listedOnly)return readRepoMeta(dir,false);
    const pending=repoReads.get(dir);
    if(pending && (!mobile || pending.gen===getConnectionGen()))return pending.read;
    const gen=getConnectionGen();
    const read:Promise<RepoSnapshot>=readRepoMeta(dir,true).then(
      value=>{
        if(repoReads.get(dir)?.read===read){
          repoReads.delete(dir);
          loadingRoots.set([...repoReads.keys()]);
        }
        return value;
      },
      e=>{
        if(repoReads.get(dir)?.read===read){
          repoReads.delete(dir);
          batch(()=>{
            if(!isClosed()){
              const message=formatAccessError(e);
              const skipRemoteDisconnect=(mobile || isRemotePeer) && (networkOffline() || isDisconnectError(e,message));
              if(!isStaleMobileDisconnect(gen,e,message) && !skipRemoteDisconnect && (repos().includes(dir) || dir===activeRepo())){
                setRepoError(dir,message);
              }
            }
            loadingRoots.set([...repoReads.keys()]);
          });
        }
        throw e;
      }
    );
    repoReads.set(dir,{gen,read});
    batch(()=>{
      clearRepoError(dir);
      loadingRoots.set([...repoReads.keys()]);
    });
    return read;
  }
  async function readRepoMeta(dir:string,listedOnly:boolean){
    const gen=getConnectionGen();
    const synced=mobile && !networkOffline()?mobileSynced:null;
    const prev=snapshots()[dir];
    const response=await request<RepoSnapshotResponse>('/open',{path:dir,listedOnly,...snapshotCursor(prev,dir)});
    const responseRoot=!('unchanged' in response && response.unchanged)
      ? (response as Partial<RepoSnapshot>).project?.root
      : undefined;
    const targetRoot=responseRoot || prev?.project?.root || dir;
    if(isClosed() || (listedOnly && !repos().includes(targetRoot))){
      const fallback=applyRepoSnapshotResponse(snapshots()[dir]??prev,response);
      if(!fallback)throw new Error('仓库状态不完整，请刷新重试');
      return fallback;
    }
    const existingTarget=snapshots()[targetRoot];
    if(mobile && gen!==getConnectionGen() && existingTarget)return existingTarget;
    const next=ingestRepoSnapshot(targetRoot,response,existingTarget??prev,!listedOnly);
    if(!next)throw new Error('仓库状态不完整，请刷新重试');
    const root=next.project.root;
    if(isClosed() || (listedOnly && !repos().includes(root)))return next;
    if(mobile && gen!==getConnectionGen() && snapshots()[root])return snapshots()[root];
    synced?.add(root);
    batch(()=>{
      storeSnapshot(root,next);
      if(!networkOffline())clearConnectionStatus();
    });
    return snapshots()[root]??next;
  }

  function refreshWorkspace(){
    const root=activeRepo();
    return runAction({action:'refresh-workspace',root,id:requirement()},async()=>{
      await loadRepoMeta(root);
    });
  }

  async function openRepo(dir:string){
    const trimmed=dir.trim();
    if(!trimmed)throw new Error('请输入仓库绝对路径');
    await restoreRepos;
    const visit=deps.bumpNavigation();
    const next=await loadRepoMeta(trimmed,false);
    if(isClosed() || deps.getNavigation()!==visit)return;
    const root=next.project.root;
    const list=await request<string[]>('/projects',{});
    if(isClosed() || deps.getNavigation()!==visit || !list.includes(root))return;
    const targetReq=next.requirements.at(-1)?.id || '';
    batch(()=>{
      repos.set(list);
      expandedRepos.set({...expandedRepos(),[root]:true});
      activeRepo.set(root);
      requirement.set(targetReq);
      deps.clearScopedMessagePreviews();
      if(!targetReq)deps.bumpNewRequirementSeq();
      deps.resetInspectorForRepoSwitch();
      setStatus('');
      deliveryError.set(null);
      addRepoOpen.set(false);
      addRepoError.set('');
      deps.onActivate?.();
    });
    await persistLastRepo(root);
  }

  async function submitAddRepo(){
    if(adding())return false;
    const pathValue=addRepoPath().trim();
    if(!pathValue){addRepoError.set('请输入仓库绝对路径或选择目录');return false;}
    adding.set('open');
    addRepoError.set('');
    try{
      await openRepo(pathValue);
      addRepoPath.set('');
      return true;
    }catch(e){
      addRepoError.set(formatAccessError(e));
      return false;
    }finally{
      adding.set(null);
    }
  }

  async function pickAndOpenRepo(){
    if(mobile || isRemotePeer || adding())return;
    adding.set('pick');
    addRepoError.set('');
    try{
      const result=await request<{path:string}>('/pick',{});
      if(result.path){
        adding.set('open');
        addRepoPath.set(result.path);
        await openRepo(result.path);
        addRepoPath.set('');
      }
    }catch(e){
      addRepoError.set(formatAccessError(e));
    }finally{
      adding.set(null);
    }
  }

  function openAddRepoDialog(){
    batch(()=>{
      addRepoError.set('');
      addRepoOpen.set(true);
    });
  }

  const dirty=new Set<string>();
  const yieldTimers=new Set<ReturnType<typeof setTimeout>>();

  function updateRepoList(nextList:string[],initializePrimary=false){
    const prevRepos=repos();
    const prevSnapshots=snapshots();
    const prevExpanded=expandedRepos();
    const prevErrors=untracked(repoErrors);
    const reposChanged=prevRepos.length!==nextList.length || prevRepos.some((root,i)=>root!==nextList[i]);
    if(mobile && reposChanged)deps.pruneDrafts(nextList);
    let nextSnapshots:Record<string,RepoSnapshot>|undefined;
    let nextExpanded:Record<string,boolean>|undefined;
    let nextErrors:Record<string,string>|undefined;
    let removedReqIds:string[]|undefined;
    const removedRoots=reposChanged?prevRepos.filter(root=>!nextList.includes(root)):[];
    for(const root of removedRoots){
      for(const req of prevSnapshots[root]?.requirements??[]){
        removedReqIds??=[];
        removedReqIds.push(req.id);
      }
      if(root in prevSnapshots){
        nextSnapshots??={...prevSnapshots};
        delete nextSnapshots[root];
      }
      if(root in prevExpanded){
        nextExpanded??={...prevExpanded};
        delete nextExpanded[root];
      }
      if(root in prevErrors){
        nextErrors??={...prevErrors};
        delete nextErrors[root];
      }
      fullProjectedRoots.delete(root);
      if(isSnapshotStoreUsable())currentSnapshotStore().removeRepo(machineId,root);
      clearPushTimer(root);
      dirty.delete(root);
      suppressNextPush.delete(root);
      skippedInFlightPush.delete(root);
    }
    if(removedRoots.length && isSnapshotStoreUsable()){
      federation?.onSnapshotChange?.();
    }
    const currentSnapshots=nextSnapshots??prevSnapshots;
    const currentExpanded=nextExpanded??prevExpanded;
    const wasActive=!!activeRepo() && !nextList.includes(activeRepo());
    if(wasActive)deps.bumpNavigation();
    const hasExpanded=Object.entries(currentExpanded).some(([root,open])=>open && nextList.includes(root));
    const initPrimary=initializePrimary && !wasActive && !activeRepo() && !hasExpanded && nextList.length>0
      ? pickPrimaryRepo(nextList,savedLastRepo??null)
      : '';
    if(initPrimary && !currentExpanded[initPrimary]){
      nextExpanded??={...prevExpanded};
      nextExpanded[initPrimary]=true;
    }
    const fallback=wasActive?(nextList[0]||''):activeRepo();
    if(wasActive && fallback && !currentExpanded[fallback]){
      nextExpanded??={...prevExpanded};
      nextExpanded[fallback]=true;
    }
    const clearWorkspaces=!!workspacesRepo() && !nextList.includes(workspacesRepo());
    if(reposChanged || nextSnapshots || nextExpanded || nextErrors || clearWorkspaces || wasActive || initPrimary){
      batch(()=>{
        if(reposChanged)repos.set(nextList);
        if(nextSnapshots)snapshots.set(nextSnapshots);
        if(nextExpanded)expandedRepos.set(nextExpanded);
        if(nextErrors)repoErrors.set(nextErrors);
        if(removedRoots.length){
          if(removedReqIds)deps.pruneCandidateUiStates(removedReqIds);
          if(mobile){
            for(const root of removedRoots)deps.updateMessagePreviewPaths(root);
            deps.evictScopedMessagePreviewsForRoots(removedRoots);
          }else deps.pruneMessagePreviews();
        }
        if(clearWorkspaces)workspacesRepo.set('');
        if(wasActive){
          activeRepo.set(fallback);
          const fallbackSnap=fallback?currentSnapshots[fallback]:undefined;
          requirement.set(fallbackSnap?.requirements.at(-1)?.id || '');
          deps.clearScopedMessagePreviews();
          deps.resetInspectorForRepoSwitch();
        }else if(initPrimary){
          activeRepo.set(initPrimary);
        }
      });
    }
    if(wasActive){
      if(fallback && !currentSnapshots[fallback])void loadRepoMeta(fallback).catch(()=>{});
      void persistLastRepo(fallback);
    }
  }

  async function removeRepo(root:string){
    await runAction({action:'remove-repo',root,id:''},async()=>{
      if(deps.confirm){
        const answer=await deps.confirm({
          title:'从列表移除仓库？',
          description:root+'\n保留文件和会话。将关闭该仓库的终端，并停止对该仓库的远程访问。',
          actions:[{id:'cancel',label:'取消',role:'cancel'},{id:'ok',label:'移除',role:'destructive'}]
        });
        if(isClosed() || answer.action!=='ok' || readOnly())return;
      }
      const list=await request<string[]>('/projects/remove',{root});
      if(!isClosed())updateRepoList(list);
    });
  }

  function toggleRepoExpanded(root:string){
    const nextOpen=!expandedRepos()[root];
    expandedRepos.set({...expandedRepos(),[root]:nextOpen});
    if(nextOpen && !snapshots()[root]){
      void loadRepoMeta(root).catch(e=>setStatus(formatAccessError(e)));
    }
  }

  function yieldMacrotask():Promise<void>{
    return new Promise(resolve=>{
      const timer=setTimeout(()=>{
        yieldTimers.delete(timer);
        resolve();
      },0);
      yieldTimers.add(timer);
    });
  }
  async function refreshMobileRoot(root:string,gen:number,synced:Set<string>){
    if(synced.has(root))return;
    const pending=repoReads.get(root);
    if(pending?.gen===gen)await pending.read.catch(()=>{});
    const running=refreshing.get(root);
    if(running)await running;
    if(!isClosed() && synced===mobileSynced && gen===getConnectionGen() && !networkOffline() && !synced.has(root)){
      await refresh(root);
    }
  }
  async function refreshMobileSecondary(roots:string[],gen:number,synced:Set<string>){
    for(const root of roots){
      await yieldMacrotask();
      if(isClosed() || synced!==mobileSynced || gen!==getConnectionGen() || networkOffline())return;
      if(!repos().includes(root) || !expandedRepos()[root])continue;
      await refreshMobileRoot(root,gen,synced);
    }
  }
  let restoreSettled=false;
  let restoreProjectsGen:number|null=null;
  function refresh(topic='*'):Promise<void>{
    clearPushTimer(topic);
    if(isClosed() || (topic!=='*' && !repos().includes(topic)))return Promise.resolve();
    dirty.add(topic);
    const activeRun=refreshing.get(topic);
    if(activeRun)return activeRun;
    let settled=false;
    const run=(async()=>{
      let gen=getConnectionGen();
      try{
        while(!isClosed() && dirty.delete(topic)){
          clearPushTimer(topic);
          if(topic==='*'){
            if(mobile)mobileSynced=new Set();
            const synced=mobileSynced;
            const waitedForRestore=!restoreSettled;
            await restoreRepos;
            if(isClosed())return;
            gen=getConnectionGen();
            let list:string[];
            if(mobile && waitedForRestore && restoreProjectsGen===gen && !networkOffline()){
              restoreProjectsGen=null;
              list=repos();
            }else{
              if(mobile)dirty.delete('*');
              list=await request<string[]>('/projects',{});
              if(isClosed())return;
              if(mobile && gen!==getConnectionGen())continue;
              updateRepoList(list,true);
            }
            if(!networkOffline())clearConnectionStatus();
            if(mobile){
              const active=activeRepo();
              if(active)await refreshMobileRoot(active,gen,synced);
              if(!isClosed() && gen===getConnectionGen() && !networkOffline() && !dirty.has('*')){
                projectsReady.set(true);
                const secondary=repos().filter(root=>root!==active && expandedRepos()[root] && !synced.has(root));
                if(secondary.length)void refreshMobileSecondary(secondary,gen,synced);
              }
            }else{
              for(const root of list)void refresh(root);
            }
          }else{
            gen=getConnectionGen();
            const prev=snapshots()[topic];
            if(prev){
              const synced=mobile && !networkOffline()?mobileSynced:null;
              const response=await request<RepoSnapshotResponse>('/snapshot',{root:topic,...snapshotCursor(prev,topic)});
              if(!isClosed() && repos().includes(topic) && (!mobile || gen===getConnectionGen())){
                const next=ingestRepoSnapshot(topic,response,snapshots()[topic]??prev);
                if(next)synced?.add(topic);
                batch(()=>{
                  if(next)storeSnapshot(topic,next);
                  if(topic===activeRepo() && !networkOffline())clearConnectionStatus();
                });
              }
            }else{
              const next=await loadRepoMeta(topic);
              if(!isClosed() && repos().includes(topic) && (!mobile || gen===getConnectionGen())){
                batch(()=>{
                  storeSnapshot(topic,next);
                  if(topic===activeRepo() && !networkOffline())clearConnectionStatus();
                });
              }
            }
          }
        }
      }catch(e){
        if(!isClosed() && (topic==='*' || topic===activeRepo())){
          const message=formatAccessError(e);
          if(isStaleMobileDisconnect(gen,e,message))return;
          batch(()=>{
            disconnected.set(true);
            if(!mobile || (!networkOffline() && !isDisconnectError(e,message))){
              setDisconnectStatus(message);
            }
          });
        }
      }finally{
        settled=true;
        refreshing.delete(topic);
        if(dirty.has(topic) && !isClosed())void refresh(topic);
      }
    })();
    if(!settled)refreshing.set(topic,run);
    return run;
  }

  let restoreGen=getConnectionGen();
  const restoreRepos=Promise.all([
    mobile || isRemotePeer?null:storage.getItem('repositories'),
    storage.getItem('lastRepository').catch(()=>null).then(last=>{
      if(savedLastRepo===undefined)savedLastRepo=last;
      return last;
    })
  ]).then(async([rawList,last])=>{
    const projectsGen=getConnectionGen();
    const projectsOnline=!networkOffline();
    restoreGen=projectsGen;
    const previous:unknown=rawList?JSON.parse(rawList):[];
    if(!Array.isArray(previous))throw new Error('本地仓库列表格式有误，请重新添加仓库');
    const list=mobile || isRemotePeer
      ? await request<string[]>('/projects',{})
      : await request<string[]>('/projects/migrate',{repositories:previous.filter(x=>typeof x==='string')});
    if(rawList!=null)await storage.removeItem('repositories').catch(()=>{});
    if(isClosed() || deps.getNavigation())return;
    if(mobile){await deps.restoredDrafts;if(isClosed())return;deps.pruneDrafts(list);}
    if(mobile && projectsOnline && !networkOffline() && projectsGen===getConnectionGen()){
      restoreProjectsGen=projectsGen;
      projectsReady.set(true);
    }
    if(!list.length)return;
    const primary=pickPrimaryRepo(list,last);
    batch(()=>{
      repos.set(list);
      activeRepo.set(primary);
      expandedRepos.set({[primary]:true});
    });
    for(const dir of mobile?[primary]:list){
      void loadRepoMeta(dir).catch(()=>{});
    }
  }).catch(e=>{
    if(isClosed())return;
    const message=formatAccessError(e);
    if(isStaleMobileDisconnect(restoreGen,e,message))return;
    if((mobile || isRemotePeer) && (networkOffline() || isDisconnectError(e,message))){
      disconnected.set(true);
      return;
    }
    if(isDisconnectError(e,message)){
      batch(()=>{
        disconnected.set(true);
        setDisconnectStatus(message);
      });
      return;
    }
    setStatus(message);
  }).finally(()=>{
    restoreSettled=true;
  });

  const unsubscribe=request.subscribe?.(topic=>{
    if(topic==='*'){
      void refresh('*');
      return;
    }
    if((inFlightWrites.get(topic)??0)>0){
      skippedInFlightPush.add(topic);
      return;
    }
    const suppressed=suppressNextPush.get(topic);
    if(suppressed){
      suppressNextPush.delete(topic);
      if(snapshots()[topic]?.seq===suppressed.seq && Date.now()-suppressed.at<1000)return;
    }
    schedulePushRefresh(topic);
  });

  let projectionSeq=0;
  if(!mobile){
    effect(()=>{
      if(isClosed())return;
      void (federation?.isActiveMachine?.()??true);
      void activeRepo();
      void workspacesRepo();
      if(!isSnapshotStoreUsable())return;
      const seq=++projectionSeq;
      queueMicrotask(()=>{
        if(seq!==projectionSeq || isClosed() || !isSnapshotStoreUsable())return;
        untracked(()=>{
          const activeMachine=federation?.isActiveMachine?.()??true;
          const active=activeRepo();
          const ws=workspacesRepo();
          const currentSnaps=snapshots();
          let nextSnaps:Record<string,RepoSnapshot>|undefined;
          const wantFull=new Set<string>();
          if(activeMachine){
            if(active)wantFull.add(active);
            if(ws)wantFull.add(ws);
          }
          for(const root of wantFull){
            if(fullProjectedRoots.has(root) || !(root in currentSnaps))continue;
            const store=currentSnapshotStore();
            const full=store.snapshot(machineId,root) as RepoSnapshot|null;
            if(!full)continue;
            const cur=store.cursor(machineId,root);
            recordMessageCursor(full.messages,cur?.afterMessage??null);
            if(full.boardPosts)recordBoardPostCursor(full.boardPosts,cur?.afterBoardPost??0);
            applyStopFlags(full);
            fullProjectedRoots.add(root);
            nextSnaps??={...currentSnaps};
            nextSnaps[root]=full;
          }
          for(const root of Array.from(fullProjectedRoots)){
            if(wantFull.has(root))continue;
            fullProjectedRoots.delete(root);
            if(!(root in currentSnaps))continue;
            const light=markLightweightSnapshot(currentSnapshotStore().lightweightSnapshot(machineId,root) as RepoSnapshot|null);
            if(!light)continue;
            applyStopFlags(light);
            nextSnaps??={...currentSnaps};
            nextSnaps[root]=light;
          }
          if(nextSnaps)snapshots.set(nextSnaps);
        });
      });
      return ()=>{projectionSeq++;};
    });
  }

  function dispose(){
    projectionSeq++;
    for(const timer of pushTimers.values())clearTimeout(timer);
    pushTimers.clear();
    for(const timer of yieldTimers)clearTimeout(timer);
    yieldTimers.clear();
    unsubscribe?.();
    fullProjectedRoots.clear();
    if(ownedSnapshotStore){
      ownedSnapshotStore.dispose();
      ownedSnapshotStore=null;
    }
  }

  return {
    getFederation:()=>federation,
    bindFederation,
    snapshotStore:()=>isSnapshotStoreUsable()?currentSnapshotStore():null,
    activeSessionSlice:(root=activeRepo(),rid=requirement())=>
      isSnapshotStoreUsable() && root?currentSnapshotStore().activeSessionSlice(machineId,root,rid):null,
    repoSummary:(root=activeRepo())=>
      isSnapshotStoreUsable() && root?currentSnapshotStore().repoSummary(machineId,root):null,
    snapshotCursor,
    ingestRepoSnapshot,
    requestCoordinatorSnapshot,
    persistLastRepo,
    storeSnapshot,
    patchStoredSnapshot,
    repoReads,
    getMobileSynced:()=>mobileSynced,
    loadingRoots,
    repoLoading:(root:string)=>loadingRoots().includes(root),
    repoError:(root:string)=>root?repoErrors()[root]??'':'',
    loadRepoMeta,
    refreshWorkspace,
    addRepoOpen,
    setAddRepoOpen:(v:boolean)=>addRepoOpen.set(v),
    addRepoPath,
    setAddRepoPath:(v:string)=>addRepoPath.set(v),
    addRepoError,
    adding,
    addRepoLoading,
    openAddRepoDialog,
    submitAddRepo,
    pickAndOpenRepo,
    updateRepoList,
    removeRepo,
    toggleRepoExpanded,
    refreshing,
    refresh,
    restoreRepos,
    dispose
  };
}
