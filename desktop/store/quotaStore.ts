import {batch,cleanup,computed,effect,lifecycle,linkedSignal,signal,untracked} from 'nsh';
import {AUTH_TOPIC} from '../../shared/auth';
import {
  normalizeQuotaSnapshot,
  tightestWindow,
  type ProviderQuota,
  type QuotaProviderId,
  type QuotaSnapshot
} from '../../shared/quota';
import {errorCode,formatAccessError,type RequestFn} from '../../shared/request';

export type QuotaTarget={
  key:string;
  request:RequestFn;
  enabled:boolean;
  offline?:boolean;
  machineName?:string;
};

const DEFAULT_POLL_MS=10*60_000;
const CLOCK_TICK_MS=60_000;
const ACTIVITY_DEBOUNCE_MS=1_500;

type DirtyMode='normal'|'force';

export function createQuotaStore(options:{
  target:()=>QuotaTarget|null;
  activeCount?:()=>number;
  pollIntervalMs?:number;
  visible?:()=>boolean;
}){
  const pollMs=options.pollIntervalMs??DEFAULT_POLL_MS;
  const snapshots=signal<Record<string,QuotaSnapshot>>({});
  const loadingKeys=signal<Record<string,boolean>>({});
  const errors=signal<Record<string,string>>({});
  let lastClockNow=Date.now();

  let closed=false;
  let seq=0;
  let inFlight:AbortController|null=null;
  let inFlightKey='';
  let inFlightForce=false;
  let activityTimer:ReturnType<typeof setTimeout>|undefined;
  let pendingActivityKey='';
  let pollTimer:ReturnType<typeof setInterval>|undefined;
  let clockTimer:ReturnType<typeof setInterval>|undefined;
  const dirtyByKey=new Map<string,DirtyMode>();

  const currentTarget=computed(()=>options.target());
  const isVisible=computed(()=>options.visible?!!options.visible():true);
  const targetSig=computed(()=>{
    const target=currentTarget();
    return target?`${target.key}\0${target.enabled?1:0}\0${target.offline?1:0}`:'';
  });
  const clockNow=linkedSignal(()=>{
    const active=lifecycle()==='active';
    const visible=isVisible();
    targetSig();
    if(active && visible)lastClockNow=Date.now();
    return lastClockNow;
  });
  const supported=computed(()=>!!currentTarget()?.enabled);
  const offline=computed(()=>!!currentTarget()?.offline);
  const currentKey=computed(()=>currentTarget()?.key??'');
  const snapshot=computed<QuotaSnapshot|null>(()=>{
    const key=currentKey();
    if(!key || !supported())return null;
    const cached=snapshots()[key];
    if(!cached)return null;
    if(!offline() && !errors()[key] && (cached.validUntil===undefined || cached.validUntil>clockNow()))return cached;
    return {...cached,providers:cached.providers.map(item=>item.status==='ready'?{...item,stale:true}:item)};
  });
  const summary=computed(()=>(snapshot()?.providers??[])
    .filter(item=>item.status==='ready')
    .map(item=>({item,tightest:tightestWindow(item)})));
  const loading=computed(()=>{
    const key=currentKey();
    return !!key && !!loadingKeys()[key] && !snapshot();
  });
  const refreshing=computed(()=>{
    const key=currentKey();
    return !!key && !!loadingKeys()[key];
  });
  const error=computed(()=>{
    const key=currentKey();
    return key?(errors()[key]??''):'';
  });
  const machineName=computed(()=>currentTarget()?.machineName??'');

  function provider(id:QuotaProviderId):ProviderQuota|null{
    return snapshot()?.providers.find(p=>p.provider===id)??null;
  }

  function markDirty(key:string,force=false){
    if(!key)return;
    if(force || !dirtyByKey.has(key)){
      dirtyByKey.set(key,force?'force':'normal');
    }
  }

  function clearDirty(key:string,force:boolean){
    if(force || dirtyByKey.get(key)==='normal'){
      dirtyByKey.delete(key);
    }
  }

  function clearActivityTimer(preserveAsDirty=false){
    if(activityTimer!==undefined){
      clearTimeout(activityTimer);
      activityTimer=undefined;
      if(preserveAsDirty && pendingActivityKey){
        markDirty(pendingActivityKey,false);
      }
      pendingActivityKey='';
    }
  }

  function isCacheExpired(cached:QuotaSnapshot|undefined):boolean{
    if(!cached)return true;
    const nowMs=Date.now();
    if(cached.validUntil!==undefined && cached.validUntil<=nowMs)return true;
    return pollMs>0 && nowMs-cached.updatedAt>=pollMs;
  }

  function isPollDue(cached:QuotaSnapshot|undefined):boolean{
    if(!cached)return true;
    return pollMs>0 && Date.now()-cached.updatedAt>=pollMs;
  }

  async function refresh(force=false):Promise<void>{
    const target=untracked(currentTarget);
    if(closed || !target || !target.enabled)return;
    if(target.offline && force)return;
    const key=target.key;
    clearDirty(key,force);
    const mySeq=++seq;
    inFlight?.abort();
    const controller=new AbortController();
    inFlight=controller;
    inFlightKey=key;
    inFlightForce=force;
    loadingKeys.update(map=>({...map,[key]:true}));
    if(force)errors.update(map=>({...map,[key]:''}));
    try{
      const raw=await target.request<unknown>('/quota',force?{force:true}:{},{signal:controller.signal});
      if(closed || mySeq!==seq)return;
      const parsed=normalizeQuotaSnapshot(raw);
      if(parsed){
        batch(()=>{
          snapshots.update(map=>({...map,[key]:parsed}));
          errors.update(map=>({...map,[key]:''}));
          clockNow.set(Date.now());
        });
      }
    }catch(err){
      if(closed || mySeq!==seq || controller.signal.aborted)return;
      const code=errorCode(err);
      const msg=formatAccessError(err);
      if(target.offline || code==='ERR_OFFLINE_UNCACHED' || code==='ERR_SESSION_CLOSED' || (!code && msg==='离线只读'))return;
      errors.update(map=>({...map,[key]:msg || '读取额度失败'}));
    }finally{
      if(!closed && mySeq===seq){
        loadingKeys.update(map=>({...map,[key]:false}));
        if(inFlight===controller){
          inFlight=null;
          inFlightKey='';
          inFlightForce=false;
        }
      }
    }
  }

  function requestAutoRefresh(force=false){
    const target=untracked(currentTarget);
    if(closed || !target || !target.enabled)return;
    if(target.offline && force)return;
    if(inFlight && inFlightKey===target.key && (!force || inFlightForce)){
      clearDirty(target.key,force);
      return;
    }
    void refresh(force);
  }

  function refreshIfStale():void{
    const target=untracked(currentTarget);
    if(closed || !target || !target.enabled || untracked(lifecycle)!=='active')return;
    const cur=untracked(snapshots)[target.key];
    if(target.offline){
      if(!cur)requestAutoRefresh(false);
      return;
    }
    const dirty=dirtyByKey.get(target.key);
    if(!cur || dirty || isCacheExpired(cur)){
      requestAutoRefresh(dirty==='force');
    }
  }

  function scheduleActivityRefresh(){
    if(closed)return;
    const target=untracked(currentTarget);
    if(!target || !target.enabled || target.offline)return;
    if(!untracked(isVisible) || untracked(lifecycle)!=='active'){
      clearActivityTimer(pendingActivityKey!=='' && pendingActivityKey!==target.key);
      markDirty(target.key,false);
      return;
    }
    clearActivityTimer(pendingActivityKey!=='' && pendingActivityKey!==target.key);
    pendingActivityKey=target.key;
    const key=target.key;
    activityTimer=setTimeout(()=>{
      activityTimer=undefined;
      pendingActivityKey='';
      if(closed)return;
      const cur=untracked(currentTarget);
      if(untracked(lifecycle)==='active' && untracked(isVisible) && cur && cur.key===key && cur.enabled && !cur.offline){
        requestAutoRefresh(false);
      }else{
        markDirty(key,false);
      }
    },ACTIVITY_DEBOUNCE_MS);
  }

  let lastTargetSig='';
  effect(()=>{
    const sig=targetSig();
    const target=untracked(currentTarget);
    if(sig===lastTargetSig)return;
    lastTargetSig=sig;
    if(inFlight){
      const abortSeq=++seq;
      inFlight.abort();
      inFlight=null;
      const abortedKey=inFlightKey;
      inFlightKey='';
      inFlightForce=false;
      if(abortedKey){
        queueMicrotask(()=>{
          if(!closed && seq===abortSeq){
            loadingKeys.update(map=>map[abortedKey]?{...map,[abortedKey]:false}:map);
          }
        });
      }
    }
    if(!target || !target.enabled)return;
    const cached=untracked(snapshots)[target.key];
    if(target.offline && cached)return;
    if(!untracked(isVisible) || untracked(lifecycle)!=='active'){
      markDirty(target.key,false);
      return;
    }
    const force=!target.offline && dirtyByKey.get(target.key)==='force';
    queueMicrotask(()=>{
      if(!closed && sig===lastTargetSig && untracked(isVisible) && untracked(lifecycle)==='active'){
        untracked(()=>{requestAutoRefresh(force);});
      }
    });
  });

  effect(()=>{
    const target=currentTarget();
    if(!target || !target.enabled || target.offline || !target.request.subscribe)return;
    return target.request.subscribe(topic=>{
      if(topic==='activity'){
        scheduleActivityRefresh();
      }else if((topic==='quota' || topic===AUTH_TOPIC) && target.key===untracked(currentKey)){
        if(pendingActivityKey===target.key)clearActivityTimer(false);
        const force=topic===AUTH_TOPIC;
        if(untracked(isVisible) && untracked(lifecycle)==='active')void refresh(force);
        else markDirty(target.key,force);
      }
    });
  });

  // Also detect requirement/task completion via activeCount drop (works on mobile & remote PCs).
  let prevActiveCount=0;
  let prevActiveKey='';
  effect(()=>{
    if(!options.activeCount)return;
    const key=currentKey();
    if(!key){
      prevActiveKey='';
      prevActiveCount=0;
      return;
    }
    const count=options.activeCount();
    if(key!==prevActiveKey){
      prevActiveKey=key;
      prevActiveCount=count;
      return;
    }
    const dropped=prevActiveCount>0 && count<prevActiveCount;
    prevActiveCount=count;
    if(dropped){
      scheduleActivityRefresh();
    }
  });

  // Periodic refresh while visible & active + resume refresh when missing, dirty, or stale.
  let hasRun=false;
  let wasRunning=false;
  let wasVisible=false;
  let wasBackground=false;
  effect(()=>{
    const active=lifecycle()==='active';
    const visible=isVisible();
    targetSig();
    const target=untracked(currentTarget);
    if(pollTimer!==undefined){
      clearInterval(pollTimer);
      pollTimer=undefined;
    }
    if(clockTimer!==undefined){
      clearInterval(clockTimer);
      clockTimer=undefined;
    }
    if(!active){
      wasBackground=true;
    }
    const running=active && visible;
    if(!running){
      clearActivityTimer(true);
      if(active && wasBackground){
        wasBackground=false;
        if(target && target.enabled && !target.offline){
          const cur=untracked(snapshots)[target.key];
          if(isPollDue(cur)){
            markDirty(target.key,false);
          }
        }
      }
      hasRun=true;
      wasRunning=false;
      wasVisible=visible;
      return;
    }
    const becameVisible=hasRun && !wasVisible;
    const resumed=(hasRun && !wasRunning) || wasBackground;
    hasRun=true;
    wasRunning=true;
    wasVisible=true;
    wasBackground=false;
    clockTimer=setInterval(()=>{
      if(!closed && untracked(lifecycle)==='active' && untracked(isVisible)){
        lastClockNow=Date.now();
        clockNow.set(lastClockNow);
      }
    },CLOCK_TICK_MS);
    if(!target || !target.enabled)return;
    if(target.offline){
      if(resumed && !untracked(snapshots)[target.key]){
        queueMicrotask(()=>{
          if(!closed && untracked(lifecycle)==='active' && untracked(isVisible)){
            untracked(()=>{requestAutoRefresh(false);});
          }
        });
      }
      return;
    }
    if(resumed){
      const cur=untracked(snapshots)[target.key];
      const dirty=dirtyByKey.get(target.key);
      const expired=becameVisible?isCacheExpired(cur):isPollDue(cur);
      if(!cur || dirty || expired){
        const force=dirty==='force';
        queueMicrotask(()=>{
          if(!closed && untracked(lifecycle)==='active' && untracked(isVisible)){
            untracked(()=>{requestAutoRefresh(force);});
          }
        });
      }
    }
    if(pollMs>0){
      pollTimer=setInterval(()=>{
        if(!closed && untracked(lifecycle)==='active' && untracked(isVisible)){
          requestAutoRefresh(false);
        }
      },pollMs);
    }
  });

  cleanup(()=>{
    closed=true;
    inFlight?.abort();
    inFlight=null;
    inFlightKey='';
    inFlightForce=false;
    clearActivityTimer(false);
    if(pollTimer!==undefined){
      clearInterval(pollTimer);
      pollTimer=undefined;
    }
    if(clockTimer!==undefined){
      clearInterval(clockTimer);
      clockTimer=undefined;
    }
  });

  return {
    snapshot,
    summary,
    offline,
    loading,
    refreshing,
    error,
    supported,
    machineName,
    clockNow,
    provider,
    refresh,
    refreshIfStale
  };
}

export type QuotaStore=ReturnType<typeof createQuotaStore>;
