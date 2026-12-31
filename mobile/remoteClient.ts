import {NativeRemoteClient} from 'avaloon-mobile-native';
import type {LanDiscoveredPeer,PairLink,RemoteNotice} from '../shared/remote-protocol';
import {codedError,errorCode,RequestRejected} from '../shared/request';
import {isChatStreamEvent,type ChatStreamEvent} from '../shared/stream';
import {isTerminalStreamEvent,type TerminalStreamEvent} from '../shared/terminal';
import type {OfflineCache} from './offlineCache';
import type {ActiveRoute,Binding,Identity} from './session';

type NativeRemoteBinding=Parameters<typeof NativeRemoteClient.openWorkspace>[0]['binding'];
type NativeRemoteEvent=Awaited<ReturnType<NativeRemoteClient['nextEvents']>>[number];
type NativeRemoteEventCompat=Omit<NativeRemoteEvent,'kind'|'stream'> & {
  kind:NativeRemoteEvent['kind']|'stream';
  stream?:unknown|null;
};

export type UploadBinaryFn=<T>(route:string,meta:object,bytes:Uint8Array,options?:{signal?:AbortSignal})=>Promise<T>;
export type UploadFileFn=(file:File,uri:string,signal:AbortSignal)=>Promise<{handle:string}|null>;
export type TimerHandle=unknown;
export type TimerHooks={
  setTimeout?:(fn:()=>void,ms:number)=>TimerHandle;
  clearTimeout?:(handle:TimerHandle)=>void;
};

export type WorkspaceContext={
  active:boolean;
  online:boolean;
  networkKind:string;
  keepAlive:boolean;
  terminalKeepAlive:boolean;
  binding?:Binding;
};

export type RemoteErrorEvent={
  kind:'error';
  code?:string;
  message:string;
  permission?:string;
  resource?:string;
};

export type WorkspaceClientEvent=
  | {kind:'status';status:'connecting'|'reconnecting'|'online'|'offline';route?:ActiveRoute;handover?:boolean}
  | {kind:'binding';binding:Binding}
  | {kind:'topic';topic:string}
  | {kind:'terminal';terminal:TerminalStreamEvent}
  | {kind:'stream';stream:ChatStreamEvent}
  | {kind:'notice';notice:RemoteNotice}
  | RemoteErrorEvent
  | {kind:'background'}
  | {kind:'resume'};

export type PairingClientEvent=
  | {kind:'pending';code:string}
  | {kind:'online';binding:Binding;route:ActiveRoute}
  | RemoteErrorEvent;

export type WorkspaceClientLike={
  updateContext:(context:WorkspaceContext)=>void;
  nextEvents:()=>Promise<WorkspaceClientEvent[]>;
  request:<T>(route:string,body:object,options?:{signal?:AbortSignal})=>Promise<T>;
  uploadBinary:UploadBinaryFn;
  uploadFile:UploadFileFn;
  ackNotice:(id:string,handled:boolean)=>void;
  setExternalBusy:(busy:boolean)=>void;
  close:()=>void;
  dispose?:()=>void;
};

export type PairingClientLike={
  nextEvents:()=>Promise<PairingClientEvent[]>;
  close:()=>void;
  dispose?:()=>void;
};

export type WorkspaceClientOpenOptions={
  identity:Identity;
  binding:Binding;
  context:WorkspaceContext;
  cache?:OfflineCache|null;
};

export type PairingClientOpenOptions={
  identity:Identity;
  route:PairLink|LanDiscoveredPeer;
  pinnedHostPk?:string;
  active:boolean;
};

export type RemoteClientFactory={
  openWorkspace:(options:WorkspaceClientOpenOptions)=>Promise<WorkspaceClientLike>;
  openPairing:(options:PairingClientOpenOptions)=>Promise<PairingClientLike>;
};

function toNativeBinding(binding:Binding):NativeRemoteBinding{
  return {
    pc:binding.pc,
    url:binding.url,
    tk:binding.tk,
    hostPk:binding.host_pk,
    name:binding.name,
    ...(binding.directEndpoints?{directEndpoints:binding.directEndpoints}:{})
  };
}

function fromNativeBinding(raw:NativeRemoteBinding):Binding{
  const directEndpoints=Array.isArray(raw.directEndpoints) && raw.directEndpoints.length?raw.directEndpoints:undefined;
  return {
    pc:raw.pc,
    url:raw.url,
    tk:raw.tk??'',
    host_pk:raw.hostPk,
    name:raw.name??raw.pc,
    ...(directEndpoints?{directEndpoints}:{})
  };
}

