import {batch,cleanup,computed,effect,linkedSignal,resource,signal,Storage,untracked,type Signal} from 'nsh';
import {defaultAgents,normalizeAgentConfig,storedSelection,type AgentConfig,type AgentSelection,type SessionAgents} from '../../shared/agents';
import {getNativeTextEngine,type NativeFederationSnapshotStore,type NativeSnapshotSessionRepoInput} from '../../shared/nativeEngines';
import type {ChatSkill} from '../../shared/skills';
import {formatAccessError,type RequestFn} from '../../shared/request';
import {deferEffect} from '../defer';
import {createAgentOptionsCache} from './agentOptions';
import {createCanvasStore,type CanvasStore} from './canvasStore';
import {createComposerPredictConfigStore} from './composerPredictStore';
import {askSourceQuestion,type CodeReference,type SourceSelection} from './diffReference';
import {createGitStore,type GitStore} from './gitStore';
import {
  canWakeSleepingTask,getSessionBoardAttention,getTaskSpec,isControlAction,isRequirementHandedOff,isTaskAction,isTaskActive,selectBuildView,type TaskAction
} from './repoSelectors';
import {messageDelta} from './repoSnapshot';
import type {
  BoardPost,DeliveryError,PeerRole,QueuedNativeMessage,RepoMessage,RepoSnapshot,
  Requirement,SessionSearchHit,SessionSearchQuery,StoreConfirmFn,StoreNotifyFn,TaskRow
} from './repoTypes';
import {
  createAttachmentsController,messagePreviewCacheKey,resolveMessagePreviewScope,
  type MediaPlaybackOptions,type MediaPlaybackResult,type MessagePreviewScope
} from './repo/attachments';
import {createCoordinatorActionsController} from './repo/coordinatorActions';
import {createDirectOpsController} from './repo/directOps';
import {
  createDraftsController,MAX_CODE_REFS,
  type AddCodeRefResult,type CoordinatorRetry,type DraftTask,type SentDraft
} from './repo/drafts';
import {createNavigationController} from './repo/navigation';
import {
  createSnapshotSyncController,isDisconnectError,isDisconnectErrorMessage,isLightweightSnapshot,
  optimisticConflictPattern,sameWork,
  type RepoFederationBindings,type WorkItem
} from './repo/snapshotSync';
import {createStreamController,type LiveStreamEntry,type StreamController} from './repo/stream';

export * from './repoTypes';
export * from './repoSelectors';
export * from './boardAttachments';
export type {CanvasSaveInput,CanvasStore,CanvasUiStateSetOptions} from './canvasStore';
export type {GitStore} from './gitStore';
export {applyRepoSnapshotResponse} from './repoSnapshot';
export {MAX_CODE_REFS,type AddCodeRefResult};
export {resolveMessagePreviewScope,messagePreviewCacheKey,type MessagePreviewScope,type MediaPlaybackOptions,type MediaPlaybackResult};
export {isDisconnectErrorMessage,isDisconnectError,type RepoFederationBindings};
export type {LiveStreamEntry};

export type CandidateCardUiState={detailsExpanded:boolean;deliveryDetailError:DeliveryError|null};
export type CandidateReviewUiState={editedFindings:string[];lastSubmittedCount:number};

const EMPTY_TASKS:TaskRow[]=[];
const EMPTY_QUEUED_MESSAGES:QueuedNativeMessage[]=[];
const EMPTY_TASK_MAP:ReadonlyMap<string,TaskRow>=new Map();
const EMPTY_CANDIDATE_CARD_UI:CandidateCardUiState={detailsExpanded:false,deliveryDetailError:null};
const EMPTY_CANDIDATE_REVIEW_UI:CandidateReviewUiState={editedFindings:[],lastSubmittedCount:0};
const MAX_CANDIDATE_UI_ENTRIES=64;

function sameTaskArray(a:readonly TaskRow[]|undefined,b:readonly TaskRow[]):boolean{
  if(a===b)return true;
  if(!a || a.length!==b.length)return false;
  for(let i=0;i<a.length;i++){
    if(a[i]!==b[i])return false;
  }
  return true;
}

