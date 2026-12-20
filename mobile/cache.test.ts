import {effect,signal} from 'nsh';
import {expect,test} from 'nsh/test';
import {
  FederationSnapshotStore,
  MobileNative,
  NativeOfflineCache,
  SnapshotEngine
} from 'workbench-mobile-native';
import {createRepoStore,type RepoSnapshot,type RepoStore} from '../desktop/store/repoStore';
import {registerNativeEngines} from '../shared/nativeEngines';
import type {RequestFn} from '../shared/request';
import {OfflineCache,type NativeCacheBackend,type NativeCacheWriteOp} from './offlineCache';

registerNativeEngines({FederationSnapshotStore,SnapshotEngine});

function createFakeTimers(){
  let now=1_000_000;
  let nextId=1;
  const tasks=new Map<number,{at:number;fn:()=>void}>();
  return {
    now:()=>now,
    setTimeout:(fn:()=>void,ms:number)=>{
      const id=nextId++;
      tasks.set(id,{at:now+Math.max(0,ms),fn});
      return id;
    },
    clearTimeout:(handle:unknown)=>{
      tasks.delete(handle as number);
    },
    async flushMicrotasks(turns=8){
      for(let i=0;i<turns;i++)await Promise.resolve();
    },
    async advance(ms:number){
      const target=now+Math.max(0,ms);
      for(;;){
        let earliestId:number|undefined;
        let earliestAt=Infinity;
        for(const [id,task] of tasks){
          if(task.at<=target && task.at<earliestAt){
            earliestAt=task.at;
            earliestId=id;
          }
        }
        if(earliestId===undefined)break;
        const task=tasks.get(earliestId)!;
        tasks.delete(earliestId);
        now=task.at;
        task.fn();
        await this.flushMicrotasks();
      }
      now=target;
      await this.flushMicrotasks();
    }
  };
}

test('native offline cache merges repo snapshot deltas, unchanged responses, deleted requirements, and searches offline',async()=>{
  const pc='repo-inc-native';
  await MobileNative.clearOfflineCache(pc);
  let cache:OfflineCache|undefined;
  let restart:OfflineCache|undefined;
  try{
    cache=await OfflineCache.openNative(pc);
    const root='D:/repo';
    const r1={id:'r1',rev:1,goal:'需求一',state:'running',plan:null,error:null,question:null,base:'a',branch:'main',candidate:null,dir:null};
    const r2={id:'r2',rev:1,goal:'需求二',state:'ready',plan:null,error:null,question:null,base:'a',branch:'main',candidate:null,dir:null};
    const full={
      seq:1,stateHash:'h1',
      repo:{root,branch:'main',head:'aaa',changes:[]},
      project:{root},
      spaces:[{id:'s1',dir:root,status:'idle'}],
      requirements:[r1,r2],
      tasks:[{id:'t1',requirement:'r1',plan_key:'k1',definition:'{}',enabled:1,ordinal:0,state:'running',stage:'执行中',current_attempt:null,dir:null,error:null}],
      messages:[
        {id:1,requirement:'r1',role:'user',content:'消息一',attachments:'[]'},
        {id:2,requirement:'r2',role:'user',content:'旧需求消息',attachments:'[]'}
      ],
      timeline:[
        {id:10,requirement:'r1',task:null,attempt:null,at:1,event:{kind:'step',text:'步骤一'}},
        {id:11,requirement:'r2',task:null,attempt:null,at:2,event:{kind:'step',text:'旧需求步骤'}}
      ]
    };
    await cache.remember('/projects',{},[root]);
    await cache.remember('/open',{path:root},full);
    await cache.remember('/snapshot',{root},{seq:1,unchanged:true,stateHash:'h1'});
    expect(await cache.readAsync('/snapshot',{root})).toEqual(full);

    await cache.remember('/snapshot',{root},{
      delta:true,seq:2,stateHash:'h1',
      messages:[
        {id:1,requirement:'r1',role:'user',content:'消息一修订',attachments:'[]',analysisState:'running'},
        {id:3,requirement:'r1',role:'lead',content:'回复一 原生检索关键字',attachments:'[]'}
      ],
      timeline:[{id:12,requirement:'r1',task:null,attempt:null,at:3,event:{kind:'step',text:'步骤二'}}]
    });
    const afterDelta=await cache.readAsync('/snapshot',{root}) as typeof full;
    expect(afterDelta.seq).toBe(2);
    expect(afterDelta.messages[0].content).toBe('消息一修订');
    expect(afterDelta.messages.map(m=>m.id)).toEqual([1,2,3]);
    expect(afterDelta.timeline.map(t=>t.id)).toEqual([10,11,12]);

    await cache.remember('/open',{path:root},{
      delta:true,seq:3,stateHash:'h2',
      requirements:[{...r1,state:'artifact_ready',candidate:'bbb'}],
      tasks:[],
      messages:[{id:4,requirement:'r1',role:'lead',content:'完成',attachments:'[]'}],
      timeline:[{id:13,requirement:'r1',task:null,attempt:null,at:4,event:{kind:'step',text:'步骤三'}}]
    });
    await cache.discard();
    cache=undefined;

    restart=await OfflineCache.openNative(pc);
    const recovered=await restart.readAsync('/snapshot',{root}) as typeof full;
    expect(recovered.seq).toBe(3);
    expect(recovered.stateHash).toBe('h2');
    expect(recovered.requirements.map(r=>r.id)).toEqual(['r1']);
    expect(recovered.requirements[0].state).toBe('artifact_ready');
    expect(recovered.messages.map(m=>m.id)).toEqual([1,3,4]);
    expect(recovered.timeline.map(t=>t.id)).toEqual([10,12,13]);

    const hits=await restart.searchSessions({
      roots:[{root,branch:'main'}],
      pcName:'Studio',
      tokens:['原生检索关键字'],
      limit:10
    });
    expect(hits.length).toBe(1);
    expect(hits[0].id).toBe('r1');
    expect(hits[0].subtitle).toContain('原生检索关键字');
  }finally{
    await cache?.discard();
    await restart?.discard();
    await MobileNative.clearOfflineCache(pc).catch(()=>{});
  }
});