function fromNativeRoute(raw:{mode:string;url:string}|null|undefined):ActiveRoute|undefined{
  if(!raw || !raw.url)return undefined;
  return {mode:raw.mode==='direct'?'direct':'relay',url:raw.url};
}

export function remoteEventError(event:RemoteErrorEvent):Error{
  const err=event.code?codedError(event.message,event.code):Error(event.message);
  if(event.code==='ABORT_ERR')err.name='AbortError';
  if(event.permission)Object.assign(err,{permission:event.permission});
  if(event.resource)Object.assign(err,{resource:event.resource});
  return err;
}

export function normalizeRemoteError(error:unknown):Error{
  if(error instanceof RequestRejected)return error;
  const code=errorCode(error);
  const message=error instanceof Error && error.message?error.message:String(error);
  if(code==='ERR_REQUEST_REJECTED')return new RequestRejected(message,code);
  if(code==='ABORT_ERR'){
    const abort=error instanceof Error?error:codedError(message,code);
    abort.name='AbortError';
    return abort;
  }
  return error instanceof Error?error:Error(message);
}

function mapErrorEvent(ev:NativeRemoteEvent):RemoteErrorEvent{
  return {
    kind:'error',
    ...(ev.code?{code:ev.code}:{}),
    message:ev.message??'连接已断开',
    ...(ev.permission?{permission:ev.permission}:{}),
    ...(ev.resource?{resource:ev.resource}:{})
  };
}

function mapWorkspaceEvent(rawEv:NativeRemoteEvent):WorkspaceClientEvent|null{
  const ev=rawEv as NativeRemoteEventCompat;
  switch(ev.kind){
    case 'status':{
      if(ev.status!=='connecting' && ev.status!=='reconnecting' && ev.status!=='online' && ev.status!=='offline')return null;
      if(ev.status==='offline' && ev.code)console.warn('mobile workspace offline',ev.code);
      const route=fromNativeRoute(ev.route);
      return {
        kind:'status',
        status:ev.status,
        ...(route?{route}:{}),
        ...(ev.handover?{handover:true}:{})
      };
    }
    case 'binding':
      return ev.binding?{kind:'binding',binding:fromNativeBinding(ev.binding)}:null;
    case 'topic':
      return typeof ev.topic==='string' && ev.topic?{kind:'topic',topic:ev.topic}:null;
    case 'terminal':
      return isTerminalStreamEvent(ev.terminal)?{kind:'terminal',terminal:ev.terminal}:null;
    case 'stream':
      return isChatStreamEvent(ev.stream)?{kind:'stream',stream:ev.stream}:null;
    case 'notice':
      return ev.notice?{kind:'notice',notice:ev.notice}:null;
    case 'error':
      return mapErrorEvent(rawEv);
    case 'background':
      return {kind:'background'};
    case 'resume':
      return {kind:'resume'};
    default:
      return null;
  }
}

function mapPairingEvent(ev:NativeRemoteEvent):PairingClientEvent|null{
  switch(ev.kind){
    case 'pending':
      return typeof ev.code==='string' && ev.code?{kind:'pending',code:ev.code}:null;
    case 'online':{
      const route=fromNativeRoute(ev.route);
      if(!ev.binding || !route)return null;
      return {kind:'online',binding:fromNativeBinding(ev.binding),route};
    }
    case 'error':
      return mapErrorEvent(ev);
    default:
      return null;
  }
}

export async function withScopedAbortSignal<T>(
  signal:AbortSignal|null|undefined,
  run:(scoped:AbortSignal|null)=>Promise<T>
):Promise<T>{
  if(!signal)return await run(null);
  if(signal.aborted){
    const err=codedError('请求已取消','ABORT_ERR');
    err.name='AbortError';
    throw err;
  }
  const child=new AbortController();
  const onAbort=()=>child.abort();
  signal.addEventListener('abort',onAbort,{once:true});
  try{
    return await run(child.signal);
  }finally{
    signal.removeEventListener('abort',onAbort);
    if(!child.signal.aborted)child.abort();
  }
}