export function createRepoStore(options:{
  request:RequestFn;
  onActivate?:()=>void;
  readOnly?:()=>boolean;
  offline?:()=>boolean;
  mobile?:boolean;
  peerId?:string;
  peerRole?:()=>PeerRole;
  federation?:RepoFederationBindings;
  storage?:Pick<typeof Storage,'getItem'|'setItem'|'removeItem'>;
  notify?:StoreNotifyFn;
  confirm?:StoreConfirmFn;
}){
  const request=options.request;
  const notify:StoreNotifyFn=(message,tone,timeout)=>options.notify?.(message,tone,timeout);
  async function searchSessions(query:SessionSearchQuery,abort:AbortSignal){
    const hits=await request<SessionSearchHit[]>('/sessions/search',query,{signal:abort});
    if(!Array.isArray(hits))throw new Error('会话搜索响应无效');
    return hits;
  }
  const storage=options.storage??Storage;
  const peerId=options.peerId??'';
  const machineId=peerId || 'local';
  const isRemotePeer=!!peerId;
  const peerRole=():PeerRole=>'owner';
  const mobile=options.mobile??(!isRemotePeer && !!options.readOnly);
  const optionsLifetime=new AbortController();
  const agentCatalog=createAgentOptionsCache(request,mobile?undefined:storage,optionsLifetime.signal);
  let closed=false;
  const isClosed=()=>closed;

  const repos=signal<string[]>([]);
  const expandedRepos=signal<Record<string,boolean>>({});
  const activeRepo=signal('');
  const rawSnapshots=signal<Record<string,RepoSnapshot>>({});
  let streamController:StreamController|undefined;
  const snapshots:Signal<Record<string,RepoSnapshot>>=Object.assign(
    ()=>rawSnapshots(),
    {
      set(next:Record<string,RepoSnapshot>){
        const prev=untracked(rawSnapshots);
        if(prev===next)return;
        batch(()=>{
          rawSnapshots.set(next);
          streamController?.reconcileSnapshots(prev,next);
        });
      },
      update(fn:(prev:Record<string,RepoSnapshot>)=>Record<string,RepoSnapshot>){
        snapshots.set(fn(untracked(rawSnapshots)));
      }
    }
  );
  const requirement=signal('');
  const workspacesRepo=signal('');

  const status=signal('');
  let statusFromDisconnect=false;
  const setStatus=(v:string)=>{
    statusFromDisconnect=false;
    status.set(v);
  };
  const setDisconnectStatus=(v:string)=>{
    statusFromDisconnect=true;
    status.set(v);
  };
  const deliveryError=signal<DeliveryError|null>(null);
  const disconnected=signal(false);
  const networkOffline=computed(()=>options.offline?!!options.offline():(mobile && !!options.readOnly?.()));
  const projectsReady=linkedSignal<boolean>(()=>{
    if(!mobile)return true;
    void networkOffline();
    return false;
  });
  let connectionGen=0;
  function clearConnectionStatus(){
    batch(()=>{
      disconnected.set(false);
      if(statusFromDisconnect || isDisconnectErrorMessage(status())){
        statusFromDisconnect=false;
        status.set('');
      }
      attachments.clearMessagePreviewErrors();
    });
  }
  const sessionHandedOff=computed(()=>{
    const root=activeRepo(),rid=requirement();
    if(!root || !rid)return false;
    const req=snapshots()[root]?.requirements.find(r=>r.id===rid);
    return isRequirementHandedOff(req);
  });
  const readOnly=computed(()=>!!options.readOnly?.() || networkOffline() || sessionHandedOff());
  const repoReadOnly=(root=activeRepo())=>
    !!options.readOnly?.() || networkOffline() || (!!root && root===activeRepo() && sessionHandedOff());
  const isDisconnected=computed(()=>networkOffline() || disconnected());
  const predictConfig=createComposerPredictConfigStore({
    request,
    offline:isDisconnected,
    signal:optionsLifetime.signal
  });
  const isStaleMobileDisconnect=(gen:number,error:unknown,message:string)=>
    mobile && (gen!==connectionGen || (!options.readOnly?.() && isDisconnectError(error,message)));
  const currentDraftKey=computed(()=>JSON.stringify([activeRepo(),requirement()]));
  if(options.readOnly || options.offline){
    let wasOffline=false;
    effect(()=>{
      if(closed)return;
      const off=networkOffline();
      if(wasOffline && !off){
        connectionGen++;
        const gen=connectionGen;
        queueMicrotask(()=>{
          if(!closed && gen===connectionGen && !untracked(networkOffline)){
            untracked(clearConnectionStatus);
          }
        });
      }
      wasOffline=off;
    });
  }

  const working=signal<WorkItem[]>([]);
  const acceptedStops=new Set<string>();
  const actionBusy=(action:string,root=activeRepo(),id=requirement(),task?:string)=>working().some(item=>sameWork(item,{action,root,id,task}));
  const repoBusy=(root=activeRepo())=>!!root && working().some(item=>item.root===root);
  const currentBusy=computed(()=>readOnly() || working().some(item=>item.root===activeRepo() && item.id===requirement()));
  const busy=(root?:string,id?:string)=>root===undefined && id===undefined
    ? currentBusy()
    : readOnly() || working().some(item=>item.root===(root??activeRepo()) && item.id===(id??requirement()));
  const pending=signal<Record<string,RepoSnapshot['messages']>>({});
  const pendingQueued=signal<Record<string,QueuedNativeMessage[]>>({});
  const interruptingPending=signal<Record<string,number>>({});
  const answeredQuestions=signal<Record<string,string>>({});
  const discussing=computed(()=>!!pending()[currentDraftKey()]);
  function clearPending(key:string,prune=true){
    const next={...pending()};
    delete next[key];
    pending.set(next);
    if(prune)attachments.pruneDraftPreviews();
  }
  function clearPendingQueued(key:string,clientId:string,prune=true){
    const current=untracked(pendingQueued)[key];
    if(!current?.length)return;
    const rest=current.filter(item=>item.clientId!==clientId);
    const next={...untracked(pendingQueued)};
    if(rest.length)next[key]=rest;
    else delete next[key];
    pendingQueued.set(next);
    if(prune)attachments.pruneDraftPreviews();
  }
  function setInterruptingPending(key:string,delta:1|-1){
    const cur=untracked(interruptingPending);
    const nextCount=(cur[key]??0)+delta;
    const next={...cur};
    if(nextCount>0)next[key]=nextCount;
    else delete next[key];
    interruptingPending.set(next);
  }

  async function runAction(item:WorkItem,fn:()=>Promise<void>,onError=(message:string)=>setStatus(message)){
    const taskAction=isTaskAction(item.action)?item.action:null;
    if(taskAction){
      if(item.root!==activeRepo() || item.id!==requirement() || !item.task
        || !canRunTaskAction(taskAction,sessionTasksById().get(item.task)))return false;
    }else if(options.readOnly?.() || working().some(w=>sameWork(w,item)) || (!isControlAction(item.action) && busy(item.root,item.id)))return false;
    const detail=taskAction && item.task===nav.activeInspector()?.task?taskDetailKey():'';
    if(detail)taskActionError.set(null);
    working.set([...working(),item]);
    try{
      await fn();
      return true;
    }catch(e){
      const message=formatAccessError(e);
      if(!detail || !taskAction)onError(message);
      else if(!closed && detail===taskDetailKey())taskActionError.set({action:taskAction,message});
      return false;
    }finally{
      working.set(working().filter(w=>w!==item));
    }
  }
  async function runRepoAction(item:WorkItem,fn:()=>Promise<void>,onError=(message:string)=>setStatus(message)){
    if(!item.root || isDisconnected() || repoReadOnly(item.root) || repoBusy(item.root) || working().some(w=>sameWork(w,item)))return false;
    working.set([...working(),item]);
    try{
      await fn();
      return true;
    }catch(e){
      onError(formatAccessError(e));
      return false;
    }finally{
      working.set(working().filter(w=>w!==item));
    }
  }
  async function runUnrestrictedAction(item:WorkItem,fn:()=>Promise<void>,onError=(message:string)=>setStatus(message)){
    if(isDisconnected() || working().some(w=>sameWork(w,item)))return false;
    working.set([...working(),item]);
    try{
      await fn();
      return true;
    }catch(e){
      const msg=formatAccessError(e);
      if(optimisticConflictPattern.test(msg))void snapshotSync.refresh(item.root);
      onError(msg);
      return false;
    }finally{
      working.set(working().filter(w=>w!==item));
    }
  }

  // Composer drafts shared signals
  const agentDrafts=signal<Record<string,{selection:AgentSelection;expectedAgents?:SessionAgents}>>({});
  const draftReviewers=signal<Record<string,boolean>>({});
  const draftReviewerConfigs=signal<Record<string,AgentConfig|null>>({});
  const drafts=signal<Record<string,string>>({});
  const draftFiles=signal<Record<string,string[]>>({});
  const draftCodeRefs=signal<Record<string,CodeReference[]>>({});
  const draftTasks=signal<Record<string,DraftTask>>({});
  const discussionRetries=new Map<string,CoordinatorRetry>();
  const composerErrors=signal<Record<string,string>>({});
  const composerError=()=>composerErrors()[currentDraftKey()]??'';
  type FailedDraft=SentDraft & {reason:string;restored:boolean};
  const failedDrafts=signal<Record<string,FailedDraft>>({});
  const failedDraft=computed<FailedDraft|undefined>(()=>failedDrafts()[currentDraftKey()]);
  function setFailedDraft(key:string,sent?:SentDraft,restored=false){
    if(closed || (!sent && !failedDrafts()[key]))return;
    const next={...failedDrafts()};
    if(sent)next[key]={...sent,restored,reason:composerErrors()[key]??''};
    else delete next[key];
    failedDrafts.set(next);
  }
  function setComposerError(message:string,key=currentDraftKey()){
    if((composerErrors()[key]??'')===message)return;
    const next={...composerErrors()};
    if(message)next[key]=message;else delete next[key];
    composerErrors.set(next);
  }

  // Candidate UI state maps
  function createCandidateUiStateMap<T>(
    empty:T,
    merge:(prev:T,patch:Partial<T>)=>T,
    same:(a:T,b:T)=>boolean,
    isEmpty:(value:T)=>boolean
  ){
    const states=signal<Record<string,T>>({});
    return {
      get:(key:string)=>states()[key]??empty,
      set(key:string,patch:Partial<T>){
        if(!key || closed)return;
        const prevMap=untracked(states);
        const prev=prevMap[key]??empty;
        const next=merge(prev,patch);
        if(same(next,prev))return;
        const updated={...prevMap};
        const sep=key.indexOf('\0');
        if(sep>0){
          const prefix=key.slice(0,sep+1);
          for(const existing of Object.keys(updated)){
            if(existing!==key && existing.startsWith(prefix))delete updated[existing];
          }
        }
        if(isEmpty(next)){
          delete updated[key];
        }else{
          delete updated[key];
          updated[key]=next;
          const keys=Object.keys(updated);
          if(keys.length>MAX_CANDIDATE_UI_ENTRIES)delete updated[keys[0]];
        }
        states.set(updated);
      },
      hasEntries:()=>Object.keys(untracked(states)).length>0,
      prune(matches:(key:string)=>boolean){
        const cur=untracked(states);
        if(!Object.keys(cur).some(matches))return;
        const next:Record<string,T>={};
        for(const [k,v] of Object.entries(cur))if(!matches(k))next[k]=v;
        states.set(next);
      },
      clear(){
        states.set({});
      }
    };
  }
  const candidateCardUi=createCandidateUiStateMap<CandidateCardUiState>(
    EMPTY_CANDIDATE_CARD_UI,
    (prev,patch)=>({
      detailsExpanded:patch.detailsExpanded??prev.detailsExpanded,
      deliveryDetailError:patch.deliveryDetailError!==undefined?patch.deliveryDetailError:prev.deliveryDetailError
    }),
    (a,b)=>a.detailsExpanded===b.detailsExpanded && a.deliveryDetailError===b.deliveryDetailError,
    value=>!value.detailsExpanded && !value.deliveryDetailError
  );
  const candidateReviewUi=createCandidateUiStateMap<CandidateReviewUiState>(
    EMPTY_CANDIDATE_REVIEW_UI,
    (prev,patch)=>({
      editedFindings:patch.editedFindings??prev.editedFindings,
      lastSubmittedCount:patch.lastSubmittedCount??prev.lastSubmittedCount
    }),
    (a,b)=>a.editedFindings===b.editedFindings && a.lastSubmittedCount===b.lastSubmittedCount,
    value=>!value.editedFindings.length && value.lastSubmittedCount===0
  );
  const candidateCardState=candidateCardUi.get;
  const setCandidateCardState=candidateCardUi.set;
  const candidateReviewState=candidateReviewUi.get;
  const setCandidateReviewState=candidateReviewUi.set;
  function pruneCandidateUiStates(removedRequirementIds:Iterable<string>){
    if(!candidateCardUi.hasEntries() && !candidateReviewUi.hasEntries())return;
    const removed=new Set(removedRequirementIds);
    if(!removed.size)return;
    const matches=(key:string)=>{
      const sep=key.indexOf('\0');
      return sep>=0 && removed.has(key.slice(0,sep));
    };
    candidateCardUi.prune(matches);
    candidateReviewUi.prune(matches);
  }

  // Skills resource
  let skillsLoadedAt=0;
  let skillsLoadedRoot='';
  const skillsTrigger=signal<{root:string;refresh:boolean}|false>(false);
  const skillsRes=resource(
    skillsTrigger,
    async({root,refresh},{signal:abort})=>{
      const reqSignal=AbortSignal.any([abort,optionsLifetime.signal]);
      reqSignal.throwIfAborted();
      const body:{root?:string;refresh?:boolean}={};
      if(root)body.root=root;
      if(refresh)body.refresh=true;
      const list=await request<ChatSkill[]>('/skills',body,{signal:reqSignal});
      reqSignal.throwIfAborted();
      skillsLoadedAt=Date.now();
      skillsLoadedRoot=root;
      return list;
    }
  );
  function loadSkills(refresh=false){
    if(closed)return;
    const root=activeRepo();
    if(skillsRes.loading() && skillsTrigger() && (skillsTrigger() as {root:string}).root===root)return;
    skillsTrigger.set({root,refresh});
  }
  const skills=()=>skillsRes()??null;
  const skillsLoading=()=>skillsRes.loading();
  const skillsError=()=>skillsRes.error() && !skills()?formatAccessError(skillsRes.error()):'';
  const skillsStale=(ttlMs:number)=>!skills() || skillsLoadedRoot!==activeRepo() || Date.now()-skillsLoadedAt>=ttlMs;

  // Derived values for current active repo & requirement
  const snapshot=computed<RepoSnapshot|null>(()=>{
    const root=activeRepo();
    return root?snapshots()[root]??null:null;
  });
  const repoFor=(root:string)=>snapshots()[root]?.repo??null;
  const repo=computed(()=>repoFor(activeRepo()));
  const selectedRequirement=computed<Requirement|undefined>(()=>{
    const rid=requirement();
    return rid?snapshot()?.requirements.find(r=>r.id===rid):undefined;
  });
  const selectedBuild=computed(()=>selectBuildView(selectedRequirement(),snapshot()?.timeline));
  const reviewerEnabled=()=>selectedRequirement()?.reviewerEnabled??(!requirement() && !!draftReviewers()[activeRepo()]);
  const setAgents=(selection:AgentSelection)=>{
    const key=currentDraftKey(),draft=agentDrafts()[key];
    const expectedAgents=draft?draft.expectedAgents:selectedRequirement()?.agents;
    agentDrafts.set({...agentDrafts(),[key]:{selection,expectedAgents}});
  };
  const editAgentOptions=()=>!requirement() || !!selectedRequirement()?.agents;
  const agents=computed(()=>{
    const draft=agentDrafts()[currentDraftKey()];
    if(draft)return draft.selection;
    const stored=selectedRequirement()?.agents;
    return stored?storedSelection(stored):defaultAgents;
  });
  const reviewerConfig=computed<AgentConfig|null>(()=>{
    const raw=requirement()?selectedRequirement()?.reviewerConfig:draftReviewerConfigs()[activeRepo()];
    return normalizeAgentConfig(raw);
  });
  const snapshotMessages=computed(()=>snapshot()?.messages);
  type SelectedMessages={rid:string;all:RepoMessage[]|undefined;rows:RepoMessage[]};
  const selectedMessages=computed<SelectedMessages>((previous:SelectedMessages|undefined)=>{
    const all=snapshotMessages(),rid=requirement();
    const delta=all && previous && previous.rid===rid && previous.all?messageDelta(all,previous.all):undefined;
    if(all && previous && previous.all && delta){
      let rows=previous.rows;
      if(delta.updated.length){
        let byMsg:Map<RepoMessage,number>|undefined;
        for(const idx of delta.updated){
          const prevMsg=previous.all[idx];
          const nextMsg=all[idx];
          if(prevMsg.requirement!==rid && nextMsg.requirement!==rid)continue;
          if(prevMsg.requirement!==nextMsg.requirement){
            return {rid,all,rows:all.filter(m=>m.requirement===rid)};
          }
          if(rows===previous.rows)rows=previous.rows.slice();
          let rowIdx:number|undefined;
          if(rows.at(-1)===prevMsg)rowIdx=rows.length-1;
          else if(rows.length>1 && rows[rows.length-2]===prevMsg)rowIdx=rows.length-2;
          else{
            byMsg??=new Map(rows.map((m,i)=>[m,i]));
            rowIdx=byMsg.get(prevMsg);
          }
          if(rowIdx===undefined){
            return {rid,all,rows:all.filter(m=>m.requirement===rid)};
          }
          rows[rowIdx]=nextMsg;
        }
      }
      for(let i=previous.all.length;i<all.length;i++){
        const msg=all[i];
        if(msg.requirement!==rid)continue;
        if(rows===previous.rows)rows=previous.rows.slice();
        rows.push(msg);
      }
      return {rid,all,rows};
    }
    return {rid,all,rows:all?.filter(m=>m.requirement===rid)??[]};
  });
  const savedMessages=computed(()=>selectedMessages().rows);
  const messages=computed(()=>pending()[currentDraftKey()]??savedMessages());
  const queuedMessages=computed<QueuedNativeMessage[]>(()=>{
    if(!requirement())return EMPTY_QUEUED_MESSAGES;
    const server=selectedRequirement()?.queuedMessages??EMPTY_QUEUED_MESSAGES;
    const optimistic=pendingQueued()[currentDraftKey()];
    if(!optimistic?.length)return server;
    return server.length?[...server,...optimistic]:optimistic;
  });
  const interrupting=computed(()=>!!selectedRequirement()?.interrupting || (interruptingPending()[currentDraftKey()]??0)>0);
  const snapshotTasks=computed(()=>snapshot()?.tasks);
  const snapshotBoardPosts=computed(()=>snapshot()?.boardPosts);
  const sessionTasks=computed<TaskRow[]>((previous:TaskRow[]|undefined)=>{
    const rid=requirement();
    if(!rid)return EMPTY_TASKS;
    const all=snapshotTasks();
    if(!all?.length)return EMPTY_TASKS;
    const next=all.filter(t=>t.requirement===rid);
    if(!next.length)return EMPTY_TASKS;
    return previous && sameTaskArray(previous,next)?previous:next;
  });
  const enabledSessionTasks=computed<TaskRow[]>((previous:TaskRow[]|undefined)=>{
    const list=sessionTasks();
    if(!list.length)return EMPTY_TASKS;
    let next:TaskRow[]|undefined;
    for(let i=0;i<list.length;i++){
      if(!list[i].enabled){
        next=list.slice(0,i);
        for(let j=i+1;j<list.length;j++){
          if(list[j].enabled)next.push(list[j]);
        }
        break;
      }
    }
    let result=next?(next.length?next:EMPTY_TASKS):list;
    for(let i=1;i<result.length;i++){
      if(result[i-1].ordinal>result[i].ordinal){
        result=(next??result.slice()).sort((a,b)=>a.ordinal-b.ordinal);
        break;
      }
    }
    return previous && sameTaskArray(previous,result)?previous:result;
  });
  const sessionTasksById=computed<ReadonlyMap<string,TaskRow>>(()=>{
    const list=sessionTasks();
    if(!list.length)return EMPTY_TASK_MAP;
    const map=new Map<string,TaskRow>();
    for(const task of list)map.set(task.id,task);
    return map;
  });
  function taskAccessIssue(task:TaskRow){
    if(isDisconnected())return '连接已断开，请在重新连接后操作。';
    if(readOnly())return '当前会话只读，请在有写入权限的设备上操作。';
    const current=sessionTasksById().get(task.id),req=selectedRequirement(),snap=snapshot();
    if(closed || !activeRepo() || !req || snap?.repo.root!==activeRepo() || snap.cached || isLightweightSnapshot(snap)
      || !current?.enabled || !task.enabled || task.requirement!==req.id || current.current_attempt!==task.current_attempt
      || current.state!==task.state || current.definition!==task.definition || current.spec?.workspace!==task.spec?.workspace)
      return '任务状态已更新，请刷新后核对。';
    const state=req.executionState??req.state;
    if(state==='deleting')return '正在清理工作区。';
    if(state==='delivering' || state==='delivery_interrupted')return '请先核对工作区的交付结果。';
    return '';
  }
  function canRunTaskAction(action:TaskAction,task:TaskRow|undefined){
    if(!task || taskAccessIssue(task))return false;
    const req=selectedRequirement()!;
    if(['merged','applied'].includes(req.executionState??req.state))return false;
    if(working().some(w=>w.root===activeRepo() && w.id===requirement()
      && (isTaskAction(w.action)?w.task===task.id:!isControlAction(action))))return false;
    switch(action){
      case 'stop-task':return isTaskActive(task.state);
      case 'wake-task':return canWakeSleepingTask(task,req);
      case 'retry':return ['failed','stopped','resume_failed'].includes(task.state);
      case 'new-task-session':return task.state==='resume_failed' && (getTaskSpec(task).workspace!=='direct' || !!options.confirm);
    }
  }
  const sessionBoardPosts=computed(()=>{
    const rid=requirement();
    if(!rid)return [] as BoardPost[];
    return (snapshotBoardPosts()??[]).filter(p=>p.requirement===rid);
  });
  const boardOverview=computed(()=>selectedRequirement()?.boardOverview);
  async function readBoardHistory(signal:AbortSignal,postId?:number){
    const root=activeRepo(),rid=requirement();
    const posts:BoardPost[]=[];
    let afterBoardPost=postId===undefined?0:postId-1;
    let latest:number|undefined;
    for(;;){
      const page=await request<{posts:BoardPost[];hasMore:boolean;latestPostId:number}>('/coordinator',{
        action:'board-history',root,requirement:rid,afterBoardPost,single:postId!==undefined
      },{signal});
      if(!Array.isArray(page.posts) || page.posts.some(post=>post.requirement!==rid)){
        throw new Error('公告板历史响应无效');
      }
      if(postId!==undefined && page.posts[0]?.id!==postId)throw new Error('原帖不存在');
      latest??=page.latestPostId;
      posts.push(...page.posts);
      const last=page.posts.at(-1)?.id;
      if(postId!==undefined || !page.hasMore || !last || last>=latest)return posts;
      if(last<=afterBoardPost)throw new Error('公告板历史游标无效');
      afterBoardPost=last;
    }
  }
  const hasSessionTasks=computed(()=>sessionTasks().length>0);
  const hasSessionBoardPosts=computed(()=>sessionBoardPosts().length>0);
  const sessionAttention=computed(()=>getSessionBoardAttention(selectedRequirement(),sessionTasks(),sessionBoardPosts(),messages()));
  const questionKey=computed(()=>{
    const q=selectedRequirement()?.question;
    if(!q)return '';
    if(q.mergeCandidate)return JSON.stringify([currentDraftKey(),q.mergeCandidate,q.rev]);
    const rows=savedMessages();
    const index=rows.findLastIndex(m=>(m.role==='lead' || m.role==='assistant') && (m.targetTaskId??null)===(q.targetTaskId??null));
    const source=q.sourceMessages??rows[index]?.id??index;
    return JSON.stringify([currentDraftKey(),source,q.targetTaskId,q.rev,q.prompt,q.mode,q.options,q.recommendedIndex,q.recommendation]);
  });
  const activeQuestion=computed(()=>{
    const req=selectedRequirement();
    const q=req?.question??null;
    if(!q || q.mergeCandidate)return q;
    if(discussing() || answeredQuestions()[currentDraftKey()]===questionKey())return null;
    const target=q.targetTaskId || null;
    const matchesTarget=(taskId?:string|null)=>!taskId || taskId===target;
    if(savedMessages().some(m=>
      m.role==='user'
      && (m.analysisState==='queued' || m.analysisState==='running')
      && matchesTarget(m.targetTaskId)
    ))return null;
    if((req?.queuedMessages??EMPTY_QUEUED_MESSAGES).some(m=>matchesTarget(m.targetTaskId))){
      return null;
    }
    return q;
  });

  // Assemble domain controllers
  const nav=createNavigationController({
    request,
    mobile,
    isRemotePeer,
    isClosed,
    onActivate:options.onActivate,
    repos,
    expandedRepos,
    activeRepo,
    snapshots,
    requirement,
    workspacesRepo,
    setStatus,
    deliveryError,
    disconnected,
    networkOffline,
    readOnly,
    isSnapshotReady:(root:string)=>{
      const s=untracked(snapshots)[root];
      return !!s && !isLightweightSnapshot(s);
    },
    getSessionCanvases:(root:string,rid:string)=>{
      if(!root || !rid)return [];
      const raw=untracked(snapshots)[root]?.canvases;
      if(!raw?.length)return [];
      return raw.filter(item=>item.requirement===rid);
    },
    getAutoPresentBlockers:()=>{
      const latestDiscussion=untracked(savedMessages).findLast(m=>!!m.discussion)?.discussion;
      return {
        hasPendingQuestion:!!untracked(activeQuestion),
        hasPendingDiscussion:latestDiscussion?.status==='awaitingAnswer' || latestDiscussion?.status==='awaitingConfirmation',
        hasPendingPlan:untracked(selectedRequirement)?.state==='ready'
      };
    },
    getConnectionGen:()=>connectionGen,
    isStaleMobileDisconnect,
    getRestoreRepos:()=>snapshotSync.restoreRepos,
    getRefreshing:()=>snapshotSync.refreshing,
    getMobileSynced:()=>snapshotSync.getMobileSynced(),
    hasRepoRead:root=>snapshotSync.repoReads.has(root),
    loadRepoMeta:(dir,listedOnly)=>snapshotSync.loadRepoMeta(dir,listedOnly),
    updateRepoList:(nextList,initializePrimary)=>snapshotSync.updateRepoList(nextList,initializePrimary),
    persistLastRepo:current=>snapshotSync.persistLastRepo(current),
    clearScopedMessagePreviews:()=>attachments.clearScopedMessagePreviews(),
    bumpNewRequirementSeq:()=>draftsController.bumpNewRequirementSeq()
  });

  const draftsController=createDraftsController({
    request,
    storage,
    mobile,
    isRemotePeer,
    isClosed,
    readOnlyOption:options.readOnly,
    notify,
    repos,
    activeRepo,
    requirement,
    currentDraftKey,
    projectsReady,
    networkOffline,
    isDisconnected,
    readOnly,
    busy,
    repo,
    selectedRequirement,
    drafts,
    draftFiles,
    draftCodeRefs,
    draftTasks,
    discussionRetries,
    setComposerError,
    getLoadingRoots:()=>snapshotSync.loadingRoots(),
    getImagePreviews:()=>attachments.imagePreviews,
    getMessagePreviews:()=>attachments.messagePreviews,
    pruneDraftPreviews:()=>attachments.pruneDraftPreviews(),
    loadAttachmentPreview:(filePath,force)=>attachments.loadAttachmentPreview(filePath,force)
  });

  const attachments=createAttachmentsController({
    request,
    mobile,
    isRemotePeer,
    isClosed,
    optionsLifetimeSignal:optionsLifetime.signal,
    notify,
    repos,
    activeRepo,
    snapshots,
    requirement,
    currentDraftKey,
    draftKey:draftsController.draftKey,
    draftFiles,
    draftAttachments:draftsController.draftAttachments,
    pending,
    pendingQueued,
    busy,
    readOnly,
    networkOffline,
    isDisconnected,
    sessionBoardPosts,
    selectedRequirement,
    setComposerError,
    bumpFillDraftSeq:draftsController.bumpFillDraftSeq,
    persistDrafts:draftsController.persistDrafts,
    applyQuotedDraft:draftsController.applyQuotedDraft
  });

  const snapshotSync=createSnapshotSyncController({
    request,
    storage,
    mobile,
    isRemotePeer,
    machineId,
    initialFederation:options.federation,
    isClosed,
    onActivate:options.onActivate,
    confirm:options.confirm,
    repos,
    expandedRepos,
    activeRepo,
    snapshots,
    requirement,
    workspacesRepo,
    setStatus,
    setDisconnectStatus,
    deliveryError,
    disconnected,
    networkOffline,
    projectsReady,
    readOnly,
    getConnectionGen:()=>connectionGen,
    isStaleMobileDisconnect,
    clearConnectionStatus,
    acceptedStops,
    answeredQuestions,
    runAction,
    pruneCandidateUiStates,
    resetInspectorForRepoSwitch:nav.resetInspectorForRepoSwitch,
    getNavigation:nav.getNavigation,
    bumpNavigation:nav.bumpNavigation,
    bumpNewRequirementSeq:draftsController.bumpNewRequirementSeq,
    restoredDrafts:draftsController.restoredDrafts,
    pruneDrafts:draftsController.pruneDrafts,
    clearScopedMessagePreviews:attachments.clearScopedMessagePreviews,
    evictScopedMessagePreviewsForRequirements:attachments.evictScopedMessagePreviewsForRequirements,
    evictScopedMessagePreviewsForRoots:attachments.evictScopedMessagePreviewsForRoots,
    updateMessagePreviewPaths:attachments.updateMessagePreviewPaths,
    pruneMessagePreviews:attachments.pruneMessagePreviews
  });

  const stream=createStreamController({
    request,
    peerId,
    isClosed,
    networkOffline,
    activeRepo,
    requirement,
    snapshots:rawSnapshots,
    refresh:snapshotSync.refresh
  });
  streamController=stream;

  const taskDetailKey=computed(()=>{
    const entry=nav.activeInspector();
    const task=entry?.kind==='tasks' && entry.task?sessionTasksById().get(entry.task):undefined;
    return task?.enabled?JSON.stringify([activeRepo(),requirement(),task.id,task.current_attempt,task.state]):'';
  });
  const taskActionError=linkedSignal<{action:TaskAction;message:string}|null>(()=>{void taskDetailKey();return null;});
  const coordinatorActions=createCoordinatorActionsController({
    request,
    mobile,
    isRemotePeer,
    isClosed,
    notify,
    confirm:options.confirm,
    activeRepo,
    requirement,
    snapshots,
    workspacesRepo,
    workspacesError:nav.workspacesError,
    diffFilePickerOpen:nav.diffFilePickerOpen,
    deliveryError,
    setStatus,
    snapshot,
    repo,
    selectedRequirement,
    savedMessages,
    sessionTasksById,
    canRunTaskAction,
    activeInspector:nav.activeInspector,
    activeQuestion,
    questionKey,
    reviewerEnabled,
    readOnly,
    busy,
    isDisconnected,
    getNavigation:nav.getNavigation,
    getFederation:snapshotSync.getFederation,
    acceptedStops,
    answeredQuestions,
    pending,
    pendingQueued,
    clearPending,
    clearPendingQueued,
    setInterruptingPending,
    runAction,
    runUnrestrictedAction,
    snapshotCursor:snapshotSync.snapshotCursor,
    requestCoordinatorSnapshot:snapshotSync.requestCoordinatorSnapshot,
    ingestRepoSnapshot:snapshotSync.ingestRepoSnapshot,
    storeSnapshot:snapshotSync.storeSnapshot,
    patchStoredSnapshot:snapshotSync.patchStoredSnapshot,
    refresh:snapshotSync.refresh,
    selectRequirement:nav.selectRequirement,
    draftKey:draftsController.draftKey,
    drafts,
    draftFiles,
    draftTasks,
    discussionRetries,
    setDraftTask:draftsController.setDraftTask,
    removeDraftTask:draftsController.removeDraftTask,
    setComposerError,
    persistDrafts:draftsController.persistDrafts,
    bumpFillDraftSeq:draftsController.bumpFillDraftSeq,
    focusComposerAtPos:draftsController.focusComposerAtPos,
    agentDrafts,
    draftReviewers,
    draftReviewerConfigs,
    imagePreviews:attachments.imagePreviews,
    messagePreviews:attachments.messagePreviews,
    pruneDraftPreviews:attachments.pruneDraftPreviews,
    loadAttachmentPreview:attachments.loadAttachmentPreview
  });

  const directOps=createDirectOpsController({
    isClosed,
    notify,
    confirm:options.confirm,
    activeRepo,
    requirement,
    snapshots,
    selectedRequirement,
    enabledSessionTasks,
    sessionTasksById,
    activeInspector:nav.activeInspector,
    readOnly,
    repoReadOnly,
    repoBusy,
    isDisconnected,
    draftKey:draftsController.draftKey,
    getNavigation:nav.getNavigation,
    setStatus,
    clearDeliveryError:()=>deliveryError.set(null),
    mergeCandidate:()=>coordinatorActions.sendCoordinator('merge',''),
    runAction,
    runRepoAction,
    snapshotCursor:snapshotSync.snapshotCursor,
    requestCoordinatorSnapshot:snapshotSync.requestCoordinatorSnapshot,
    storeSnapshot:snapshotSync.storeSnapshot,
    refresh:snapshotSync.refresh
  });

  const canvas:CanvasStore=createCanvasStore({
    request,
    isClosed,
    activeRepo,
    requirement,
    snapshot,
    disconnected:isDisconnected,
    readOnly,
    patchStoredSnapshot:snapshotSync.patchStoredSnapshot,
    refresh:snapshotSync.refresh,
    notify
  });
  const git:GitStore=createGitStore({
    request,
    activeRepo,
    requirement,
    onMutated:root=>{
      if(!closed && root)void snapshotSync.refresh(root);
    }
  });
  const sessionCanvases=canvas.snapshotCanvases;
  const hasSessionCanvases=computed(()=>sessionCanvases().length>0);
  const hasLoadedSnapshot=computed(()=>{
    const s=snapshot();
    return !!s && !isLightweightSnapshot(s);
  });
  const activeSessionCanvasIdsKey=computed(()=>{
    const list=sessionCanvases();
    if(!list.length)return '';
    const ids:string[]=[];
    for(const item of list){
      if(!item.archived && item.id)ids.push(item.id);
    }
    return ids.join('\0');
  });
  effect(()=>{
    if(closed)return;
    const root=activeRepo();
    const rid=requirement();
    const loaded=hasLoadedSnapshot();
    const idsKey=activeSessionCanvasIdsKey();
    return deferEffect(()=>{
      if(!closed)nav.syncStageSession(root,rid,root && rid && loaded?(idsKey?idsKey.split('\0'):[]):null);
    });
  });

  function dispose(){
    if(closed)return;
    closed=true;
    optionsLifetime.abort();
    predictConfig.dispose();
    canvas.dispose();
    nav.dispose();
    stream.dispose();
    snapshotSync.dispose();
    draftsController.dispose();
    attachments.dispose();
    candidateCardUi.clear();
    candidateReviewUi.clear();
  }
  cleanup(dispose);

  return {
    request,peerId,isRemotePeer,peerRole,
    bindFederation:snapshotSync.bindFederation,
    snapshotStore:snapshotSync.snapshotStore,
    activeSessionSlice:snapshotSync.activeSessionSlice,
    repoSummary:snapshotSync.repoSummary,
    resolvePeerName:(id:string)=>snapshotSync.getFederation()?.resolvePeerName?.(id) || id,
    canHandoff:()=>snapshotSync.getFederation()?.canHandoff?.()??false,
    requestHandoff:(mode:'transfer'|'patch',root=activeRepo(),rid=requirement(),candidate=selectedRequirement()?.candidate)=>
      snapshotSync.getFederation()?.onRequestHandoff?.(mode,root,rid,candidate),
    jumpToPeer:(targetPcId:string,root=activeRepo(),rid=requirement())=>
      snapshotSync.getFederation()?.onJumpToPeer?.(targetPcId,root,rid),
    repos,expandedRepos,activeRepo,snapshots,repoFor,searchSessions,messageSearch:nav.messageSearch,agentCatalog,predictConfig,git,
    askSourceQuestion:(input:SourceSelection & {question:string})=>askSourceQuestion(request,input),
    snapshot,repo,requirement,selectedRequirement,selectedBuild,messages,liveStream:stream.activeLiveStream,liveStreamFor:stream.liveStreamFor,wasStreamedMessage:stream.wasStreamedMessage,queuedMessages,interrupting,activeQuestion,questionKey,
    sessionTasks,enabledSessionTasks,sessionTasksById,canRunTaskAction,taskAccessIssue,taskActionError,
    candidateCardState,setCandidateCardState,candidateReviewState,setCandidateReviewState,
    sessionHandedOff,reclaimSession:coordinatorActions.reclaimSession,
    hasSessionTasks,hasSessionBoardPosts,hasSessionCanvases,
    boardPosts:sessionBoardPosts,boardOverview,readBoardHistory,boardAttachments:attachments.boardAttachments,canvases:sessionCanvases,canvas,sessionAttention,
    status,setStatus,
    deliveryError,clearDeliveryError:()=>deliveryError.set(null),
    mobile,openNotification:nav.openNotification,pickStatus:attachments.pickStatus,cancelPick:attachments.cancelPick,readOnly,repoReadOnly,disconnected:isDisconnected,busy,repoBusy,discussing,agents,setAgents,editAgentOptions,
    addRepoOpen:snapshotSync.addRepoOpen,setAddRepoOpen:snapshotSync.setAddRepoOpen,
    addRepoPath:snapshotSync.addRepoPath,setAddRepoPath:snapshotSync.setAddRepoPath,
    actionBusy,repoLoading:snapshotSync.repoLoading,repoError:snapshotSync.repoError,adding:snapshotSync.adding,addRepoError:snapshotSync.addRepoError,addRepoLoading:snapshotSync.addRepoLoading,openAddRepoDialog:snapshotSync.openAddRepoDialog,submitAddRepo:snapshotSync.submitAddRepo,pickAndOpenRepo:snapshotSync.pickAndOpenRepo,
    workspacesRepo,workspacesError:nav.workspacesError,openWorkspaces:nav.openWorkspaces,closeWorkspaces:nav.closeWorkspaces,activeInspector:nav.activeInspector,previousInspector:nav.previousInspector,inspectorAnimatedSeq:nav.inspectorAnimatedSeq,diffExpanded:nav.diffExpanded,
    diffFilePickerOpen:nav.diffFilePickerOpen,setDiffFilePickerOpen:nav.setDiffFilePickerOpen,
    openWideDiff:nav.openWideDiff,closeWideDiff:nav.closeWideDiff,
    setCanDock:nav.setCanDock,
    openInspector:nav.openInspector,closeInspector:nav.closeInspector,stepBackInspector:nav.stepBackInspector,toggleTasksInspector:nav.toggleTasksInspector,openBoardInspector:nav.openBoardInspector,openCanvasInspector:nav.openCanvasInspector,openGitInspector:nav.openGitInspector,toggleGitInspector:nav.toggleGitInspector,
    filePreview:nav.filePreview,openFilePreview:nav.openFilePreview,closeFilePreview:nav.closeFilePreview,
    mainView:nav.mainView,stageCanvasId:nav.stageCanvasId,canvasStageEngine:nav.canvasStageEngine,isCanvasStageDismissed:nav.isCanvasStageDismissed,
    enterCanvasStage:nav.enterCanvasStage,exitCanvasStage:nav.exitCanvasStage,toggleCanvasStage:nav.toggleCanvasStage,setStageCanvasId:nav.setStageCanvasId,
    syncStageCanvases:nav.syncStageCanvases,evaluateCanvasAutoPresent:nav.evaluateCanvasAutoPresent,evaluateCanvasBridgeMessage:nav.evaluateCanvasBridgeMessage,deriveCanvasStageStatus:nav.deriveCanvasStageStatus,
    openUnloadedSidebarRepo:nav.openUnloadedSidebarRepo,
    removeRepo:snapshotSync.removeRepo,toggleRepoExpanded:snapshotSync.toggleRepoExpanded,selectRequirement:nav.selectRequirement,startNewRequirement:nav.startNewRequirement,refresh:snapshotSync.refresh,refreshWorkspace:snapshotSync.refreshWorkspace,
    sendCoordinator:coordinatorActions.sendCoordinator,sendDiscussion:coordinatorActions.sendDiscussion,promoteQueuedMessage:coordinatorActions.promoteQueuedMessage,recallQueuedMessage:coordinatorActions.recallQueuedMessage,deleteQueuedMessage:coordinatorActions.deleteQueuedMessage,confirmDiscussion:coordinatorActions.confirmDiscussion,planDiscussion:coordinatorActions.planDiscussion,submitFindings:coordinatorActions.submitFindings,wakeTask:coordinatorActions.wakeTask,
    directBusy:directOps.directBusy,directRollbackError:directOps.directRollbackError,commitTargetValid:directOps.commitTargetValid,
    rollbackDirectTask:directOps.rollbackDirectTask,promoteDirectTasks:directOps.promoteDirectTasks,directRollbackConflict:directOps.directRollbackConflict,clearDirectRollbackConflict:directOps.clearDirectRollbackConflict,directPromoteError:directOps.directPromoteError,clearDirectPromoteError:directOps.clearDirectPromoteError,
    commitWorkspaceDialog:directOps.commitWorkspaceDialog,commitWorkspaceError:directOps.commitWorkspaceError,clearCommitWorkspaceError:directOps.clearCommitWorkspaceError,commitWorkspaceMode:directOps.commitWorkspaceMode,openCommitWorkspaceDialog:directOps.openCommitWorkspaceDialog,closeCommitWorkspaceDialog:directOps.closeCommitWorkspaceDialog,commitWorkspace:directOps.commitWorkspace,
    setSkipVerification:coordinatorActions.setSkipVerification,reviewerEnabled,setReviewerEnabled:coordinatorActions.setReviewerEnabled,reviewerConfig,setReviewerConfig:coordinatorActions.setReviewerConfig,manage:coordinatorActions.manage,diff:coordinatorActions.diff,reveal:coordinatorActions.reveal,removeWorktree:coordinatorActions.removeWorktree,pruneWorktrees:coordinatorActions.pruneWorktrees,
    setConflictDeliveryPolicy:coordinatorActions.setConflictDeliveryPolicy,
    failedDraft,setFailedDraft,
    canAppendDraftText:draftsController.canAppendDraftText,appendDraftText:draftsController.appendDraftText,
    draftKey:draftsController.draftKey,draftValue:draftsController.draftValue,setDraftValue:draftsController.setDraftValue,fillDraft:draftsController.fillDraft,focusComposer:draftsController.focusComposer,blurComposer:draftsController.blurComposer,insertComposerNewline:draftsController.insertComposerNewline,bindComposer:draftsController.bindComposer,unbindComposer:draftsController.unbindComposer,
    composerEditing:draftsController.composerEditing,composerComposing:draftsController.composerComposing,newRequirementSeq:draftsController.newRequirementSeq,clearDraftFor:draftsController.clearDraftFor,restoreDraftFor:draftsController.restoreDraftFor,
    registerCodeRefDrag:draftsController.registerCodeRefDrag,codeRefDrop:draftsController.codeRefDrop,
    draftRefs:draftsController.draftRefs,addCodeRef:draftsController.addCodeRef,removeCodeRef:draftsController.removeCodeRef,highlightedCodeRefId:draftsController.highlightedCodeRefId,draftTask:()=>draftTasks()[draftsController.draftKey()],selectDraftTask:draftsController.selectDraftTask,removeDraftTask:draftsController.removeDraftTask,
    skills,skillsLoading,skillsError,skillsStale,loadSkills,
    draftAttachments:draftsController.draftAttachments,attachPaths:attachments.attachPaths,removeAttachment:attachments.removeAttachment,imagePreviews:attachments.imagePreviews,messagePreviews:attachments.messagePreviews,messageAttachments:attachments.messageAttachments,
    messagePreviewKey:attachments.messagePreviewKey,messagePreview:attachments.messagePreview,previewLoading:attachments.previewLoading,messagePreviewLoading:attachments.messagePreviewLoading,messagePreviewError:attachments.messagePreviewError,
    pasting:attachments.pasting,picking:attachments.picking,composerError,setComposerError,pasteFromEvent:attachments.pasteFromEvent,pickFiles:attachments.pickFiles,loadAttachmentPreview:attachments.loadAttachmentPreview,loadMessagePreview:attachments.loadMessagePreview,loadFullImagePreview:attachments.loadFullImagePreview,loadMediaPlayback:attachments.loadMediaPlayback,
    dispose
  };
}

