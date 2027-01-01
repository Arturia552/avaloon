import {batch,cleanup,computed,effect,keyboardFrame,lifecycle,linkedSignal,network,safeArea,signal,Storage,Text,untracked,View,type JSX} from 'nsh';
import type {createApkUpdate} from './apkUpdate';
import {WorkbenchApp,type WorkbenchNavigation} from '../desktop/WorkbenchApp';
import type {MobileSidebarSearch} from '../desktop/components/RepoSidebar';
import {canonicalAttachmentPath,createRepoStore,isRequirementActive,isTaskActive,type RepoSnapshot,type Requirement,type TaskRow} from '../desktop/store/repoStore';
import {
  Action,IconButton,StatusDot,confirmAlert,hapticNotify,hapticSelection,layoutSpace,
  mobileFloatingHeaderOffset,mobileMinimalCardSurface,pushToast,space,textScale,typeClass
} from '../shared/ui';
import {codedError,formatAccessError,isAbortError,type RequestFn,type RequestOptions} from '../shared/request';
import {getNativeTerminalClientEngine} from '../shared/nativeEngines';
import type {ChatStreamEvent} from '../shared/stream';
import {TERMINAL_ROUTES,type TerminalAttachResponse,type TerminalInputRequest,type TerminalInputResponse,type TerminalStreamEvent} from '../shared/terminal';
import {isAgentOptions} from '../shared/agents';
import type {NotificationLink,RemoteNotice} from '../shared/remote-protocol';
import type {NotificationController} from './notifications';
import {agentOptionsKey,type OfflineCache} from './offlineCache';
import {
  formatHandoffErrorTitle,normalizePeersOverview,PeerHandoffSheet,
  readRequirementHandoff,type HandoffSessionError,type HandoffSheetMode,type PeerOverviewItem
} from './PeerHandoffSheet';
import {
  openNativeWorkspaceClient,remoteEventError,type RemoteClientFactory,type TimerHandle,
  type TimerHooks,type WorkspaceClientEvent,type WorkspaceClientLike,type WorkspaceContext
} from './remoteClient';
import {TextShareBar,type TextShares} from './TextShares';
import {attachmentHandle,buildMobileMediaRequestBody,coordinatorAttachment,pickUploads} from './attachments';
import {mobileUploadPrefix,releasePreviewUrl,repoFilePrefix} from '../shared/chat';
import type {ActiveRoute,Binding,Identity} from './session';

export const DEFAULT_BACKGROUND_GRACE_MS=20_000;
export const DEFAULT_TERMINAL_BACKGROUND_GRACE_MS=300_000;