test('deferred native writes flush in one rememberBatch call and recover after reopen',async()=>{
  const pc='batch-pc-native';
  await MobileNative.clearOfflineCache(pc);
  const timers=createFakeTimers();
  let batchCalls=0;
  let lastBatchSize=0;
  let cache:OfflineCache|undefined;
  let restart:OfflineCache|undefined;
  try{
    cache=await OfflineCache.openNative(pc,{
      persistDelayMs:60,
      setTimeout:timers.setTimeout,
      clearTimeout:timers.clearTimeout,
      now:timers.now,
      open:async id=>{
        const real=await NativeOfflineCache.open(id);
        return {
          remember:(route,params,value)=>real.remember(route,params,value),
          rememberBatch:async(ops:NativeCacheWriteOp[])=>{
            batchCalls++;
            lastBatchSize=ops.length;
            await real.rememberBatch(ops);
          },
          read:(route,params)=>real.read(route,params),
          freshAgentOptions:params=>real.freshAgentOptions(params),
          forgetDiff:params=>real.forgetDiff(params),
          searchSessions:(roots,pcName,tokens,limit)=>real.searchSessions(roots,pcName,tokens,limit),
          dispose:()=>real.dispose()
        };
      }
    });
    const root='D:/repo-batch';
    await cache.remember('/projects',{},[root]);
    batchCalls=0;

    const base={
      seq:1,stateHash:'h1',
      repo:{root,branch:'main',head:'aaa',changes:[]},
      project:{root},
      spaces:[],
      requirements:[{id:'r1',rev:1,goal:'流式更新',state:'running',plan:null,error:null,question:null,base:'a',branch:'main',candidate:null,dir:null}],
      tasks:[],
      messages:[{id:1,requirement:'r1',role:'user',content:'开始',attachments:'[]'}],
      timeline:[{id:1,requirement:'r1',task:null,attempt:null,at:1,event:{kind:'step',text:'步骤 1'}}]
    };
    const diffBody={root,requirement:'r1',action:'diff'};

    const pending=[
      cache.remember('/open',{path:root},base,{deferPersist:true}),
      cache.remember('/snapshot',{root},{
        delta:true,seq:2,stateHash:'h1',
        messages:[{id:2,requirement:'r1',role:'lead',content:'增量 1',attachments:'[]'}],
        timeline:[{id:2,requirement:'r1',task:null,attempt:null,at:2,event:{kind:'step',text:'步骤 2'}}]
      },{deferPersist:true}),
      cache.remember('/snapshot',{root},{
        delta:true,seq:3,stateHash:'h2',
        messages:[{id:3,requirement:'r1',role:'lead',content:'增量 2',attachments:'[]'}],
        timeline:[{id:3,requirement:'r1',task:null,attempt:null,at:3,event:{kind:'step',text:'步骤 3'}}]
      },{deferPersist:true}),
      cache.remember('/coordinator',diffBody,{diff:'v1'},{deferPersist:true}),
      cache.remember('/coordinator',diffBody,{diff:'v2'},{deferPersist:true})
    ];

    expect(batchCalls).toBe(0);
    await timers.advance(59);
    expect(batchCalls).toBe(0);
    await timers.advance(1);
    await Promise.all(pending);
    expect(batchCalls).toBe(1);
    expect(lastBatchSize).toBe(5);

    await cache.discard();
    cache=undefined;

    restart=await OfflineCache.openNative(pc);
    const recovered=await restart.readAsync('/snapshot',{root}) as typeof base;
    expect(recovered.seq).toBe(3);
    expect(recovered.stateHash).toBe('h2');
    expect(recovered.messages.map(m=>m.id)).toEqual([1,2,3]);
    expect(recovered.timeline.map(t=>t.id)).toEqual([1,2,3]);
    expect(await restart.readAsync('/coordinator',diffBody)).toMatchObject({diff:'v2'});
  }finally{
    await cache?.discard();
    await restart?.discard();
    await MobileNative.clearOfflineCache(pc).catch(()=>{});
  }
});