export type RepoStore=ReturnType<typeof createRepoStore>;

export function searchSnapshotSessions(snaps:Record<string,RepoSnapshot>,query:SessionSearchQuery):SessionSearchHit[]{
  const {roots,pcName,tokens,limit}=query;
  if(!roots.length)return [];
  const native=getNativeTextEngine();
  if(!native)throw new Error('TextEngine 原生模块未注册');
  const seenRoots=new Set<string>();
  const entries:NativeSnapshotSessionRepoInput[]=[];
  for(const {root,branch} of roots){
    if(seenRoots.has(root))continue;
    seenRoots.add(root);
    const snap=snaps[root];
    if(!snap)continue;
    entries.push({root,branch,requirements:snap.requirements,messages:snap.messages});
  }
  if(!entries.length)return [];
  return native.searchSnapshotSessions(entries,pcName,tokens,limit);
}

function sameSearchData(a:RepoSnapshot|undefined,b:RepoSnapshot|undefined){
  if(a===b)return true;
  if(!a || !b)return false;
  if(a.seq!==b.seq || a.stateHash!==b.stateHash)return false;
  if(a.requirements!==b.requirements && (a.requirements.length!==b.requirements.length || !a.requirements.every((r,i)=>{
    const s=b.requirements[i];
    return r===s || (r.id===s.id && r.goal===s.goal && r.state===s.state && r.candidateReview?.status===s.candidateReview?.status);
  })))return false;
  return a.messages===b.messages || (a.messages.length===b.messages.length && a.messages.every((m,i)=>{
    const n=b.messages[i];
    return m===n || (m.requirement===n.requirement && m.content===n.content);
  }));
}