export function createTerminalKeepAliveTracker(){
  const NativeEngineCtor=getNativeTerminalClientEngine();
  const active=signal(false);

  if(NativeEngineCtor){
    const native=new NativeEngineCtor();

    function onEvent(event:TerminalStreamEvent){
      if(event.peerId || !event.root || event.root==='*')return;
      if(!Number.isSafeInteger(event.generation) || event.generation<0)return;
      active.set(native.keepAliveOnEvent({
        kind:event.kind,
        root:event.root,
        generation:event.generation,
        ...(event.kind==='state'
          ? {
            status:event.status,
            ...(typeof event.interacted==='boolean'?{interacted:event.interacted}:{})
          }
          : {})
      }));
    }

    function inputSession({root,order}:TerminalInputRequest){
      const token=native.keepAliveInputSession(root,order?order.stream:null);
      return token===null?undefined:token;
    }

    function onRpcSuccess(route:string,body:object,result:unknown){
      const bodyRoot=typeof (body as {root?:unknown}).root==='string'?(body as {root:string}).root:'';
      if(route===TERMINAL_ROUTES.input){
        const req=body as TerminalInputRequest;
        const reply=result as TerminalInputResponse|null;
        active.set(native.keepAliveOnInputSuccess({
          root:bodyRoot,
          ok:reply?.ok===true,
          buffered:Boolean(reply?.buffered),
          orderStream:req.order?req.order.stream:null
        }));
        return;
      }
      if(route===TERMINAL_ROUTES.close){
        if(!bodyRoot)return;
        active.set(native.keepAliveOnCloseSuccess(bodyRoot));
        return;
      }
      if(route===TERMINAL_ROUTES.attach || route===TERMINAL_ROUTES.resume || route===TERMINAL_ROUTES.restart){
        if(result===null){
          active.set(native.keepAliveOnCloseSuccess(bodyRoot));
          return;
        }
        if(!result || typeof result!=='object')return;
        const res=result as Partial<TerminalAttachResponse>;
        const root=typeof res.root==='string' && res.root?res.root:bodyRoot;
        const generation=typeof res.generation==='number' && Number.isSafeInteger(res.generation) && res.generation>=0
          ? res.generation
          : null;
        const status=res.status==='running' || res.status==='exited'?res.status:null;
        const interacted=typeof res.interacted==='boolean'?res.interacted:null;
        const inputStream=typeof res.inputStream==='string' && res.inputStream?res.inputStream:null;
        active.set(native.keepAliveOnAttachSuccess({
          root,
          generation,
          status,
          interacted,
          restart:route===TERMINAL_ROUTES.restart,
          inputStream
        }));
      }
    }

    function clear(){
      active.set(native.keepAliveClear());
    }

    return {
      active:()=>active(),
      inputSession,
      onEvent,
      onRpcSuccess,
      clear
    };
  }

  const activeRoots=new Set<string>();
  const sessions=new Map<string,{generation:number|null;running:boolean;stream?:string}>();

  function sync(){
    active.set(activeRoots.size>0);
  }

  function applyState(
    root:string,
    generation:number|null,
    status:string|undefined,
    interacted:boolean|undefined,
    restart=false,
    stream?:string
  ){
    if(!root || root==='*')return;
    const session=sessions.get(root);
    const known=session?.generation??null;
    if(generation!==null && known!==null && generation<known)return;
    const genChanged=generation!==null && generation!==known;

    if(status==='running'){
      // Keep the same identity across detach and same-generation state updates.
      if(!session?.running || restart || genChanged || (stream && stream!==session.stream)){
        sessions.set(root,{generation:generation??known,running:true,stream});
      }
      if(interacted===true){
        activeRoots.add(root);
      }else if(interacted===false || restart || (known!==null && genChanged)){
        activeRoots.delete(root);
      }
    }else if(status==='exited'){
      if(generation===null && known===null)sessions.delete(root);
      else sessions.set(root,{generation:generation??known,running:false});
      activeRoots.delete(root);
    }
    sync();
  }

  function onEvent(event:TerminalStreamEvent){
    if(event.peerId || !event.root || event.root==='*')return;
    if(event.kind==='state'){
      applyState(event.root,event.generation,event.status,event.interacted);
      return;
    }
    const known=sessions.get(event.root)?.generation;
    if(event.kind==='closed' || (known!=null && event.generation>known)){
      applyState(event.root,event.generation,'exited',undefined);
    }
  }

  function inputSession({root,order}:TerminalInputRequest){
    const session=sessions.get(root);
    if(!session?.running || (order && order.stream!==session.stream))return;
    return session;
  }

  function onRpcSuccess(route:string,body:object,result:unknown){
    const bodyRoot=typeof (body as {root?:unknown}).root==='string'?(body as {root:string}).root:'';
    if(route===TERMINAL_ROUTES.input){
      const reply=result as TerminalInputResponse|null;
      if(!bodyRoot || reply?.ok!==true || reply.buffered)return;
      if(sessions.has(bodyRoot) && !inputSession(body as TerminalInputRequest))return;
      activeRoots.add(bodyRoot);
      sync();
      return;
    }
    if(route===TERMINAL_ROUTES.close){
      if(!bodyRoot)return;
      applyState(bodyRoot,null,'exited',undefined);
      return;
    }
    if(route===TERMINAL_ROUTES.attach || route===TERMINAL_ROUTES.resume || route===TERMINAL_ROUTES.restart){
      if(result===null){
        applyState(bodyRoot,null,'exited',undefined);
        return;
      }
      if(!result || typeof result!=='object')return;
      const res=result as Partial<TerminalAttachResponse>;
      const root=typeof res.root==='string' && res.root?res.root:bodyRoot;
      const generation=typeof res.generation==='number' && Number.isFinite(res.generation)?res.generation:null;
      const interacted=typeof res.interacted==='boolean'?res.interacted:undefined;
      applyState(root,generation,res.status,interacted,route===TERMINAL_ROUTES.restart,res.inputStream);
    }
  }

  function clear(){
    if(!activeRoots.size && !sessions.size)return;
    activeRoots.clear();
    sessions.clear();
    sync();
  }

  return {
    active:()=>active(),
    inputSession,
    onEvent,
    onRpcSuccess,
    clear
  };
}

function isActiveRequirement(req:Requirement):boolean{
  return isRequirementActive(req.state)
    || isRequirementActive(req.executionState)
    || req.state==='delivering'
    || req.state==='handing_off'
    || req.candidateReview?.status==='running';
}

function isActiveTask(task:TaskRow):boolean{
  return Boolean(task.enabled) && isTaskActive(task.state);
}

export function hasActiveRepoWork(snapshots:Record<string,RepoSnapshot>):boolean{
  for(const snap of Object.values(snapshots)){
    if((snap.requirements??[]).some(isActiveRequirement))return true;
    if((snap.tasks??[]).some(isActiveTask))return true;
  }
  return false;
}

async function waitForAgentOptions<T>(request:Promise<T>,signal?:AbortSignal){
  if(!signal)return request;
  let cancel!:()=>void;
  const aborted=new Promise<never>((_,reject)=>{
    cancel=()=>reject(signal.reason);
    signal.addEventListener('abort',cancel,{once:true});
  });
  try{return await Promise.race([request,aborted]);}
  finally{signal.removeEventListener('abort',cancel);}
}