export async function openNativeWorkspaceClient(options:WorkspaceClientOpenOptions):Promise<WorkspaceClientLike>{
  const native=await NativeRemoteClient.openWorkspace({
    deviceId:options.identity.id,
    seedHex:options.identity.seed,
    binding:toNativeBinding(options.binding),
    context:{
      active:options.context.active,
      online:options.context.online,
      networkKind:options.context.networkKind,
      keepAlive:options.context.keepAlive,
      terminalKeepAlive:options.context.terminalKeepAlive,
      binding:options.context.binding?toNativeBinding(options.context.binding):null
    }
  },options.cache?.nativeInstance??null);
  return {
    updateContext(context){
      native.updateContext({
        active:context.active,
        online:context.online,
        networkKind:context.networkKind,
        keepAlive:context.keepAlive,
        terminalKeepAlive:context.terminalKeepAlive,
        binding:context.binding?toNativeBinding(context.binding):null
      });
    },
    async nextEvents(){
      const raw=await native.nextEvents();
      const events:WorkspaceClientEvent[]=[];
      for(const ev of raw){
        const mapped=mapWorkspaceEvent(ev);
        if(mapped)events.push(mapped);
      }
      return events;
    },
    async request<T>(route:string,body:object,reqOptions?:{signal?:AbortSignal}):Promise<T>{
      try{return await withScopedAbortSignal(reqOptions?.signal,scoped=>native.request(route,body,scoped)) as T;}
      catch(err){throw normalizeRemoteError(err);}
    },
    async uploadBinary<T>(route:string,meta:object,bytes:Uint8Array,reqOptions?:{signal?:AbortSignal}):Promise<T>{
      try{return await withScopedAbortSignal(reqOptions?.signal,scoped=>native.uploadBinary(route,meta,bytes,scoped)) as T;}
      catch(err){throw normalizeRemoteError(err);}
    },
    async uploadFile(file,uri,signal){
      try{
        const res=await withScopedAbortSignal(signal,scoped=>native.uploadFile(file.name,file.type,uri,scoped));
        return (res??null) as {handle:string}|null;
      }catch(err){throw normalizeRemoteError(err);}
    },
    ackNotice(id,handled){native.ackNotice(id,handled);},
    setExternalBusy(busy){native.setExternalBusy(busy);},
    close(){native.close();},
    dispose(){native.dispose();}
  };
}

export async function openNativePairingClient(options:PairingClientOpenOptions):Promise<PairingClientLike>{
  const {route}=options;
  const native=await NativeRemoteClient.openPairing({
    deviceId:options.identity.id,
    seedHex:options.identity.seed,
    ...('pcId' in route
      ? {
        mode:'lan',
        pc:route.pcId,
        name:route.name,
        url:route.endpoint,
        tk:'',
        invite:'',
        pkFingerprint:route.pkFingerprint
      }
      : {
        mode:'relay',
        pc:route.pc,
        name:'',
        url:route.url,
        tk:route.tk,
        invite:route.invite,
        pkFingerprint:''
      }),
    pinnedHostPk:options.pinnedHostPk??null,
    active:options.active
  });
  return {
    async nextEvents(){
      const raw=await native.nextEvents();
      const events:PairingClientEvent[]=[];
      for(const ev of raw){
        const mapped=mapPairingEvent(ev);
        if(mapped)events.push(mapped);
      }
      return events;
    },
    close(){native.close();},
    dispose(){native.dispose();}
  };
}

export async function runPairingClient(options:PairingClientOpenOptions & {
  factory?:RemoteClientFactory;
  signal?:AbortSignal;
  pending:(code:string)=>void;
  online:(binding:Binding,route:ActiveRoute)=>Promise<void>;
}):Promise<void>{
  const {signal}=options;
  signal?.throwIfAborted();
  const opener=options.factory?.openPairing??openNativePairingClient;
  const client=await opener(options);
  const onAbort=()=>client.close();
  if(signal?.aborted){
    client.close();
    client.dispose?.();
    throw signal.reason;
  }
  signal?.addEventListener('abort',onAbort,{once:true});
  try{
    let completed=false;
    while(!signal?.aborted){
      const batch=await client.nextEvents();
      if(!batch.length)break;
      for(const ev of batch){
        if(signal?.aborted)break;
        if(ev.kind==='pending'){
          options.pending(ev.code);
        }else if(ev.kind==='online'){
          completed=true;
          await options.online(ev.binding,ev.route);
          return;
        }else if(ev.kind==='error'){
          throw remoteEventError(ev);
        }
      }
    }
    if(signal?.aborted)throw signal.reason;
    if(!completed){
      const lan='pcId' in options.route;
      throw Error(lan?'局域网配对已中断，请重试':'配对已中断，请在 PC 上重新生成二维码或短码后再试');
    }
  }finally{
    signal?.removeEventListener('abort',onAbort);
    client.close();
    client.dispose?.();
  }
}