export type SessionSearchSource={
  pcId:string;
  pcName:string;
  store?:RepoStore;
  searchCache?:(query:SessionSearchQuery,abort:AbortSignal)=>Promise<SessionSearchHit[]>;
};
type SearchResult={pending?:boolean;status:'live'|'cached'|'failed';hits:SessionSearchHit[]};
export type SearchWork={controller:AbortController;hits?:Signal<SessionSearchHit[]|undefined>};
export type MachineSearch={
  src:SessionSearchSource;snaps:Record<string,RepoSnapshot>;offline:boolean;
  params:SessionSearchQuery;work:SearchWork;getFederationStore?:()=>NativeFederationSnapshotStore|null;
};

async function searchOfflineMachine({src,snaps,params,work,getFederationStore}:MachineSearch){
  if(src.searchCache)return src.searchCache(params,work.controller.signal);
  const {roots,pcName,tokens,limit}=params;
  try{
    const native=getFederationStore?.()??src.store?.snapshotStore?.();
    if(native && roots.some(({root})=>native.repoSummary(src.pcId,root))){
      return native.searchMachine(src.pcId,roots,pcName,tokens,limit);
    }
  }catch{
    // The native store can be disposed while a request is in flight.
  }
  if(!roots.some(({root})=>snaps[root]))throw Error('没有可搜索的快照');
  return searchSnapshotSessions(snaps,params);
}

