import {batch,cleanup,computed,effect,lifecycle,signal,untracked} from 'nsh';
import {
  AUTH_ROUTES,
  AUTH_TOPIC,
  hasActiveAuthLogin,
  isAuthLoginActive,
  normalizeAuthLoginSession,
  normalizeAuthStatus,
  type AuthLoginMethod,
  type AuthLoginSession,
  type AuthProviderId,
  type AuthStatusSnapshot,
  type CancelAuthLoginRequest,
  type LogoutAuthRequest,
  type ProviderAuthStatus,
  type StartAuthLoginRequest,
  type SubmitAuthCodeRequest
} from '../../shared/auth';
import {errorCode,formatAccessError,isAbortError,type RequestFn} from '../../shared/request';

export type AuthTargetKind='local'|'mobile'|'remote_peer';

export type AuthTarget={
  key:string;
  request:RequestFn;
  enabled:boolean;
  offline?:boolean;
  remote?:boolean;
  kind?:AuthTargetKind;
  machineName?:string;
};

export type AuthActionKind='login'|'submit_code'|'cancel'|'logout';

export type StartAuthLoginOptions={
  method?:AuthLoginMethod;
  apiKey?:string;
  openBrowser?:boolean;
};

export type AuthActionResult=
  | {ok:true;session:AuthLoginSession|null;snapshot:AuthStatusSnapshot|null}
  | {ok:false;error:string;code?:string;session?:AuthLoginSession|null};

export type CreateAuthStoreOptions={
  target:()=>AuthTarget|null;
  visible?:()=>boolean;
  keepActiveWhileLogin?:boolean;
  loginPollIntervalMs?:number;
};

const DEFAULT_LOGIN_POLL_MS=5_000;
const OFFLINE_WRITE_ERROR='当前处于离线状态，联网后可操作账号';
const UNSUPPORTED_AUTH_ERROR='当前目标端暂不支持在线账号管理，请升级后重试';
const DISABLED_AUTH_ERROR='当前目标不支持账号管理';

const NON_UNSUPPORTED_CODES=new Set([
  'ERR_OFFLINE_UNCACHED',
  'ERR_SESSION_CLOSED',
  'ERR_ACCESS_DENIED',
  'ERR_NOT_AUTHORIZED',
  'ABORT_ERR',
  'ETIMEDOUT',
  'ERR_BUSY'
]);

const UNSUPPORTED_CODES=new Set([
  'ERR_UNSUPPORTED',
  'ERR_NOT_FOUND',
  'ERR_UNKNOWN_ROUTE',
  'METHOD_NOT_FOUND'
]);

const UNSUPPORTED_MESSAGE_PATTERN=/此操作仅限桌面|此操作仅在桌面端可用|缺少字段\s+root|未知路由|不支持(?:的|该)?路由|未支持|暂不支持|unknown route|unsupported route|method not found|not implemented|\b404\b/i;

export function isAuthRouteUnsupportedError(err:unknown):boolean{
  const code=errorCode(err);
  if(code && NON_UNSUPPORTED_CODES.has(code))return false;
  if(code && UNSUPPORTED_CODES.has(code))return true;
  const msg=err instanceof Error && err.message?err.message:String(err??'');
  return UNSUPPORTED_MESSAGE_PATTERN.test(msg);
}

function isTransientOfflineError(err:unknown,targetOffline:boolean):boolean{
  if(targetOffline)return true;
  const code=errorCode(err);
  if(code==='ERR_OFFLINE_UNCACHED' || code==='ERR_SESSION_CLOSED')return true;
  const msg=err instanceof Error && err.message?err.message:String(err??'');
  return !code && msg==='离线只读';
}

function extractMutationPayload(raw:unknown,provider:AuthProviderId):{
  snapshot:AuthStatusSnapshot|null;
  session:AuthLoginSession|null;
}{
  if(!raw || typeof raw!=='object')return {snapshot:null,session:null};
  const obj=raw as Record<string,unknown>;
  const snapshot=
    normalizeAuthStatus(obj.snapshot)
    ?? normalizeAuthStatus(obj.status)
    ?? normalizeAuthStatus(raw);
  const directSession=
    normalizeAuthLoginSession(obj.session,provider)
    ?? normalizeAuthLoginSession(obj.login,provider)
    ?? (!snapshot?normalizeAuthLoginSession(raw,provider):null);
  const snapshotSession=snapshot?.providers.find(item=>item.provider===provider)?.login??null;
  return {
    snapshot,
    session:directSession??snapshotSession
  };
}