test('native cache enforces 4 MiB quota and drops oversized entries without evicting valid entries',async()=>{
  const pc='quota-pc-native';
  await MobileNative.clearOfflineCache(pc);
  let cache:OfflineCache|undefined;
  let reopened:OfflineCache|undefined;
  try{
    cache=await OfflineCache.openNative(pc);
    const root='D:/repo-quota';
    const d1={root,requirement:'r1',action:'diff',task:'t1'};
    const d2={root,requirement:'r1',action:'diff',task:'t2'};
    const d3={root,requirement:'r1',action:'diff',task:'t3'};
    const snap={
      seq:1,stateHash:'h1',
      repo:{root,branch:'main',head:'aaa',changes:[]},
      project:{root},spaces:[],requirements:[],tasks:[],messages:[],timeline:[]
    };
    await cache.remember('/projects',{},[root]);
    await cache.remember('/open',{path:root},snap);
    await cache.remember('/coordinator',d1,{diff:'old-1'});
    await cache.remember('/coordinator',d2,{diff:'keep-2'});

    const huge='x'.repeat(4*1024*1024);
    await cache.remember('/coordinator',d1,{diff:huge});
    await expect(cache.readAsync('/coordinator',d1)).rejects.toThrow();
    expect(await cache.readAsync('/snapshot',{root})).toEqual(snap);
    expect(await cache.readAsync('/coordinator',d2)).toMatchObject({diff:'keep-2'});

    const half='a'.repeat(2500*1024);
    await cache.remember('/coordinator',d1,{diff:half});
    await cache.remember('/coordinator',d3,{diff:half});
    await expect(cache.readAsync('/coordinator',d1)).rejects.toThrow();
    expect((await cache.readAsync('/coordinator',d3) as {diff:string}).diff.length).toBe(half.length);

    await cache.discard();
    cache=undefined;

    reopened=await OfflineCache.openNative(pc);
    await expect(reopened.readAsync('/coordinator',d1)).rejects.toThrow();
    expect((await reopened.readAsync('/coordinator',d3) as {diff:string}).diff.length).toBe(half.length);
  }finally{
    await cache?.discard();
    await reopened?.discard();
    await MobileNative.clearOfflineCache(pc).catch(()=>{});
  }
});

