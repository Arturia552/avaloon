import {batch,cleanup,computed,effect,lifecycle,signal,untracked} from 'nsh';
import {newId} from '../../shared/chat';
import {
  COMPOSER_PREDICT_CONFIG_TOPIC,
  COMPOSER_PREDICT_ROUTES,
  DEFAULT_COMPOSER_PREDICT_CONFIG,
  buildPredictionFingerprint,
  isPredictionEligible,
  normalizeComposerPredictConfig,
  normalizeComposerPredictModel,
  normalizeComposerPredictSuggestion,
  sameComposerPredictConfig,
  type ComposerPredictCancelRequest,
  type ComposerPredictCancelResponse,
  type ComposerPredictConfig,
  type ComposerPredictConfigPatch,
  type ComposerPredictRequest,
  type ComposerPredictResponse,
  type SetComposerPredictConfigRequest
} from '../../shared/composerPredict';
import {errorCode,formatAccessError,isAbortError,type RequestFn} from '../../shared/request';
import type {RepoMessage,Requirement} from './repoTypes';

const OFFLINE_SAVE_ERROR='当前处于离线状态，联网后可修改预测配置';
const DEFAULT_DEBOUNCE_MS=250;
const DEFAULT_MAX_CACHE_ENTRIES=64;
const DEFAULT_MAX_DISMISSED_ENTRIES=128;

function isTransientOfflineError(err:unknown,offlineNow:boolean):boolean{
  if(offlineNow)return true;
  const code=errorCode(err);
  if(code==='ERR_OFFLINE_UNCACHED' || code==='ERR_SESSION_CLOSED')return true;
  const msg=err instanceof Error && err.message?err.message:String(err??'');
  return !code && msg==='离线只读';
}

export type CreateComposerPredictConfigStoreOptions={
  request:RequestFn;
  offline?:()=>boolean;
  signal?:AbortSignal;
};

export type LoadComposerPredictConfigOptions={
  silent?:boolean;
};

