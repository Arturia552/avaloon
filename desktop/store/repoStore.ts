import {batch,cleanup,computed,effect,linkedSignal,resource,signal,Storage,untracked,type InputRef,type PasteEvent} from 'nsh';
import {defaultAgents,normalizeAgentConfig,storedSelection,type AgentConfig,type AgentSelection,type SessionAgents} from '../../shared/agents';
import {createAgentOptionsCache} from './agentOptions';
import {createComposerPredictConfigStore} from './composerPredictStore';
import type {ChatSkill} from '../../shared/skills';
import {errorCode,formatAccessError,type CandidateReviewTarget,type RequestFn} from '../../shared/request';

import type {
  BoardPost,DeliveryError,DiffOptions,DiffResponse,DiffSide,FederationBindings,NativeDiscussMode,
  PeerRole,QueuedNativeMessage,RecalledNativeMessage,RepoInspectorItem,RepoMessage,RepoMessageAttachment,RepoSnapshot,RepoSnapshotResponse,Requirement,
  SessionSearchHit,SessionSearchQuery,StoreConfirmFn,StoreNotifyFn,TaskRow
} from './repoTypes';
import {
  getNativeFederationSnapshotStore,
  type NativeFederationSnapshotStore
} from '../../shared/nativeEngines';
import {
  createDeliveryError,extractDirectRollbackConflict,extractStructuredDeliveryConflict,getMessageAttachments,
  getSessionBoardAttention,getTaskSpec,isControlAction,isRequirementHandedOff,isTaskActive,parseDeliveryError,
  type DirectRollbackConflict
} from './repoSelectors';
import {
  applyIngestedSnapshotDelta,applyRepoSnapshotResponse,boardPostCursor,messageCursor,messageDelta,
  recordBoardPostCursor,recordMessageCursor
} from './repoSnapshot';
import {
  canonicalRepoFilePath,draftAttachmentBytes,draftAttachmentName,formatMobileUploadPath,formatRepoFileDraftPath,isDraftImageAttachment,
  isImageFilename,isReusableRepoFile,mobileUploadPrefix,newId,parseMobileUploadRef,releasePreviewUrl,repoFilePrefix
} from '../../shared/chat';
import {createAttachmentPaste} from './pasteImage';
import {
  canonicalAttachmentPath,createBoardAttachmentController,isBoardFilePath
} from './boardAttachments';
import {isHttpUrl,isInlineImageDataUrl,isRelativePathLike,normalizeRepoRootKey,sameNormalizedRepoRoot} from '../markdownLinks';
import {askSourceQuestion,type CodeReference,type SourceSelection} from './diffReference';

export * from './repoTypes';
export * from './repoSelectors';
export * from './boardAttachments';
export {applyRepoSnapshotResponse} from './repoSnapshot';

export type AddCodeRefResult={status:'added'|'duplicate'|'limit_reached';id:string};
export const MAX_CODE_REFS=12;

export type MessagePreviewScope={root?:string;requirement?:string};

const SCOPED_RELATIVE_PREVIEW_PREFIX='rel-preview\0';

function isScopedRelativePreviewKey(key:string):boolean{
  return key.startsWith(SCOPED_RELATIVE_PREVIEW_PREFIX);
}

function parseScopedRelativePreviewKey(key:string):{normRoot:string;normReq:string;path:string}|null{
  if(!key.startsWith(SCOPED_RELATIVE_PREVIEW_PREFIX))return null;
  const rest=key.slice(SCOPED_RELATIVE_PREVIEW_PREFIX.length);
  const firstSep=rest.indexOf('\0');
  if(firstSep<0)return null;
  const secondSep=rest.indexOf('\0',firstSep+1);
  if(secondSep<0)return null;
  return {
    normRoot:rest.slice(0,firstSep),
    normReq:rest.slice(firstSep+1,secondSep),
    path:rest.slice(secondSep+1)
  };
}

export function resolveMessagePreviewScope(
  override:MessagePreviewScope|undefined,
  activeRoot:string,
  activeRequirement:string
):MessagePreviewScope{
  const overrideRoot=override?.root?.trim() || '';
  const root=overrideRoot || activeRoot.trim();
  const sameRepo=!overrideRoot || (!!activeRoot && sameNormalizedRepoRoot(root,activeRoot));
  const rid=override?.requirement!==undefined
    ? override.requirement.trim()
    : sameRepo?activeRequirement.trim():'';
  return {
    ...(root?{root}:{}),
    ...(rid?{requirement:rid}:{})
  };
}

export function messagePreviewCacheKey(filePath:string,scope?:MessagePreviewScope):string{
  if(!filePath || !isRelativePathLike(filePath))return filePath;
  const normRoot=scope?.root?normalizeRepoRootKey(scope.root):'';
  const normReq=scope?.requirement?.trim() || '';
  return SCOPED_RELATIVE_PREVIEW_PREFIX+normRoot+'\0'+normReq+'\0'+filePath;
}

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

type SourceEntry={name:string;path:string;kind:'directory'|'file'};

function awaitingTaskDelivery(m:RepoMessage){
  if(m.correction)return !m.correction.result;
  return !!m.targetTaskId && m.deliveryStatus!=='agentReceived';
}

const optimisticConflictPattern=/会话状态已由其他设备更新|会话(?:只读|原生对话)模式已变化|角色配置已由其他设备更新|会话版本已更新|expectedRev|乐观锁/i;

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

type WorkItem={action:string;root:string;id:string;task?:string};
const sameWork=(a:WorkItem,b:WorkItem)=>a.action===b.action && a.root===b.root && a.id===b.id && a.task===b.task;

const pushRefreshDelayMs=60;

function formatSkippedAttachmentsToast(skipped:Array<{name:string;reason:string}>,crossDevice:boolean):string{
  if(skipped.length===1){
    const item=skipped[0];
    return crossDevice
      ? '已跳过不可跨端回填的附件：'+item.name
      : '已跳过不可用附件：'+item.name+(item.reason?'（'+item.reason+'）':'');
  }
  const names=skipped.slice(0,2).map(item=>item.name).join('、')+(skipped.length>2?' 等 '+skipped.length+' 个':'');
  return crossDevice
    ? '已跳过 '+skipped.length+' 个不可跨端回填的附件：'+names
    : '已跳过 '+skipped.length+' 个不可用附件：'+names;
}

