import {NativeOfflineCache} from 'avaloon-mobile-native';
import type {RepoSnapshotResponse,SessionSearchHit,SessionSearchQuery} from '../desktop/store/repoStore';
import {isAgentOptions} from '../shared/agents';
import {codedError} from '../shared/request';
import type {TimerHandle,TimerHooks} from './remoteClient';

type Params={root?:string;provider?:string;model?:string|null;path?:string;requirement?:string;task?:string;action?:string;file?:string;indexOnly?:boolean};
type RememberOptions={deferPersist?:boolean};
type CacheOptions=TimerHooks & {persistDelayMs?:number;now?:()=>number};
export type NativeCacheWriteOp={route:string;params:unknown;value:unknown};
export type NativeCacheBackend={
  remember:(route:string,params:unknown,value:unknown)=>Promise<void>;
  rememberBatch?:(ops:NativeCacheWriteOp[])=>Promise<void>;
  read:(route:string,params:unknown)=>Promise<unknown>;
  freshAgentOptions:(params:unknown)=>Promise<unknown|null>;
  forgetDiff:(params:unknown)=>Promise<void>;
  searchSessions:(roots:{root:string;branch:string}[],pcName:string,tokens:string[],limit:number)=>Promise<SessionSearchHit[]>;
  dispose?:()=>void;
};
export type OpenNativeOptions=CacheOptions & {
  open?:(pc:string)=>Promise<NativeCacheBackend>;
};
type PersistWaiter={resolve:()=>void;reject:(error:unknown)=>void};
const defaultPersistDelayMs=2000;
const id=(...parts:unknown[])=>JSON.stringify(parts);

export const agentOptionsKey=(p:Params)=>p.provider==='codex'?id('agent-options',p.root,'codex',null):id('agent-options',p.root,p.model??null);

function isRepoSnapshotResponse(value:unknown):value is RepoSnapshotResponse{
  return !!value && typeof value==='object' && typeof (value as {seq?:unknown}).seq==='number';
}

function isUnchangedSnapshot(value:unknown):boolean{
  return !!value && typeof value==='object' && (value as {unchanged?:unknown}).unchanged===true;
}

function isCacheableNativeOp(route:string,p:Params,value:unknown):boolean{
  if(route==='/quota')return true;
  if(route==='/projects')return Array.isArray(value) && value.every(item=>typeof item==='string');
  if(route==='/agent-options')return !!p.root && isAgentOptions(value,p.provider);
  if(route==='/open')return !!p.path && !isUnchangedSnapshot(value);
  if(route==='/snapshot')return !!p.root && !isUnchangedSnapshot(value);
  if(route==='/coordinator')return !!p.root && (p.action==='diff' || (isRepoSnapshotResponse(value) && !isUnchangedSnapshot(value)));
  return false;
}

export class OfflineCache {
  private persistDelayMs:number;
  private flushing=false;
  private immediateRequested=false;
  private microtaskScheduled=false;
  private timer:TimerHandle|undefined;
  private scheduleTimer:(fn:()=>void,ms:number)=>TimerHandle;
  private cancelTimer:(handle:TimerHandle)=>void;
  private inFlightWaiters:PersistWaiter[]=[];
  private pendingWaiters:PersistWaiter[]=[];
  private pendingNativeOps:NativeCacheWriteOp[]=[];
  private activeNativeOps=0;
  private nativeIdleWaiters:Array<()=>void>=[];
  private discardPromise:Promise<void>|undefined;
  private discarded=false;

  private constructor(options:CacheOptions|undefined,private readonly native:NativeCacheBackend){
    this.persistDelayMs=Math.max(0,options?.persistDelayMs??defaultPersistDelayMs);
    this.scheduleTimer=options?.setTimeout??((fn,ms)=>setTimeout(fn,ms));
    this.cancelTimer=options?.clearTimeout??(h=>clearTimeout(h as ReturnType<typeof setTimeout>));
  }

  static async openNative(pc:string,options?:OpenNativeOptions):Promise<OfflineCache>{
    const opener=options?.open??((id:string)=>NativeOfflineCache.open(id));
    const native=await opener(pc);
    return new OfflineCache(options,native);
  }