export function createComposerPredictConfigStore(options:CreateComposerPredictConfigStoreOptions){
  const {request}=options;
  const isOffline=()=>!!options.offline?.();

  const config=signal<ComposerPredictConfig>({...DEFAULT_COMPOSER_PREDICT_CONFIG});
  const loading=signal(false);
  const saving=signal(false);
  const failure=signal<{kind:'load'|'save';message:string}|null>(null);
  const loadedState=signal(false);

  let confirmedConfig:ComposerPredictConfig={...DEFAULT_COMPOSER_PREDICT_CONFIG};
  let closed=Boolean(options.signal?.aborted);
  let dirty=false;
  let version=0;
  let saveSeq=0;
  let activeLoad:Promise<ComposerPredictConfig>|null=null;
  let activeLoadSilent=true;
  let loadController:AbortController|null=null;
  let saveController:AbortController|null=null;

  function abortLoad(syncLoading=true){
    if(loadController){
      loadController.abort();
      loadController=null;
    }
    activeLoad=null;
    activeLoadSilent=true;
    if(!closed && untracked(loading)){
      if(syncLoading){
        loading.set(false);
      }else{
        queueMicrotask(()=>{
          if(!closed && !loadController && untracked(loading))loading.set(false);
        });
      }
    }
  }

  async function load(
    force=false,
    loadOptions?:LoadComposerPredictConfigOptions
  ):Promise<ComposerPredictConfig>{
    if(closed)return untracked(config);
    if(saveController){
      if(force)dirty=true;
      return untracked(config);
    }
    if(untracked(isOffline)){
      dirty=true;
      return untracked(config);
    }
    const silent=Boolean(loadOptions?.silent) && (!activeLoad || activeLoadSilent);
    if(!force && untracked(loadedState) && !dirty){
      return untracked(config);
    }
    if(!force && activeLoad){
      if(!silent){
        activeLoadSilent=false;
        failure.set(null);
      }
      return activeLoad;
    }

    const myVersion=++version;
    abortLoad();

    const controller=new AbortController();
    loadController=controller;
    activeLoadSilent=silent;
    loading.set(true);
    if(!silent)failure.set(null);

    let task:Promise<ComposerPredictConfig>|null=null;
    const runLoad=async():Promise<ComposerPredictConfig>=>{
      try{
        const raw=await request<unknown>(
          COMPOSER_PREDICT_ROUTES.config,
          {},
          {signal:controller.signal}
        );
        if(closed || myVersion!==version || controller.signal.aborted || untracked(isOffline)){
          return untracked(config);
        }
        const parsed=normalizeComposerPredictConfig(raw);
        if(!parsed)throw Error('预测配置响应无效');
        confirmedConfig=parsed;
        dirty=false;
        batch(()=>{
          if(!sameComposerPredictConfig(untracked(config),parsed)){
            config.set(parsed);
          }
          loadedState.set(true);
          failure.set(null);
        });
        return parsed;
      }catch(err){
        if(closed || myVersion!==version || controller.signal.aborted){
          return untracked(config);
        }
        if(isTransientOfflineError(err,untracked(isOffline)))dirty=true;
        if(!activeLoadSilent){
          failure.set({kind:'load',message:formatAccessError(err,'无法获取配置')});
        }
        return untracked(config);
      }finally{
        if(loadController===controller)loadController=null;
        if(task && activeLoad===task){
          activeLoad=null;
          activeLoadSilent=true;
        }
        if(!closed && myVersion===version){
          loading.set(false);
        }
      }
    };
    task=runLoad();

    if(loadController===controller)activeLoad=task;
    return task;
  }

  function rollbackSave(message:string){
    batch(()=>{
      if(!sameComposerPredictConfig(untracked(config),confirmedConfig)){
        config.set(confirmedConfig);
      }
      failure.set({kind:'save',message});
    });
  }

  async function save(patch:ComposerPredictConfigPatch):Promise<boolean>{
    if(closed)return false;

    const payload:SetComposerPredictConfigRequest={};
    let hasField=false;
    if(typeof patch.enabled==='boolean'){
      payload.enabled=patch.enabled;
      hasField=true;
    }
    if(patch.model!==undefined){
      payload.model=normalizeComposerPredictModel(patch.model);
      hasField=true;
    }
    if(!hasField)return false;

    if(untracked(isOffline)){
      failure.set({kind:'save',message:OFFLINE_SAVE_ERROR});
      return false;
    }

    const prev=untracked(config);
    const next:ComposerPredictConfig={
      enabled:payload.enabled!==undefined?payload.enabled:prev.enabled,
      model:payload.model!==undefined?payload.model:prev.model
    };

    const myVersion=++version;
    const mySaveSeq=++saveSeq;
    abortLoad();
    if(saveController){
      saveController.abort();
      saveController=null;
    }

    const controller=new AbortController();
    saveController=controller;
    batch(()=>{
      if(!sameComposerPredictConfig(prev,next)){
        config.set(next);
      }
      saving.set(true);
      failure.set(null);
    });

    try{
      const raw=await request<unknown>(
        COMPOSER_PREDICT_ROUTES.setConfig,
        payload,
        {signal:controller.signal}
      );
      if(closed || mySaveSeq!==saveSeq || controller.signal.aborted){
        return false;
      }
      if(untracked(isOffline)){
        dirty=true;
        rollbackSave(OFFLINE_SAVE_ERROR);
        return false;
      }
      const resolved=normalizeComposerPredictConfig(raw);
      if(!resolved)throw Error('预测配置响应无效');
      confirmedConfig=resolved;
      dirty=false;
      batch(()=>{
        if(!sameComposerPredictConfig(untracked(config),resolved)){
          config.set(resolved);
        }
        loadedState.set(true);
        failure.set(null);
      });
      return true;
    }catch(err){
      if(closed || mySaveSeq!==saveSeq || controller.signal.aborted){
        return false;
      }
      const msg=isTransientOfflineError(err,untracked(isOffline))
        ? OFFLINE_SAVE_ERROR
        : formatAccessError(err,'未收到保存确认');
      rollbackSave(msg);
      return false;
    }finally{
      if(saveController===controller)saveController=null;
      if(!closed && mySaveSeq===saveSeq){
        saving.set(false);
      }
      if(!closed && myVersion===version && untracked(loading)){
        loading.set(false);
      }
    }
  }

  const unsubscribe=closed?undefined:request.subscribe?.(topic=>{
    if(closed || (topic!==COMPOSER_PREDICT_CONFIG_TOPIC && topic!=='*'))return;
    dirty=true;
    if(untracked(isOffline) || saveController)return;
    void load(true,{silent:true});
  });

  if(options.offline){
    let wasOffline=false;
    effect(()=>{
      if(closed)return;
      const off=isOffline();
      if(off){
        dirty=true;
        abortLoad(false);
        if(saveController){
          const seq=++saveSeq;
          saveController.abort();
          saveController=null;
          queueMicrotask(()=>{
            if(closed || seq!==saveSeq)return;
            rollbackSave(OFFLINE_SAVE_ERROR);
            saving.set(false);
          });
        }
      }else if(wasOffline && dirty){
        queueMicrotask(()=>{
          if(!closed && dirty && !untracked(isOffline) && !saveController){
            void load(false,{silent:true});
          }
        });
      }
      wasOffline=off;
    });
  }

  function dispose(){
    if(closed)return;
    closed=true;
    version++;
    saveSeq++;
    if(loadController){
      loadController.abort();
      loadController=null;
    }
    if(saveController){
      saveController.abort();
      saveController=null;
    }
    activeLoad=null;
    unsubscribe?.();
    options.signal?.removeEventListener('abort',dispose);
  }

  if(!closed && options.signal){
    options.signal.addEventListener('abort',dispose,{once:true});
  }
  cleanup(dispose);

  return {
    config:()=>config(),
    loading:()=>loading(),
    saving:()=>saving(),
    error:()=>failure()?.message??'',
    errorKind:()=>failure()?.kind,
    loaded:()=>loadedState(),
    load,
    save,
    dispose
  };
}