export function createAuthStore(options:CreateAuthStoreOptions){
  const pollMs=options.loginPollIntervalMs??DEFAULT_LOGIN_POLL_MS;
  const snapshots=signal<Record<string,AuthStatusSnapshot>>({});
  const activeLogins=signal<Record<string,Partial<Record<AuthProviderId,AuthLoginSession>>>>({});
  const loadingKeys=signal<Record<string,boolean>>({});
  const busyActions=signal<Record<string,Partial<Record<AuthProviderId,AuthActionKind>>>>({});
  const errors=signal<Record<string,string>>({});
  const actionErrors=signal<Record<string,Partial<Record<AuthProviderId,string>>>>({});
  const unsupportedKeys=signal<Record<string,boolean>>({});

  let closed=false;
  let seq=0;
  let inFlight:AbortController|null=null;
  let inFlightKey='';
  let inFlightForce=false;
  let pollTimer:ReturnType<typeof setInterval>|undefined;
  const writeControllers=new Set<AbortController>();
  const dirtyByKey=new Set<string>();

  const currentTarget=computed(()=>options.target());
  const targetRequest=computed(()=>currentTarget()?.request??null);
  const targetSig=computed(()=>{
    const target=currentTarget();
    return target?`${target.key}\0${target.enabled?1:0}\0${target.offline?1:0}`:'';
  });
  const currentKey=computed(()=>currentTarget()?.key??'');
  const unsupported=computed(()=>{
    const key=currentKey();
    return !!key && !!unsupportedKeys()[key];
  });
  const supported=computed(()=>!!currentTarget()?.enabled && !unsupported());
  const offline=computed(()=>!!currentTarget()?.offline);
  const targetKind=computed<AuthTargetKind>(()=>{
    const target=currentTarget();
    if(target?.kind)return target.kind;
    return target?.remote?'remote_peer':'local';
  });
  const remote=computed(()=>{
    const target=currentTarget();
    return Boolean(target?.remote || (target?.kind && target.kind!=='local'));
  });
  const machineName=computed(()=>currentTarget()?.machineName??'');

  const snapshot=computed<AuthStatusSnapshot|null>(()=>{
    const key=currentKey();
    if(!key || !supported())return null;
    const base=snapshots()[key];
    if(!base)return null;
    const overrides=activeLogins()[key];
    if(!overrides || !Object.keys(overrides).length)return base;
    let changed=false;
    const providers=base.providers.map(item=>{
      const override=overrides[item.provider];
      if(override && !item.login){
        changed=true;
        return {...item,login:override};
      }
      return item;
    });
    return changed?{...base,providers}:base;
  });

  const providers=computed<ProviderAuthStatus[]>(()=>snapshot()?.providers??[]);

  const hasActiveLogin=computed<boolean>(()=>{
    const key=currentKey();
    if(!key || !supported())return false;
    if(hasActiveAuthLogin(snapshot()))return true;
    const overrides=activeLogins()[key];
    if(!overrides)return false;
    return Object.values(overrides).some(session=>isAuthLoginActive(session));
  });

  const isVisible=computed(()=>
    (options.visible?!!options.visible():true)
    || (!!options.keepActiveWhileLogin && hasActiveLogin())
  );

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

  function provider(id:AuthProviderId):ProviderAuthStatus|null{
    return snapshot()?.providers.find(item=>item.provider===id)??null;
  }

  function loginForKey(key:string,id:AuthProviderId):AuthLoginSession|null{
    if(!key)return null;
    const fromSnap=snapshots()[key]?.providers.find(item=>item.provider===id)?.login??null;
    if(fromSnap)return fromSnap;
    return activeLogins()[key]?.[id]??null;
  }

  function loginFor(id:AuthProviderId):AuthLoginSession|null{
    const key=currentKey();
    if(!key || !supported())return null;
    return provider(id)?.login??activeLogins()[key]?.[id]??null;
  }

  function busyAction(id:AuthProviderId):AuthActionKind|null{
    const key=currentKey();
    return key?(busyActions()[key]?.[id]??null):null;
  }

  function busy(id?:AuthProviderId):boolean{
    const key=currentKey();
    if(!key)return false;
    const map=busyActions()[key];
    if(!map)return false;
    if(id)return !!map[id];
    return Object.values(map).some(Boolean);
  }

  function actionError(id:AuthProviderId):string{
    const key=currentKey();
    return key?(actionErrors()[key]?.[id]??''):'';
  }

  function setActionError(key:string,id:AuthProviderId,message:string){
    actionErrors.update(map=>{
      const prev=map[key];
      if((prev?.[id]??'')===message)return map;
      const nextGroup={...prev};
      if(message)nextGroup[id]=message;
      else delete nextGroup[id];
      return {...map,[key]:nextGroup};
    });
  }

  function clearActionError(id?:AuthProviderId){
    const key=untracked(currentKey);
    if(!key)return;
    if(id){
      setActionError(key,id,'');
      return;
    }
    actionErrors.update(map=>{
      if(!map[key] || !Object.keys(map[key]).length)return map;
      const next={...map};
      delete next[key];
      return next;
    });
  }

  function setBusyAction(key:string,id:AuthProviderId,kind:AuthActionKind|null){
    busyActions.update(map=>{
      const prev=map[key];
      if((prev?.[id]??null)===kind)return map;
      const nextGroup={...prev};
      if(kind)nextGroup[id]=kind;
      else delete nextGroup[id];
      return {...map,[key]:nextGroup};
    });
  }

  function setActiveLogin(key:string,id:AuthProviderId,session:AuthLoginSession|null){
    activeLogins.update(map=>{
      const prev=map[key];
      const nextGroup={...prev};
      if(session)nextGroup[id]=session;
      else delete nextGroup[id];
      if(!Object.keys(nextGroup).length){
        if(!prev)return map;
        const next={...map};
        delete next[key];
        return next;
      }
      return {...map,[key]:nextGroup};
    });
  }

  function clearActiveLogins(key:string){
    activeLogins.update(map=>{
      if(!map[key])return map;
      const next={...map};
      delete next[key];
      return next;
    });
  }

  function applySnapshot(key:string,parsed:AuthStatusSnapshot){
    batch(()=>{
      snapshots.update(map=>({...map,[key]:parsed}));
      errors.update(map=>map[key]?{...map,[key]:''}:map);
      unsupportedKeys.update(map=>map[key]?{...map,[key]:false}:map);
      clearActiveLogins(key);
    });
  }

  function clearProviderLoginInSnapshot(key:string,id:AuthProviderId){
    snapshots.update(map=>{
      const cur=map[key];
      if(!cur)return map;
      const idx=cur.providers.findIndex(item=>item.provider===id && item.login);
      if(idx<0)return map;
      const providers=cur.providers.map((item,i)=>i===idx?{...item,login:null}:item);
      return {...map,[key]:{...cur,providers}};
    });
  }

  function abortInFlightRefresh(syncReset=false){
    if(!inFlight)return;
    const abortedKey=inFlightKey;
    seq++;
    inFlight.abort();
    inFlight=null;
    inFlightKey='';
    inFlightForce=false;
    if(!abortedKey)return;
    const clearLoading=()=>{
      if(!closed && (!inFlight || inFlightKey!==abortedKey)){
        loadingKeys.update(map=>map[abortedKey]?{...map,[abortedKey]:false}:map);
      }
    };
    if(syncReset)clearLoading();
    else queueMicrotask(clearLoading);
  }

  function markDirty(key:string){
    if(key)dirtyByKey.add(key);
  }

  async function refresh(force=false):Promise<AuthStatusSnapshot|null>{
    const target=untracked(currentTarget);
    if(closed || !target || !target.enabled)return null;
    const key=target.key;
    if(target.offline)return untracked(snapshots)[key]??null;
    if(!force && untracked(unsupportedKeys)[key])return null;

    dirtyByKey.delete(key);
    const mySeq=++seq;
    inFlight?.abort();
    const controller=new AbortController();
    inFlight=controller;
    inFlightKey=key;
    inFlightForce=force;
    loadingKeys.update(map=>({...map,[key]:true}));
    if(force)errors.update(map=>map[key]?{...map,[key]:''}:map);

    try{
      const raw=await target.request<unknown>(
        AUTH_ROUTES.status,
        force?{force:true}:{},
        {signal:controller.signal}
      );
      if(closed || mySeq!==seq)return null;
      const parsed=normalizeAuthStatus(raw);
      if(parsed){
        applySnapshot(key,parsed);
        return parsed;
      }
      errors.update(map=>({...map,[key]:'认证状态响应无效'}));
      return null;
    }catch(err){
      if(closed || mySeq!==seq || controller.signal.aborted || isAbortError(err))return null;
      if(isAuthRouteUnsupportedError(err)){
        batch(()=>{
          unsupportedKeys.update(map=>({...map,[key]:true}));
          errors.update(map=>map[key]?{...map,[key]:''}:map);
          clearActiveLogins(key);
        });
        return null;
      }
      if(isTransientOfflineError(err,untracked(offline)))return null;
      const msg=formatAccessError(err,'读取账号状态失败');
      errors.update(map=>({...map,[key]:msg || '读取账号状态失败'}));
      return null;
    }finally{
      if(!closed && mySeq===seq){
        loadingKeys.update(map=>map[key]?{...map,[key]:false}:map);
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
    if(closed || !target || !target.enabled || target.offline)return;
    if(!force && untracked(unsupportedKeys)[target.key])return;
    if(inFlight && inFlightKey===target.key && (!force || inFlightForce)){
      dirtyByKey.delete(target.key);
      return;
    }
    void refresh(force);
  }

  function guardWrite(
    id:AuthProviderId,
    allowWhenBusy:AuthActionKind[]=[]
  ):{ok:true;target:AuthTarget}|{ok:false;result:AuthActionResult}{
    if(closed){
      return {ok:false,result:{ok:false,error:'认证状态已关闭'}};
    }
    const target=untracked(currentTarget);
    if(!target || !target.enabled){
      return {ok:false,result:{ok:false,error:DISABLED_AUTH_ERROR,code:'ERR_NOT_AUTHORIZED'}};
    }
    const key=target.key;
    if(target.offline){
      setActionError(key,id,OFFLINE_WRITE_ERROR);
      return {ok:false,result:{ok:false,error:OFFLINE_WRITE_ERROR,code:'ERR_OFFLINE'}};
    }
    if(untracked(unsupportedKeys)[key]){
      setActionError(key,id,UNSUPPORTED_AUTH_ERROR);
      return {ok:false,result:{ok:false,error:UNSUPPORTED_AUTH_ERROR,code:'ERR_UNSUPPORTED'}};
    }
    const curBusy=untracked(busyActions)[key]?.[id]??null;
    if(curBusy && !allowWhenBusy.includes(curBusy)){
      return {ok:false,result:{ok:false,error:'操作正在进行中',code:'ERR_BUSY'}};
    }
    return {ok:true,target};
  }

  async function runWrite(
    target:AuthTarget,
    id:AuthProviderId,
    kind:AuthActionKind,
    route:string,
    payload:object,
    fallbackError:string,
    onSuccess:(raw:unknown,key:string)=>Promise<AuthActionResult>
  ):Promise<AuthActionResult>{
    const key=target.key;
    abortInFlightRefresh(true);
    seq++;
    const controller=new AbortController();
    writeControllers.add(controller);
    batch(()=>{
      setBusyAction(key,id,kind);
      setActionError(key,id,'');
    });
    function stale(){
      if(closed || controller.signal.aborted)return true;
      const current=untracked(currentTarget);
      return current?.key!==key || current.request!==target.request || !current.enabled || current.offline;
    }
    try{
      const raw=await target.request<unknown>(route,payload,{signal:controller.signal});
      if(stale()){
        return {ok:false,error:'操作已取消',code:'ABORT_ERR'};
      }
      abortInFlightRefresh(true);
      seq++;
      return await onSuccess(raw,key);
    }catch(err){
      if(stale() || isAbortError(err)){
        return {ok:false,error:'操作已取消',code:'ABORT_ERR'};
      }
      if(isAuthRouteUnsupportedError(err)){
        batch(()=>{
          unsupportedKeys.update(map=>({...map,[key]:true}));
          errors.update(map=>map[key]?{...map,[key]:''}:map);
          setActionError(key,id,UNSUPPORTED_AUTH_ERROR);
          clearActiveLogins(key);
        });
        return {ok:false,error:UNSUPPORTED_AUTH_ERROR,code:'ERR_UNSUPPORTED'};
      }
      const msg=formatAccessError(err,fallbackError) || fallbackError;
      setActionError(key,id,msg);
      return {ok:false,error:msg,code:errorCode(err)};
    }finally{
      writeControllers.delete(controller);
      if(!closed)setBusyAction(key,id,null);
    }
  }

  async function settleAfterWrite(key:string,forceRefresh:boolean):Promise<AuthStatusSnapshot|null>{
    if(closed)return null;
    if(untracked(currentKey)===key && !untracked(offline)){
      return await refresh(forceRefresh);
    }
    markDirty(key);
    return null;
  }

  async function settleLoginWrite(
    raw:unknown,
    key:string,
    id:AuthProviderId,
    failedFallback:string
  ):Promise<AuthActionResult>{
    const {snapshot:nextSnap,session}=extractMutationPayload(raw,id);
    if(nextSnap){
      applySnapshot(key,nextSnap);
      if(session && isAuthLoginActive(session) && !nextSnap.providers.find(p=>p.provider===id)?.login){
        setActiveLogin(key,id,session);
      }
      if(session?.state==='failed'){
        const msg=session.error || session.message || failedFallback;
        setActionError(key,id,msg);
        return {ok:false,error:msg,session};
      }
      return {ok:true,session,snapshot:nextSnap};
    }
    if(session && isAuthLoginActive(session)){
      setActiveLogin(key,id,session);
      return {ok:true,session,snapshot:null};
    }
    setActiveLogin(key,id,null);
    clearProviderLoginInSnapshot(key,id);
    if(session?.state==='failed'){
      const msg=session.error || session.message || failedFallback;
      setActionError(key,id,msg);
      return {ok:false,error:msg,session};
    }
    const refreshed=await settleAfterWrite(key,true);
    return {ok:true,session,snapshot:refreshed};
  }

  async function settleClearWrite(
    raw:unknown,
    key:string,
    id:AuthProviderId,
    forceRefresh:boolean
  ):Promise<AuthActionResult>{
    const {snapshot:nextSnap}=extractMutationPayload(raw,id);
    setActiveLogin(key,id,null);
    clearProviderLoginInSnapshot(key,id);
    if(nextSnap){
      applySnapshot(key,nextSnap);
      return {ok:true,session:null,snapshot:nextSnap};
    }
    const refreshed=await settleAfterWrite(key,forceRefresh);
    return {ok:true,session:null,snapshot:refreshed};
  }

  async function startLogin(
    id:AuthProviderId,
    loginOptions?:StartAuthLoginOptions
  ):Promise<AuthActionResult>{
    const guard=guardWrite(id);
    if(!guard.ok)return guard.result;
    const {target}=guard;
    const apiKey=loginOptions?.apiKey?.trim();
    if(loginOptions?.method==='api_key' && !apiKey){
      setActionError(target.key,id,'请输入 API Key');
      return {ok:false,error:'请输入 API Key',code:'ERR_INVALID_ARGUMENT'};
    }
    const payload:StartAuthLoginRequest={
      provider:id,
      ...(loginOptions?.method?{method:loginOptions.method}:{}),
      ...(loginOptions?.apiKey!==undefined?{apiKey:apiKey??''}:{}),
      ...(loginOptions?.openBrowser!==undefined?{openBrowser:loginOptions.openBrowser}:{})
    };
    return await runWrite(
      target,
      id,
      'login',
      AUTH_ROUTES.loginStart,
      payload,
      '发起登录失败',
      (raw,key)=>settleLoginWrite(raw,key,id,'登录失败')
    );
  }

  async function submitCode(
    id:AuthProviderId,
    code:string,
    loginId?:string
  ):Promise<AuthActionResult>{
    const guard=guardWrite(id);
    if(!guard.ok)return guard.result;
    const {target}=guard;
    const trimmed=code.trim();
    if(!trimmed){
      setActionError(target.key,id,'请输入授权码');
      return {ok:false,error:'请输入授权码',code:'ERR_INVALID_ARGUMENT'};
    }
    const effectiveLoginId=loginId?.trim() || untracked(()=>loginForKey(target.key,id)?.loginId) || undefined;
    const payload:SubmitAuthCodeRequest={
      provider:id,
      code:trimmed,
      ...(effectiveLoginId?{loginId:effectiveLoginId}:{})
    };
    return await runWrite(
      target,
      id,
      'submit_code',
      AUTH_ROUTES.loginSubmitCode,
      payload,
      '提交授权码失败',
      (raw,key)=>settleLoginWrite(raw,key,id,'授权码验证失败')
    );
  }

  async function cancelLogin(
    id:AuthProviderId,
    loginId?:string
  ):Promise<AuthActionResult>{
    const guard=guardWrite(id,['login','submit_code']);
    if(!guard.ok)return guard.result;
    const {target}=guard;
    const effectiveLoginId=loginId?.trim() || untracked(()=>loginForKey(target.key,id)?.loginId) || undefined;
    const payload:CancelAuthLoginRequest={
      provider:id,
      ...(effectiveLoginId?{loginId:effectiveLoginId}:{})
    };
    return await runWrite(
      target,
      id,
      'cancel',
      AUTH_ROUTES.loginCancel,
      payload,
      '取消登录失败',
      (raw,key)=>settleClearWrite(raw,key,id,false)
    );
  }

  async function logout(id:AuthProviderId):Promise<AuthActionResult>{
    const guard=guardWrite(id);
    if(!guard.ok)return guard.result;
    const {target}=guard;
    const payload:LogoutAuthRequest={provider:id};
    return await runWrite(
      target,
      id,
      'logout',
      AUTH_ROUTES.logout,
      payload,
      '退出登录失败',
      (raw,key)=>settleClearWrite(raw,key,id,true)
    );
  }

  // Load auth status whenever the active target changes or comes online.
  let lastTargetSig='';
  effect(()=>{
    const sig=targetSig();
    const target=untracked(currentTarget);
    if(sig===lastTargetSig)return;
    lastTargetSig=sig;
    abortInFlightRefresh();
    if(!target || !target.enabled || target.offline)return;
    if(untracked(unsupportedKeys)[target.key])return;
    if(!untracked(isVisible) || untracked(lifecycle)!=='active'){
      markDirty(target.key);
      return;
    }
    queueMicrotask(()=>{
      if(!closed && sig===lastTargetSig && untracked(isVisible) && untracked(lifecycle)==='active'){
        untracked(()=>{requestAutoRefresh(false);});
      }
    });
  });

  // Real-time subscription to `auth` topic pushes on the active target.
  effect(()=>{
    targetSig();
    const req=targetRequest();
    const target=untracked(currentTarget);
    if(!target || !target.enabled || target.offline || !req?.subscribe)return;
    const key=target.key;
    return req.subscribe(topic=>{
      if(closed || topic!==AUTH_TOPIC)return;
      if(untracked(unsupportedKeys)[key])return;
      if(key!==untracked(currentKey))return;
      if(untracked(isVisible) && untracked(lifecycle)==='active'){
        void refresh(false);
      }else{
        markDirty(key);
      }
    });
  });

  // Resume refresh when returning to foreground/visible + low-frequency fallback poll while a login is active.
  let hasRun=false;
  let wasRunning=false;
  effect(()=>{
    const active=lifecycle()==='active';
    const visible=isVisible();
    targetSig();
    const pollingNeeded=hasActiveLogin();
    const isUnsupported=unsupported();
    const target=untracked(currentTarget);
    if(pollTimer!==undefined){
      clearInterval(pollTimer);
      pollTimer=undefined;
    }
    const running=active && visible;
    if(!running){
      hasRun=true;
      wasRunning=false;
      return;
    }
    const resumed=hasRun && !wasRunning;
    hasRun=true;
    wasRunning=true;
    if(!target || !target.enabled || target.offline || isUnsupported)return;
    if(resumed){
      const key=target.key;
      const cur=untracked(snapshots)[key];
      if(!cur || dirtyByKey.has(key) || pollingNeeded){
        queueMicrotask(()=>{
          if(!closed && untracked(lifecycle)==='active' && untracked(isVisible) && untracked(currentKey)===key){
            untracked(()=>{requestAutoRefresh(false);});
          }
        });
      }
    }
    if(pollingNeeded && pollMs>0){
      pollTimer=setInterval(()=>{
        if(!closed && untracked(lifecycle)==='active' && untracked(isVisible) && untracked(hasActiveLogin)){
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
    for(const controller of writeControllers)controller.abort();
    writeControllers.clear();
    if(pollTimer!==undefined){
      clearInterval(pollTimer);
      pollTimer=undefined;
    }
  });

  return {
    snapshot,
    providers,
    provider,
    loginFor,
    hasActiveLogin,
    supported,
    unsupported,
    offline,
    remote,
    targetKind,
    machineName,
    loading,
    refreshing,
    error,
    busyAction,
    busy,
    actionError,
    clearActionError,
    refresh,
    startLogin,
    submitCode,
    cancelLogin,
    logout
  };
}

export type AuthStore=ReturnType<typeof createAuthStore>;