  get nativeInstance():NativeOfflineCache|null{
    return this.native instanceof NativeOfflineCache?this.native:null;
  }

  private runNativeOp<T>(fn:(native:NativeCacheBackend)=>Promise<T>):Promise<T>{
    if(this.discarded)return Promise.reject(Error('离线缓存已释放'));
    const native=this.native;
    this.activeNativeOps++;
    return (async()=>{
      try{return await fn(native);}
      finally{
        this.activeNativeOps--;
        if(this.activeNativeOps===0){
          const waiters=this.nativeIdleWaiters;
          this.nativeIdleWaiters=[];
          for(const wake of waiters)wake();
        }
      }
    })();
  }

  private async runNativeAfterFlush<T>(fn:(native:NativeCacheBackend)=>Promise<T>):Promise<T>{
    if(this.discarded)throw Error('离线缓存已释放');
    await this.flush().catch(()=>{});
    if(this.discarded)throw Error('离线缓存已释放');
    return await this.runNativeOp(fn);
  }

  private async tryRunNativeAfterFlush<T>(fn:(native:NativeCacheBackend)=>Promise<T>):Promise<T|undefined>{
    if(this.discarded)return undefined;
    await this.flush().catch(()=>{});
    if(this.discarded)return undefined;
    return await this.runNativeOp(fn);
  }

  discard():Promise<void>{
    if(this.discardPromise)return this.discardPromise;
    this.discarded=true;
    if(this.timer!==undefined){
      this.cancelTimer(this.timer);
      this.timer=undefined;
    }
    this.pendingNativeOps=[];
    const dropped=this.pendingWaiters;
    this.pendingWaiters=[];
    for(const waiter of dropped)waiter.resolve();
    this.discardPromise=(async()=>{
      if(this.flushing){
        await new Promise<void>(resolve=>{
          this.inFlightWaiters.push({resolve,reject:()=>resolve()});
        });
      }
      while(this.activeNativeOps>0){
        await new Promise<void>(resolve=>{
          this.nativeIdleWaiters.push(resolve);
        });
      }
      try{this.native.dispose?.();}catch{}
    })();
    return this.discardPromise;
  }

  private scheduleMicrotaskFlush(){
    if(this.flushing || this.microtaskScheduled)return;
    this.microtaskScheduled=true;
    void Promise.resolve().then(()=>{
      this.microtaskScheduled=false;
      void this.runFlushLoop();
    });
  }

  private scheduleTimerFlush(){
    if(this.flushing || this.microtaskScheduled || this.timer!==undefined)return;
    this.timer=this.scheduleTimer(()=>{
      this.timer=undefined;
      void this.runFlushLoop();
    },this.persistDelayMs);
  }

  private hasPendingPersist():boolean{
    return this.pendingNativeOps.length>0;
  }

  private schedulePersist(immediate:boolean):Promise<void>{
    if(this.discarded || !this.hasPendingPersist())return Promise.resolve();
    return new Promise<void>((resolve,reject)=>{
      this.pendingWaiters.push({resolve,reject});
      if(immediate){
        this.immediateRequested=true;
        if(this.timer!==undefined){
          this.cancelTimer(this.timer);
          this.timer=undefined;
        }
        this.scheduleMicrotaskFlush();
      }else{
        this.scheduleTimerFlush();
      }
    });
  }

  private settleInFlightWaiters(error?:unknown,failed=false){
    const done=this.inFlightWaiters;
    this.inFlightWaiters=[];
    for(const waiter of done){
      if(failed)waiter.reject(error);
      else waiter.resolve();
    }
  }

  private async flushNativeBatch(){
    const batch=this.pendingNativeOps;
    this.pendingNativeOps=[];
    if(!batch.length)return;
    await this.runNativeOp(async native=>{
      if(batch.length===1 || !native.rememberBatch){
        for(const op of batch){
          if(this.discarded)break;
          await native.remember(op.route,op.params,op.value);
        }
      }else{
        await native.rememberBatch(batch);
      }
    });
  }