export type ComposerPredictConfigStore=ReturnType<typeof createComposerPredictConfigStore>;

export type ComposerPredictRepoSource={
  request:RequestFn;
  peerId?:string;
  activeRepo:()=>string;
  requirement:()=>string;
  selectedRequirement:()=>Requirement|undefined;
  messages:()=>RepoMessage[];
  activeQuestion:()=>Requirement['question']|null;
  draftValue:()=>string;
  draftAttachments:()=>string[];
  draftRefs:()=>readonly unknown[];
  draftTask:()=>unknown;
  composerComposing:()=>boolean;
  busy:()=>boolean;
  discussing:()=>boolean;
  picking?:()=>boolean;
  pasting?:()=>boolean;
  readOnly:()=>boolean;
  disconnected:()=>boolean;
  predictConfig:Pick<ComposerPredictConfigStore,'config'|'load'> & Partial<Pick<ComposerPredictConfigStore,'loaded'>>;
};

export type CreateComposerPredictControllerOptions={
  repo:ComposerPredictRepoSource;
  selectedOptionsCount?:()=>number;
  pickerOpen?:()=>boolean;
  active?:()=>boolean;
  onAccept?:(text:string)=>void;
  debounceMs?:number;
  maxCacheEntries?:number;
  maxDismissedEntries?:number;
};

type InFlightPrediction={
  controller:AbortController;
  root:string;
  requirement:string;
  requestId:string;
  fingerprint:string;
};

