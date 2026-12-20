import {effect,signal} from 'nsh';
import {expect,test} from 'nsh/test';
import {
  AUTH_ROUTES,
  AUTH_TOPIC,
  type AuthProviderId
} from '../../shared/auth';
import {codedError,type RequestFn,type RequestOptions} from '../../shared/request';
import {createAgentOptionsCache} from './agentOptions';
import {
  createAuthStore,
  type AuthStore,
  type AuthTarget
} from './authStore';

async function flush(){
  await new Promise<void>(resolve=>{setTimeout(resolve,0);});
}

type MockRequestCall={route:string;body:Record<string,unknown>};

function createMockRequest(
  handler:(route:string,body:Record<string,unknown>,options?:RequestOptions)=>Promise<unknown>|unknown
){
  const calls:MockRequestCall[]=[];
  const listeners=new Set<(topic:string)=>void>();
  const request:RequestFn=async <T,>(route:string,body:object,options?:RequestOptions)=>{
    const record={...(body as Record<string,unknown>)};
    calls.push({route,body:record});
    return await handler(route,record,options) as T;
  };
  request.subscribe=listener=>{
    listeners.add(listener);
    return ()=>{listeners.delete(listener);};
  };
  return {
    request,
    calls,
    listenerCount:()=>listeners.size,
    emit:(topic:string)=>{for(const fn of [...listeners])fn(topic);}
  };
}

function makeStatusSnapshot(
  now:number,
  overrides?:Partial<Record<AuthProviderId,Record<string,unknown>>>
){
  const codex={
    provider:'codex',
    status:'unauthenticated',
    installed:true,
    authenticated:false,
    version:'codex-cli 0.177.3',
    account:null,
    canLogin:true,
    canLogout:false,
    supportedMethods:['browser','device_code','api_key'],
    login:null,
    checkedAt:now,
    ...(overrides?.codex??{})
  };
  const antigravity={
    provider:'antigravity',
    status:'unauthenticated',
    installed:true,
    authenticated:false,
    version:'1.5.31',
    account:null,
    canLogin:true,
    canLogout:false,
    supportedMethods:['browser','code'],
    login:null,
    checkedAt:now,
    ...(overrides?.antigravity??{})
  };
  return {
    updatedAt:now,
    providers:[codex,antigravity]
  };
}

test('authStore isolates multi-target state across local, mobile, remote OwnerPc, and disabled peers',async()=>{
  const alive=signal(true);

  const slowLocal={resolve:null as ((value:unknown)=>void)|null};
  const localMock=createMockRequest((route,_body,options)=>{
    if(route!==AUTH_ROUTES.status)return {ok:true};
    return new Promise((resolve,reject)=>{
      slowLocal.resolve=resolve;
      options?.signal?.addEventListener('abort',()=>{
        reject(codedError('aborted','ABORT_ERR'));
      },{once:true});
    });
  });
  const mobileMock=createMockRequest(()=>makeStatusSnapshot(Date.now(),{
    codex:{status:'authenticated',authenticated:true,authMode:'chatgpt',account:{email:'mobile-pc@example.com',plan:'plus'},canLogout:true}
  }));
  const remoteOwnerMock=createMockRequest(()=>makeStatusSnapshot(Date.now(),{
    codex:{status:'authenticated',authenticated:true,authMode:'api_key',account:null,canLogout:true}
  }));
  const collabMock=createMockRequest(()=>makeStatusSnapshot(Date.now()));

  const targets:Record<string,AuthTarget>={
    local:{key:'local',request:localMock.request,enabled:true,kind:'local',remote:false},
    mobile:{key:'pc-home',request:mobileMock.request,enabled:true,kind:'mobile',remote:true,machineName:'Home PC'},
    owner:{key:'pc-work',request:remoteOwnerMock.request,enabled:true,kind:'remote_peer',remote:true,machineName:'Work PC'},
    collab:{key:'pc-collab',request:collabMock.request,enabled:false,kind:'remote_peer',remote:true,machineName:'Peer PC'}
  };
  const selected=signal<keyof typeof targets>('local');

  let store!:AuthStore;
  try{
    effect(()=>{
      if(!alive())return;
      store=createAuthStore({target:()=>targets[selected()]});
    });

    await flush();
    expect(localMock.calls.length).toBe(1);
    expect(store.loading()).toBe(true);
    expect(store.remote()).toBe(false);
    expect(store.targetKind()).toBe('local');

    // Switch to mobile -> PC while local request is still pending.
    selected.set('mobile');
    await flush();
    slowLocal.resolve?.(makeStatusSnapshot(Date.now(),{
      codex:{status:'authenticated',authenticated:true,account:{email:'stale@example.com'}}
    }));
    await flush();
    expect(store.remote()).toBe(true);
    expect(store.targetKind()).toBe('mobile');
    expect(store.machineName()).toBe('Home PC');
    expect(store.provider('codex')?.account?.email).toBe('mobile-pc@example.com');

    // Switch to desktop remote OwnerPc.
    selected.set('owner');
    await flush();
    expect(store.targetKind()).toBe('remote_peer');
    expect(store.machineName()).toBe('Work PC');
    expect(store.provider('codex')?.authMode).toBe('api_key');

    // Switch to disabled collaborator peer -> no requests, writes rejected.
    selected.set('collab');
    await flush();
    expect(store.supported()).toBe(false);
    expect(store.snapshot()).toBeNull();
    expect(collabMock.calls.length).toBe(0);
    const blocked=await store.startLogin('codex');
    expect(blocked.ok).toBe(false);
    if(!blocked.ok)expect(blocked.code).toBe('ERR_NOT_AUTHORIZED');
    expect(collabMock.calls.length).toBe(0);

    // Switch back to mobile -> cached snapshot is immediately visible.
    selected.set('mobile');
    expect(store.provider('codex')?.account?.email).toBe('mobile-pc@example.com');
  }finally{
    alive.set(false);
  }
});