test('OfflineCache.discard waits for all in-flight native ops, calls dispose, and blocks post-discard calls',async()=>{
  let releaseRead!:()=>void;
  let releaseOptions!:()=>void;
  let releaseSearch!:()=>void;
  let releaseForget!:()=>void;
  let markRead!:()=>void;
  let markOptions!:()=>void;
  let markSearch!:()=>void;
  let markForget!:()=>void;
  const allEntered=Promise.all([
    new Promise<void>(resolve=>{markRead=resolve;}),
    new Promise<void>(resolve=>{markOptions=resolve;}),
    new Promise<void>(resolve=>{markSearch=resolve;}),
    new Promise<void>(resolve=>{markForget=resolve;})
  ]);
  let readCalls=0,optionsCalls=0,searchCalls=0,forgetCalls=0,disposes=0;

  const backend:NativeCacheBackend={
    remember:async()=>{},
    read:async()=>{
      readCalls++;
      markRead();
      await new Promise<void>(resolve=>{releaseRead=resolve;});
      return {ok:true};
    },
    freshAgentOptions:async()=>{
      optionsCalls++;
      markOptions();
      await new Promise<void>(resolve=>{releaseOptions=resolve;});
      return {models:[],efforts:[]};
    },
    forgetDiff:async()=>{
      forgetCalls++;
      markForget();
      await new Promise<void>(resolve=>{releaseForget=resolve;});
    },
    searchSessions:async()=>{
      searchCalls++;
      markSearch();
      await new Promise<void>(resolve=>{releaseSearch=resolve;});
      return [];
    },
    dispose:()=>{disposes++;}
  };

  const cache=await OfflineCache.openNative('pc-discard-inflight',{open:async()=>backend});
  const root='D:/repo-discard';
  const pRead=cache.readAsync('/snapshot',{root});
  const pOpts=cache.freshAgentOptionsAsync({root});
  const pSearch=cache.searchSessions({roots:[{root,branch:'main'}],pcName:'Studio',tokens:['a'],limit:5});
  const pForget=cache.forgetDiff({root,requirement:'r1',action:'diff',task:'t1'});
  await allEntered;

  let discardedDone=false;
  const discarding=cache.discard().then(()=>{discardedDone=true;});

  await expect(cache.readAsync('/projects',{})).rejects.toThrow('离线缓存已释放');
  await expect(cache.searchSessions({roots:[{root,branch:'main'}],pcName:'Studio',tokens:['a'],limit:5}))
    .rejects.toThrow('离线缓存已释放');
  expect(await cache.freshAgentOptionsAsync({root})).toBeUndefined();
  await cache.forgetDiff({root,requirement:'r1',action:'diff',task:'t1'});
  expect([readCalls,optionsCalls,searchCalls,forgetCalls]).toEqual([1,1,1,1]);

  releaseRead();
  releaseOptions();
  releaseForget();
  await Promise.all([pRead,pOpts,pForget]);
  for(let i=0;i<8;i++)await Promise.resolve();
  expect(discardedDone).toBe(false);
  expect(disposes).toBe(0);

  releaseSearch();
  await pSearch;
  await discarding;
  expect(discardedDone).toBe(true);
  expect(disposes).toBe(1);
  await cache.discard();
  expect(disposes).toBe(1);

  // Calls waiting on flush() must bail out after discard() without invoking native methods.
  let releaseFlush!:()=>void;
  let flushStarted!:()=>void;
  const flushReady=new Promise<void>(resolve=>{flushStarted=resolve;});
  let postFlushCalls=0,disposes2=0;
  const backend2:NativeCacheBackend={
    remember:async()=>{
      flushStarted();
      await new Promise<void>(resolve=>{releaseFlush=resolve;});
    },
    read:async()=>{postFlushCalls++;return [];},
    freshAgentOptions:async()=>{postFlushCalls++;return null;},
    forgetDiff:async()=>{postFlushCalls++;},
    searchSessions:async()=>{postFlushCalls++;return [];},
    dispose:()=>{disposes2++;}
  };
  const timers2=createFakeTimers();
  const cache2=await OfflineCache.openNative('pc-discard-flush',{
    persistDelayMs:50,
    setTimeout:timers2.setTimeout,
    clearTimeout:timers2.clearTimeout,
    now:timers2.now,
    open:async()=>backend2
  });
  const pWrite=cache2.remember('/quota',{},{'ok':1},{deferPersist:true});
  const pBlockedRead=cache2.readAsync('/quota',{});
  const pBlockedOpts=cache2.freshAgentOptionsAsync({root});
  const pBlockedSearch=cache2.searchSessions({roots:[{root,branch:'main'}],pcName:'Studio',tokens:['a'],limit:5});
  const pBlockedForget=cache2.forgetDiff({root,requirement:'r1',action:'diff',task:'t1'});
  await flushReady;

  const readRejection=expect(pBlockedRead).rejects.toThrow('离线缓存已释放');
  const searchRejection=expect(pBlockedSearch).rejects.toThrow('离线缓存已释放');
  const discarding2=cache2.discard();
  releaseFlush();
  await pWrite;
  await readRejection;
  await searchRejection;
  expect(await pBlockedOpts).toBeUndefined();
  await pBlockedForget;
  await discarding2;
  expect(postFlushCalls).toBe(0);
  expect(disposes2).toBe(1);
});

