import {signal} from 'nsh';
import {expect,test} from 'nsh/test';
import type {RequestFn,RequestOptions} from '../../shared/request';
import {
  REPO_MEMORY_ROUTES,
  createRepoMemoryStore,
  type RepoMemory
} from './repoMemoryStore';

async function flush(ms=10){
  await new Promise<void>(resolve=>{setTimeout(resolve,ms);});
}

async function waitFor(pred:()=>boolean,timeoutMs=2000){
  const start=Date.now();
  while(!pred()){
    if(Date.now()-start>timeoutMs)throw new Error('Timed out waiting for condition');
    await flush(5);
  }
}

type MockCall={route:string;body:Record<string,unknown>};

function createMockRequest(
  handler:(route:string,body:Record<string,unknown>,options?:RequestOptions)=>Promise<unknown>|unknown
){
  const calls:MockCall[]=[];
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

function makeMemory(id:string,overrides:Partial<RepoMemory>={}):RepoMemory{
  return {
    id,
    root:'/repo-a',
    kind:'architecture',
    status:'active',
    title:`记忆标题 ${id}`,
    body:`记忆正文 ${id}`,
    tags:['sqlite'],
    pinned:false,
    sourceSessionId:null,
    sourcePostId:null,
    supersedesId:null,
    authorKind:'user',
    authorKey:'user',
    createdAt:1000,
    updatedAt:2000,
    ...overrides
  };
}

test('createRepoMemoryStore ignores stale list responses across rapid repo switches',async()=>{
  const rootSig=signal('/repo-slow');
  const openSig=signal(true);
  let resolveSlow!:((value:RepoMemory[])=>void);

  const mock=createMockRequest((route,body)=>{
    if(route!==REPO_MEMORY_ROUTES.list)throw new Error('unexpected '+route);
    if(body.root==='/repo-slow'){
      return new Promise<RepoMemory[]>(resolve=>{resolveSlow=resolve;});
    }
    return [makeMemory('fast-1',{root:'/repo-fast',title:'快速仓库记忆'})];
  });

  const store=createRepoMemoryStore({
    request:()=>mock.request,
    root:()=>rootSig(),
    open:()=>openSig()
  });

  await waitFor(()=>mock.calls.length===1);
  rootSig.set('/repo-fast');
  await waitFor(()=>store.items().length===1 && store.items()[0].id==='fast-1');

  // Late arrival from /repo-slow must not overwrite /repo-fast.
  resolveSlow([makeMemory('slow-1',{root:'/repo-slow',title:'慢速仓库记忆'})]);
  await flush(20);
  expect(store.items().map(m=>m.id)).toEqual(['fast-1']);

  store.dispose();
});