  private async runFlushLoop(){
    if(this.flushing || this.discarded)return;
    this.flushing=true;
    try{
      while(!this.discarded && this.hasPendingPersist()){
        this.inFlightWaiters=this.pendingWaiters;
        this.pendingWaiters=[];
        this.immediateRequested=false;
        try{
          await this.flushNativeBatch();
          this.settleInFlightWaiters();
        }catch(error){
          this.settleInFlightWaiters(error,true);
        }
        if(this.hasPendingPersist() && !this.immediateRequested)break;
      }
    }finally{
      this.flushing=false;
      if(!this.discarded && this.hasPendingPersist()){
        if(this.immediateRequested)this.scheduleMicrotaskFlush();
        else this.scheduleTimerFlush();
      }
    }
  }

  flush():Promise<void>{
    if(!this.discarded && this.hasPendingPersist())return this.schedulePersist(true);
    if(this.flushing){
      return new Promise<void>((resolve,reject)=>{
        this.inFlightWaiters.push({resolve,reject});
      });
    }
    return Promise.resolve();
  }

  remember(route:string,p:Params,value:unknown,options?:RememberOptions):Promise<void>{
    if(this.discarded || !isCacheableNativeOp(route,p,value))return Promise.resolve();
    this.pendingNativeOps.push({route,params:p,value});
    return this.schedulePersist(options?.deferPersist!==true);
  }

  forgetDiff(p:Params):Promise<void>{
    if(this.discarded || !p.root || p.action!=='diff')return Promise.resolve();
    return this.tryRunNativeAfterFlush(native=>native.forgetDiff(p)).then(()=>{});
  }

  async freshAgentOptionsAsync(p:Params):Promise<unknown>{
    const value=await this.tryRunNativeAfterFlush(native=>native.freshAgentOptions(p));
    return isAgentOptions(value,p.provider)?value:undefined;
  }

  async readAsync(route:string,p:Params):Promise<unknown>{
    if(route==='/sessions/search')return this.searchSessions(p as unknown as SessionSearchQuery);
    if(route==='/agent-options'){
      const catalog=await this.freshAgentOptionsAsync(p);
      if(catalog!==undefined)return catalog;
      throw codedError('会话选项未缓存或已过期，联网后可查看','ERR_OFFLINE_UNCACHED');
    }
    return this.runNativeAfterFlush(native=>native.read(route,p));
  }

  async searchCachedSessions(query:SessionSearchQuery,abort:AbortSignal):Promise<SessionSearchHit[]>{
    const roots=query.roots.length?query.roots:(await this.readAsync('/projects',{}) as string[]).map(root=>({root,branch:''}));
    abort.throwIfAborted();
    if(roots.length){
      const hits=await this.searchSessions({...query,roots});
      abort.throwIfAborted();
      if(hits.length)return hits;
      // The native search skips missing snapshots, including when every listed repo is uncached.
      for(const {root} of roots){
        const snapshot=await this.readAsync('/snapshot',{root}).catch(()=>null);
        abort.throwIfAborted();
        if(isRepoSnapshotResponse(snapshot))return [];
      }
    }
    throw codedError('此 PC 没有可搜索的缓存','ERR_OFFLINE_UNCACHED');
  }

  async searchSessions(query:SessionSearchQuery):Promise<SessionSearchHit[]>{
    const raw=query as {roots?:unknown;pcName?:unknown;tokens?:unknown;limit?:unknown};
    const roots=Array.isArray(raw.roots)
      ? raw.roots
          .filter((item):item is {root:string;branch?:unknown}=>!!item && typeof item==='object' && typeof (item as {root?:unknown}).root==='string')
          .map(item=>({root:item.root,branch:typeof item.branch==='string'?item.branch:''}))
      : [];
    const tokens=Array.isArray(raw.tokens)?raw.tokens.filter((tok):tok is string=>typeof tok==='string'):[];
    const limit=typeof raw.limit==='number' && Number.isFinite(raw.limit)
      ? Math.max(1,Math.min(40,Math.trunc(raw.limit)))
      : 40;
    const pcName=typeof raw.pcName==='string'?raw.pcName:'';
    return this.runNativeAfterFlush(native=>native.searchSessions(roots,pcName,tokens,limit));
  }
}