export type RepoFederationBindings=FederationBindings & {
  snapshotStore?:NativeFederationSnapshotStore;
  onSnapshotChange?:()=>void;
  isStoreDisposed?:()=>boolean;
};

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
  let federation:RepoFederationBindings|undefined=options.federation;
  const mobile=options.mobile??(!isRemotePeer && !!options.readOnly);
  const optionsLifetime=new AbortController();
  const agentCatalog=createAgentOptionsCache(request,mobile?undefined:storage,optionsLifetime.signal);
  let closed=false;
  const repos=signal<string[]>([]);
  const expandedRepos=signal<Record<string,boolean>>({});
  const activeRepo=signal('');
  const snapshots=signal<Record<string,RepoSnapshot>>({});
  const requirement=signal('');
  const messageSearch=signal<string[]>([]);
  let ownedSnapshotStore:NativeFederationSnapshotStore|null=null;
  let boundSnapshotStore:NativeFederationSnapshotStore|undefined=options.federation?.snapshotStore;
  const fullProjectedRoots=new Set<string>();
  function isSnapshotStoreUsable():boolean{
    return !closed && !(federation?.isStoreDisposed?.()??false);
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
        if(!closed && federation===next && isSnapshotStoreUsable()){
          onSnapshotChange();
        }
      });
    }
  }

  const status=signal('');
  let statusFromDisconnect=false;
  const setStatus=(v:string)=>{
    statusFromDisconnect=false;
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
      if(Object.keys(untracked(messagePreviewErrors)).length)messagePreviewErrors.set({});
    });
  }
  const sessionHandedOff=computed(()=>{
    const root=activeRepo(),rid=requirement();
    if(!root || !rid)return false;
    const req=snapshots()[root]?.requirements.find(r=>r.id===rid);
    return isRequirementHandedOff(req);
  });
  const readOnly=computed(()=>!!options.readOnly?.() || networkOffline() || sessionHandedOff());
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
  const currentBusy=computed(()=>readOnly() || working().some(item=>item.root===activeRepo() && item.id===requirement()));
  const busy=(root?:string,id?:string)=>root===undefined && id===undefined
    ? currentBusy()
    : readOnly() || working().some(item=>item.root===(root??activeRepo()) && item.id===(id??requirement()));
  const pending=signal<Record<string,RepoSnapshot['messages']>>({});
  const pendingQueued=signal<Record<string,QueuedNativeMessage[]>>({});
  const interruptingPending=signal<Record<string,number>>({});
  let nextOptimisticQueueId=-1;
  const answeredQuestions=signal<Record<string,string>>({});
  const discussing=computed(()=>!!pending()[currentDraftKey()]);
  function clearPending(key:string,prune=true){
    const next={...pending()};
    delete next[key];
    pending.set(next);
    if(prune)pruneDraftPreviews();
  }
  function clearPendingQueued(key:string,clientId:string,prune=true){
    const current=untracked(pendingQueued)[key];
    if(!current?.length)return;
    const rest=current.filter(item=>item.clientId!==clientId);
    const next={...untracked(pendingQueued)};
    if(rest.length)next[key]=rest;
    else delete next[key];
    pendingQueued.set(next);
    if(prune)pruneDraftPreviews();
  }
  function setInterruptingPending(key:string,delta:1|-1){
    const cur=untracked(interruptingPending);
    const nextCount=(cur[key]??0)+delta;
    const next={...cur};
    if(nextCount>0)next[key]=nextCount;
    else delete next[key];
    interruptingPending.set(next);
  }

  // Dialogs & overlays
  const addRepoOpen=signal(false);
  const addRepoPath=signal('');
  const addRepoError=signal('');
  const adding=signal<'pick'|'open'|null>(null);
  const addRepoLoading=()=>!!adding();

  const workspacesRepo=signal('');
  const workspacesError=signal('');
  const inspectorStack=signal<RepoInspectorItem[]>([]);
  const activeInspector=computed(()=>inspectorStack().at(-1)??null);
  const previousInspector=computed(()=>inspectorStack().length>1?inspectorStack().at(-2)!:null);
  const inspectorAnimatedSeq=signal(0);
  let canDockInspector=()=>!mobile;
  const diffExpanded=signal(false);
  const diffFilePickerOpen=signal(false);

  // Composer drafts keyed by repo + requirement
  const agentDrafts=signal<Record<string,{selection:AgentSelection;expectedAgents?:SessionAgents}>>({});
  const draftReviewers=signal<Record<string,boolean>>({});
  const draftReviewerConfigs=signal<Record<string,AgentConfig|null>>({});
  const draftReadOnly=signal<Record<string,boolean>>({});
  const reviewerEnabled=()=>selectedRequirement()?.reviewerEnabled??(!requirement() && !!draftReviewers()[activeRepo()]);
  const setAgents=(selection:AgentSelection)=>{
    const key=currentDraftKey(),draft=agentDrafts()[key];
    const expectedAgents=draft?draft.expectedAgents:selectedRequirement()?.agents;
    agentDrafts.set({...agentDrafts(),[key]:{selection,expectedAgents}});
  };
  const editAgentOptions=()=>!requirement() || !!selectedRequirement()?.agents;
  const drafts=signal<Record<string,string>>({});
  const draftFiles=signal<Record<string,string[]>>({});
  const draftCodeRefs=signal<Record<string,CodeReference[]>>({});
  const highlightedCodeRefId=signal('');
  let codeRefHighlightTimer:ReturnType<typeof setTimeout>|undefined;
  function highlightCodeRef(id:string){
    if(codeRefHighlightTimer!==undefined){
      clearTimeout(codeRefHighlightTimer);
      codeRefHighlightTimer=undefined;
    }
    highlightedCodeRefId.set(id);
    if(!id)return;
    codeRefHighlightTimer=setTimeout(()=>{
      codeRefHighlightTimer=undefined;
      if(!closed && highlightedCodeRefId()===id)highlightedCodeRefId.set('');
    },1200);
  }
  type DraftTask={id:string;title:string};
  const draftTasks=signal<Record<string,DraftTask>>({});
  type CoordinatorRetry={body:string;id:string;messageCount:number;cursor:ReturnType<typeof snapshotCursor>;rev?:number};
  type SavedDrafts={
    text:Record<string,string>;files:Record<string,string[]>;refs:Record<string,CodeReference[]>;
    tasks:Record<string,DraftTask>;retries:Record<string,CoordinatorRetry>;
  };
  const discussionRetries=new Map<string,CoordinatorRetry>();
  const composerEditing=signal(false);
  const composerComposing=signal(false);
  const newRequirementSeq=signal(0);
  let composerInput:InputRef|undefined;
  const draftsReady=signal(false);
  let draftRetryTimer:ReturnType<typeof setTimeout>|undefined;
  let draftSavePending=false;
  let draftBackup:string|undefined;
  let draftSave=Promise.resolve();
  let draftSaveTimer:ReturnType<typeof setTimeout>|undefined;
  function writeDraftsNow(){
    if(draftSaveTimer){clearTimeout(draftSaveTimer);draftSaveTimer=undefined;}
    draftSavePending=false;
    const payload:SavedDrafts={text:{},files:{},refs:{},tasks:draftTasks(),retries:{}};
    for(const [k,v] of Object.entries(drafts()))if(v)payload.text[k]=v;
    for(const [k,v] of Object.entries(draftFiles()))if(v.length)payload.files[k]=v;
    for(const [k,v] of Object.entries(draftCodeRefs()))if(v.length)payload.refs[k]=v;
    for(const [key,retry] of discussionRetries){
      if(payload.text[key] || payload.files[key] || payload.refs[key])payload.retries[key]=retry;
    }
    const hasAny=Object.keys(payload.text).length || Object.keys(payload.files).length || Object.keys(payload.refs).length || Object.keys(payload.tasks).length;
    draftSave=draftSave.then(async()=>{
      if(draftBackup!==undefined){
        await storage.setItem('repo-drafts-backup-'+newId(),draftBackup);
        draftBackup=undefined;
      }
      if(hasAny)await storage.setItem('repo-drafts',JSON.stringify(payload));
      else await storage.removeItem('repo-drafts');
    }).catch(()=>{
      if(!closed)notify('草稿保存失败，请勿关闭工作区','warning');
    });
  }
  function persistDrafts(immediate=false){
    if(!untracked(draftsReady)){draftSavePending=true;return;}
    if(immediate){writeDraftsNow();return;}
    if(draftSaveTimer)clearTimeout(draftSaveTimer);
    draftSaveTimer=setTimeout(writeDraftsNow,250);
  }
  function parseDrafts(raw:string):Partial<SavedDrafts>{
    const parsed=JSON.parse(raw) as Partial<SavedDrafts>;
    if(!parsed || typeof parsed!=='object' || Array.isArray(parsed))throw Error('草稿格式有误');
    for(const group of [parsed.text,parsed.files,parsed.refs,parsed.tasks,parsed.retries]){
      if(group===undefined)continue;
      if(!group || typeof group!=='object' || Array.isArray(group))throw Error('草稿格式有误');
      for(const key of Object.keys(group)){
        const pair=JSON.parse(key);
        if(!Array.isArray(pair) || pair.length!==2 || !pair.every(v=>typeof v==='string'))throw Error('草稿标识有误');
      }
    }
    if(Object.values(parsed.text??{}).some(v=>typeof v!=='string')
      || Object.values(parsed.files??{}).some(v=>!Array.isArray(v) || v.some(path=>typeof path!=='string'))
      || Object.values(parsed.refs??{}).some(v=>!Array.isArray(v) || v.some(ref=>
        !ref || [ref.id,ref.path,ref.label,ref.text].some(value=>typeof value!=='string')))
      || Object.values(parsed.tasks??{}).some(v=>!v || typeof v.id!=='string' || typeof v.title!=='string')
      || Object.values(parsed.retries??{}).some(v=>!v || typeof v.id!=='string'))throw Error('草稿内容有误');
    return parsed;
  }
  async function restoreDrafts(delay=250){
    let raw:string|null;
    try{
      raw=await storage.getItem('repo-drafts');
    }catch{
      if(closed)return;
      draftRetryTimer=setTimeout(()=>void restoreDrafts(Math.min(delay*2,30000)),delay);
      if(delay===250)notify('草稿读取失败，正在重试，暂未保存新编辑','warning');
      return;
    }
    if(closed)return;
    let parsed:Partial<SavedDrafts>={};
    if(raw!==null){
      try{
        parsed=parseDrafts(raw);
        if(draftSavePending)draftBackup=raw;
      }catch{
        draftBackup=raw;
        notify('草稿数据损坏，保存新草稿前将备份原数据','warning');
      }
    }
    batch(()=>{
      for(const [key,retry] of Object.entries(parsed.retries??{})){
        if(!(key in drafts()) && !(key in draftFiles()) && !(key in draftCodeRefs()))discussionRetries.set(key,retry);
      }
      if(parsed.text)drafts.set({...parsed.text,...drafts()});
      if(parsed.files)draftFiles.set({...parsed.files,...draftFiles()});
      if(parsed.refs)draftCodeRefs.set({...parsed.refs,...draftCodeRefs()});
      if(parsed.tasks)draftTasks.set({...parsed.tasks,...draftTasks()});
      draftsReady.set(true);
    });
    if(mobile && projectsReady())pruneDrafts(repos());
    if(draftSavePending)writeDraftsNow();
  }
  const pickers=signal<Record<string,{controller:AbortController;status:string}>>({});
  const picking=computed(()=>!!pickers()[currentDraftKey()]);
  const pickStatus=computed(()=>pickers()[currentDraftKey()]?.status??'');
  const composerErrors=signal<Record<string,string>>({});
  const composerError=()=>composerErrors()[draftKey()]??'';
  function setComposerError(message:string,key=draftKey()){
    if((composerErrors()[key]??'')===message)return;
    const next={...composerErrors()};
    if(message)next[key]=message;else delete next[key];
    composerErrors.set(next);
  }
  const previewReads=signal<string[]>([]);
  const previewSeq=new Map<string,number>();
  const pickedOriginals=new Set<string>();
  function releaseDraftPreview(uri:string){
    pickedOriginals.delete(uri);
    releasePreviewUrl(uri);
  }
  const messagePreviews=signal<Record<string,string>>({});
  const messagePreviewReads=signal<string[]>([]);
  const messagePreviewErrors=signal<Record<string,string>>({});
  const messagePreviewSeq=new Map<string,number>();
  const messagePathsByRoot=new Map<string,Map<string,number>>();
  const messagePathRootCounts=new Map<string,number>();
  const fullPreviewReleases=new Set<()=>void>();
  function clearScopedMessagePreviews(){
    const relEvicted=new Set<string>();
    for(const key of Object.keys(untracked(messagePreviews)))if(isScopedRelativePreviewKey(key))relEvicted.add(key);
    for(const key of untracked(messagePreviewReads))if(isScopedRelativePreviewKey(key))relEvicted.add(key);
    for(const key of Object.keys(untracked(messagePreviewErrors)))if(isScopedRelativePreviewKey(key))relEvicted.add(key);
    if(relEvicted.size)evictMessagePreviews(relEvicted);
    if(Object.keys(untracked(messagePreviewErrors)).length)messagePreviewErrors.set({});
  }
  function previewScope(override?:MessagePreviewScope,tracked=false):MessagePreviewScope{
    return resolveMessagePreviewScope(
      override,
      tracked?activeRepo():untracked(activeRepo),
      tracked?requirement():untracked(requirement)
    );
  }
  function resolvePreviewKey(filePath:string,scope?:MessagePreviewScope,tracked=false):string{
    if(!filePath || !isRelativePathLike(filePath))return filePath;
    return messagePreviewCacheKey(filePath,previewScope(scope,tracked));
  }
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

  const refreshing=new Map<string,Promise<void>>();
  const restoredDrafts=restoreDrafts();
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
    if(closed || !repos().includes(topic) || pushTimers.has(topic))return;
    const timer=setTimeout(()=>{
      if(pushTimers.get(topic)!==timer)return;
      pushTimers.delete(topic);
      if(closed)return;
      if((inFlightWrites.get(topic)??0)>0){
        skippedInFlightPush.add(topic);
        return;
      }
      void refresh(topic);
    },pushRefreshDelayMs);
    pushTimers.set(topic,timer);
  }
  function snapshotCursor(snap:RepoSnapshot|undefined,root?:string){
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
      const light=store.lightweightSnapshot(machineId,root) as RepoSnapshot|null;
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
  const retries=new Map<string,CoordinatorRetry>();
  let navigation=0;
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

  async function runAction(item:WorkItem,fn:()=>Promise<void>,onError=(message:string)=>setStatus(message)){
    const control=isControlAction(item.action);
    if(options.readOnly?.() || working().some(w=>sameWork(w,item)) || (!control && busy(item.root,item.id)))return false;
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

  function storeSnapshot(root:string,next:RepoSnapshot,syncNative=false){
    if(closed || ((mobile || isRemotePeer) && !repos().includes(root)))return;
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
    const activeRid=requirement();
    const activeNextReq=root===activeRepo() && activeRid
      ? next.requirements.find(r=>r.id===activeRid)
      : undefined;
    const closeHiddenInspector=!!activeNextReq?.readOnly
      && !next.tasks.some(t=>t.requirement===activeRid)
      && !(next.boardPosts??[]).some(p=>p.requirement===activeRid)
      && !!activeInspector() && activeInspector()?.kind!=='source';
    batch(()=>{
      snapshots.set({...snapshots(),[root]:next});
      if(closeHiddenInspector)closeInspector();
      if(remainingAnswers)answeredQuestions.set(remainingAnswers);
      if(removedReqIds){
        pruneCandidateUiStates(removedReqIds);
        evictScopedMessagePreviewsForRequirements(root,removedReqIds);
      }
      if(mobile && prev?.messages!==next.messages)updateMessagePreviewPaths(root,prev?.messages,next.messages);
    });
  }

  function patchStoredSnapshot(root:string,patch:(snap:RepoSnapshot)=>RepoSnapshot){
    if(closed || ((mobile || isRemotePeer) && !repos().includes(root)))return;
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
        const light=store.lightweightSnapshot(machineId,root) as RepoSnapshot|null;
        storeSnapshot(root,light??patch(cur));
        return;
      }
    }
    storeSnapshot(root,patch(cur));
  }

  const repoReads=new Map<string,{gen:number;read:Promise<RepoSnapshot>}>();
  let mobileSynced=new Set<string>();
  const loadingRoots=signal<string[]>([]);
  function loadRepoMeta(dir:string,listedOnly=true){
    if(!listedOnly)return readRepoMeta(dir,false);
    const pending=repoReads.get(dir);
    if(pending && (!mobile || pending.gen===connectionGen))return pending.read;
    const read:Promise<RepoSnapshot>=readRepoMeta(dir,true).finally(()=>{
      if(repoReads.get(dir)?.read!==read)return;
      repoReads.delete(dir);
      loadingRoots.set([...repoReads.keys()]);
    });
    repoReads.set(dir,{gen:connectionGen,read});
    loadingRoots.set([...repoReads.keys()]);
    return read;
  }
  async function readRepoMeta(dir:string,listedOnly:boolean){
    const gen=connectionGen;
    const synced=mobile && !networkOffline()?mobileSynced:null;
    const prev=snapshots()[dir];
    const response=await request<RepoSnapshotResponse>('/open',{path:dir,listedOnly,...snapshotCursor(prev,dir)});
    const responseRoot=!('unchanged' in response && response.unchanged)
      ? (response as Partial<RepoSnapshot>).project?.root
      : undefined;
    const targetRoot=responseRoot || prev?.project?.root || dir;
    if(closed || (listedOnly && !repos().includes(targetRoot))){
      const fallback=applyRepoSnapshotResponse(snapshots()[dir]??prev,response);
      if(!fallback)throw new Error('仓库状态不完整，请刷新重试');
      return fallback;
    }
    const existingTarget=snapshots()[targetRoot];
    if(mobile && gen!==connectionGen && existingTarget)return existingTarget;
    const next=ingestRepoSnapshot(targetRoot,response,existingTarget??prev,!listedOnly);
    if(!next)throw new Error('仓库状态不完整，请刷新重试');
    const root=next.project.root;
    if(closed || (listedOnly && !repos().includes(root)))return next;
    if(mobile && gen!==connectionGen && snapshots()[root])return snapshots()[root];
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
    const visit=++navigation;
    const next=await loadRepoMeta(trimmed,false);
    if(closed || navigation!==visit)return;
    const root=next.project.root;
    const list=await request<string[]>('/projects',{});
    if(closed || navigation!==visit || !list.includes(root))return;
    const targetReq=next.requirements.at(-1)?.id || '';
    batch(()=>{
      repos.set(list);
      expandedRepos.set({...expandedRepos(),[root]:true});
      activeRepo.set(root);
      requirement.set(targetReq);
      clearScopedMessagePreviews();
      if(!targetReq)newRequirementSeq.update(n=>n+1);
      diffExpanded.set(false);
      diffFilePickerOpen.set(false);
      inspectorStack.set([]);
      setStatus('');
      deliveryError.set(null);
      addRepoOpen.set(false);
      addRepoError.set('');
      options.onActivate?.();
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

  function pruneDrafts(roots:string[]){
    if(options.readOnly?.())return;
    const keys=Object.keys({...drafts(),...draftFiles(),...draftCodeRefs(),...draftTasks()});
    if(!keys.length)return;
    const listed=new Set(roots);
    const obsolete=keys.filter(key=>!listed.has(JSON.parse(key)[0]));
    if(!obsolete.length)return;
    const text={...drafts()},files={...draftFiles()},refs={...draftCodeRefs()},tasks={...draftTasks()};
    for(const key of obsolete){delete text[key];delete files[key];delete refs[key];delete tasks[key];discussionRetries.delete(key);}
    batch(()=>{drafts.set(text);draftFiles.set(files);draftCodeRefs.set(refs);draftTasks.set(tasks);pruneDraftPreviews();});
    persistDrafts(true);
  }
  function updateRepoList(nextList:string[],initializePrimary=false){
    const prevRepos=repos();
    const prevSnapshots=snapshots();
    const prevExpanded=expandedRepos();
    const reposChanged=prevRepos.length!==nextList.length || prevRepos.some((root,i)=>root!==nextList[i]);
    if(mobile && reposChanged)pruneDrafts(nextList);
    let nextSnapshots:Record<string,RepoSnapshot>|undefined;
    let nextExpanded:Record<string,boolean>|undefined;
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
    if(wasActive)navigation++;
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
    if(reposChanged || nextSnapshots || nextExpanded || clearWorkspaces || wasActive || initPrimary){
      batch(()=>{
        if(reposChanged)repos.set(nextList);
        if(nextSnapshots)snapshots.set(nextSnapshots);
        if(nextExpanded)expandedRepos.set(nextExpanded);
        if(removedRoots.length){
          if(removedReqIds)pruneCandidateUiStates(removedReqIds);
          if(mobile){
            for(const root of removedRoots)updateMessagePreviewPaths(root);
            evictScopedMessagePreviewsForRoots(removedRoots);
          }else pruneMessagePreviews();
        }
        if(clearWorkspaces)workspacesRepo.set('');
        if(wasActive){
          activeRepo.set(fallback);
          const fallbackSnap=fallback?currentSnapshots[fallback]:undefined;
          requirement.set(fallbackSnap?.requirements.at(-1)?.id || '');
          clearScopedMessagePreviews();
          diffExpanded.set(false);
          diffFilePickerOpen.set(false);
          inspectorStack.set([]);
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
      if(options.confirm){
        const answer=await options.confirm({
          title:'从列表移除仓库？',
          description:root+'\n保留文件和会话。将关闭该仓库的终端，并停止对该仓库的远程访问。',
          actions:[{id:'cancel',label:'取消',role:'cancel'},{id:'ok',label:'移除',role:'destructive'}]
        });
        if(closed || answer.action!=='ok' || readOnly())return;
      }
      const list=await request<string[]>('/projects/remove',{root});
      if(!closed)updateRepoList(list);
    });
  }

  function toggleRepoExpanded(root:string){
    const nextOpen=!expandedRepos()[root];
    expandedRepos.set({...expandedRepos(),[root]:nextOpen});
    if(nextOpen && !snapshots()[root]){
      void loadRepoMeta(root).catch(e=>setStatus(formatAccessError(e)));
    }
  }

  async function selectRequirement(root:string,rid:string,tokens?:string[]){
    if(mobile || isRemotePeer){
      await restoreRepos;
      if(!repos().includes(root)){setStatus('当前 PC 找不到仓库，可能已移除');return;}
    }
    const cached=mobile && networkOffline() && snapshots()[root];
    const needsLoad=!cached && (repoReads.has(root) || !snapshots()[root] || activeRepo()!==root);
    return activateRequirement(root,rid,needsLoad,tokens);
  }

  async function activateRequirement(root:string,rid:string,needsLoad:boolean,tokens:string[]=[]){
    const visit=++navigation;
    batch(()=>{
      activeRepo.set(root);
      expandedRepos.set({...expandedRepos(),[root]:true});
      requirement.set(rid);
      clearScopedMessagePreviews();
      messageSearch.set(tokens);
      if(!rid)newRequirementSeq.update(n=>n+1);
      diffExpanded.set(false);
      diffFilePickerOpen.set(false);
      inspectorStack.set([]);
      setStatus('');
      deliveryError.set(null);
      options.onActivate?.();
    });
    if(needsLoad){
      try{await loadRepoMeta(root);}
      catch(e){if(visit===navigation)setStatus(formatAccessError(e));return;}
    }
    if(closed || visit!==navigation || activeRepo()!==root || requirement()!==rid)return;
    void persistLastRepo(root);
  }

  async function openNotification(root:string,rid:string,current:()=>boolean){
    await restoreRepos;
    if(closed || !current())return;
    const offline=mobile && networkOffline();
    const sync=mobile && !offline && refreshing.get('*');
    const preview=sync && snapshots()[root]?.requirements.some(item=>item.id===rid)
      ?activateRequirement(root,rid,false):undefined;
    const visit=navigation;
    if(sync)await Promise.all([sync,preview]);
    else if(!offline){
      const list=await request<string[]>('/projects',{});
      if(closed || !current())return;
      updateRepoList(list);
    }
    if(closed || !current())return;
    if(!repos().includes(root))throw Error('当前 PC 找不到仓库，可能已移除');
    const cached=offline || (sync && mobileSynced.has(root));
    const next=(cached && snapshots()[root]) || await loadRepoMeta(root);
    if(closed || !current())return;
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
      void loadRepoMeta(root).catch(e=>{if(workspacesRepo()===root)workspacesError.set(formatAccessError(e));});
    }
  }

  function closeWorkspaces(){
    workspacesError.set('');
    workspacesRepo.set('');
  }

  function openInspector(item:RepoInspectorItem,options?:{push?:boolean;replace?:boolean}){
    if(!canInspectTasks() && item.kind!=='source')return;
    batch(()=>{
      diffFilePickerOpen.set(false);
      inspectorAnimatedSeq.update(n=>n+1);
      inspectorStack.update(stack=>{
        if(options?.push && stack.length){
          const top=stack.at(-1)!;
          if(top.kind===item.kind && top.task===item.task && top.file===item.file && top.line===item.line && (top.side??'new')===(item.side??'new') && top.postId===item.postId)return stack;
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
        const gen=connectionGen;
        void loadRepoMeta(root).catch(e=>{
          if(closed || activeRepo()!==root)return;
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
    if(current && current.kind!=='source')closeInspector();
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

  function toggleSourceInspector(file?:string){
    if(file){
      openInspector({kind:'source',file});
      return;
    }
    if(activeInspector()?.kind==='source')closeInspector();
    else openInspector({kind:'source'});
  }

  const dirty=new Set<string>();
  const yieldTimers=new Set<ReturnType<typeof setTimeout>>();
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
    if(!closed && synced===mobileSynced && gen===connectionGen && !networkOffline() && !synced.has(root)){
      await refresh(root);
    }
  }
  async function refreshMobileSecondary(roots:string[],gen:number,synced:Set<string>){
    for(const root of roots){
      await yieldMacrotask();
      if(closed || synced!==mobileSynced || gen!==connectionGen || networkOffline())return;
      if(!repos().includes(root) || !expandedRepos()[root])continue;
      await refreshMobileRoot(root,gen,synced);
    }
  }
  let restoreSettled=false;
  let restoreProjectsGen:number|null=null;
  function refresh(topic='*'):Promise<void>{
    clearPushTimer(topic);
    if(closed || (topic!=='*' && !repos().includes(topic)))return Promise.resolve();
    dirty.add(topic);
    const activeRun=refreshing.get(topic);
    if(activeRun)return activeRun;
    let settled=false;
    const run=(async()=>{
      let gen=connectionGen;
      try{
        while(!closed && dirty.delete(topic)){
          clearPushTimer(topic);
          if(topic==='*'){
            // Include reads started by navigation or a push while /projects is pending.
            if(mobile)mobileSynced=new Set();
            const synced=mobileSynced;
            const waitedForRestore=!restoreSettled;
            await restoreRepos;
            if(closed)return;
            gen=connectionGen;
            let list:string[];
            if(mobile && waitedForRestore && restoreProjectsGen===gen && !networkOffline()){
              restoreProjectsGen=null;
              list=repos();
            }else{
              if(mobile)dirty.delete('*');
              list=await request<string[]>('/projects',{});
              if(closed)return;
              if(mobile && gen!==connectionGen)continue;
              updateRepoList(list,true);
            }
            if(!networkOffline())clearConnectionStatus();
            if(mobile){
              const active=activeRepo();
              if(active)await refreshMobileRoot(active,gen,synced);
              if(!closed && gen===connectionGen && !networkOffline() && !dirty.has('*')){
                projectsReady.set(true);
                const secondary=repos().filter(root=>root!==active && expandedRepos()[root] && !synced.has(root));
                if(secondary.length)void refreshMobileSecondary(secondary,gen,synced);
              }
            }else{
              for(const root of list)void refresh(root);
            }
          }else{
            gen=connectionGen;
            const prev=snapshots()[topic];
            if(prev){
              const synced=mobile && !networkOffline()?mobileSynced:null;
              const response=await request<RepoSnapshotResponse>('/snapshot',{root:topic,...snapshotCursor(prev,topic)});
              if(!closed && repos().includes(topic) && (!mobile || gen===connectionGen)){
                const next=ingestRepoSnapshot(topic,response,snapshots()[topic]??prev);
                if(next)synced?.add(topic);
                batch(()=>{
                  if(next)storeSnapshot(topic,next);
                  if(topic===activeRepo() && !networkOffline())clearConnectionStatus();
                });
              }
            }else{
              const next=await loadRepoMeta(topic);
              if(!closed && repos().includes(topic) && (!mobile || gen===connectionGen)){
                batch(()=>{
                  storeSnapshot(topic,next);
                  if(topic===activeRepo() && !networkOffline())clearConnectionStatus();
                });
              }
            }
          }
        }
      }catch(e){
        if(!closed && (topic==='*' || topic===activeRepo())){
          const message=formatAccessError(e);
          if(isStaleMobileDisconnect(gen,e,message))return;
          batch(()=>{
            disconnected.set(true);
            if(!mobile || (!networkOffline() && !isDisconnectError(e,message))){
              statusFromDisconnect=true;
              status.set(message);
            }
          });
        }
      }finally{
        settled=true;
        refreshing.delete(topic);
        if(dirty.has(topic) && !closed)void refresh(topic);
      }
    })();
    if(!settled)refreshing.set(topic,run);
    return run;
  }
  let restoreGen=connectionGen;
  // Restore saved repositories on boot and enter the primary available repository automatically
  const restoreRepos=Promise.all([
    mobile || isRemotePeer?null:storage.getItem('repositories'),
    storage.getItem('lastRepository').catch(()=>null).then(last=>{
      if(savedLastRepo===undefined)savedLastRepo=last;
      return last;
    })
  ]).then(async([rawList,last])=>{
    const projectsGen=connectionGen;
    const projectsOnline=!networkOffline();
    restoreGen=projectsGen;
    const previous:unknown=rawList?JSON.parse(rawList):[];
    if(!Array.isArray(previous))throw new Error('本地仓库列表格式有误，请重新添加仓库');
    const list=mobile || isRemotePeer?await request<string[]>('/projects',{}):await request<string[]>('/projects/migrate',{repositories:previous.filter(x=>typeof x==='string')});
    if(rawList!=null)await storage.removeItem('repositories').catch(()=>{});
    if(closed || navigation)return;
    if(mobile){await restoredDrafts;if(closed)return;pruneDrafts(list);}
    if(mobile && projectsOnline && !networkOffline() && projectsGen===connectionGen){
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
    if(closed)return;
    const message=formatAccessError(e);
    if(isStaleMobileDisconnect(restoreGen,e,message))return;
    if((mobile || isRemotePeer) && (networkOffline() || isDisconnectError(e,message))){
      disconnected.set(true);
      return;
    }
    if(isDisconnectError(e,message)){
      batch(()=>{
        disconnected.set(true);
        statusFromDisconnect=true;
        status.set(message);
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
  function dispose(){
    if(closed)return;
    closed=true;
    projectionSeq++;
    for(const timer of pushTimers.values())clearTimeout(timer);
    pushTimers.clear();
    if(draftRetryTimer!==undefined)clearTimeout(draftRetryTimer);
    optionsLifetime.abort();
    predictConfig.dispose();
    paste.dispose();
    boardAttachments.dispose();
    if(codeRefHighlightTimer!==undefined){
      clearTimeout(codeRefHighlightTimer);
      codeRefHighlightTimer=undefined;
    }
    if(draftSaveTimer)writeDraftsNow();
    for(const timer of yieldTimers)clearTimeout(timer);
    yieldTimers.clear();
    for(const picker of Object.values(untracked(pickers)))picker.controller.abort();
    Object.values(untracked(imagePreviews)).forEach(releaseDraftPreview);
    Object.values(untracked(messagePreviews)).forEach(releasePreviewUrl);
    for(const release of Array.from(fullPreviewReleases))release();
    fullPreviewReleases.clear();
    candidateCardUi.clear();
    candidateReviewUi.clear();
    unsubscribe?.();
    fullProjectedRoots.clear();
    if(ownedSnapshotStore){
      ownedSnapshotStore.dispose();
      ownedSnapshotStore=null;
    }
  }
  cleanup(dispose);

  if(!mobile){
    effect(()=>{
      if(closed)return;
      void (federation?.isActiveMachine?.()??true);
      void activeRepo();
      void workspacesRepo();
      if(!isSnapshotStoreUsable())return;
      const seq=++projectionSeq;
      queueMicrotask(()=>{
        if(seq!==projectionSeq || closed || !isSnapshotStoreUsable())return;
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
            const light=currentSnapshotStore().lightweightSnapshot(machineId,root) as RepoSnapshot|null;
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
  const sessionReadOnly=computed(()=>requirement()?!!selectedRequirement()?.readOnly:!!draftReadOnly()[activeRepo()]);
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
  const messages=computed(()=>pending()[draftKey()]??savedMessages());
  const queuedMessages=computed<QueuedNativeMessage[]>(()=>{
    if(!requirement() || !sessionReadOnly())return EMPTY_QUEUED_MESSAGES;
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
  const sessionBoardPosts=computed(()=>{
    const rid=requirement();
    if(!rid)return [] as BoardPost[];
    return (snapshotBoardPosts()??[]).filter(p=>p.requirement===rid);
  });
  const hasSessionTasks=computed(()=>sessionTasks().length>0);
  const hasSessionBoardPosts=computed(()=>sessionBoardPosts().length>0);
  const canInspectTasks=computed(()=>!sessionReadOnly() || hasSessionTasks() || hasSessionBoardPosts());
  const sessionAttention=computed(()=>getSessionBoardAttention(selectedRequirement(),sessionTasks(),sessionBoardPosts(),messages()));
  const modeIdleStates=new Set(['draft','paused','stopped','completed','merged','applied','artifact_ready','failed','inspect']);
  const deliveredExecStates=new Set(['merged','applied','completed']);
  const modeBlockReason=computed(()=>{
    if(!requirement())return '';
    const req=selectedRequirement();
    if(!req)return '会话状态加载中，暂不可切换';
    const exec=req.executionState??req.state;
    if(req.state==='planning' || exec==='planning' || req.interrupting || messages().some(m=>!!m.analysisState)){
      return '正在分析回复中，请等待完成后再切换';
    }
    if(req.readOnly && (queuedMessages().length>0 || (req.queuedMessages?.length??0)>0)){
      return '当前有待发送队列消息，请先处理后再切换';
    }
    if(req.plan!=null || req.state==='ready' || exec==='ready'){
      return '当前有待确认计划，请先处理后再切换';
    }
    if(enabledSessionTasks().some(t=>isTaskActive(t.state))){
      return '仍有任务在运行、等待或休眠中，请等待完成或停止后再切换';
    }
    if(req.candidateRun || !modeIdleStates.has(req.state) || !modeIdleStates.has(exec)){
      return '仅会话空闲时可切换模式';
    }
    return '';
  });
  const modeLocked=computed(()=>!!modeBlockReason());
  function sessionModeError(enabled?:boolean){
    if(modeLocked())return modeBlockReason();
    const req=selectedRequirement();
    const target=enabled??!sessionReadOnly();
    if(target && req){
      const exec=req.executionState??req.state;
      if(!!req.candidate && !deliveredExecStates.has(exec)){
        return '当前存在未交付候选，请先合并或应用后再切回原生对话';
      }
    }
    return '';
  }
  const questionKey=computed(()=>{
    const q=selectedRequirement()?.question;
    if(!q)return '';
    if(q.mergeCandidate)return JSON.stringify([draftKey(),q.mergeCandidate,q.rev]);
    // User messages and delivery updates don't start a new question round.
    const rows=savedMessages();
    const index=rows.findLastIndex(m=>(m.role==='lead' || m.role==='assistant') && (m.targetTaskId??null)===(q.targetTaskId??null));
    const source=q.sourceMessages??rows[index]?.id??index;
    return JSON.stringify([draftKey(),source,q.targetTaskId,q.rev,q.prompt,q.mode,q.options,q.recommendedIndex,q.recommendation]);
  });
  const activeQuestion=computed(()=>{
    const q=selectedRequirement()?.question??null;
    if(q?.mergeCandidate && sessionReadOnly())return null;
    if(!q || q.mergeCandidate)return q;
    return discussing() || answeredQuestions()[draftKey()]===questionKey()?null:q;
  });

  const isDeliveryAction=(name:string)=>['merge','apply','rebase','resolve','simplify','test-and-merge','skip-test-and-merge'].includes(name);

  // Actions
  function submitFindings(target:CandidateReviewTarget,findingIds:readonly string[]){
    if(sessionReadOnly())return Promise.resolve(false);
    const sortedIds=[...findingIds].sort();
    if(!sortedIds.length)return Promise.resolve(false);
    const key=draftKey();
    return runAction({action:'submit-findings',root:activeRepo(),id:requirement()},async()=>{
      const current=repo();
      if(!current)throw new Error('请先打开仓库');
      const rid=requirement(),visit=navigation;
      if(current.root!==target.root || rid!==target.requirement)throw new Error('候选已切换，请在当前卡片上操作');
      const snap=snapshot();
      const snapReq=rid?snap?.requirements.find(r=>r.id===rid):undefined;
      const payload={...target,findingIds:sortedIds};
      const fingerprint=JSON.stringify(payload);
      const submission=snapReq?.candidateReview?.submission??null;
      const retryKey=JSON.stringify([key,'submit-findings',submission?.status==='failed'?submission.sourceMessage:null]);
      let retry=retries.get(retryKey);
      if(retry?.body!==fingerprint){
        retry={body:fingerprint,id:newId(),rev:target.expectedRev,messageCount:0,cursor:snapshotCursor(snap??undefined,current.root)};
        retries.set(retryKey,retry);
      }
      let next:RepoSnapshot;
      let nextReq=rid;
      try{
        const result=await requestCoordinatorSnapshot<RepoSnapshotResponse & {requirement?:string;submission?:'submitted'|'alreadySubmitted'}>(
          current.root,{...payload,...retry.cursor,id:retry.id},snap??undefined,'/review/submit'
        );
        next=result.snapshot;
        nextReq=result.response.requirement??rid;
        if(!result.response.submission)throw new Error('未收到协调员响应，请重试提交');
        const message=result.response.submission==='alreadySubmitted'
          ? '这些问题已提交给协调员'
          : `已将 ${sortedIds.length} 个问题提交给协调员`;
        notify(message,'success');
      }catch(e){
        const errText=formatAccessError(e);
        if(optimisticConflictPattern.test(errText)){
          retries.delete(retryKey);
        }
        await refresh(current.root);
        throw e;
      }
      retries.delete(retryKey);
      batch(()=>{
        storeSnapshot(current.root,next);
        if(visit!==navigation || activeRepo()!==current.root || requirement()!==rid)return;
        if(nextReq!==rid)diffFilePickerOpen.set(false);
        requirement.set(nextReq);
        setStatus('');
        deliveryError.set(null);
      });
    },message=>{
      if(key===draftKey())setStatus(message);
      else notify(message,'danger');
    });
  }

  function sendCoordinator(actionName:string,text:string,task?:string,attachments?:string[],candidate?:string){
    return coordinatorAction(actionName,text,{task,attachments,candidate});
  }
  function sendDiscussion(text:string,attachments:string[],questionTaskId?:string|null,mode?:NativeDiscussMode){
    if(!sessionReadOnly() && questionTaskId && draftTasks()[draftKey()]?.id!==questionTaskId){
      const task=sessionTasksById().get(questionTaskId);
      setDraftTask(questionTaskId,task?getTaskSpec(task).title:questionTaskId);
    }
    return coordinatorAction('discuss',text,{attachments,mode});
  }
  function confirmDiscussion(discussionMessage:number,start:boolean){
    return coordinatorAction(start?'start':'confirm-discussion','',{discussionMessage});
  }
  function planDiscussion(discussionMessage:number){
    return coordinatorAction('plan-discussion','',{discussionMessage});
  }
  const readOnlyBlockedActions=new Set([
    'verify','continue-verification','new-task-session','retry','start','resume','pause','stop','stop-task','review','stop-review','confirm-discussion','plan-discussion','rollback-direct-task','promote-direct'
  ]);
  function coordinatorAction(actionName:string,text:string,{task,attachments,candidate,discussionMessage,mode}:{
    task?:string;attachments?:string[];candidate?:string;discussionMessage?:number;mode?:NativeDiscussMode
  }){
    const isDelivery=isDeliveryAction(actionName);
    if(sessionReadOnly() && (isDelivery || readOnlyBlockedActions.has(actionName)))return Promise.resolve(false);
    const isDiscuss=actionName==='discuss';
    const key=draftKey();
    const sentTask=isDiscuss && !sessionReadOnly()?draftTasks()[key]:undefined;
    let optimisticQueuedId='';
    let optimisticInterruptKey='';
    return runAction({action:actionName,root:activeRepo(),id:requirement(),task},async()=>{
      if(isDelivery)deliveryError.set(null);
      const current=repo();
      if(!current)throw new Error('请先打开仓库');
      const rid=requirement(),visit=navigation;
      const snap=snapshot();
      const snapReq=rid?snap?.requirements.find(r=>r.id===rid):undefined;
      const selected=snapReq;
      if(actionName==='stop' && selected?.candidateRun){
        await request('/coordinator',{root:current.root,requirement:rid,action:'stop-candidate',run:selected.candidateRun});
        const latest=snapshots()[current.root];
        if(latest?.requirements.some(r=>r.candidateRun===selected.candidateRun)){
          acceptedStops.add(selected.candidateRun);
          patchStoredSnapshot(current.root,snap=>({
            ...snap,
            requirements:snap.requirements.map(r=>r.candidateRun===selected.candidateRun?{...r,stopping:true}:r)
          }));
        }
        void refresh(current.root);
        return;
      }
      const useExpectedRev=!!rid && snapReq?.rev!==undefined && !['stop','stop-analysis','stop-task','stop-review','pause'].includes(actionName);
      const newDiscussion=isDiscuss && !rid;
      const readOnlyMode=isDiscuss && sessionReadOnly();
      const discussMode:NativeDiscussMode|undefined=isDiscuss && readOnlyMode?mode:undefined;
      const nativeLive=isDiscuss && readOnlyMode && !!rid && (snapReq?.state==='planning' || !!snapReq?.interrupting);
      const optimisticQueue=nativeLive && discussMode!=='interrupt';
      const optimisticInterrupt=nativeLive && discussMode==='interrupt';
      const wireAttachments=attachments?.length
        ? attachments.map(p=>isReusableRepoFile(p)?canonicalRepoFilePath(p):p)
        : undefined;
      const agentDraft=isDiscuss?agentDrafts()[key]:undefined;
      const wireAgents=newDiscussion
        ? (readOnlyMode?{lead:(agentDraft?.selection??defaultAgents).lead,worker:null}:(agentDraft?.selection??defaultAgents))
        : agentDraft?.selection;
      const draftReviewerConfig=newDiscussion && !readOnlyMode
        ? normalizeAgentConfig(draftReviewerConfigs()[current.root])
        : null;
      const body={
        root:current.root,
        requirement:rid||undefined,
        rev:selected?.rev,
        ...(useExpectedRev?{expectedRev:snapReq!.rev}:{}),
        ...(['merge','apply','simplify','test-and-merge','skip-test-and-merge','stop-review'].includes(actionName) && selected?.candidateReview
          ?{candidateVersion:selected.candidateReview.version}:{}),
        ...(actionName==='stop-analysis'?{analysis:selected?.analysis}:{}),
        ...(actionName==='skip-test-and-merge'?{candidate}:{}),
        ...(actionName==='test-and-merge'?{candidate:selected?.question?.mergeCandidate,command:text}:{}),
        ...(['simplify','review'].includes(actionName)?{candidate:selected?.candidate}:{}),
        ...(['merge','apply'].includes(actionName) && (selected?.candidate || selected?.question?.mergeCandidate)?{candidate:selected?.candidate || selected?.question?.mergeCandidate}:{}),
        ...(['stop-task','retry','new-task-session'].includes(actionName)?{attempt:(task?(sessionTasksById().get(task)??snap?.tasks.find(row=>row.id===task)):undefined)?.current_attempt}:{}),
        ...(wireAgents?{agents:wireAgents}:{}),
        ...(rid && agentDraft?{expectedAgents:agentDraft.expectedAgents}:{}),
        ...(isDiscuss && (readOnlyMode || snapReq?.readOnly!==undefined)?{readOnly:readOnlyMode}:{}),
        ...(discussMode?{mode:discussMode}:{}),
        ...(newDiscussion?{
          ...(!readOnlyMode && reviewerEnabled()?{reviewerEnabled:true}:{}),
          ...(draftReviewerConfig?{reviewerConfig:draftReviewerConfig}:{})
        }:{}),
        action:actionName,
        ...(sentTask?{targetTaskId:sentTask.id}:{}),
        discussionMessage,
        text:actionName==='test-and-merge'?undefined:text,
        attachments:wireAttachments,
        task
      };
      // A lost receipt can be retried after analysis advances the session revision.
      const fingerprint=JSON.stringify(isDiscuss?{...body,rev:undefined,expectedRev:undefined}:body);
      const attempts=isDiscuss?discussionRetries:retries;
      const retryKey=isDiscuss?key:JSON.stringify([key,actionName,task]);
      const priorMessages=isDiscuss?savedMessages():[];
      const question=isDiscuss?activeQuestion():null;
      const answering=question && !question.mergeCandidate && (!sentTask || sentTask.id===question.targetTaskId)?questionKey():'';
      let retry=attempts.get(retryKey);
      if(retry?.body!==fingerprint){
        retry={body:fingerprint,id:newId(),rev:body.rev,messageCount:priorMessages.length,cursor:snapshotCursor(snap??undefined,current.root)};
        attempts.set(retryKey,retry);
      }
      if(isDiscuss){
        const parsedAttachments:RepoMessageAttachment[]=(attachments??[]).map(path=>{
          const name=draftAttachmentName(path);
          const bytes=draftAttachmentBytes(path);
          const mime=isDraftImageAttachment(path) && !isImageFilename(name)?'image/*':undefined;
          return {
            path,
            name,
            ...(mime?{mime}:{}),
            ...(Number.isFinite(bytes) && bytes>=0?{bytes}:{})
          };
        });
        if(optimisticQueue){
          const queuedItem:QueuedNativeMessage={
            id:nextOptimisticQueueId--,
            clientId:retry.id,
            content:text,
            attachments:JSON.stringify(parsedAttachments),
            parsedAttachments,
            createdAt:Date.now()
          };
          optimisticQueuedId=retry.id;
          pendingQueued.set({...untracked(pendingQueued),[key]:[...(untracked(pendingQueued)[key]??[]),queuedItem]});
          setComposerError('',key);
        }else if(optimisticInterrupt){
          optimisticInterruptKey=key;
          setInterruptingPending(key,1);
          setComposerError('',key);
        }else{
          const message:RepoMessage={clientId:retry.id,requirement:rid,role:'user',content:text,createdAt:Date.now(),analysisState:'queued',
            ...(sentTask?{targetTaskId:sentTask.id}:{}),
            attachments:JSON.stringify(parsedAttachments),parsedAttachments};
          // A pushed snapshot can already contain this send before its receipt arrives.
          const messages=priorMessages.slice(0,retry.messageCount);
          messages.push(message);
          pending.set({...pending(),[key]:messages});
          setComposerError('',key);
        }
      }
      let next:RepoSnapshot;
      let nextReq=rid;
      try{
        const result=await requestCoordinatorSnapshot<RepoSnapshotResponse & {requirement?:string}>(
          current.root,{...body,rev:retry.rev,...(useExpectedRev && retry.rev!==undefined?{expectedRev:retry.rev}:{}),...retry.cursor,id:retry.id},snap??undefined
        );
        next=result.snapshot;
        nextReq=result.response.requirement??rid;
      }catch(e){
        const errText=formatAccessError(e);
        const conflict=optimisticConflictPattern.test(errText);
        if(conflict){
          discussionRetries.delete(key);
          retries.delete(retryKey);
        }else if(isDiscuss && !drafts()[key]){
          discussionRetries.set(key,retry);
        }
        if(conflict)await refresh(current.root);
        if(isDelivery){
          const err=createDeliveryError(rid,actionName,e,errText);
          if(key===draftKey())deliveryError.set(err);
          else notify(parseDeliveryError(actionName,err.raw,err).title,'danger');
          return;
        }
        throw e;
      }
      attempts.delete(retryKey);
      batch(()=>{
        if(answering)answeredQuestions.set({...answeredQuestions(),[key]:answering});
        if(isDiscuss){
          if(optimisticQueuedId){
            clearPendingQueued(key,optimisticQueuedId);
            optimisticQueuedId='';
          }else if(optimisticInterruptKey){
            setInterruptingPending(optimisticInterruptKey,-1);
            optimisticInterruptKey='';
          }else{
            clearPending(key);
          }
        }
        if(sentTask && draftTasks()[key]===sentTask)removeDraftTask(key);
        if(newDiscussion && draftReadOnly()[current.root]!==undefined){
          const remaining={...draftReadOnly()};
          delete remaining[current.root];
          draftReadOnly.set(remaining);
        }
        if(newDiscussion && draftReviewers()[current.root]){
          const remaining={...draftReviewers()};
          delete remaining[current.root];
          draftReviewers.set(remaining);
        }
        if(newDiscussion && draftReviewerConfigs()[current.root]!==undefined){
          const remaining={...draftReviewerConfigs()};
          delete remaining[current.root];
          draftReviewerConfigs.set(remaining);
        }
        if(agentDraft && agentDraft===agentDrafts()[key]){
          const remaining={...agentDrafts()};
          delete remaining[key];
          agentDrafts.set(remaining);
        }
        storeSnapshot(current.root,next);
        if(visit!==navigation || activeRepo()!==current.root || requirement()!==rid)return;
        if(nextReq!==rid)diffFilePickerOpen.set(false);
        requirement.set(nextReq);
        if(next.requirements.find(r=>r.id===nextReq)?.readOnly
          && !next.tasks.some(t=>t.requirement===nextReq)
          && !(next.boardPosts??[]).some(p=>p.requirement===nextReq))closeNonSourceInspector();
        setStatus('');
        deliveryError.set(null);
      });
      if(actionName==='merge' && next.requirements.some(r=>r.id===nextReq && r.state==='merged'))notify('已合并候选提交到目标分支','success');
      else if(actionName==='apply')notify('已应用候选改动到工作区','success');
      else if(actionName==='rebase')notify('已开始基于目标分支最新提交重建候选');
      else if(actionName==='resolve')notify('已派发冲突解决任务');
    },message=>{
      if(isDiscuss)batch(()=>{
        if(optimisticQueuedId){
          clearPendingQueued(key,optimisticQueuedId,false);
          optimisticQueuedId='';
        }else if(optimisticInterruptKey){
          setInterruptingPending(optimisticInterruptKey,-1);
          optimisticInterruptKey='';
        }else{
          clearPending(key,false);
        }
        setComposerError(message,key);
      });
      else if(key===draftKey())setStatus(message);
      else notify(message,'danger');
    });
  }

  function applyRecalledDraft(key:string,recalled:RecalledNativeMessage){
    if(closed)return;
    const crossDevice=mobile || isRemotePeer;
    const items:RepoMessageAttachment[]=[];
    const seen=new Set<string>();
    for(const item of recalled.attachments??[]){
      if(!item?.path)continue;
      const canonical=canonicalRepoFilePath(item.path);
      if(seen.has(canonical))continue;
      seen.add(canonical);
      items.push(item);
    }
    const recalledFiles:string[]=[];
    const skipped:Array<{name:string;reason:string}>=[];
    for(const item of items){
      if(item.path.startsWith(mobileUploadPrefix)){
        if(parseMobileUploadRef(item.path)){
          recalledFiles.push(item.path);
        }else{
          const handle=item.path.slice(mobileUploadPrefix.length).split('/')[0];
          recalledFiles.push(handle?formatMobileUploadPath(handle,item.bytes??0,item.name||handle):item.path);
        }
        continue;
      }
      if(isReusableRepoFile(item.path)){
        recalledFiles.push(formatRepoFileDraftPath(item.path,item.name,item.bytes,item.mime));
        continue;
      }
      if(isBoardFilePath(canonicalAttachmentPath(item.path))){
        recalledFiles.push(item.path);
        continue;
      }
      if(crossDevice){
        skipped.push({name:item.name || draftAttachmentName(item.path),reason:'不可跨端回填'});
      }else{
        recalledFiles.push(item.path);
      }
    }
    const prevText=untracked(drafts)[key]??'';
    const recalledText=recalled.content??'';
    const nextText=prevText.trim()
      ? (recalledText.trim()?recalledText+'\n\n'+prevText:prevText)
      : recalledText;
    const prevFiles=untracked(draftFiles)[key]??[];
    const nextFiles=recalledFiles.length
      ? [...new Set([...recalledFiles,...prevFiles])].slice(0,16)
      : prevFiles;
    const seedPreviews:Record<string,string>={};
    const previewToLoad:string[]=[];
    const msgPrevs=untracked(messagePreviews);
    const imgPrevs=untracked(imagePreviews);
    for(const filePath of recalledFiles){
      if(!nextFiles.includes(filePath) || !isDraftImageAttachment(filePath))continue;
      const canonical=canonicalRepoFilePath(filePath);
      const existing=msgPrevs[canonical] ?? msgPrevs[filePath] ?? imgPrevs[filePath];
      if(existing && !existing.startsWith('blob:')){
        seedPreviews[filePath]=existing;
      }else{
        previewToLoad.push(filePath);
      }
    }
    batch(()=>{
      if(key===draftKey())fillDraftSeq++;
      discussionRetries.delete(key);
      drafts.set({...untracked(drafts),[key]:nextText});
      if(nextFiles!==prevFiles){
        const nextDraftFiles={...untracked(draftFiles)};
        if(nextFiles.length)nextDraftFiles[key]=nextFiles;
        else delete nextDraftFiles[key];
        draftFiles.set(nextDraftFiles);
      }
      setComposerError('',key);
      if(Object.keys(seedPreviews).length){
        imagePreviews.set({...untracked(imagePreviews),...seedPreviews});
      }
      pruneDraftPreviews();
      for(const filePath of previewToLoad){
        loadAttachmentPreview(filePath,false);
      }
    });
    persistDrafts(true);
    if(draftKey()===key)focusComposerAt?.(nextText.length);
    if(skipped.length){
      notify(formatSkippedAttachmentsToast(skipped,crossDevice),'warning');
    }
  }

  function promoteQueuedMessage(queueId:number):Promise<boolean>{
    const root=activeRepo(),rid=requirement(),selected=selectedRequirement();
    if(!root || !rid || !selected || !sessionReadOnly() || readOnly() || isDisconnected())return Promise.resolve(false);
    if(!Number.isSafeInteger(queueId) || queueId<=0)return Promise.resolve(false);
    const key=draftKey(),visit=navigation;
    let markedInterrupt=false;
    return runAction({action:'promote-queued',root,id:rid,task:String(queueId)},async()=>{
      const prev=snapshots()[root];
      const latestReq=prev?.requirements.find(r=>r.id===rid)??selected;
      if(latestReq.state==='planning' || !!latestReq.interrupting){
        markedInterrupt=true;
        setInterruptingPending(key,1);
      }
      try{
        const {snapshot:next}=await requestCoordinatorSnapshot<RepoSnapshotResponse & {requirement?:string}>(
          root,
          {root,requirement:rid,action:'promote-queued',queueId,id:newId(),...snapshotCursor(prev,root)},
          prev
        );
        batch(()=>{
          if(markedInterrupt){
            setInterruptingPending(key,-1);
            markedInterrupt=false;
          }
          storeSnapshot(root,next);
          if(visit===navigation && activeRepo()===root && requirement()===rid)setStatus('');
        });
      }catch(e){
        if(markedInterrupt){
          setInterruptingPending(key,-1);
          markedInterrupt=false;
        }
        void refresh(root);
        throw e;
      }
    },message=>{
      if(key===draftKey())setStatus(message);
      else notify(message,'danger');
    });
  }

  function recallQueuedMessage(queueId:number):Promise<boolean>{
    const root=activeRepo(),rid=requirement(),selected=selectedRequirement();
    if(!root || !rid || !selected || !sessionReadOnly() || readOnly() || isDisconnected())return Promise.resolve(false);
    if(!Number.isSafeInteger(queueId) || queueId<=0)return Promise.resolve(false);
    const key=draftKey(),visit=navigation;
    const fallbackItem=(selected.queuedMessages??[]).find(item=>item.id===queueId);
    return runAction({action:'recall-queued',root,id:rid,task:String(queueId)},async()=>{
      const prev=snapshots()[root];
      try{
        const {response,snapshot:next}=await requestCoordinatorSnapshot<RepoSnapshotResponse & {requirement?:string;recalled?:RecalledNativeMessage}>(
          root,
          {root,requirement:rid,action:'recall-queued',queueId,id:newId(),...snapshotCursor(prev,root)},
          prev
        );
        const recalled=response.recalled??(fallbackItem
          ? {id:fallbackItem.id,content:fallbackItem.content,attachments:getMessageAttachments(fallbackItem)}
          : undefined);
        batch(()=>{
          storeSnapshot(root,next);
          if(visit===navigation && activeRepo()===root && requirement()===rid)setStatus('');
        });
        if(recalled)applyRecalledDraft(key,recalled);
      }catch(e){
        void refresh(root);
        throw e;
      }
    },message=>{
      if(key===draftKey())setStatus(message);
      else notify(message,'danger');
    });
  }

  function deleteQueuedMessage(queueId:number):Promise<boolean>{
    const root=activeRepo(),rid=requirement(),selected=selectedRequirement();
    if(!root || !rid || !selected || !sessionReadOnly() || readOnly() || isDisconnected())return Promise.resolve(false);
    if(!Number.isSafeInteger(queueId) || queueId<=0)return Promise.resolve(false);
    const key=draftKey(),visit=navigation;
    return runAction({action:'delete-queued',root,id:rid,task:String(queueId)},async()=>{
      const prev=snapshots()[root];
      try{
        const {snapshot:next}=await requestCoordinatorSnapshot<RepoSnapshotResponse & {requirement?:string}>(
          root,
          {root,requirement:rid,action:'delete-queued',queueId,id:newId(),...snapshotCursor(prev,root)},
          prev
        );
        batch(()=>{
          storeSnapshot(root,next);
          if(visit===navigation && activeRepo()===root && requirement()===rid)setStatus('');
        });
      }catch(e){
        void refresh(root);
        throw e;
      }
    },message=>{
      if(key===draftKey())setStatus(message);
      else notify(message,'danger');
    });
  }

  function sameBoardPostAttachments(a:BoardPost['attachments'],b:BoardPost['attachments']):boolean{
    if(a===b)return true;
    const la=a?.length??0,lb=b?.length??0;
    if(la!==lb)return false;
    for(let i=0;i<la;i++){
      const x=a![i],y=b![i];
      if(x.path!==y.path || x.name!==y.name || x.mime!==y.mime || x.bytes!==y.bytes)return false;
    }
    return true;
  }

  function mergeReturnedBoardPost(next:RepoSnapshot,returned:BoardPost|undefined):RepoSnapshot{
    if(!returned)return next;
    const existing=next.boardPosts??[];
    const idx=existing.findIndex(p=>p.id===returned.id);
    if(idx>=0 && existing[idx].pinned===returned.pinned && existing[idx].body===returned.body
      && sameBoardPostAttachments(existing[idx].attachments,returned.attachments))return next;
    const boardPosts=idx>=0
      ? existing.map((p,i)=>i===idx?returned:p)
      : [...existing,returned].sort((a,b)=>a.id-b.id);
    return {...next,boardPosts};
  }

  function runBoardAction(
    action:'wake-task',
    payload:Record<string,unknown>,
    opts?:{
      task?:string;
      onSuccess?:()=>void;
    }
  ):Promise<boolean>{
    const root=activeRepo(),rid=requirement(),selected=selectedRequirement();
    if(!root || !rid || !selected || readOnly() || sessionReadOnly() || isDisconnected())return Promise.resolve(false);
    const exec=selected.executionState??selected.state;
    if(exec==='merged' || exec==='applied')return Promise.resolve(false);
    const key=draftKey(),visit=navigation;
    return runAction({action,root,id:rid,...(opts?.task?{task:opts.task}:{})},async()=>{
      const prev=snapshots()[root];
      const cursor=snapshotCursor(prev,root);
      const {response,snapshot:next}=await requestCoordinatorSnapshot<RepoSnapshotResponse & {requirement?:string;task?:string;post?:BoardPost}>(
        root,
        {
          root,
          requirement:rid,
          action,
          ...payload,
          id:newId(),
          ...cursor
        },
        prev
      );
      const merged=mergeReturnedBoardPost(next,response.post);
      batch(()=>{
        storeSnapshot(root,merged,merged!==next);
        if(visit===navigation && activeRepo()===root && requirement()===rid)setStatus('');
      });
      opts?.onSuccess?.();
    },message=>{
      if(key===draftKey())setStatus(message);
      else notify(message,'danger');
    });
  }

  function wakeTask(task:string,note?:string):Promise<boolean>{
    const taskRef=task.trim();
    if(!taskRef)return Promise.resolve(false);
    const trimmedNote=note?.trim()||'';
    return runBoardAction(
      'wake-task',
      {task:taskRef,...(trimmedNote?{note:trimmedNote}:{})},
      {task:taskRef,onSuccess:()=>notify('已唤醒任务','success')}
    );
  }

  type DirectPromoteErrorState={
    requirement:string;
    task?:string;
    title:string;
    conflicts:string[];
    detail:string;
  };
  const directRollbackConflicts=signal<Record<string,DirectRollbackConflict & {taskId:string}>>({});
  const directPromoteErrors=signal<Record<string,DirectPromoteErrorState>>({});
  const directConflictKey=(root:string,rid:string,taskId:string)=>`${root}\0${rid}\0${taskId}`;
  const directRollbackConflict=(taskId:string,root=activeRepo(),rid=requirement())=>
    directRollbackConflicts()[directConflictKey(root,rid,taskId)]??null;
  function clearDirectRollbackConflict(taskId:string,root=activeRepo(),rid=requirement()){
    const key=directConflictKey(root,rid,taskId);
    const cur=untracked(directRollbackConflicts);
    if(!(key in cur))return;
    const next={...cur};
    delete next[key];
    directRollbackConflicts.set(next);
  }
  const directPromoteError=(root=activeRepo(),rid=requirement())=>
    directPromoteErrors()[`${root}\0${rid}`]??null;
  function clearDirectPromoteError(root=activeRepo(),rid=requirement()){
    const key=`${root}\0${rid}`;
    const cur=untracked(directPromoteErrors);
    if(!(key in cur))return;
    const next={...cur};
    delete next[key];
    directPromoteErrors.set(next);
  }

  function formatDirectPathPreview(paths:readonly string[]|undefined,limit=5):string{
    if(!paths?.length)return '';
    const head=paths.slice(0,limit);
    return head.join('\n')+(paths.length>limit?`\n… 等共 ${paths.length} 个文件`:'');
  }

  async function rollbackDirectTask(
    taskId:string,
    opts?:{force?:boolean;skipConfirm?:boolean}
  ):Promise<boolean>{
    const root=activeRepo(),rid=requirement(),selected=selectedRequirement();
    const taskRef=taskId.trim();
    if(!root || !rid || !selected || !taskRef || readOnly() || sessionReadOnly() || isDisconnected())return false;
    const taskRow=sessionTasksById().get(taskRef);
    const safety=taskRow?.view?.directSafety;
    const force=Boolean(opts?.force);
    if(!opts?.skipConfirm && options.confirm){
      const title=taskRow?getTaskSpec(taskRow).title:taskRef;
      const preview=formatDirectPathPreview(safety?.paths);
      const countText=safety?.changedCount?`（${safety.changedCount} 个文件）`:'';
      const description=[
        `任务「${title}」${countText}`,
        '仅恢复该直改任务范围内的文件至执行前快照，保留其余未提交改动。若文件在任务完成后被再次修改，将先拦截并提示冲突路径。',
        preview?`受影响文件：\n${preview}`:''
      ].filter(Boolean).join('\n\n');
      const answer=await options.confirm({
        title:force?'强制回滚直改改动？':'回滚直改改动？',
        description,
        actions:[
          {id:'cancel',label:'取消',role:'cancel'},
          {id:'ok',label:force?'强制回滚':'回滚直改',role:'destructive'}
        ]
      });
      if(closed || answer.action!=='ok')return false;
    }

    const key=draftKey(),visit=navigation;
    const conflictBox:{value:DirectRollbackConflict|null}={value:null};
    const ok=await runAction(
      {action:'rollback-direct-task',root,id:rid,task:taskRef},
      async()=>{
        const prev=snapshots()[root];
        const expectedRev=prev?.requirements.find(r=>r.id===rid)?.rev;
        const cursor=snapshotCursor(prev,root);
        try{
          const {response,snapshot:next}=await requestCoordinatorSnapshot<
            RepoSnapshotResponse & {requirement?:string;task?:string;rolledBackPaths?:string[]}
          >(
            root,
            {
              root,
              requirement:rid,
              action:'rollback-direct-task',
              task:taskRef,
              ...(force?{force:true}:{}),
              ...(expectedRev!==undefined?{expectedRev}:{}),
              id:newId(),
              ...cursor
            },
            prev
          );
          batch(()=>{
            storeSnapshot(root,next);
            clearDirectRollbackConflict(taskRef,root,rid);
            clearDirectPromoteError(root,rid);
            if(visit===navigation && activeRepo()===root && requirement()===rid)setStatus('');
          });
          const count=response.rolledBackPaths?.length??safety?.changedCount??0;
          notify(count>0?`已回滚直改改动（${count} 个文件）`:'已回滚直改改动','success');
        }catch(err){
          const errText=formatAccessError(err);
          const conflict=!force?extractDirectRollbackConflict(err,errText):null;
          if(conflict){
            conflictBox.value=conflict;
            directRollbackConflicts.set({
              ...untracked(directRollbackConflicts),
              [directConflictKey(root,rid,taskRef)]:{...conflict,taskId:taskRef}
            });
            return;
          }
          if(optimisticConflictPattern.test(errText))void refresh(root);
          throw err;
        }
      },
      message=>{
        if(key===draftKey())setStatus(message);
        else notify(message,'danger');
      }
    );

    if(conflictBox.value){
      const conflict=conflictBox.value;
      if(options.confirm && !closed){
        const preview=formatDirectPathPreview(conflict.conflicts,8);
        const description=[
          `检测到以下 ${conflict.conflicts.length} 个文件在直改任务完成后被再次修改，默认已取消回滚：`,
          preview,
          '若继续强制回滚，将覆盖这些文件的二次修改并恢复至任务执行前快照。'
        ].filter(Boolean).join('\n\n');
        const answer=await options.confirm({
          title:'检测到二次修改冲突',
          description,
          actions:[
            {id:'cancel',label:'保留本地改动',role:'cancel'},
            {id:'force',label:'强制回滚',role:'destructive'}
          ]
        });
        if(!closed && answer.action==='force'){
          return rollbackDirectTask(taskRef,{force:true,skipConfirm:true});
        }
      }
      notify(
        conflict.conflicts.length>0
          ? `检测到 ${conflict.conflicts.length} 个文件存在二次修改，已取消回滚`
          : '检测到二次修改冲突，已取消回滚',
        'warning'
      );
      return false;
    }
    return ok;
  }

  async function promoteDirectTasks(opts?:{
    task?:string;
    tasks?:string[];
    skipConfirm?:boolean;
  }):Promise<boolean>{
    const root=activeRepo(),rid=requirement(),selected=selectedRequirement();
    if(!root || !rid || !selected || readOnly() || sessionReadOnly() || isDisconnected())return false;
    const singleTask=opts?.task?.trim() || undefined;
    const taskList=opts?.tasks?.map(item=>item.trim()).filter(Boolean);
    if(!opts?.skipConfirm && options.confirm){
      const promotable=enabledSessionTasks().filter(t=>t.view?.directSafety?.canPromote);
      const targetTask=singleTask?sessionTasksById().get(singleTask):undefined;
      const targetTitle=targetTask?getTaskSpec(targetTask).title:(singleTask??'');
      const count=taskList?.length??(singleTask?1:promotable.length);
      const title=singleTask?'转入候选验证与审查？':'将全部直改任务转入候选？';
      const description=[
        singleTask
          ? `任务「${targetTitle}」`
          : `共 ${count} 项已完成且未回滚的直改任务`,
        '将按任务快照改动应用至基于会话基线的隔离候选工作区并生成候选提交，随后进入候选验证与 AI 审查流程，不会修改当前主工作区文件。'
      ].join('\n\n');
      const answer=await options.confirm({
        title,
        description,
        actions:[
          {id:'cancel',label:'取消',role:'cancel'},
          {id:'ok',label:'转入候选',role:'default'}
        ]
      });
      if(closed || answer.action!=='ok')return false;
    }

    const key=draftKey(),visit=navigation;
    return runAction(
      {action:'promote-direct',root,id:rid,...(singleTask?{task:singleTask}:{})},
      async()=>{
        const prev=snapshots()[root];
        const expectedRev=prev?.requirements.find(r=>r.id===rid)?.rev;
        const cursor=snapshotCursor(prev,root);
        try{
          const {snapshot:next}=await requestCoordinatorSnapshot<
            RepoSnapshotResponse & {requirement?:string;candidate?:string;promotedTasks?:string[]}
          >(
            root,
            {
              root,
              requirement:rid,
              action:'promote-direct',
              ...(singleTask?{task:singleTask}:{}),
              ...(taskList?.length?{tasks:taskList}:{}),
              ...(expectedRev!==undefined?{expectedRev}:{}),
              id:newId(),
              ...cursor
            },
            prev
          );
          batch(()=>{
            storeSnapshot(root,next);
            clearDirectPromoteError(root,rid);
            if(visit===navigation && activeRepo()===root && requirement()===rid)setStatus('');
          });
          notify('已转入候选，正在验证与审查','success');
        }catch(err){
          const errText=formatAccessError(err);
          if(optimisticConflictPattern.test(errText))void refresh(root);
          const conflict=extractStructuredDeliveryConflict(err,errText);
          const conflicts=conflict?.conflicts??[];
          const title=conflicts.length>0
            ? `无法转入候选：${conflicts.length} 个文件与会话基线冲突`
            : errText.split(/\r?\n/)[0] || '转入候选失败';
          directPromoteErrors.set({
            ...untracked(directPromoteErrors),
            [`${root}\0${rid}`]:{
              requirement:rid,
              ...(singleTask?{task:singleTask}:{}),
              title,
              conflicts,
              detail:conflict?.detail || errText
            }
          });
          throw err;
        }
      },
      message=>{
        if(key===draftKey())setStatus(message);
        else notify(message,'danger');
      }
    );
  }

  function setSessionReadOnly(enabled:boolean){
    if(!activeRepo() || busy() || isDisconnected() || sessionModeError(enabled))return Promise.resolve(false);
    if(!requirement()){
      batch(()=>{
        draftReadOnly.set({...draftReadOnly(),[activeRepo()]:enabled});
        if(enabled)closeNonSourceInspector();
      });
      return Promise.resolve(true);
    }
    return setSessionOption('set-read-only',{readOnly:enabled});
  }
  function setReviewerEnabled(enabled:boolean){
    if(sessionReadOnly())return Promise.resolve(false);
    if(!requirement()){
      draftReviewers.set({...draftReviewers(),[activeRepo()]:enabled});
      return;
    }
    return setSessionOption('set-reviewer-enabled',{enabled});
  }
  function setReviewerConfig(config:AgentConfig|null){
    if(sessionReadOnly())return Promise.resolve(false);
    const normalized=normalizeAgentConfig(config);
    if(!requirement()){
      const root=activeRepo();
      if(!root)return Promise.resolve(false);
      const next={...draftReviewerConfigs()};
      if(normalized)next[root]=normalized;
      else delete next[root];
      draftReviewerConfigs.set(next);
      return Promise.resolve(true);
    }
    return setSessionOption('set-reviewer-config',{reviewerConfig:normalized});
  }
  function setSkipVerification(skip:boolean|{module?:boolean;full?:boolean}){
    if(sessionReadOnly())return Promise.resolve(false);
    const setting:{module?:boolean;full?:boolean}=typeof skip==='boolean'
      ? {module:skip,full:skip}
      : {
          ...(typeof skip.module==='boolean'?{module:skip.module}:{}),
          ...(typeof skip.full==='boolean'?{full:skip.full}:{})
        };
    if(setting.module===undefined && setting.full===undefined)return Promise.resolve(false);
    return setSessionOption('set-skip-verification',setting);
  }
  function setSessionOption(
    action:'set-read-only'|'set-skip-verification'|'set-reviewer-enabled'|'set-reviewer-config',
    setting:{readOnly:boolean}|{module?:boolean;full?:boolean}|{enabled:boolean}|{reviewerConfig:AgentConfig|null}
  ){
    const root=activeRepo(),rid=requirement();
    const selected=selectedRequirement();
    if(!root || !rid || !selected)return Promise.resolve(false);
    const exec=selected.executionState??selected.state;
    if(action!=='set-read-only' && (exec==='merged' || exec==='applied'))return Promise.resolve(false);
    const key=draftKey(),visit=navigation;
    const sendExpectedRev=action==='set-read-only' || !!federation?.optimisticLock?.();
    return runAction({action,root,id:rid},async()=>{
      const prev=snapshots()[root];
      try{
        const {snapshot:next}=await requestCoordinatorSnapshot(root,{
          root,requirement:rid,action,...setting,
          ...(sendExpectedRev?{expectedRev:selected.rev}:{}),
          ...snapshotCursor(prev,root)
        },prev);
        batch(()=>{
          storeSnapshot(root,next);
          if(visit===navigation && activeRepo()===root && requirement()===rid)setStatus('');
        });
      }catch(e){
        if(optimisticConflictPattern.test(formatAccessError(e)))void refresh(root);
        throw e;
      }
    },message=>{
      if(key===draftKey())setStatus(message);
      else notify(message,'danger');
    });
  }

  const confirmingManage=new Set<string>();
  async function manage(root:string,id:string,action:'rename'|'delete'){
    const confirmKey=root+'\0'+id;
    if(closed || busy(root,id) || confirmingManage.has(confirmKey))return;
    const title=snapshots()[root]?.requirements.find(r=>r.id===id)?.goal || '';
    const rename=action==='rename';
    let description:string|undefined;
    if(!rename){
      const trimmed=title.trim();
      const chars=Array.from(trimmed);
      const shortTitle=chars.length>24?chars.slice(0,24).join('')+'…':trimmed;
      description=(shortTitle?'「'+shortTitle+'」\n':'')+'将停止任务并清理隔离工作区。删除后，会话记录和工作区内未提交的改动无法恢复。';
    }
    if(!options.confirm)return;
    confirmingManage.add(confirmKey);
    let answer:Awaited<ReturnType<StoreConfirmFn>>;
    try{
      answer=await options.confirm({
        title:rename?'重命名会话':'删除会话？',
        description,
        input:rename?{defaultValue:title}:undefined,
        actions:[{id:'cancel',label:'取消',role:'cancel'},{id:'ok',label:rename?'保存':'删除',role:rename?'default':'destructive'}]
      });
    }finally{
      confirmingManage.delete(confirmKey);
    }
    if(closed || answer.action!=='ok')return;
    await runAction({action,root,id},async()=>{
      const prev=snapshots()[root];
      const expectedRev=prev?.requirements.find(r=>r.id===id)?.rev;
      try{
        const {snapshot:next}=await requestCoordinatorSnapshot(root,{
          root,requirement:id,action,text:answer.value,id:newId(),
          ...(expectedRev!==undefined?{expectedRev}:{}),
          ...snapshotCursor(prev,root)
        },prev);
        if(closed)return;
        storeSnapshot(root,next);
        if(!rename && root===activeRepo() && requirement()===id)await selectRequirement(root,next.requirements.at(-1)?.id || '');
      }catch(e){
        if(optimisticConflictPattern.test(formatAccessError(e)))void refresh(root);
        throw e;
      }
    });
  }
  function diff(task?:string,options?:DiffOptions){
    const body:{root:string;requirement:string;action:'diff';task?:string;file?:string;indexOnly?:boolean}={
      root:activeRepo(),requirement:requirement(),action:'diff',task
    };
    if(options?.file!==undefined)body.file=options.file;
    if(options?.indexOnly!==undefined)body.indexOnly=options.indexOnly;
    return request<DiffResponse>('/coordinator',body);
  }
  function reveal(worktree?:string){
    const root=workspacesRepo();
    if(mobile || isRemotePeer || !root)return;
    workspacesError.set('');
    return runAction({action:'reveal',root,id:worktree??''},async()=>{
      await request('/reveal',{root,worktree});
    },message=>{if(workspacesRepo()===root)workspacesError.set(message);});
  }
  function removeWorktree(root:string,worktree:string){
    workspacesError.set('');
    return runAction({action:'remove-worktree',root,id:worktree},async()=>{
      try{
        const prev=snapshots()[root];
        const {snapshot:next}=await requestCoordinatorSnapshot(root,{root,action:'remove-worktree',worktree,...snapshotCursor(prev,root)},prev);
        storeSnapshot(root,next);
        notify('已删除工作区','success');
      }catch(e){
        workspacesError.set(formatAccessError(e));
        throw e;
      }
    });
  }
  function pruneWorktrees(root:string){
    workspacesError.set('');
    return runAction({action:'prune-worktrees',root,id:''},async()=>{
      try{
        const prev=snapshots()[root];
        const {snapshot:next}=await requestCoordinatorSnapshot(root,{root,action:'prune-worktrees',...snapshotCursor(prev,root)},prev);
        storeSnapshot(root,next);
        notify('已清理闲置工作区','success');
      }catch(e){
        workspacesError.set(formatAccessError(e));
        void refresh(root);
        throw e;
      }
    });
  }

  let fillDraftSeq=0;
  function draftKey(){return currentDraftKey();}
  function draftValue(){return drafts()[draftKey()]??'';}
  function setDraftTask(id:string,title:string){
    draftTasks.set({...draftTasks(),[draftKey()]:{id,title}});
    persistDrafts();
  }
  function selectDraftTask(task:TaskRow){
    if(readOnly() || sessionReadOnly() || task.requirement!==requirement() || !task.enabled)return;
    setDraftTask(task.id,getTaskSpec(task).title);
  }
  function removeDraftTask(key=draftKey()){
    const next={...draftTasks()};
    delete next[key];
    draftTasks.set(next);
    persistDrafts(true);
  }
  function setDraftValue(v:string,immediate=false){
    const key=draftKey();
    fillDraftSeq++;
    if(v!==draftValue())discussionRetries.delete(key);
    drafts.set({...drafts(),[key]:v});
    persistDrafts(immediate);
  }
  function canAppendDraftText(){
    const root=activeRepo();
    return !closed && draftsReady() && projectsReady() && !isDisconnected() && !busy() && !!root && repos().includes(root)
      && repo()?.root===root && !loadingRoots().includes(root) && (!requirement() || !!selectedRequirement());
  }
  function appendDraftText(key:string,text:string){
    if(!text.trim() || draftKey()!==key || !canAppendDraftText())return false;
    const previous=draftValue();
    setDraftValue(previous?previous+'\n\n'+text:text,true);
    return true;
  }
  function applyQuotedDraft(
    key:string,
    quoteText:string,
    stagedPaths:string[],
    stagedPreviews:Record<string,string>
  ){
    if(closed || draftKey()!==key)return;
    const prevText=drafts()[key]??'';
    const nextText=!prevText.trim()
      ? quoteText
      : prevText.includes(quoteText)
        ? prevText
        : prevText+'\n\n'+quoteText;
    const prevFiles=draftFiles()[key]??[];
    const nextFiles=stagedPaths.length
      ? [...new Set([...prevFiles,...stagedPaths])].slice(0,16)
      : prevFiles;
    batch(()=>{
      fillDraftSeq++;
      if(nextText!==prevText)discussionRetries.delete(key);
      drafts.set({...drafts(),[key]:nextText});
      if(nextFiles!==prevFiles)draftFiles.set({...draftFiles(),[key]:nextFiles});
      if(Object.keys(stagedPreviews).length){
        imagePreviews.set({...untracked(imagePreviews),...stagedPreviews});
      }
      setComposerError('',key);
      if(!mobile){
        for(const filePath of stagedPaths){
          if(nextFiles.includes(filePath) && isDraftImageAttachment(filePath) && !stagedPreviews[filePath]){
            loadAttachmentPreview(filePath,false);
          }
        }
      }
    });
    persistDrafts(true);
    focusComposerAt?.(nextText.length);
  }
  let focusComposerAt:((pos:number)=>void)|undefined;
  let composerModEnter:(()=>boolean)|undefined;
  async function fillDraft(text:string,attachments:readonly RepoMessageAttachment[]=[]){
    if(closed)return;
    const key=draftKey(),root=activeRepo(),rid=requirement(),seq=++fillDraftSeq;
    const items:RepoMessageAttachment[]=[];
    const seen=new Set<string>();
    for(const item of attachments){
      if(!item?.path)continue;
      const canonical=canonicalRepoFilePath(item.path);
      if(seen.has(canonical))continue;
      seen.add(canonical);
      items.push(item);
    }
    const nextFiles:string[]=[];
    const skipped:Array<{name:string;reason:string}>=[];
    const crossDevice=mobile || isRemotePeer;
    if(items.length){
      if(crossDevice){
        for(const item of items){
          if(isReusableRepoFile(item.path)){
            if(nextFiles.length<16){
              nextFiles.push(formatRepoFileDraftPath(item.path,item.name,item.bytes,item.mime));
            }
          }else{
            skipped.push({name:item.name || draftAttachmentName(item.path),reason:'不可跨端回填'});
          }
        }
      }else{
        try{
          const res=await request<{results?:Array<{path:string;available:boolean;reason?:string}>}>(
            '/attachments/check',
            {root,requirement:rid||undefined,paths:items.map(item=>canonicalRepoFilePath(item.path))}
          );
          if(closed || seq!==fillDraftSeq || draftKey()!==key)return;
          const results=Array.isArray(res?.results)?res.results:[];
          for(let i=0;i<items.length;i++){
            const item=items[i];
            const result=results[i];
            if(result?.available){
              if(nextFiles.length<16){
                nextFiles.push(isReusableRepoFile(item.path)
                  ? formatRepoFileDraftPath(item.path,item.name,item.bytes,item.mime)
                  : item.path);
              }
            }else{
              skipped.push({name:item.name || draftAttachmentName(item.path),reason:result?.reason || '文件不可用'});
            }
          }
        }catch{
          if(closed || seq!==fillDraftSeq || draftKey()!==key)return;
          for(const item of items){
            skipped.push({name:item.name || draftAttachmentName(item.path),reason:'校验失败'});
          }
        }
      }
    }
    if(closed || seq!==fillDraftSeq || draftKey()!==key)return;
    const prevFiles=untracked(draftFiles)[key]??[];
    const staleUploads=crossDevice && !networkOffline()
      ? prevFiles.filter(p=>p.startsWith(mobileUploadPrefix) && !nextFiles.includes(p))
      : [];
    const seedPreviews:Record<string,string>={};
    const previewToLoad:string[]=[];
    const msgPrevs=untracked(messagePreviews);
    const imgPrevs=untracked(imagePreviews);
    for(const filePath of nextFiles){
      if(!isDraftImageAttachment(filePath))continue;
      const canonical=canonicalRepoFilePath(filePath);
      const existing=msgPrevs[canonical] ?? msgPrevs[filePath] ?? imgPrevs[filePath];
      if(existing && !existing.startsWith('blob:')){
        seedPreviews[filePath]=existing;
      }else{
        previewToLoad.push(filePath);
      }
    }
    batch(()=>{
      discussionRetries.delete(key);
      drafts.set({...drafts(),[key]:text});
      const nextDraftFiles={...draftFiles()};
      if(nextFiles.length)nextDraftFiles[key]=nextFiles;
      else delete nextDraftFiles[key];
      draftFiles.set(nextDraftFiles);
      if(draftCodeRefs()[key]?.length){
        const nextRefs={...draftCodeRefs()};
        delete nextRefs[key];
        draftCodeRefs.set(nextRefs);
      }
      setComposerError('',key);
      if(Object.keys(seedPreviews).length){
        imagePreviews.set({...untracked(imagePreviews),...seedPreviews});
      }
      pruneDraftPreviews();
      for(const filePath of previewToLoad){
        loadAttachmentPreview(filePath,false);
      }
    });
    for(const filePath of staleUploads){
      void request('/attachments/cancel',{path:filePath}).catch(()=>{});
    }
    persistDrafts(true);
    focusComposerAt?.(text.length);
    if(skipped.length){
      notify(formatSkippedAttachmentsToast(skipped,crossDevice),'warning');
    }
  }
  function focusComposer(){
    composerInput?.focus();
  }
  function blurComposer(){
    composerInput?.blur();
  }
  function insertComposerNewline(){
    if(composerComposing())return;
    if(composerModEnter?.())return;
    composerInput?.insertText('\n');
  }
  function bindComposer(ref:InputRef,focusAt:(pos:number)=>void,onModEnter?:()=>boolean){
    const replaced=Boolean(composerInput && composerInput!==ref);
    composerInput=ref;
    focusComposerAt=focusAt;
    composerModEnter=onModEnter;
    if(replaced && (untracked(composerEditing) || untracked(composerComposing))){
      queueMicrotask(()=>{
        if(closed || composerInput!==ref)return;
        batch(()=>{
          if(untracked(composerEditing))composerEditing.set(false);
          if(untracked(composerComposing))composerComposing.set(false);
        });
      });
    }
  }
  function unbindComposer(ref:InputRef){
    if(composerInput!==ref)return;
    composerInput=undefined;
    focusComposerAt=undefined;
    composerModEnter=undefined;
    if(untracked(composerEditing) || untracked(composerComposing)){
      queueMicrotask(()=>{
        if(closed || composerInput)return;
        batch(()=>{
          if(untracked(composerEditing))composerEditing.set(false);
          if(untracked(composerComposing))composerComposing.set(false);
        });
      });
    }
  }
  function draftAttachments(){return draftFiles()[draftKey()]??[];}
  function draftRefs(){return draftCodeRefs()[draftKey()]??[];}
  const codeRefDrags=new Map<string,()=>void>();
  function registerCodeRefDrag(reference:()=>void){
    const id='diff-ref:'+newId();
    codeRefDrags.set(id,reference);
    cleanup(()=>{codeRefDrags.delete(id);});
    return id;
  }
  function codeRefDrop(value:unknown){
    if(mobile || readOnly() || sessionReadOnly() || typeof value!=='string')return;
    return codeRefDrags.get(value);
  }
  function addCodeRef(ref:CodeReference):AddCodeRefResult{
    const key=draftKey();
    const list=draftCodeRefs()[key]??[];
    if(list.some(item=>item.id===ref.id)){
      highlightCodeRef(ref.id);
      notify('已引用 '+ref.label+'，已在输入框中定位');
      return {status:'duplicate',id:ref.id};
    }
    if(list.length>=MAX_CODE_REFS){
      notify('已达 12 条，请移除一条再引用','warning');
      return {status:'limit_reached',id:ref.id};
    }
    draftCodeRefs.set({...draftCodeRefs(),[key]:[...list,ref]});
    persistDrafts(true);
    notify('已引用 '+ref.label,'success');
    return {status:'added',id:ref.id};
  }
  function removeCodeRef(id:string){
    const key=draftKey();
    if(highlightedCodeRefId()===id)highlightCodeRef('');
    draftCodeRefs.set({...draftCodeRefs(),[key]:(draftCodeRefs()[key]??[]).filter(item=>item.id!==id)});
    persistDrafts(true);
  }
  function referencedDraftPaths(){
    const live=new Set<string>();
    for(const list of Object.values(untracked(draftFiles))){
      for(const path of list)live.add(path);
    }
    for(const list of Object.values(untracked(pending))){
      for(const msg of list){
        for(const item of getMessageAttachments(msg))if(item.path)live.add(item.path);
      }
    }
    for(const list of Object.values(untracked(pendingQueued))){
      for(const msg of list){
        for(const item of getMessageAttachments(msg))if(item.path)live.add(item.path);
      }
    }
    return live;
  }
  function pruneDraftPreviews(){
    const current=untracked(imagePreviews);
    const reading=untracked(previewReads);
    const currentKeys=Object.keys(current);
    if(!currentKeys.length && !reading.length)return;
    const live=referencedDraftPaths();
    const evicted=new Set<string>();
    let changed=false;
    const next:Record<string,string>={};
    for(const key of currentKeys){
      if(live.has(key))next[key]=current[key];
      else{
        releaseDraftPreview(current[key]);
        changed=true;
        evicted.add(key);
      }
    }
    for(const key of reading){
      if(!live.has(key))evicted.add(key);
    }
    if(evicted.size){
      for(const key of evicted)previewSeq.set(key,(previewSeq.get(key)??0)+1);
      if(reading.some(key=>evicted.has(key))){
        previewReads.set(reading.filter(key=>!evicted.has(key)));
      }
    }
    if(changed)imagePreviews.set(next);
  }
  function updateMessagePreviewPaths(root:string,previous?:RepoMessage[],messages?:RepoMessage[]){
    const oldPaths=messagePathsByRoot.get(root);
    const delta=oldPaths && previous && messages?messageDelta(messages,previous):undefined;
    if(oldPaths && previous && messages && delta){
      const addPath=(path:string)=>{
        const prevCount=oldPaths.get(path)??0;
        oldPaths.set(path,prevCount+1);
        if(prevCount===0)messagePathRootCounts.set(path,(messagePathRootCounts.get(path)??0)+1);
      };
      for(let i=previous.length;i<messages.length;i++){
        for(const {path} of messageAttachments(messages[i])){
          if(path.startsWith('repo-file:'))addPath(path);
        }
      }
      if(!delta.attachmentsChanged.length)return;
      for(const idx of delta.attachmentsChanged){
        for(const {path} of messageAttachments(messages[idx])){
          if(path.startsWith('repo-file:'))addPath(path);
        }
      }
      const evicted=new Set<string>();
      for(const idx of delta.attachmentsChanged){
        for(const {path} of messageAttachments(previous[idx])){
          if(!path.startsWith('repo-file:'))continue;
          const remainingInRoot=(oldPaths.get(path)??0)-1;
          if(remainingInRoot>0){
            oldPaths.set(path,remainingInRoot);
          }else if(oldPaths.delete(path)){
            const remainingRoots=(messagePathRootCounts.get(path)??1)-1;
            if(remainingRoots>0)messagePathRootCounts.set(path,remainingRoots);
            else{
              messagePathRootCounts.delete(path);
              evicted.add(path);
            }
          }
        }
      }
      evictMessagePreviews(evicted);
      return;
    }
    const paths=new Map<string,number>();
    if(messages){
      for(let i=0;i<messages.length;i++){
        for(const {path} of messageAttachments(messages[i])){
          if(!path.startsWith('repo-file:'))continue;
          const prevCount=paths.get(path)??0;
          paths.set(path,prevCount+1);
          if(prevCount===0 && !oldPaths?.has(path)){
            messagePathRootCounts.set(path,(messagePathRootCounts.get(path)??0)+1);
          }
        }
      }
      messagePathsByRoot.set(root,paths);
    }else messagePathsByRoot.delete(root);
    if(!oldPaths?.size)return;
    const evicted=new Set<string>();
    for(const path of oldPaths.keys()){
      if(paths.has(path))continue;
      const remaining=messagePathRootCounts.get(path)!-1;
      if(remaining)messagePathRootCounts.set(path,remaining);
      else{
        messagePathRootCounts.delete(path);
        evicted.add(path);
      }
    }
    evictMessagePreviews(evicted);
  }
  function evictScopedMessagePreviewsForRoots(removedRoots:readonly string[]){
    const removed=new Set(removedRoots.map(normalizeRepoRootKey).filter(Boolean));
    if(!removed.size)return;
    const evicted=new Set<string>();
    const collect=(key:string)=>{
      const parsed=parseScopedRelativePreviewKey(key);
      if(parsed && removed.has(parsed.normRoot))evicted.add(key);
    };
    for(const key of Object.keys(untracked(messagePreviews)))collect(key);
    for(const key of untracked(messagePreviewReads))collect(key);
    for(const key of Object.keys(untracked(messagePreviewErrors)))collect(key);
    evictMessagePreviews(evicted);
  }
  function evictScopedMessagePreviewsForRequirements(root:string,removedReqIds:readonly string[]){
    const normRoot=normalizeRepoRootKey(root);
    if(!normRoot || !removedReqIds.length)return;
    const removed=new Set(removedReqIds);
    const evicted=new Set<string>();
    const collect=(key:string)=>{
      const parsed=parseScopedRelativePreviewKey(key);
      if(parsed && parsed.normRoot===normRoot && parsed.normReq && removed.has(parsed.normReq))evicted.add(key);
    };
    for(const key of Object.keys(untracked(messagePreviews)))collect(key);
    for(const key of untracked(messagePreviewReads))collect(key);
    for(const key of Object.keys(untracked(messagePreviewErrors)))collect(key);
    evictMessagePreviews(evicted);
  }
  function pruneMessagePreviews(){
    const current=untracked(messagePreviews);
    const reading=untracked(messagePreviewReads);
    const errors=untracked(messagePreviewErrors);
    const currentKeys=Object.keys(current);
    const errorKeys=Object.keys(errors);
    if(!currentKeys.length && !reading.length && !errorKeys.length)return;
    const live=new Set<string>();
    const liveRoots=new Set(untracked(repos).map(normalizeRepoRootKey).filter(Boolean));
    const liveReqIdsByRoot=new Map<string,Set<string>>();
    for(const [root,snap] of Object.entries(untracked(snapshots))){
      const normRoot=normalizeRepoRootKey(root);
      if(normRoot){
        liveRoots.add(normRoot);
        liveReqIdsByRoot.set(normRoot,new Set(snap.requirements.map(r=>r.id)));
      }
      for(const msg of snap.messages){
        for(const item of messageAttachments(msg))if(item.path)live.add(item.path);
      }
    }
    const evicted=new Set<string>();
    for(const key of new Set([...currentKeys,...reading,...errorKeys])){
      const parsed=parseScopedRelativePreviewKey(key);
      if(parsed){
        if(!parsed.normRoot || !liveRoots.has(parsed.normRoot)){
          evicted.add(key);
          continue;
        }
        if(parsed.normReq){
          const reqIds=liveReqIdsByRoot.get(parsed.normRoot);
          if(reqIds && !reqIds.has(parsed.normReq))evicted.add(key);
        }
        continue;
      }
      if(!live.has(key))evicted.add(key);
    }
    evictMessagePreviews(evicted);
  }
  function evictMessagePreviews(evicted:Set<string>){
    if(!evicted.size)return;
    const current=untracked(messagePreviews);
    const reading=untracked(messagePreviewReads);
    const errors=untracked(messagePreviewErrors);
    let next:Record<string,string>|undefined;
    let nextErrors:Record<string,string>|undefined;
    for(const key of evicted){
      if(messagePreviewSeq.has(key))messagePreviewSeq.set(key,messagePreviewSeq.get(key)!+1);
      if(current[key]){
        next??={...current};
        releasePreviewUrl(current[key]);
        delete next[key];
      }
      if(errors[key]){
        nextErrors??={...errors};
        delete nextErrors[key];
      }
    }
    if(next)messagePreviews.set(next);
    if(nextErrors)messagePreviewErrors.set(nextErrors);
    if(reading.some(key=>evicted.has(key)))messagePreviewReads.set(reading.filter(key=>!evicted.has(key)));
  }
  function attachReadyPaths(paths:string[],key:string,refresh:boolean,inlinePreviews?:Record<string,string>){
    if(!paths.length)return;
    if(key===draftKey())fillDraftSeq++;
    const next=[...new Set([...(draftFiles()[key]??[]),...paths])].slice(0,16);
    batch(()=>{
      if(inlinePreviews && Object.keys(inlinePreviews).length){
        imagePreviews.set({...imagePreviews(),...inlinePreviews});
      }
      draftFiles.set({...draftFiles(),[key]:next});
      if(!mobile){
        for(const filePath of paths){
          if(next.includes(filePath) && isDraftImageAttachment(filePath) && !(inlinePreviews && inlinePreviews[filePath])){
            loadAttachmentPreview(filePath,refresh);
          }
        }
      }
    });
    persistDrafts(true);
  }
  function attachPaths(paths:string[],key=draftKey(),refresh=true){
    if(!paths.length)return;
    if(!isRemotePeer){
      attachReadyPaths(paths,key,refresh);
      return;
    }
    const readyPaths:string[]=[];
    const rawLocalPaths:string[]=[];
    for(const p of paths){
      if(p.startsWith(mobileUploadPrefix) || p.startsWith('repo-file:'))readyPaths.push(p);
      else rawLocalPaths.push(p);
    }
    if(readyPaths.length)attachReadyPaths(readyPaths,key,refresh);
    if(!rawLocalPaths.length)return;
    const remaining=Math.max(0,16-(draftFiles()[key]??[]).length);
    if(remaining<=0){
      setComposerError('最多支持添加 16 个附件，请先移除部分附件',key);
      return;
    }
    setComposerError('',key);
    void request<{files:Array<{path:string;dataUrl?:string}>}>('/attachments/upload-local-paths',{
      paths:rawLocalPaths.slice(0,remaining)
    }).then(res=>{
      if(closed)return;
      const uploadedPaths:string[]=[];
      const inlinePreviews:Record<string,string>={};
      for(const item of res?.files??[]){
        if(!item?.path)continue;
        uploadedPaths.push(item.path);
        if(item.dataUrl)inlinePreviews[item.path]=item.dataUrl;
      }
      if(uploadedPaths.length)attachReadyPaths(uploadedPaths,key,refresh,inlinePreviews);
    }).catch(e=>{if(!closed)setComposerError(formatAccessError(e),key);});
  }
  function removeAttachment(filePath:string){
    const key=draftKey();
    fillDraftSeq++;
    batch(()=>{
      draftFiles.set({...draftFiles(),[key]:(draftFiles()[key]??[]).filter(p=>p!==filePath)});
      pruneDraftPreviews();
    });
    if((mobile || isRemotePeer) && filePath.startsWith(mobileUploadPrefix) && !networkOffline()){
      void request('/attachments/cancel',{path:filePath}).catch(e=>setComposerError(formatAccessError(e),key));
    }
    persistDrafts(true);
  }
  function clearDraftFor(key:string,sent:string,sentFiles:string[]=[],sentRefIds:string[]=[]){
    if(key===draftKey())fillDraftSeq++;
    let changed=false;
    batch(()=>{
      if(sent && drafts()[key]===sent){
        drafts.set({...drafts(),[key]:''});
        changed=true;
      }
      if(sentFiles.length){
        const current=draftFiles()[key]??[];
        const rest=current.filter(p=>!sentFiles.includes(p));
        if(rest.length!==current.length){
          draftFiles.set({...draftFiles(),[key]:rest});
          pruneDraftPreviews();
          changed=true;
        }
      }
      if(sentRefIds.length){
        if(sentRefIds.includes(highlightedCodeRefId()))highlightCodeRef('');
        const current=draftCodeRefs()[key]??[];
        const rest=current.filter(r=>!sentRefIds.includes(r.id));
        if(rest.length!==current.length){
          draftCodeRefs.set({...draftCodeRefs(),[key]:rest});
          changed=true;
        }
      }
    });
    if(changed)persistDrafts(true);
  }
  function restoreDraftFor(key:string,sent:string,sentFiles:string[]=[],sentRefs:CodeReference[]=[]){
    batch(()=>{
      if(sent && !drafts()[key])drafts.set({...drafts(),[key]:sent});
      if(sentFiles.length){
        const current=draftFiles()[key]??[];
        const merged=[...sentFiles.filter(p=>!current.includes(p)),...current];
        draftFiles.set({...draftFiles(),[key]:merged});
        if(!mobile){
          for(const filePath of sentFiles){
            if(isDraftImageAttachment(filePath))loadAttachmentPreview(filePath,false);
          }
        }
      }
      if(sentRefs.length){
        const current=draftCodeRefs()[key]??[];
        const ids=new Set(current.map(item=>item.id));
        const merged=[...sentRefs.filter(item=>!ids.has(item.id)),...current];
        draftCodeRefs.set({...draftCodeRefs(),[key]:merged});
      }
      pruneDraftPreviews();
    });
    persistDrafts(true);
  }
  const pasteKey=signal('');
  const paste=createAttachmentPaste(request,busy,paths=>attachPaths(paths,pasteKey(),false),message=>setComposerError(message,pasteKey()));
  const {imagePreviews}=paste;
  const pasting=computed(()=>paste.pasting() && pasteKey()===currentDraftKey());
  function pasteFromEvent(event:PasteEvent){
    if(paste.pasting())return;
    pasteKey.set(draftKey());
    return paste.pasteFromEvent(event);
  }
  async function pickFiles(){
    if(picking() || busy() || isDisconnected())return;
    const key=draftKey(),root=activeRepo();
    const picker=new AbortController();
    const report=(status:string)=>{
      const current=pickers();
      if(current[key]?.controller===picker && current[key]?.status===status)return;
      pickers.set({...current,[key]:{controller:picker,status}});
    };
    batch(()=>{report('正在选择附件');setComposerError('',key);});
    let nextPaths:string[]|undefined;
    let nextPreviews:Record<string,string>|undefined;
    let nextError='';
    try{
      const res=await request<{paths:string[];previews?:Record<string,string>}>('/attachments/pick',(mobile || isRemotePeer)?{attached:draftAttachments()}:{},
        {signal:picker.signal,onUploadProgress:(index,total)=>report('正在上传附件 '+index+'/'+total)});
      if(!closed && !picker.signal.aborted && repos().includes(root)){
        nextPaths=res.paths;
        nextPreviews=res.previews;
      }else if(mobile){
        Object.values(res.previews??{}).forEach(releasePreviewUrl);
        for(const path of res.paths)void request('/attachments/cancel',{path}).catch(()=>{});
      }
    }catch(err){
      if(!closed && !picker.signal.aborted)nextError=formatAccessError(err);
    }finally{
      batch(()=>{
        if(nextPaths?.length){
          const hasInlinePreviews=!!nextPreviews && Object.keys(nextPreviews).length>0;
          if(hasInlinePreviews){
            for(const uri of Object.values(nextPreviews!)){
              if(uri.startsWith('blob:'))pickedOriginals.add(uri);
            }
            imagePreviews.set({...untracked(imagePreviews),...nextPreviews});
          }
          attachPaths(nextPaths,key,!hasInlinePreviews);
          if(mobile && hasInlinePreviews)pruneDraftPreviews();
          if(hasInlinePreviews && !mobile){
            for(const filePath of nextPaths){
              if(!nextPreviews![filePath] && isDraftImageAttachment(filePath))loadAttachmentPreview(filePath,true);
            }
          }
        }
        if(nextError)setComposerError(nextError,key);
        const current=pickers();
        if(current[key]?.controller===picker){
          const remaining={...current};
          delete remaining[key];
          pickers.set(remaining);
        }
      });
    }
  }
  function loadAttachmentPreview(filePath:string,force=false){
    if(isInlineImageDataUrl(filePath)){
      if(untracked(imagePreviews)[filePath]!==filePath){
        imagePreviews.set({...untracked(imagePreviews),[filePath]:filePath});
      }
      return;
    }
    const requestPath=canonicalAttachmentPath(filePath);
    if(mobile && !filePath.startsWith(mobileUploadPrefix) && !isReusableRepoFile(filePath) && !isBoardFilePath(requestPath))return;
    const reading=untracked(previewReads);
    if(!force && (untracked(imagePreviews)[filePath] || reading.includes(filePath)))return;
    const seq=(previewSeq.get(filePath)??0)+1;
    previewSeq.set(filePath,seq);
    if(!reading.includes(filePath))previewReads.set([...reading,filePath]);
    const scope=previewScope();
    void request<{mime:string;dataUrl:string}>('/attachments/preview',{path:requestPath,maxDimension:240,...scope}).then(res=>{
      if(closed || previewSeq.get(filePath)!==seq || !referencedDraftPaths().has(filePath)){
        releasePreviewUrl(res.dataUrl);
        return;
      }
      const previous=untracked(imagePreviews)[filePath];
      if(previous && previous!==res.dataUrl && (res.dataUrl || force))releaseDraftPreview(previous);
      if(res.dataUrl){
        imagePreviews.set({...untracked(imagePreviews),[filePath]:res.dataUrl});
      }else if(force && untracked(imagePreviews)[filePath]){
        const next={...untracked(imagePreviews)};
        delete next[filePath];
        imagePreviews.set(next);
      }
    }).catch(()=>{
      if(closed || previewSeq.get(filePath)!==seq || !force)return;
      if(untracked(imagePreviews)[filePath]){
        const next={...untracked(imagePreviews)};
        releaseDraftPreview(next[filePath]);
        delete next[filePath];
        imagePreviews.set(next);
      }
    }).finally(()=>{
      if(previewSeq.get(filePath)===seq){
        previewReads.update(paths=>paths.filter(path=>path!==filePath));
      }
    });
  }
  function messageAttachments(msg:RepoMessage){
    const items=getMessageAttachments(msg);
    if(!items.length || !(mobile || isRemotePeer) || msg.id==null)return items;
    let rewritten:RepoMessageAttachment[]|undefined;
    for(let i=0;i<items.length;i++){
      const item=items[i];
      if(isImageFilename(item.name) && !item.path.startsWith('repo-file:') && !item.path.startsWith(mobileUploadPrefix)){
        rewritten??=items.slice();
        rewritten[i]={...item,path:'repo-file:legacy/'+msg.id+'/'+i};
      }
    }
    return rewritten??items;
  }
  function loadMessagePreview(filePath:string,options?:{force?:boolean;root?:string;requirement?:string}){
    if(!filePath)return;
    if(isInlineImageDataUrl(filePath)){
      if(untracked(messagePreviews)[filePath]!==filePath){
        messagePreviews.set({...untracked(messagePreviews),[filePath]:filePath});
      }
      return;
    }
    if(isHttpUrl(filePath))return;
    const requestPath=canonicalAttachmentPath(filePath);
    if(!requestPath)return;
    const scope=previewScope(options,false);
    const cacheKey=messagePreviewCacheKey(filePath,scope);
    const reading=untracked(messagePreviewReads);
    if(reading.includes(cacheKey))return;
    if(!options?.force && (untracked(messagePreviews)[cacheKey] || untracked(messagePreviewErrors)[cacheKey]))return;
    const seq=(messagePreviewSeq.get(cacheKey)??0)+1;
    messagePreviewSeq.set(cacheKey,seq);
    batch(()=>{
      if(untracked(messagePreviewErrors)[cacheKey]){
        const nextErrors={...untracked(messagePreviewErrors)};
        delete nextErrors[cacheKey];
        messagePreviewErrors.set(nextErrors);
      }
      messagePreviewReads.set([...reading,cacheKey]);
    });
    void (async()=>{
      let dataUrl='';
      let errMsg='';
      try{
        const res=await request<{mime:string;dataUrl:string}>('/attachments/preview',{
          path:requestPath,
          maxDimension:360,
          ...scope
        });
        dataUrl=res?.dataUrl??'';
        if(!dataUrl)errMsg='图片预览不可用';
      }catch(err){
        errMsg=formatAccessError(err,'图片预览不可用');
      }
      const current=messagePreviewSeq.get(cacheKey)===seq;
      if(closed || !current || !dataUrl){
        releasePreviewUrl(dataUrl);
        if(!closed && current){
          batch(()=>{
            if(errMsg){
              messagePreviewErrors.set({...untracked(messagePreviewErrors),[cacheKey]:errMsg});
            }
            messagePreviewReads.update(paths=>paths.filter(path=>path!==cacheKey));
          });
        }
        return;
      }
      batch(()=>{
        const prev=untracked(messagePreviews);
        const next={...prev};
        if(next[cacheKey] && next[cacheKey]!==dataUrl)releasePreviewUrl(next[cacheKey]);
        delete next[cacheKey];
        next[cacheKey]=dataUrl;
        const keys=Object.keys(next);
        if(keys.length>128){
          const activeReading=new Set(untracked(messagePreviewReads));
          for(const oldKey of keys){
            if(Object.keys(next).length<=128)break;
            if(oldKey===cacheKey || activeReading.has(oldKey))continue;
            releasePreviewUrl(next[oldKey]);
            delete next[oldKey];
          }
        }
        messagePreviews.set(next);
        if(untracked(messagePreviewErrors)[cacheKey]){
          const nextErrors={...untracked(messagePreviewErrors)};
          delete nextErrors[cacheKey];
          messagePreviewErrors.set(nextErrors);
        }
        messagePreviewReads.update(paths=>paths.filter(path=>path!==cacheKey));
      });
    })();
  }
  async function loadFullImagePreview(
    filePath:string,
    signal?:AbortSignal,
    options?:{root?:string;requirement?:string}
  ):Promise<string|null>{
    if(closed || signal?.aborted || !filePath)return null;
    if(isInlineImageDataUrl(filePath))return filePath;
    if(isHttpUrl(filePath))return filePath;
    const requestPath=canonicalAttachmentPath(filePath);
    if(!requestPath)return null;
    const local=untracked(imagePreviews)[filePath];
    if(pickedOriginals.has(local))return local;
    const reqSignal=signal?AbortSignal.any([signal,optionsLifetime.signal]):optionsLifetime.signal;
    const scope=previewScope(options);
    let res:{mime:string;dataUrl:string}|undefined;
    try{
      res=await request<{mime:string;dataUrl:string}>('/attachments/preview',{path:requestPath,...scope},{signal:reqSignal});
    }catch(err){
      if(closed || reqSignal.aborted)return null;
      throw err;
    }
    const dataUrl=res?.dataUrl??'';
    if(closed || reqSignal.aborted){
      releasePreviewUrl(dataUrl);
      return null;
    }
    if(dataUrl.startsWith('blob:')){
      let released=false;
      const release=()=>{
        if(released)return;
        released=true;
        fullPreviewReleases.delete(release);
        signal?.removeEventListener('abort',release);
        releasePreviewUrl(dataUrl);
      };
      fullPreviewReleases.add(release);
      if(signal)signal.addEventListener('abort',release,{once:true});
    }
    return dataUrl || null;
  }
  const boardAttachments=createBoardAttachmentController({
    request,
    mobile,
    isRemotePeer,
    draftKey,
    boardPosts:sessionBoardPosts,
    selectedRequirement,
    disconnected:isDisconnected,
    readOnly,
    notify,
    draftAttachments,
    applyQuotedDraft
  });
  effect(()=>{
    if(closed)return;
    const files=draftAttachments();
    if(!files.length || ((mobile || isRemotePeer) && isDisconnected()))return;
    const targets=files.filter(isDraftImageAttachment);
    if(!targets.length)return;
    queueMicrotask(()=>{
      if(closed)return;
      untracked(()=>{
        for(const filePath of targets){
          loadAttachmentPreview(filePath,false);
        }
      });
    });
  });

  async function runUnrestrictedAction(item:WorkItem,fn:()=>Promise<void>,onError=(message:string)=>setStatus(message)){
    if(isDisconnected() || working().some(w=>sameWork(w,item)))return false;
    working.set([...working(),item]);
    try{
      await fn();
      return true;
    }catch(e){
      const msg=formatAccessError(e);
      if(optimisticConflictPattern.test(msg))void refresh(item.root);
      onError(msg);
      return false;
    }finally{
      working.set(working().filter(w=>w!==item));
    }
  }

  function reclaimSession(root=activeRepo(),rid=requirement()){
    if(!root || !rid)return Promise.resolve(false);
    return runUnrestrictedAction({action:'handoff-reclaim',root,id:rid},async()=>{
      const res=await request<RepoSnapshotResponse|{snapshot?:RepoSnapshotResponse}>('/handoff/reclaim',{root,requirement:rid});
      const snapPayload=(res && typeof res==='object' && 'snapshot' in res && res.snapshot)?res.snapshot:res;
      if(snapPayload && typeof snapPayload==='object' && ('seq' in snapPayload || 'delta' in snapPayload || 'unchanged' in snapPayload)){
        const merged=ingestRepoSnapshot(root,snapPayload as RepoSnapshotResponse,snapshots()[root],true);
        if(merged)storeSnapshot(root,merged);
      }else{
        await refresh(root);
      }
      federation?.onSessionTransferred?.();
      notify(isRemotePeer?'会话已迁回当前 PC':'会话已迁回本机','success');
    });
  }

  return {
    request,peerId,isRemotePeer,peerRole,
    bindFederation,
    snapshotStore:()=>isSnapshotStoreUsable()?currentSnapshotStore():null,
    activeSessionSlice:(root=activeRepo(),rid=requirement())=>
      isSnapshotStoreUsable() && root?currentSnapshotStore().activeSessionSlice(machineId,root,rid):null,
    repoSummary:(root=activeRepo())=>
      isSnapshotStoreUsable() && root?currentSnapshotStore().repoSummary(machineId,root):null,
    resolvePeerName:(id:string)=>federation?.resolvePeerName?.(id) || id,
    canHandoff:()=>federation?.canHandoff?.()??false,
    requestHandoff:(mode:'transfer'|'patch',root=activeRepo(),rid=requirement(),candidate=selectedRequirement()?.candidate)=>
      federation?.onRequestHandoff?.(mode,root,rid,candidate),
    jumpToPeer:(targetPcId:string,root=activeRepo(),rid=requirement())=>
      federation?.onJumpToPeer?.(targetPcId,root,rid),
    repos,expandedRepos,activeRepo,snapshots,repoFor,searchSessions,messageSearch,agentCatalog,predictConfig,
    listSourceDirectory:async(root:string,path:string,signal:AbortSignal)=>{
      const res=await request<SourceEntry[]|{entries:SourceEntry[]}>('/files/list',{root,path},{signal});
      return Array.isArray(res)?res:(res?.entries??[]);
    },
    readSourceFile:async(root:string,path:string,signal:AbortSignal)=>{
      const res=await request<string|{content:string}>('/files/read',{root,path},{signal});
      return typeof res==='string'?res:(res?.content??'');
    },
    askSourceQuestion:(input:SourceSelection & {question:string})=>askSourceQuestion(request,input),
    snapshot,repo,requirement,selectedRequirement,messages,queuedMessages,interrupting,activeQuestion,questionKey,
    sessionTasks,enabledSessionTasks,sessionTasksById,
    candidateCardState,setCandidateCardState,candidateReviewState,setCandidateReviewState,
    sessionHandedOff,reclaimSession,
    sessionReadOnly,setSessionReadOnly,sessionModeError,hasSessionTasks,hasSessionBoardPosts,canInspectTasks,
    boardPosts:sessionBoardPosts,boardAttachments,sessionAttention,
    status,setStatus,
    deliveryError,clearDeliveryError:()=>deliveryError.set(null),
    mobile,openNotification,pickStatus,cancelPick:()=>pickers()[draftKey()]?.controller.abort(),readOnly,disconnected:isDisconnected,busy,discussing,agents,setAgents,editAgentOptions,
    addRepoOpen,setAddRepoOpen:(v:boolean)=>addRepoOpen.set(v),
    addRepoPath,setAddRepoPath:(v:string)=>addRepoPath.set(v),
    actionBusy,repoLoading:(root:string)=>loadingRoots().includes(root),adding,addRepoError,addRepoLoading,openAddRepoDialog,submitAddRepo,pickAndOpenRepo,
    workspacesRepo,workspacesError,openWorkspaces,closeWorkspaces,activeInspector,previousInspector,inspectorAnimatedSeq,diffExpanded,
    diffFilePickerOpen,setDiffFilePickerOpen:(v:boolean)=>diffFilePickerOpen.set(v),
    openWideDiff,closeWideDiff,
    setCanDock:(fn:()=>boolean)=>{canDockInspector=fn;},
    openInspector,closeInspector,stepBackInspector,toggleTasksInspector,openBoardInspector,toggleSourceInspector,
    removeRepo,toggleRepoExpanded,selectRequirement,startNewRequirement,refresh,refreshWorkspace,
    sendCoordinator,sendDiscussion,promoteQueuedMessage,recallQueuedMessage,deleteQueuedMessage,confirmDiscussion,planDiscussion,submitFindings,wakeTask,
    rollbackDirectTask,promoteDirectTasks,directRollbackConflict,clearDirectRollbackConflict,directPromoteError,clearDirectPromoteError,
    setSkipVerification,reviewerEnabled,setReviewerEnabled,reviewerConfig,setReviewerConfig,manage,diff,reveal,removeWorktree,pruneWorktrees,
    canAppendDraftText,appendDraftText,
    draftKey,draftValue,setDraftValue,fillDraft,focusComposer,blurComposer,insertComposerNewline,bindComposer,unbindComposer,
    composerEditing,composerComposing,newRequirementSeq,clearDraftFor,restoreDraftFor,
    registerCodeRefDrag,codeRefDrop,
    draftRefs,addCodeRef,removeCodeRef,highlightedCodeRefId,draftTask:()=>sessionReadOnly()?undefined:draftTasks()[draftKey()],selectDraftTask,removeDraftTask,
    skills,skillsLoading,skillsError,skillsStale,loadSkills,
    draftAttachments,attachPaths,removeAttachment,imagePreviews,messagePreviews,messageAttachments,
    messagePreviewKey:(path:string,scope?:MessagePreviewScope)=>resolvePreviewKey(path,scope,true),
    messagePreview:(path:string,scope?:MessagePreviewScope)=>messagePreviews()[resolvePreviewKey(path,scope,true)],
    previewLoading:(path:string,scope?:MessagePreviewScope)=>previewReads().includes(path) || messagePreviewReads().includes(resolvePreviewKey(path,scope,true)),
    messagePreviewLoading:(path:string,scope?:MessagePreviewScope)=>messagePreviewReads().includes(resolvePreviewKey(path,scope,true)),
    messagePreviewError:(path:string,scope?:MessagePreviewScope)=>messagePreviewErrors()[resolvePreviewKey(path,scope,true)]??'',
    pasting,picking,composerError,setComposerError,pasteFromEvent,pickFiles,loadAttachmentPreview,loadMessagePreview,loadFullImagePreview,
    dispose
  };
}

export type RepoStore=ReturnType<typeof createRepoStore>;