export function createWorkspaceConnection(options:{
  binding:Binding|(()=>Binding);
  identity:Identity;
  remoteClient?:RemoteClientFactory;
  timing?:TimerHooks;
  cache:Promise<OfflineCache>;
  status:(status:string,route?:ActiveRoute)=>void;
  onBinding?:(binding:Binding)=>void;
  error:(message:string)=>void;
  onOnline?:()=>void;
  onNotice?:(notice:RemoteNotice)=>boolean|Promise<boolean>;
  activeRepo?:()=>string;
  isActive?:()=>boolean;
  getNetwork?:()=>{online:boolean;kind:string};
  keepAliveInBackground?:()=>boolean;
  terminalKeepAlive?:()=>boolean;
}){
  const {cache:ready}=options;
  const getBinding=typeof options.binding==='function'?options.binding:()=>options.binding as Binding;
  const isActive=options.isActive??(()=>lifecycle()==='active');
  const getNetwork=options.getNetwork??network;
  const keepAliveInBackground=options.keepAliveInBackground??(()=>false);
  const terminalKeepAlive=options.terminalKeepAlive??(()=>false);
  const scheduleTimer=(fn:()=>void,ms:number):TimerHandle=>options.timing?.setTimeout?options.timing.setTimeout(fn,ms):setTimeout(fn,ms);
  const cancelTimer=(handle:TimerHandle)=>{
    if(options.timing?.clearTimeout)options.timing.clearTimeout(handle);
    else clearTimeout(handle as ReturnType<typeof setTimeout>);
  };
  const online=signal(false);
  const foregroundRevision=signal(0);
  let binding=untracked(getBinding);
  let lastBinding=binding;
  let client:WorkspaceClientLike|undefined;
  let pendingContext:WorkspaceContext|undefined;
  let closed=false,externalBusy=false,transfers=0;
  let connection:AbortController|undefined;
  let pendingOptions=new Map<string,Promise<unknown>>();
  let onOnlineTimer:TimerHandle|undefined;
  let flushTimer:TimerHandle|undefined;
  const lifetime=new AbortController();
  const listeners=new Set<(topic:string)=>void>();
  const terminalListeners=new Set<(event:TerminalStreamEvent)=>void>();
  const streamListeners=new Set<(event:ChatStreamEvent)=>void>();
  const bufferedTopics=new Set<string>();
  const previewUrls=new Map<string,(()=>void)|null>();
  const dispatch=(topic:string)=>{for(const fn of listeners)fn(topic);};
  const dispatchTerminal=(event:TerminalStreamEvent)=>{for(const fn of terminalListeners)fn(event);};
  const dispatchStream=(event:ChatStreamEvent)=>{for(const fn of streamListeners)fn(event);};
  const clearStreams=()=>dispatchStream({kind:'clear',root:'*',requirement:'*',analysis:'',seq:0});
  function releaseTrackedPreviewUrl(url:string){
    const unbind=previewUrls.get(url);
    if(unbind===undefined)return;
    previewUrls.delete(url);
    unbind?.();
    releasePreviewUrl(url);
  }
  function releaseAllTrackedPreviewUrls(){
    for(const [url,unbind] of previewUrls){
      unbind?.();
      releasePreviewUrl(url);
    }
    previewUrls.clear();
  }
  function trackPreviewUrl(url:string,reqSignal?:AbortSignal):string{
    if(closed || lifetime.signal.aborted || reqSignal?.aborted){
      releasePreviewUrl(url);
      return url;
    }
    if(reqSignal){
      const onAbort=()=>releaseTrackedPreviewUrl(url);
      reqSignal.addEventListener('abort',onAbort,{once:true});
      previewUrls.set(url,()=>reqSignal.removeEventListener('abort',onAbort));
    }else{
      previewUrls.set(url,null);
    }
    return url;
  }
  function flushCache(){
    void ready.then(cache=>cache.flush()).catch(()=>{});
  }
  function clearFlushTimer(){
    if(flushTimer!==undefined){
      cancelTimer(flushTimer);
      flushTimer=undefined;
    }
  }
  const notify=(topic:string)=>{
    if(!isActive() || flushTimer!==undefined){
      if(topic==='*'){
        bufferedTopics.clear();
        bufferedTopics.add('*');
      }else if(!bufferedTopics.has('*')){
        bufferedTopics.add(topic);
      }
      return;
    }
    if(topic==='*')bufferedTopics.clear();
    dispatch(topic);
  };
  function flushBufferedTopics(){
    clearFlushTimer();
    if(closed || !isActive() || !untracked(online) || !bufferedTopics.size)return;
    batch(()=>{
      const active=options.activeRepo?.();
      let remaining=4;
      if(active && bufferedTopics.delete(active)){
        dispatch(active);
        remaining--;
      }
      for(const topic of bufferedTopics){
        if(!isActive())break;
        bufferedTopics.delete(topic);
        dispatch(topic);
        if(--remaining===0)break;
      }
    });
    if(!closed && isActive())scheduleFlushBufferedTopics();
  }
  function scheduleFlushBufferedTopics(){
    if(!bufferedTopics.size || flushTimer!==undefined)return;
    flushTimer=scheduleTimer(flushBufferedTopics,0);
  }
  function syncExternalBusy(){
    const next=Boolean(transfers || pendingOptions.size);
    if(externalBusy===next)return;
    externalBusy=next;
    if(!closed)client?.setExternalBusy(next);
  }
  const trackTransfer=async <T,>(work:Promise<T>)=>{
    transfers++;
    syncExternalBusy();
    try{return await work;}
    finally{transfers--;syncExternalBusy();}
  };
  function resetSession(message='连接已断开'){
    if(onOnlineTimer!==undefined){
      cancelTimer(onOnlineTimer);
      onOnlineTimer=undefined;
    }
    clearFlushTimer();
    bufferedTopics.clear();
    pendingOptions=new Map();
    syncExternalBusy();
    connection?.abort(codedError(message,'ERR_SESSION_CLOSED'));
    connection=undefined;
  }
  function activate(session:WorkspaceClientLike,route:ActiveRoute,handover:boolean){
    const wasOnline=untracked(online) || handover;
    resetSession(wasOnline?'连接已切换':'连接已断开');
    const activeConn=new AbortController();
    connection=activeConn;
    online.set(true);
    options.status('已加密连接',route);
    if(wasOnline)foregroundRevision.set(untracked(foregroundRevision)+1);
    notify('*');
    if(!closed && options.onOnline){
      onOnlineTimer=scheduleTimer(()=>{
        onOnlineTimer=undefined;
        if(client===session && connection===activeConn && !closed)options.onOnline?.();
      },0);
    }
  }
  function applyEvents(session:WorkspaceClientLike,events:WorkspaceClientEvent[]){
    batch(()=>{
      for(const event of events){
        if(closed || client!==session)break;
        switch(event.kind){
          case 'binding':
            binding=event.binding;
            options.onBinding?.(event.binding);
            break;
          case 'status':
            if(event.status==='connecting'){
              options.status('正在连接');
            }else if(event.status==='reconnecting'){
              options.status('正在重连');
            }else if(event.status==='online' && event.route){
              activate(session,event.route,Boolean(event.handover));
            }else if(event.status==='offline'){
              resetSession();
              online.set(false);
              clearStreams();
              options.status('离线只读');
            }
            break;
          case 'topic':
            if(untracked(online))notify(event.topic);
            break;
          case 'terminal':
            if(untracked(online))dispatchTerminal(event.terminal);
            break;
          case 'stream':
            if(untracked(online) && isActive())dispatchStream(event.stream);
            break;
          case 'notice':{
            const {notice}=event;
            if(notice.pc!==binding.pc || !options.onNotice){
              session.ackNotice(notice.id,false);
              break;
            }
            void (async()=>{
              let handled=false;
              try{handled=Boolean(await options.onNotice!(notice));}catch{}
              if(!closed && client===session)session.ackNotice(notice.id,handled);
            })();
            break;
          }
          case 'error':
            options.error(formatAccessError(remoteEventError(event)));
            break;
          case 'background':
            clearFlushTimer();
            flushCache();
            break;
          case 'resume':
            foregroundRevision.set(untracked(foregroundRevision)+1);
            scheduleFlushBufferedTopics();
            break;
        }
      }
    });
  }
  effect(()=>{
    if(closed)return;
    const current=getBinding();
    const updated=current!==lastBinding && current!==binding;
    const switchedPc=updated && (current.pc!==binding.pc || current.host_pk!==binding.host_pk);
    lastBinding=current;
    if(updated)binding=current;
    if(switchedPc)releaseAllTrackedPreviewUrls();
    const net=getNetwork(),active=isActive();
    const keepAlive=!active && keepAliveInBackground();
    const termKeepAlive=!active && !keepAlive && terminalKeepAlive();
    const nextContext:WorkspaceContext={
      active,online:net.online,networkKind:net.kind,keepAlive,terminalKeepAlive:termKeepAlive,
      ...(updated?{binding}:{})
    };
    pendingContext=nextContext;
    untracked(()=>{client?.updateContext(nextContext);});
  });
  async function start(){
    const cache=await ready;
    if(closed)return;
    const initialContext:WorkspaceContext=pendingContext
      ? {
        active:pendingContext.active,
        online:pendingContext.online,
        networkKind:pendingContext.networkKind,
        keepAlive:pendingContext.keepAlive,
        terminalKeepAlive:pendingContext.terminalKeepAlive
      }
      : {
        active:untracked(isActive),
        online:untracked(getNetwork).online,
        networkKind:untracked(getNetwork).kind,
        keepAlive:false,
        terminalKeepAlive:false
      };
    const openedContext=pendingContext;
    const opener=options.remoteClient?.openWorkspace??openNativeWorkspaceClient;
    const next=await opener({
      identity:options.identity,
      binding,
      context:initialContext,
      cache
    });
    if(closed){
      next.close();
      next.dispose?.();
      return;
    }
    client=next;
    if(pendingContext && pendingContext!==openedContext){
      next.updateContext(pendingContext);
    }
    if(externalBusy)next.setExternalBusy(true);
    while(!closed){
      const events=await next.nextEvents();
      if(closed || !events.length)break;
      applyEvents(next,events);
    }
  }
  void start().catch(error=>{
    if(closed)return;
    dispose();
    options.status('离线只读');
    options.error(formatAccessError(error));
  });
  function dispose(deferSignal=false){
    if(closed)return;
    closed=true;
    const activeClient=client;
    client=undefined;
    activeClient?.close();
    activeClient?.dispose?.();
    lifetime.abort();
    resetSession();
    releaseAllTrackedPreviewUrls();
    if(untracked(online)){
      if(deferSignal)queueMicrotask(()=>online.set(false));
      else online.set(false);
    }
    listeners.clear();
    terminalListeners.clear();
    streamListeners.clear();
    flushCache();
  }
  cleanup(()=>dispose(true));

  const request:RequestFn=async <T,>(route:string,body:object,reqOptions?:RequestOptions)=>{
    const isTerminal=route.startsWith('/terminal/');
    const cache=isTerminal?undefined:await ready;
    lifetime.signal.throwIfAborted();reqOptions?.signal?.throwIfAborted();
    if(route==='/open-local-path')throw Error('本地路径仅支持在主机桌面端打开');
    if(!online() || !client || !connection){
      if(isTerminal)throw Error('PC 未连接，终端连接已断开');
      if(route==='/agent-options' && reqOptions?.forceRefresh)throw Error('PC 未连接');
      const value=await cache!.readAsync(route,body);
      lifetime.signal.throwIfAborted();reqOptions?.signal?.throwIfAborted();
      return value as T;
    }
    const session=client;
    const activeConn=connection;
    if(route==='/agent-options'){
      const key=agentOptionsKey(body);
      if(!reqOptions?.forceRefresh){
        const cached=await waitForAgentOptions(
          cache!.freshAgentOptionsAsync(body).catch(()=>undefined),
          reqOptions?.signal
        );
        lifetime.signal.throwIfAborted();reqOptions?.signal?.throwIfAborted();
        if(connection!==activeConn || closed)throw codedError('连接已切换','ERR_SESSION_CLOSED');
        if(cached!==undefined)return cached as T;
      }
      const pending=pendingOptions;
      let query=pending.get(key);
      if(!query){
        query=(async()=>{
          const value=await session.request(route,body,{signal:activeConn.signal});
          if(connection!==activeConn || closed)throw codedError('连接已切换','ERR_SESSION_CLOSED');
          if(!isAgentOptions(value,(body as {provider?:string}).provider))throw Error('模型目录响应无效');
          return value;
        })().finally(()=>{pending.delete(key);syncExternalBusy();});
        pending.set(key,query);
        syncExternalBusy();
      }
      return await waitForAgentOptions(query,reqOptions?.signal) as T;
    }
    if(route==='/attachments/pick'){
      const signal=AbortSignal.any([activeConn.signal,reqOptions?.signal??lifetime.signal]);
      return await pickUploads(
        {
          request:session.request,
          uploadBinary:session.uploadBinary,
          uploadFile:session.uploadFile,
          trackTransfer
        },
        signal,
        (body as {attached:string[]}).attached,
        reqOptions?.onUploadProgress
      ) as T;
    }
    if(route==='/attachments/cancel'){
      const path=(body as {path:string}).path;
      if(path.startsWith(repoFilePrefix))return {} as T;
      body={handle:attachmentHandle(path)};
    }
    if(['/pick','/reveal','/projects/remove','/projects/migrate','/attachments/paste','/attachments/paste-clipboard'].includes(route))
      throw Error('请在 PC 上操作');
    if(route==='/attachments/preview'){
      const {path,maxDimension,root,requirement}=body as {
        path:string;maxDimension?:number;root?:string;requirement?:string;
      };
      const scope={
        ...(maxDimension!==undefined?{maxDimension}:{}),
        ...(root?{root}:{}),
        ...(requirement?{requirement}:{})
      };
      body=path.startsWith(mobileUploadPrefix)
        ? {handle:attachmentHandle(path),...scope,binary:true}
        : {path:canonicalAttachmentPath(path),...scope,binary:true};
    }
    if(route==='/attachments/media')body=buildMobileMediaRequestBody(body,canonicalAttachmentPath);
    const fields=body as {attachments?:string[];action?:string};
    if(fields.attachments?.length && route==='/coordinator')
      body={...body,attachments:fields.attachments.map(coordinatorAttachment)};
    const isMediaRoute=route==='/attachments/media';
    const requestOptions=(route==='/attachments/preview' || isMediaRoute)
      ? {
        ...reqOptions,
        signal:AbortSignal.any(
          reqOptions?.signal
            ? [activeConn.signal,lifetime.signal,reqOptions.signal]
            : [activeConn.signal,lifetime.signal]
        )
      }
      : reqOptions;
    let value:T;
    try{
      const pendingReq=session.request<T>(route,body,requestOptions);
      value=await (isMediaRoute?trackTransfer(pendingReq):pendingReq);
    }catch(err){
      reqOptions?.signal?.throwIfAborted();
      if(connection!==activeConn || closed || activeConn.signal.aborted)throw codedError('连接已切换','ERR_SESSION_CLOSED');
      lifetime.signal.throwIfAborted();
      throw err;
    }
    reqOptions?.signal?.throwIfAborted();
    if(connection!==activeConn || closed || activeConn.signal.aborted)throw codedError('连接已切换','ERR_SESSION_CLOSED');
    lifetime.signal.throwIfAborted();
    if(route==='/attachments/preview' && value && typeof value==='object'){
      const preview=value as {mime?:unknown;blob?:unknown};
      if(typeof preview.mime==='string' && preview.blob instanceof Blob){
        const dataUrl=trackPreviewUrl(URL.createObjectURL(preview.blob),reqOptions?.signal);
        return {mime:preview.mime,dataUrl} as T;
      }
    }
    if(isMediaRoute && value && typeof value==='object'){
      const media=value as {mime?:unknown;bytes?:unknown;name?:unknown;blob?:unknown};
      if(typeof media.mime==='string' && media.blob instanceof Blob){
        const url=trackPreviewUrl(URL.createObjectURL(media.blob));
        const bytes=typeof media.bytes==='number' && Number.isFinite(media.bytes) && media.bytes>=0
          ? media.bytes
          : media.blob.size;
        return {
          mime:media.mime,
          bytes,
          ...(typeof media.name==='string' && media.name?{name:media.name}:{}),
          url
        } as T;
      }
    }
    if(route==='/coordinator' && fields.action!=='diff')hapticNotify('success');
    return value;
  };
  const subscribe:NonNullable<RequestFn['subscribe']>=listener=>{listeners.add(listener);return ()=>listeners.delete(listener);};
  const subscribeTerminal:NonNullable<RequestFn['subscribeTerminal']>=listener=>{terminalListeners.add(listener);return ()=>terminalListeners.delete(listener);};
  const subscribeStream:NonNullable<RequestFn['subscribeStream']>=listener=>{streamListeners.add(listener);return ()=>streamListeners.delete(listener);};
  return {
    request:Object.assign(request,{subscribe,subscribeTerminal,subscribeStream,foregroundRevision:()=>foregroundRevision()}),
    online:()=>online(),
    dispose:()=>dispose(false)
  };
}