export function createComposerPredictController(options:CreateComposerPredictControllerOptions){
  const {repo}=options;
  const debounceMs=Math.max(0,options.debounceMs??DEFAULT_DEBOUNCE_MS);
  const maxCache=Math.max(1,options.maxCacheEntries??DEFAULT_MAX_CACHE_ENTRIES);
  const maxDismissed=Math.max(1,options.maxDismissedEntries??DEFAULT_MAX_DISMISSED_ENTRIES);

  const cache=new Map<string,string|null>();
  const dismissed=new Set<string>();
  const cacheVersion=signal(0);
  const dismissVersion=signal(0);
  const loading=signal(false);

  let closed=false;
  let configSynced=false;
  let runSeq=0;
  let pendingTimer:ReturnType<typeof setTimeout>|undefined;
  let pendingMicrotask=false;
  let pendingFingerprint='';
  let awaitingConfig=false;
  let inFlight:InFlightPrediction|null=null;

  const hasPending=()=>pendingTimer!==undefined || pendingMicrotask || awaitingConfig;

  function touchCacheEntry(key:string){
    const value=cache.get(key);
    if(value===undefined)return;
    cache.delete(key);
    cache.set(key,value);
  }

  function setCacheEntry(key:string,value:string|null){
    cache.delete(key);
    cache.set(key,value);
    while(cache.size>maxCache){
      const oldest=cache.keys().next().value;
      if(oldest===undefined)break;
      cache.delete(oldest);
    }
    if(!closed)cacheVersion.update(n=>n+1);
  }

  function markDismissed(key:string){
    if(!key)return;
    dismissed.delete(key);
    dismissed.add(key);
    while(dismissed.size>maxDismissed){
      const oldest=dismissed.values().next().value;
      if(oldest===undefined)break;
      dismissed.delete(oldest);
    }
    if(!closed)dismissVersion.update(n=>n+1);
  }

  const isAppActive=computed(()=>
    lifecycle()==='active' && (options.active?!!options.active():true)
  );

  const eligible=computed(()=>isPredictionEligible({
    enabled:repo.predictConfig.config().enabled,
    root:repo.activeRepo(),
    requirement:repo.requirement(),
    selectedRequirement:repo.selectedRequirement(),
    messages:repo.messages(),
    draftText:repo.draftValue(),
    attachmentsCount:repo.draftAttachments().length,
    codeRefsCount:repo.draftRefs().length,
    selectedOptionsCount:options.selectedOptionsCount?.()??0,
    hasDraftTask:Boolean(repo.draftTask()),
    hasActiveQuestion:Boolean(repo.activeQuestion()),
    composing:repo.composerComposing(),
    busy:repo.busy(),
    discussing:repo.discussing(),
    picking:repo.picking?.()??false,
    pasting:repo.pasting?.()??false,
    readOnly:repo.readOnly(),
    disconnected:repo.disconnected(),
    pickerOpen:options.pickerOpen?.()??false
  }));

  const fingerprint=computed(()=>{
    if(!eligible())return '';
    return buildPredictionFingerprint({
      machineId:repo.peerId || 'local',
      root:repo.activeRepo(),
      requirement:repo.requirement(),
      selectedRequirement:repo.selectedRequirement(),
      messages:repo.messages(),
      model:repo.predictConfig.config().model
    });
  });

  const suggestion=computed<string|null>(()=>{
    if(!isAppActive() || !eligible())return null;
    const fp=fingerprint();
    if(!fp)return null;
    dismissVersion();
    if(dismissed.has(fp))return null;
    cacheVersion();
    return cache.get(fp)??null;
  });

  function clearPendingTimer(){
    if(pendingTimer!==undefined){
      clearTimeout(pendingTimer);
      pendingTimer=undefined;
    }
  }

  function clearLoading(sync:boolean){
    if(closed || !untracked(loading))return;
    if(sync){
      loading.set(false);
    }else{
      queueMicrotask(()=>{
        if(!closed && !inFlight && untracked(loading))loading.set(false);
      });
    }
  }

  function cancelInternal(syncLoading:boolean){
    clearPendingTimer();
    pendingMicrotask=false;
    awaitingConfig=false;
    pendingFingerprint='';
    runSeq++;
    const activeReq=inFlight;
    inFlight=null;
    if(activeReq){
      activeReq.controller.abort();
      clearLoading(syncLoading);
      const payload:ComposerPredictCancelRequest={
        root:activeReq.root,
        requirement:activeReq.requirement,
        requestId:activeReq.requestId
      };
      void repo.request<ComposerPredictCancelResponse>(COMPOSER_PREDICT_ROUTES.cancel,payload).catch(()=>{});
    }else{
      clearLoading(syncLoading);
    }
  }

  function cancel(){
    cancelInternal(true);
  }

  async function runPrediction(mySeq:number,initialFingerprint:string){
    if(closed || mySeq!==runSeq)return;

    const alreadyLoaded=typeof repo.predictConfig.loaded==='function'
      ? untracked(repo.predictConfig.loaded)
      : false;
    if(!configSynced && !alreadyLoaded){
      awaitingConfig=true;
      pendingFingerprint=initialFingerprint;
      try{
        await repo.predictConfig.load(false,{silent:true});
      }catch{
        // Silent error handling: fall back to current/default config.
      }finally{
        if(mySeq===runSeq){
          awaitingConfig=false;
        }
      }
      configSynced=true;
      if(closed || mySeq!==runSeq)return;
    }else{
      configSynced=true;
    }

    pendingFingerprint='';
    if(!untracked(isAppActive) || !untracked(eligible))return;
    const fp=untracked(fingerprint);
    if(!fp || dismissed.has(fp) || cache.has(fp))return;

    const root=untracked(repo.activeRepo);
    const requirement=untracked(repo.requirement);
    if(!root || !requirement)return;

    const controller=new AbortController();
    const requestId=newId();
    const entry:InFlightPrediction={
      controller,
      root,
      requirement,
      requestId,
      fingerprint:fp
    };
    inFlight=entry;
    loading.set(true);

    const payload:ComposerPredictRequest={
      root,
      requirement,
      requestId,
      fingerprint:fp
    };

    try{
      const raw=await repo.request<ComposerPredictResponse>(
        COMPOSER_PREDICT_ROUTES.predict,
        payload,
        {signal:controller.signal}
      );
      if(closed || mySeq!==runSeq || controller.signal.aborted)return;
      if(raw && typeof raw==='object' && typeof raw.fingerprint==='string' && raw.fingerprint && raw.fingerprint!==fp){
        return;
      }
      setCacheEntry(fp,normalizeComposerPredictSuggestion(raw));
    }catch(err){
      if(closed || mySeq!==runSeq || controller.signal.aborted || isAbortError(err))return;
      // Silent error handling: suppress retries on the unchanged fingerprint without surfacing errors.
      setCacheEntry(fp,null);
    }finally{
      if(inFlight===entry){
        inFlight=null;
        if(!closed)loading.set(false);
      }
    }
  }

  effect(()=>{
    if(closed)return;
    const active=isAppActive();
    const isEligible=eligible();
    const fp=fingerprint();
    dismissVersion();
    cacheVersion();

    if(!active || !isEligible || !fp || dismissed.has(fp)){
      if(inFlight || hasPending())cancelInternal(false);
      return;
    }

    if(cache.has(fp)){
      touchCacheEntry(fp);
      if(inFlight && inFlight.fingerprint!==fp)cancelInternal(false);
      else if(hasPending() && pendingFingerprint!==fp)cancelInternal(false);
      return;
    }

    if(inFlight && inFlight.fingerprint===fp)return;
    if(hasPending() && pendingFingerprint===fp)return;

    if(inFlight || hasPending())cancelInternal(false);

    const mySeq=++runSeq;
    pendingFingerprint=fp;
    if(debounceMs===0){
      pendingMicrotask=true;
      queueMicrotask(()=>{
        if(mySeq===runSeq)pendingMicrotask=false;
        if(!closed && mySeq===runSeq){
          void runPrediction(mySeq,fp);
        }
      });
    }else{
      pendingTimer=setTimeout(()=>{
        pendingTimer=undefined;
        if(!closed && mySeq===runSeq){
          void runPrediction(mySeq,fp);
        }
      },debounceMs);
    }
  });

  function accept():string|null{
    const text=untracked(suggestion);
    if(!text)return null;
    const fp=untracked(fingerprint);
    cancel();
    if(fp)markDismissed(fp);
    options.onAccept?.(text);
    return text;
  }

  function dismiss(){
    const fp=untracked(fingerprint);
    cancel();
    if(fp)markDismissed(fp);
  }

  function dispose(){
    if(closed)return;
    closed=true;
    cancel();
  }

  cleanup(dispose);

  return {
    suggestion,
    loading:()=>loading(),
    eligible,
    fingerprint,
    accept,
    dismiss,
    cancel,
    dispose
  };
}

export type ComposerPredictController=ReturnType<typeof createComposerPredictController>;