test('mobile native SnapshotEngine and FederationSnapshotStore merge deltas and search across machines',()=>{
  const root='/repo/mobile-snap';
  const base={
    seq:1,stateHash:'m1',
    repo:{root,branch:'main',head:'aaa',changes:[]},
    project:{root},spaces:[],tasks:[],timeline:[],
    requirements:[{id:'r1',rev:1,goal:'移动端快照测试',state:'ready',plan:null,error:null,question:null,base:'aaa',branch:'main',candidate:null,dir:null}],
    messages:[{id:1,requirement:'r1',role:'user',content:'移动端消息',attachments:'[]'}]
  };
  const merged=SnapshotEngine.applyRepoSnapshotResponse(base,{
    delta:true,seq:2,
    messages:[
      {id:1,requirement:'r1',role:'user',content:'移动端消息更新',attachments:'[{"name":"x.png","path":"x.png"}]'},
      {id:2,requirement:'r1',role:'lead',content:'新增移动端回复',attachments:'[]'}
    ]
  });
  expect(merged.kind).toBe('updated');
  expect(merged.canTrackDelta).toBe(true);
  expect(merged.updated).toEqual([0]);
  expect(merged.attachmentsChanged).toEqual([0]);
  expect(merged.cursor).toBe(2);

  const store=new FederationSnapshotStore();
  try{
    store.ingestResponse('studio',root,base);
    const delta=store.ingestResponse('studio',root,{
      delta:true,seq:2,
      messages:[{id:2,requirement:'r1',role:'lead',content:'跨机离线检索正文',attachments:'[]'}]
    });
    expect(delta.kind).toBe('updated');
    expect(delta.appendedMessages.length).toBe(1);
    const inbox=store.attentionInbox([{pcId:'studio',pcName:'Studio',isLocal:false,roots:[root]}]);
    expect(inbox.map(item=>[item.pcId,item.requirementId,item.badge])).toEqual([['studio','r1','待确认计划']]);
    const hits=store.searchSessions([{pcId:'studio',pcName:'Studio',roots:[{root}]}],['跨机离线检索'],10);
    expect(hits.length).toBe(1);
    expect(hits[0].pcId).toBe('studio');
    expect(hits[0].id).toBe('r1');
    expect(store.activeSessionSlice('studio',root,'r1')?.messages.length).toBe(2);
    expect((store.lightweightSnapshot('studio',root) as {messages:unknown[]}).messages).toEqual([]);
  }finally{
    store.dispose();
  }
});

