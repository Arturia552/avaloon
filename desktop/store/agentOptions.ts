import {batch,signal,type Storage} from 'nsh';
import {agentOptions,isAgentOptions,type AgentCatalog,type DynamicProvider} from '../../shared/agents';
import {AUTH_TOPIC} from '../../shared/auth';
import {formatAccessError,type RequestFn} from '../../shared/request';

type CacheStorage=Pick<typeof Storage,'getItem'|'setItem'> & Partial<Pick<typeof Storage,'removeItem'|'keys'>>;
type SavedOptions={updatedAt:number;options:AgentCatalog};

function isAgentOptionsStorageKey(key:string):boolean{
  return key.startsWith('codex-options/') || key.startsWith('agy-options/');
}

function createEntry(
  request:RequestFn,
  storage:CacheStorage|undefined,
  key:string,
  root:string,
  provider:DynamicProvider,
  model:string|null,
  abort:AbortSignal,
  getInvalidatedAt:()=>number,
  freshAfterInvalidation:Set<string>
){
  const options=signal<AgentCatalog|null>(null);
  const maxAge=provider==='codex'?5*60*1000:24*60*60*1000;
  const loading=signal(false);
  const error=signal('');
  let updatedAt=0;
  let entryEpoch=0;
  let fetchController:AbortController|null=null;
  let pending:Promise<void>|undefined;
  let restored:Promise<void>|undefined;

  function invalidate(){
    entryEpoch++;
    updatedAt=0;
    restored=undefined;
    pending=undefined;
    fetchController?.abort();
    fetchController=null;
    batch(()=>{
      options.set(null);
      error.set('');
      loading.set(false);
    });
  }

  function ensureRestored(){
    if(restored)return restored;
    const myEpoch=entryEpoch;
    restored=storage?.getItem(key).then(raw=>{
      if(!raw || abort.aborted || myEpoch!==entryEpoch)return;
      const saved=JSON.parse(raw) as SavedOptions;
      const invalidatedAt=getInvalidatedAt();
      if(invalidatedAt>0 && !freshAfterInvalidation.has(key) && Number.isFinite(saved?.updatedAt) && saved.updatedAt<=invalidatedAt){
        void storage?.removeItem?.(key)?.catch(()=>{});
        return;
      }
      if(Number.isFinite(saved?.updatedAt) && isAgentOptions(saved.options,provider)){
        updatedAt=saved.updatedAt;
        options.set(saved.options);
      }
    }).catch(()=>{}) ?? Promise.resolve();
    return restored;
  }

  async function fetchOptions(force:boolean){
    const myEpoch=entryEpoch;
    const controller=new AbortController();
    fetchController=controller;
    const onAbort=()=>controller.abort();
    if(abort.aborted)controller.abort();
    else abort.addEventListener('abort',onAbort,{once:true});

    loading.set(true);
    error.set('');
    try{
      const result=await agentOptions(request,root,provider,model,controller.signal,force);
      if(abort.aborted || controller.signal.aborted || myEpoch!==entryEpoch)return;
      if(!isAgentOptions(result,provider))throw Error('模型目录响应无效');
      const saved:SavedOptions={updatedAt:Date.now(),options:result};
      updatedAt=saved.updatedAt;
      options.set(result);
      freshAfterInvalidation.add(key);
      await storage?.setItem(key,JSON.stringify(saved)).catch(()=>{});
    }catch(e){
      if(!abort.aborted && !controller.signal.aborted && myEpoch===entryEpoch){
        error.set(formatAccessError(e));
      }
    }finally{
      abort.removeEventListener('abort',onAbort);
      if(fetchController===controller)fetchController=null;
      if(myEpoch===entryEpoch)loading.set(false);
    }
  }

  async function load(force=false){
    await ensureRestored();
    if(abort.aborted)return;
    if(pending)return pending;
    const age=Date.now()-updatedAt;
    if(storage && !force && options() && age>=0 && age<maxAge)return;
    const task=fetchOptions(force).finally(()=>{
      if(pending===task)pending=undefined;
    });
    pending=task;
    return task;
  }
  return {handle:{options,loading,error,load},invalidate};
}

export function createAgentOptionsCache(request:RequestFn,storage:CacheStorage|undefined,abort:AbortSignal){
  const entries=new Map<string,ReturnType<typeof createEntry>>();
  let cacheEpoch=0;
  let invalidatedAt=0;
  const freshAfterInvalidation=new Set<string>();

  function invalidateAll(){
    if(abort.aborted)return;
    const epoch=++cacheEpoch;
    invalidatedAt=Date.now();
    freshAfterInvalidation.clear();
    for(const [key,entry] of entries){
      entry.invalidate();
      void storage?.removeItem?.(key)?.catch(()=>{});
    }
    if(storage?.keys && storage?.removeItem){
      const remove=storage.removeItem.bind(storage);
      void storage.keys().then(keys=>Promise.all(
        keys
          .filter(key=>isAgentOptionsStorageKey(key) && epoch===cacheEpoch && !freshAfterInvalidation.has(key))
          .map(key=>remove(key).catch(()=>{}))
      )).catch(()=>{});
    }
  }

  const unsubscribe=request.subscribe?.(topic=>{
    if(topic===AUTH_TOPIC)invalidateAll();
  });
  if(unsubscribe){
    if(abort.aborted)unsubscribe();
    else abort.addEventListener('abort',unsubscribe,{once:true});
  }

  return (root:string,provider:DynamicProvider,model:string|null)=>{
    const key=provider==='codex'?'codex-options/'+JSON.stringify(root):'agy-options/'+JSON.stringify([root,model]);
    let entry=entries.get(key);
    if(!entry){
      entry=createEntry(
        request,
        storage,
        key,
        root,
        provider,
        model,
        abort,
        ()=>invalidatedAt,
        freshAfterInvalidation
      );
      entries.set(key,entry);
    }
    return entry.handle;
  };
}