test('agentOptions cache invalidates memory, persisted storage, and in-flight fetches on auth topic',async()=>{
  const kv=new Map<string,string>();
  const fullStorage={
    getItem:async (key:string)=>kv.get(key)??null,
    setItem:async (key:string,value:string)=>{kv.set(key,value);},
    removeItem:async (key:string)=>{kv.delete(key);},
    keys:async ()=>[...kv.keys()]
  };

  let version=1;
  let holdNext:((value:unknown)=>void)|null=null;
  const mock=createMockRequest((route,body)=>{
    if(route!=='/agent-options')throw new Error('unexpected route '+route);
    if(holdNext){
      const release=holdNext;
      holdNext=null;
      return new Promise(resolve=>{release(resolve);});
    }
    if(body.provider==='codex'){
      return {
        models:[{
          id:'gpt-5-v'+version,
          label:'GPT-5 v'+version,
          efforts:[{id:'medium',label:'medium'}],
          defaultEffort:'medium',
          inputModalities:['text']
        }],
        defaultModel:'gpt-5-v'+version,
        configuredEffort:'medium'
      };
    }
    return {
      models:[{id:'gemini-v'+version,label:'Gemini v'+version}],
      efforts:[{id:'high',label:'high'}]
    };
  });

  const controller=new AbortController();
  try{
    // Pre-seed an unloaded persisted entry to verify storage.keys() sweep.
    kv.set('codex-options/'+JSON.stringify('D:/unloaded'),JSON.stringify({
      updatedAt:Date.now(),
      options:{
        models:[{id:'old-model',label:'Old',efforts:[{id:'low',label:'low'}],defaultEffort:'low',inputModalities:['text']}],
        defaultModel:'old-model',
        configuredEffort:'low'
      }
    }));
    kv.set('unrelated-key','keep-me');

    const catalog=createAgentOptionsCache(mock.request,fullStorage,controller.signal);
    const codexEntry=catalog('D:/repo','codex',null);
    const agyEntry=catalog('D:/repo','antigravity',null);

    await codexEntry.load();
    await agyEntry.load();
    expect(mock.calls.length).toBe(2);
    expect(codexEntry.options()?.models[0]?.id).toBe('gpt-5-v1');
    expect(agyEntry.options()?.models[0]?.id).toBe('gemini-v1');

    // Cached load should not issue a new RPC.
    await codexEntry.load();
    expect(mock.calls.length).toBe(2);

    // Auth change clears in-memory entries and persisted cache keys while keeping unrelated storage.
    version=2;
    mock.emit(AUTH_TOPIC);
    await flush();
    expect(codexEntry.options()).toBeNull();
    expect(agyEntry.options()).toBeNull();
    expect(kv.has('codex-options/'+JSON.stringify('D:/repo'))).toBe(false);
    expect(kv.has('agy-options/'+JSON.stringify(['D:/repo',null]))).toBe(false);
    expect(kv.has('codex-options/'+JSON.stringify('D:/unloaded'))).toBe(false);
    expect(kv.get('unrelated-key')).toBe('keep-me');

    // Next load fetches fresh options for the new account.
    await codexEntry.load();
    expect(mock.calls.length).toBe(3);
    expect(codexEntry.options()?.models[0]?.id).toBe('gpt-5-v2');

    // In-flight fetch invalidated mid-flight must discard its stale response.
    const inFlight={resolve:null as ((val:unknown)=>void)|null};
    holdNext=resolver=>{inFlight.resolve=resolver as (val:unknown)=>void;};
    const staleLoad=codexEntry.load(true);
    await flush();
    version=3;
    mock.emit(AUTH_TOPIC);
    inFlight.resolve?.({
      models:[{
        id:'stale-model',
        label:'Stale',
        efforts:[{id:'medium',label:'medium'}],
        defaultEffort:'medium',
        inputModalities:['text']
      }],
      defaultModel:'stale-model',
      configuredEffort:'medium'
    });
    await staleLoad;
    expect(codexEntry.options()).toBeNull();
    expect(kv.has('codex-options/'+JSON.stringify('D:/repo'))).toBe(false);

    // Storage without keys() still discards persisted entries predating an auth invalidation.
    const peerKv=new Map<string,string>();
    peerKv.set('codex-options/'+JSON.stringify('D:/peer-repo'),JSON.stringify({
      updatedAt:Date.now(),
      options:{
        models:[{id:'stale-peer',label:'Stale Peer',efforts:[{id:'medium',label:'medium'}],defaultEffort:'medium',inputModalities:['text']}],
        defaultModel:'stale-peer',
        configuredEffort:'medium'
      }
    }));
    const peerStorage={
      getItem:async (key:string)=>peerKv.get(key)??null,
      setItem:async (key:string,value:string)=>{peerKv.set(key,value);},
      removeItem:async (key:string)=>{peerKv.delete(key);}
    };
    const peerAbort=new AbortController();
    const peerCatalog=createAgentOptionsCache(mock.request,peerStorage,peerAbort.signal);
    mock.emit(AUTH_TOPIC);
    const peerEntry=peerCatalog('D:/peer-repo','codex',null);
    await peerEntry.load();
    expect(peerEntry.options()?.models[0]?.id).toBe('gpt-5-v3');
    peerAbort.abort();

    controller.abort();
    expect(mock.listenerCount()).toBe(0);
  }finally{
    controller.abort();
  }
});