export async function searchMachine(machine:MachineSearch):Promise<SearchResult|undefined>{
  const {src,offline,params,work}=machine;
  const abort=work.controller.signal;
  if(abort.aborted)return;
  let result:SearchResult|undefined;
  if(!offline && src.store){
    try{
      const hits=params.roots.length?await src.store.searchSessions(params,abort):[];
      result={status:'live',hits};
    }catch{
      if(abort.aborted)return;
    }
  }
  if(!result){
    try{
      result={status:'cached',hits:await searchOfflineMachine(machine)};
    }catch{
      result={status:'failed',hits:[]};
    }
  }
  if(abort.aborted)return;
  work.hits?.set(result.hits);
  return result;
}

type SearchSpec=Omit<MachineSearch,'work'> & {retained?:SearchResult};

export function createMachineSearch(
  sources:()=>SessionSearchSource[],tokens:()=>string[],limit:()=>number,
  getFederationStore?:()=>NativeFederationSnapshotStore|null
){
  const results=signal(new Map<SearchSpec,SearchResult>());
  const specs=computed<SearchSpec[]>((previous:SearchSpec[]|undefined)=>{
    const prior=new Map(previous?.map(m=>[m.src.pcId,m]));
    const terms=tokens(),count=limit();
    const next=sources().map(src=>{
      const snaps=src.store?.snapshots()??{};
      const roots=src.store?.repos().map(root=>({root,branch:snaps[root]?.repo.branch??''}))??[];
      const offline=src.store?.disconnected()??true;
      const prev=prior.get(src.pcId);
      const sameQuery=prev && prev.src.store===src.store && prev.src.pcName===src.pcName
        && prev.params.limit===count && prev.params.tokens.length===terms.length && terms.every((t,i)=>t===prev.params.tokens[i])
        && prev.params.roots.length===roots.length && roots.every(({root,branch},i)=>
          root===prev.params.roots[i].root && branch===prev.params.roots[i].branch);
      if(sameQuery && prev.offline===offline && roots.every(({root})=>sameSearchData(prev.snaps[root],snaps[root])))return prev;
      const retained=sameQuery?untracked(results).get(prev)??prev.retained:undefined;
      return {src,snaps,offline,params:{roots,pcName:src.pcName,tokens:terms,limit:count},getFederationStore,retained};
    });
    return previous && previous.length===next.length && next.every((spec,i)=>previous[i]===spec)?previous:next;
  });
  const active=new Map<SearchSpec,AbortController>();
  function run(spec:SearchSpec){
    const controller=new AbortController();
    active.set(spec,controller);
    void searchMachine({...spec,work:{controller}}).then(result=>{
      if(!result || active.get(spec)!==controller)return;
      results.update(prev=>{
        const old=prev.get(spec)??spec.retained;
        if(result.status==='failed' && old?.hits.length)result.hits=old.hits;
        return new Map(prev).set(spec,result);
      });
    });
  }
  effect(()=>{
    const machines=specs();
    let current=true;
    queueMicrotask(()=>{
      if(!current)return;
      const keep=new Set(machines);
      for(const [spec,controller] of active){
        if(keep.has(spec))continue;
        controller.abort();
        active.delete(spec);
      }
      if([...results().keys()].some(spec=>!keep.has(spec))){
        results.update(prev=>new Map([...prev].filter(([spec])=>keep.has(spec))));
      }
      for(const spec of machines)if(!active.has(spec))run(spec);
    });
    return ()=>{current=false;};
  });
  cleanup(()=>{for(const controller of active.values())controller.abort();active.clear();});

  const machines=computed(()=>specs().map(spec=>({
    src:spec.src,
    result:results().get(spec)??(spec.retained?{...spec.retained,pending:true}:undefined)
  })));
  const searching=()=>machines().some(m=>!m.result || m.result.pending);
  function retry(){
    if(searching())return;
    const next=new Map(results());
    for(const spec of specs()){
      const old=next.get(spec);
      if(!old || old.status==='live' || (!spec.src.store && old.status==='cached'))continue;
      next.set(spec,{...old,pending:true});
      run(spec);
    }
    results.set(next);
  }
  return {machines,searching,retry};
}