export function Workspace(p:{binding:Binding;identity:Identity;remoteClient?:RemoteClientFactory;cache:Promise<OfflineCache>;remembered:()=>boolean;link:()=>NotificationLink|null;consume:(link:NotificationLink)=>void;
  shares:TextShares;
  onBinding?:(binding:Binding)=>void;
  cacheFor?:(pc:string)=>Promise<OfflineCache>;
  pairedBindings?:()=>Binding[];onSwitchPc?:(pc:string,target?:{root?:string;req?:string})=>void;
  handoffTarget?:()=>{pc:string;root?:string;req?:string}|null;consumeHandoffTarget?:(val:{pc:string;root?:string;req?:string})=>void;
  pairing?:()=>boolean;suppressErrorBanner?:()=>boolean;notifications?:NotificationController;apk?:ReturnType<typeof createApkUpdate>;
  remoteSettings?:(close:()=>void)=>JSX.Element;remoteStatus?:()=>{name:string;status:string;tone:import('../shared/ui').SemanticTone};back:(handler:()=>boolean)=>void;status:(status:string,route?:ActiveRoute)=>void;error:(message:string)=>void}){
  const pc=()=>p.binding.pc;
  let closed=false;
  const lifetime=new AbortController();
  let currentSession=()=>({root:'',req:''});
  let hasActiveWork=()=>false;
  let isHandoffOpen=()=>false;
  let currentNav:WorkbenchNavigation|null=null;
  const navigation=signal<WorkbenchNavigation|null>(null);
  const getNav=()=>navigation()??currentNav;
  const handoffMode=signal<HandoffSheetMode>('handoff');
  const peers=signal<PeerOverviewItem[]>([]);
  const peersLoading=signal(false);
  const peersLoaded=signal(false);
  const peersError=signal('');
  const reclaiming=signal(false);
  const terminalTracker=createTerminalKeepAliveTracker();
  const sessionVisible=()=>(getNav()?.sessionVisible()??false) && !isHandoffOpen();
  const sessionViewVisible=()=>lifecycle()==='active' && !(p.pairing?.()??false) && sessionVisible();
  cleanup(()=>{closed=true;lifetime.abort();});
  const {request:rawRequest,online}=createWorkspaceConnection({
    binding:()=>p.binding,identity:p.identity,remoteClient:p.remoteClient,cache:p.cache,
    status:(next,route)=>{
      if(next==='离线只读')terminalTracker.clear();
      p.status(next,route);
    },
    error:p.error,onBinding:p.onBinding,
    keepAliveInBackground:()=>Boolean(
      p.notifications?.enabled()
      && p.notifications?.permission()==='granted'
      && hasActiveWork()
    ),
    terminalKeepAlive:()=>(getNav()?.terminalOpen()??false) || terminalTracker.active(),
    activeRepo:()=>currentSession().root,
    onOnline:()=>{void p.notifications?.requestOnFirstConnect().catch(()=>{});},
    onNotice:notice=>{
      if(!p.notifications)return false;
      const {root,req}=currentSession();
      return p.notifications.handleNotice(notice,untracked(()=>({
        active:lifecycle()==='active',
        pairing:p.pairing?.()??false,
        sessionVisible:sessionVisible(),
        pc:pc(),
        root,
        req
      })));
    }
  });
  const stopTerminalTracking=rawRequest.subscribeTerminal(event=>terminalTracker.onEvent(event));
  cleanup(stopTerminalTracking);
  const trackedRequest:RequestFn=async <T,>(route:string,body:object,reqOptions?:RequestOptions)=>{
    const input=route===TERMINAL_ROUTES.input?body as TerminalInputRequest:undefined;
    const session=input?terminalTracker.inputSession(input):undefined;
    const value=await rawRequest<T>(route,body,reqOptions);
    if(route.startsWith('/terminal/') && !closed && untracked(online)){
      if(!input || input.order)reqOptions?.signal?.throwIfAborted();
      if(!input || (session && terminalTracker.inputSession(input)===session)){
        terminalTracker.onRpcSuccess(route,body,value);
      }
    }
    return value;
  };
  const request=Object.assign(trackedRequest,{
    subscribe:rawRequest.subscribe,
    subscribeTerminal:rawRequest.subscribeTerminal,
    subscribeStream:rawRequest.subscribeStream,
    foregroundRevision:rawRequest.foregroundRevision
  });
  const key=(group:string,name:string)=>'mobile-'+group+'/'+pc()+'/'+name;
  const store=(key:string,value:string|null)=>!p.remembered()?Promise.resolve():value===null?Storage.removeItem(key):Storage.setItem(key,value);
  const repoKey=(name:string)=>name.startsWith('repo-drafts')?key('draft',name.replace('repo-drafts','repo/state')):key('layout',name);
  const readOnly=()=>!online();
  const repo=createRepoStore({request,readOnly,notify:pushToast,confirm:confirmAlert,storage:{
    getItem:name=>Storage.getItem(repoKey(name)),
    setItem:(name,value)=>store(repoKey(name),value),
    removeItem:name=>store(repoKey(name),null)
  }});
  const activeWork=computed(()=>hasActiveRepoWork(repo.snapshots()));
  hasActiveWork=()=>activeWork();
  currentSession=()=>({root:untracked(repo.activeRepo),req:untracked(repo.requirement)});
  const pairedBindings=()=>p.pairedBindings?.()??[p.binding];
  const mobileSearch:MobileSidebarSearch={
    sources:()=>{
      const others=p.cacheFor && p.onSwitchPc?pairedBindings().filter(b=>b.pc!==pc()):[];
      return [p.binding,...others].map(binding=>{
        const current=binding.pc===pc();
        return {
          pcId:current?'local':binding.pc,
          pcName:binding.name || binding.pc,
          store:current?repo:undefined,
          searchCache:async (query,abort)=>{
            const cache=await (p.cacheFor?.(binding.pc)??p.cache);
            abort.throwIfAborted();
            return cache.searchCachedSessions(query,abort);
          }
        };
      });
    },
    open:(target,hit)=>switchPc(target,{root:hit.root,req:hit.id})
  };

  const handoffOpen=linkedSignal(()=>{
    void repo.activeRepo();
    void repo.requirement();
    return false;
  });
  isHandoffOpen=handoffOpen;

  const handoffError=linkedSignal<HandoffSessionError|null>(()=>{
    void repo.activeRepo();
    void repo.requirement();
    return null;
  });
  const currentHandoffError=computed<HandoffSessionError|null>(()=>{
    const err=handoffError();
    if(!err)return null;
    return err.root===repo.activeRepo() && err.requirement===repo.requirement()?err:null;
  });
  function handleHandoffErrorChange(next:HandoffSessionError|null){
    if(!next){
      handoffError.set(null);
      return;
    }
    if(next.root===untracked(repo.activeRepo) && next.requirement===untracked(repo.requirement)){
      handoffError.set(next);
    }
  }
  function dismissHandoffError(){
    hapticSelection();
    handoffError.set(null);
  }

  let peerFetchSeq=0;
  async function refreshPeers(){
    if(!online()){
      batch(()=>{
        peers.set([]);
        peersLoading.set(false);
        peersLoaded.set(false);
        peersError.set('');
      });
      return;
    }
    const seq=++peerFetchSeq;
    peersLoading.set(true);
    try{
      const root=untracked(repo.activeRepo);
      const raw=await request<unknown>('/peers/overview',root?{root}:{},{signal:lifetime.signal});
      if(!closed && seq===peerFetchSeq){
        batch(()=>{
          peers.set(normalizePeersOverview(raw,pc()));
          peersError.set('');
          peersLoaded.set(true);
          peersLoading.set(false);
        });
      }
    }catch(err){
      if(!closed && seq===peerFetchSeq){
        batch(()=>{
          if(!isAbortError(err))peersError.set(formatAccessError(err,'获取在线设备失败，请重试'));
          peersLoading.set(false);
        });
      }
    }
  }

  let lastPeerLookupKey='';
  effect(()=>{
    if(!online())return;
    const req=repo.selectedRequirement();
    const handoffPc=readRequirementHandoff(req).handoffToPc;
    if(!handoffPc)return;
    const knownIds=new Set([...pairedBindings().map(b=>b.pc),...untracked(peers).map(x=>x.pcId)]);
    if(knownIds.has(handoffPc))return;
    const lookupKey=pc()+'\0'+handoffPc;
    if(lookupKey===lastPeerLookupKey)return;
    lastPeerLookupKey=lookupKey;
    queueMicrotask(()=>{if(!closed)void refreshPeers();});
  });

  async function reclaimSession():Promise<boolean>{
    const root=repo.activeRepo(),requirement=repo.requirement();
    if(!root || !requirement || !online() || reclaiming())return false;
    const {handoffToPc}=readRequirementHandoff(repo.selectedRequirement());
    reclaiming.set(true);
    try{
      await request('/handoff/reclaim',{
        root,
        requirement,
        ...(handoffToPc?{targetPcId:handoffToPc}:{})
      },{signal:lifetime.signal});
      if(closed)return false;
      hapticNotify('success');
      await repo.refresh(root);
      if(closed)return false;
      pushToast('会话已迁回当前 PC','success');
      return true;
    }catch(err){
      if(!closed && !isAbortError(err)){
        p.error(formatAccessError(err));
        hapticNotify('error');
      }
      return false;
    }finally{
      if(!closed)reclaiming.set(false);
    }
  }

  function openHandoff(mode:HandoffSheetMode='handoff'){
    hapticSelection();
    if(keyboardFrame().height>0)repo.blurComposer();
    batch(()=>{handoffMode.set(mode);handoffOpen.set(true);});
  }

  function switchPc(targetPcId:string,target?:{root?:string;req?:string}){
    p.onSwitchPc?.(targetPcId,target);
  }

  effect(()=>{
    const target=p.handoffTarget?.();
    const connected=online();
    const roots=repo.repos();
    const currentPc=pc();
    if(!target || target.pc!==currentPc || !target.req || !roots.length)return;
    if(!connected && target.root && !roots.includes(target.root))return;
    let current=true;
    const preferredRoot=target.root && roots.includes(target.root)?target.root:roots[0];
    const reqId=target.req;
    queueMicrotask(()=>{
      const live=()=>current && !closed && p.handoffTarget?.()===target;
      if(!live())return;
      void repo.openNotification(preferredRoot,reqId,live).then(()=>{
        if(live()){p.error('');p.consumeHandoffTarget?.(target);}
      }).catch(e=>{
        if(live() && connected){p.error(formatAccessError(e));p.consumeHandoffTarget?.(target);}
      });
    });
    return ()=>{current=false;};
  });

  let lastCleared='';
  effect(()=>{
    const visible=sessionViewVisible();
    const root=repo.activeRepo();
    const req=repo.requirement();
    const currentPc=pc();
    if(!visible || !root || !req){
      lastCleared='';
      return;
    }
    const sessionKey=currentPc+'\0'+root+'\0'+req;
    if(sessionKey===lastCleared)return;
    let current=true;
    queueMicrotask(()=>{
      if(!current || closed || sessionKey===lastCleared)return;
      lastCleared=sessionKey;
      void p.notifications?.clearSession({pc:currentPc,root,req}).catch(()=>{});
    });
    return ()=>{current=false;};
  });
  effect(()=>{
    const nav=navigation(),link=p.link(),connected=online();
    if(!nav || !link || link.pc!==pc())return;
    let current=true;
    queueMicrotask(()=>{
      const live=()=>current && !closed && p.link()===link;
      if(!live())return;
      void nav.open(link,live).then(()=>{
        if(live()){p.error('');p.consume(link);}
      }).catch(e=>{
        if(live()){p.error(formatAccessError(e));if(connected)p.consume(link);}
      });
    });
    return ()=>{current=false;};
  });

  const activeSessionHeaderVisible=computed(()=>
    Boolean(repo.repo() && repo.requirement())
    && (getNav()?.sessionVisible()??true)
    && !repo.activeInspector()
  );
  const isHandedOff=computed(()=>readRequirementHandoff(repo.selectedRequirement()).isHandedOff);
  const showHandoffErrorBanner=computed<HandoffSessionError|null>(()=>{
    const err=currentHandoffError();
    if(!err || handoffOpen() || (p.pairing?.()??false) || (p.suppressErrorBanner?.()??false))return null;
    if(!activeSessionHeaderVisible() || !sessionVisible())return null;
    return err;
  });

  return <View class="flex-1" style={{minWidth:0,minHeight:0,flexDirection:'column',position:'relative'}}>
    <WorkbenchApp request={request} repo={repo} mobileMachineId={pc()} mobileSearch={mobileSearch} apkSettings={p.apk?.render} apkStatusDot={p.apk?.statusDot} remoteSettings={p.remoteSettings} remoteStatus={p.remoteStatus}
      mobileSessionActions={{
        canHandoff:activeSessionHeaderVisible,
        openHandoff:()=>openHandoff(currentHandoffError()?.mode??'handoff'),
        isHandedOff
      }}
      readOnly={readOnly} openingRequirement={()=>p.link()?.pc===pc() || p.handoffTarget?.()?.pc===pc()} onNavigation={nav=>{
      currentNav=nav;
      queueMicrotask(()=>{if(!closed)navigation.set(nav);});
      p.back(()=>{
        if(handoffOpen()){handoffOpen.set(false);return true;}
        return nav.back();
      });
    }} layoutStorage={{
      read:name=>Storage.getItem(key('layout',name)),write:(name,value)=>store(key('layout',name),value)
    }}/>

    <If when={showHandoffErrorBanner()}>
      {err=><View testID="workspace-handoff-error-banner"
        style={{
          position:'absolute',
          top:mobileFloatingHeaderOffset(safeArea().top)+space.sm,
          left:space.md,
          right:space.md,
          zIndex:26,
          pointerEvents:'box-none'
        }}>
        <View accessibilityLiveRegion="polite"
          class={`flex-row flex-wrap items-center justify-end ${layoutSpace.rowPad} ${layoutSpace.inlineGap}`}
          style={mobileMinimalCardSurface({tone:'danger',radius:16})}>
          <View class={`flex-row items-start ${layoutSpace.inlineGap}`} style={{minWidth:0,flexGrow:1,flexShrink:1,flexBasis:Math.round(168*textScale())}}>
            <View class="pt-1" style={{flexShrink:0}}><StatusDot tone="danger"/></View>
            <View class={`flex-1 ${layoutSpace.tightGap}`} style={{minWidth:0}}>
              <Text class={`${typeClass.label} text-destructive`} style={{minWidth:0}}>
                {formatHandoffErrorTitle({mode:err().mode})}
              </Text>
              <If when={err().targetName}>{name=>
                <Text class={`${typeClass.caption} text-foreground`} style={{minWidth:0,numberOfLines:1,textOverflow:'ellipsis'}}>{name()}</Text>
              }</If>
              <Text class={`${typeClass.caption} text-foreground`} style={{minWidth:0,numberOfLines:3,textOverflow:'ellipsis'}}>
                {err().message}
              </Text>
            </View>
          </View>
          <View class={`flex-row flex-wrap items-center justify-end ${layoutSpace.cardGap}`} style={{maxWidth:'100%'}}>
            <Action size="md" touch centered variant="secondary" shape="card"
              label="重新打开跨机面板"
              onPress={()=>openHandoff(err().mode)}/>
            <IconButton size="md" touch icon="close" label="关闭跨机失败提示" onPress={dismissHandoffError}/>
          </View>
        </View>
      </View>}
    </If>

    <If when={p.shares.pending().length>0 && !p.pairing?.() && sessionVisible() && !repo.activeInspector()}>
      <TextShareBar shares={p.shares} repo={repo} pcName={p.binding.name} choose={()=>getNav()?.openSessions()}/>
    </If>

    <PeerHandoffSheet open={handoffOpen} mode={handoffMode} onModeChange={m=>handoffMode.set(m)}
      onClose={()=>handoffOpen.set(false)} repo={repo} request={request} online={online}
      currentPcId={pc()} pairedBindings={pairedBindings} peers={peers} peersLoading={peersLoading}
      peersLoaded={peersLoaded} peersError={peersError}
      onRefreshPeers={()=>{void refreshPeers();}} reclaiming={reclaiming} onReclaim={reclaimSession}
      onSwitchPc={switchPc} handoffError={currentHandoffError} onHandoffErrorChange={handleHandoffErrorChange}/>
  </View>;
}
