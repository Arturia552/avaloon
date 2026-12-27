import {effect,signal} from 'nsh';
import {expect,test} from 'nsh/test';
import {
  AUTH_ROUTES,
  type AuthProviderId
} from '../../shared/auth';
import {codedError,type RequestFn,type RequestOptions} from '../../shared/request';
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
    calls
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