const draftRoot='/repo/restore',draftKey=JSON.stringify([draftRoot,'']);
async function openDraftStore(read:()=>Promise<string>,failBackup=false){
  const alive=signal(true),writes=new Map<string,string|null>();
  const snapshot:RepoSnapshot={
    seq:1,repo:{root:draftRoot,branch:'main',head:'base',changes:[]},project:{root:draftRoot},
    spaces:[],timeline:[],messages:[],tasks:[],requirements:[]
  };
  const request:RequestFn=async <T,>(route:string)=>{
    if(route==='/projects')return [draftRoot] as T;
    if(route==='/open')return snapshot as T;
    throw Error('unexpected '+route);
  };
  let repo!:RepoStore;
  effect(()=>{
    if(alive())repo=createRepoStore({request,readOnly:()=>false,storage:{
      getItem:async name=>name==='repo-drafts'?read():null,
      setItem:async(name,value)=>{
        if(!name.startsWith('repo-drafts'))return;
        if(name.startsWith('repo-drafts-backup-') && failBackup)throw Error('backup failed');
        writes.set(name,value);
      },
      removeItem:async name=>{if(name==='repo-drafts')writes.set(name,null);}
    }});
  });
  await repo.selectRequirement(draftRoot,'');
  return {repo,writes,close:()=>{repo.dispose();alive.set(false);}};
}

for(const failBackup of [false,true]){
  test('corrupt draft JSON allows sharing and requires a backup before replacement, backup fails: '+failBackup,async()=>{
    const raw='{"text":';
    const {repo,writes,close}=await openDraftStore(async()=>raw,failBackup);
    try{
      expect(repo.appendDraftText(draftKey,'分享')).toBe(true);
      expect(repo.draftValue()).toBe('分享');
      await new Promise<void>(resolve=>setTimeout(resolve,0));
      if(failBackup)expect(writes.has('repo-drafts')).toBe(false);
      else{
        expect([...writes.values()][0]).toBe(raw);
        expect(JSON.parse(writes.get('repo-drafts')!).text[draftKey]).toBe('分享');
      }
    }finally{
      close();
    }
  });
}

test('a rejected draft read retries without losing edits, attachments, references or other sessions',async()=>{
  const other=JSON.stringify([draftRoot,'r1']);
  const ref={id:'local',label:'a.ts:1',path:'a.ts',text:'local'};
  const raw=JSON.stringify({
    text:{[draftKey]:'旧稿',[other]:'其他会话'},files:{[draftKey]:['old.txt'],[other]:['other.txt']},
    refs:{[draftKey]:[{...ref,id:'old'}],[other]:[ref]}
  });
  let reads=0,release!:()=>void,retrying!:()=>void;
  const started=new Promise<void>(resolve=>{retrying=resolve;});
  const pending=new Promise<void>(resolve=>{release=resolve;});
  const {repo,writes,close}=await openDraftStore(async()=>{
    if(++reads===1)throw Error('read failed');
    retrying();
    await pending;
    return raw;
  });
  try{
    expect(repo.appendDraftText(draftKey,'过早')).toBe(false);
    repo.setDraftValue('手写');
    await started;
    repo.attachPaths(['new.txt']);
    repo.addCodeRef(ref);
    await Promise.resolve();
    expect(writes.has('repo-drafts')).toBe(false);
    release();
    await new Promise<void>(resolve=>setTimeout(resolve,0));
    expect(reads).toBe(2);
    expect([...writes.values()][0]).toBe(raw);
    const saved=JSON.parse(writes.get('repo-drafts')!);
    expect(saved.text).toEqual({[draftKey]:'手写',[other]:'其他会话'});
    expect(saved.files).toEqual({[draftKey]:['new.txt'],[other]:['other.txt']});
    expect(saved.refs).toEqual({[draftKey]:[ref],[other]:[ref]});
    expect(repo.appendDraftText(draftKey,'分享')).toBe(true);
    expect(repo.draftValue()).toBe('手写\n\n分享');
    expect(repo.draftAttachments()).toEqual(['new.txt']);
    expect(repo.draftRefs()).toEqual([ref]);
  }finally{
    release();
    close();
  }
});
