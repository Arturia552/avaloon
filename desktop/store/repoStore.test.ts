import {effect,signal} from 'nsh';
import {expect,test} from 'nsh/test';
import {FederationSnapshotStore,SnapshotEngine} from 'workbench-native';
import {registerNativeEngines} from '../../shared/nativeEngines';
import type {RequestFn} from '../../shared/request';
import {queuedAttachmentCount,summarizeQueuedMessage} from '../components/NativeQueueTray';
import {createPeerStore} from './peerStore';
import {boardPostCursor,messageAppendBase,messageCursor,messageDelta} from './repoSnapshot';
import {
  applyRepoSnapshotResponse,canPromoteDirectTask,canRollbackDirectTask,createRepoStore,
  DIRECT_ROLLBACK_CONFLICT_CODE,DIRECT_ROLLBACK_CONFLICT_MARKER,extractDirectRollbackConflict,
  type BoardPost,type QueuedNativeMessage,type RepoMessage,type RepoSnapshot,
  type RepoSnapshotResponse,type Requirement,type TaskDirectSafety,type TaskRow
} from './repoStore';

registerNativeEngines({FederationSnapshotStore,SnapshotEngine});

async function waitForState(pred:()=>boolean,timeoutMs=2000){
  const start=Date.now();
  while(!pred()){
    if(Date.now()-start>timeoutMs)throw Error('Timed out waiting for store state');
    await new Promise(r=>setTimeout(r,5));
  }
}

test('desktop SnapshotEngine WeakMap deltas and FederationSnapshotStore on-demand projection work end-to-end',async()=>{
  const localRoot='/repo/fed-local';
  const localInactive='/repo/fed-local-idle';
  const peerRoot='/repo/fed-peer';
  const reqBase=(id:string,goal:string,state:string)=>({
    id,rev:1,goal,state,plan:null,error:null,question:null,base:'aaa',branch:'main',candidate:null,dir:null
  });

  // 1) WeakMap messageDelta / messageAppendBase / messageCursor backed by native SnapshotEngine.
  const base:RepoSnapshot={
    seq:1,stateHash:'h1',
    repo:{root:localRoot,branch:'main',head:'aaa',changes:[]},
    project:{root:localRoot},spaces:[],tasks:[],timeline:[],
    requirements:[reqBase('r1','增量测试','running')],
    messages:[
      {id:1,requirement:'r1',role:'user',content:'第一条',attachments:'[]',parsedAttachments:[]},
      {id:2,requirement:'r1',role:'lead',content:'第二条',attachments:'[]'}
    ]
  };
  const appended=applyRepoSnapshotResponse(base,{
    delta:true,seq:2,
    messages:[{id:3,requirement:'r1',role:'lead',content:'追加消息',attachments:'[]'}]
  });
  expect(messageAppendBase(appended.messages)).toBe(base.messages);
  expect(messageDelta(appended.messages,base.messages)).toEqual({updated:[],attachmentsChanged:[]});
  expect(messageCursor(appended.messages)).toBe(3);
  expect(appended.messages[0]).toBe(base.messages[0]);

  const updated=applyRepoSnapshotResponse(appended,{
    delta:true,seq:3,
    messages:[{id:1,requirement:'r1',role:'user',content:'第一条',attachments:'[{"name":"a.png","path":"a.png"}]'}]
  });
  expect(messageAppendBase(updated.messages)).toBe(undefined);
  expect(messageDelta(updated.messages,appended.messages)).toEqual({updated:[0],attachmentsChanged:[0]});
  expect(updated.messages[1]).toBe(appended.messages[1]);

  // 2) Multi-PC FederationSnapshotStore drives lightweight inactive projection, full hydration, and offline search.
  const localSnap:RepoSnapshot={
    seq:1,stateHash:'hl1',
    repo:{root:localRoot,branch:'main',head:'aaa',changes:[]},
    project:{root:localRoot},spaces:[{id:'sp-local',dir:localRoot,status:'idle'}],tasks:[],timeline:[],
    requirements:[reqBase('r-local','本地需求','running')],
    messages:[{id:1,requirement:'r-local',role:'user',content:'本地正文 联邦索引',attachments:'[]'}]
  };
  const idleSnap:RepoSnapshot={
    seq:1,stateHash:'hi1',
    repo:{root:localInactive,branch:'dev',head:'bbb',changes:[]},
    project:{root:localInactive},spaces:[{id:'sp-idle',dir:localInactive,status:'idle'}],tasks:[],timeline:[],
    requirements:[reqBase('r-idle','闲置仓库需求','ready')],
    messages:[{id:1,requirement:'r-idle',role:'user',content:'闲置仓库深层消息 联邦索引',attachments:'[]'}]
  };
  const peerSnap:RepoSnapshot={
    seq:1,stateHash:'hp1',
    repo:{root:peerRoot,branch:'feat/peer',head:'ccc',changes:[]},
    project:{root:peerRoot},spaces:[{id:'sp-peer',dir:peerRoot,status:'idle'}],tasks:[],timeline:[],
    requirements:[reqBase('r-peer','远端需求','failed')],
    messages:[{id:1,requirement:'r-peer',role:'lead',content:'远端离线可检索正文 联邦索引',attachments:'[]'}]
  };

  const mockReq:RequestFn=async <T,>(route:string,body:object)=>{
    const rec=body as Record<string,unknown>;
    if(route==='/projects/migrate' || route==='/projects')return [localRoot,localInactive] as T;
    if(route==='/open' || route==='/snapshot'){
      const root=String(rec.path??rec.root??'');
      return (root===localInactive?idleSnap:localSnap) as T;
    }
    if(route==='/peers/list'){
      return [{pcId:'pc-remote',name:'RemoteBox',role:'owner',linkMode:'offline',online:false,activeJobs:0}] as T;
    }
    if(route==='/peers/rpc'){
      const subRoute=String(rec.route??'');
      if(subRoute==='/projects')return [peerRoot] as T;
      if(subRoute==='/open' || subRoute==='/snapshot')return peerSnap as T;
    }
    throw new Error('unexpected route '+route);
  };
  const mem=new Map<string,string>();
  const kv={
    getItem:async(k:string)=>mem.get(k)??null,
    setItem:async(k:string,v:string)=>{mem.set(k,v);},
    removeItem:async(k:string)=>{mem.delete(k);}
  };

  const alive=signal(true);
  let localStore!:ReturnType<typeof createRepoStore>;
  let peerStore!:ReturnType<typeof createPeerStore>;
  effect(()=>{
    if(!alive())return;
    localStore=createRepoStore({request:mockReq,storage:kv});
    peerStore=createPeerStore({localRepo:localStore,request:mockReq,storage:kv,pollIntervalMs:0});
  });

  const waitUntil=async(pred:()=>boolean)=>{
    const deadline=Date.now()+4000;
    while(!pred()){
      if(Date.now()>deadline)throw new Error('timed out waiting for federation projection');
      await new Promise(r=>setTimeout(r,15));
    }
  };

  try{
    await waitUntil(()=>
      !!localStore.snapshots()[localRoot]
      && !!localStore.snapshots()[localInactive]
      && !!peerStore.peerStoreFor('pc-remote')?.snapshots()[peerRoot]
    );

    // Active repo on active machine keeps full messages; inactive repo & inactive PC hold lightweight projections.
    expect(localStore.snapshots()[localRoot].messages.length).toBe(1);
    expect(localStore.snapshots()[localInactive].messages.length).toBe(0);
    expect(peerStore.peerStoreFor('pc-remote')!.snapshots()[peerRoot].messages.length).toBe(0);

    // Cross-PC offline search still searches full messages of inactive repo & inactive PC in Rust.
    const offlineHits=peerStore.searchOfflineSessions([
      {pcId:'local',pcName:'本机',roots:[{root:localRoot},{root:localInactive}]},
      {pcId:'pc-remote',pcName:'RemoteBox',roots:[{root:peerRoot}]}
    ],['联邦索引'],20);
    expect(offlineHits.map(h=>[h.pcId,h.id])).toEqual([
      ['local','r-idle'],
      ['pc-remote','r-peer'],
      ['local','r-local']
    ]);

    // Switching to remote machine hydrates full messages synchronously from Rust and demotes local.
    await peerStore.selectMachineRequirement('pc-remote',peerRoot,'r-peer');
    await waitUntil(()=>
      peerStore.peerStoreFor('pc-remote')!.snapshots()[peerRoot].messages.length===1
      && localStore.snapshots()[localRoot].messages.length===0
    );
    expect(peerStore.peerStoreFor('pc-remote')!.activeSessionSlice(peerRoot,'r-peer')?.messages.length).toBe(1);
  }finally{
    alive.set(false);
  }
});

test('repoStore guards FederationSnapshotStore against out-of-order full snapshots and stale mobile reconnect reads',async()=>{
  const root='/repo/out-of-order';
  const makeSnap=(seq:number,messages:RepoMessage[],timelineId=seq*10):RepoSnapshot=>({
    seq,stateHash:'h'+seq,
    repo:{root,branch:'main',head:'aaa',changes:[]},
    project:{root},spaces:[],tasks:[],
    requirements:[{
      id:'r1',rev:seq,goal:'乱序保护',state:'running',
      plan:null,error:null,question:null,base:'aaa',branch:'main',candidate:null,dir:null
    }],
    messages,
    timeline:[{id:timelineId,requirement:'r1',task:null,attempt:null,at:seq,event:{kind:'step',text:'s'+seq}}]
  });

  // 1) Out-of-order full snapshot (seq 8 after seq 10) must not roll back Rust store or cursor.
  const seq10=makeSnap(10,[
    {id:1,requirement:'r1',role:'user',content:'一',attachments:'[]'},
    {id:2,requirement:'r1',role:'lead',content:'二',attachments:'[]'},
    {id:3,requirement:'r1',role:'user',content:'三',attachments:'[]'}
  ],20);
  const staleSeq8=makeSnap(8,[
    {id:1,requirement:'r1',role:'user',content:'旧一',attachments:'[]'}
  ],10);
  let snapshotResponse:RepoSnapshotResponse=staleSeq8;
  const desktopReq:RequestFn=async <T,>(route:string)=>{
    if(route==='/projects' || route==='/projects/migrate')return [root] as T;
    if(route==='/open')return seq10 as T;
    if(route==='/snapshot')return snapshotResponse as T;
    throw new Error('unexpected '+route);
  };
  const emptyKv={getItem:async()=>null,setItem:async()=>{},removeItem:async()=>{}};

  const aliveDesktop=signal(true);
  let desktopStore!:ReturnType<typeof createRepoStore>;
  effect(()=>{
    if(aliveDesktop())desktopStore=createRepoStore({request:desktopReq,storage:emptyKv});
  });

  try{
    await waitForState(()=>desktopStore.snapshots()[root]?.seq===10);
    await desktopStore.refresh(root);
    expect(desktopStore.snapshots()[root].seq).toBe(10);
    expect(desktopStore.snapshots()[root].messages.map(m=>m.id)).toEqual([1,2,3]);
    expect(desktopStore.snapshotStore()!.cursor('local',root)).toEqual({
      seq:10,stateHash:'h10',afterMessage:3,afterTimeline:20,afterBoardPost:0
    });

    snapshotResponse={
      delta:true,seq:11,stateHash:'h11',
      messages:[
        {id:2,requirement:'r1',role:'lead',content:'更新二',attachments:'[]'},
        {id:4,requirement:'r1',role:'lead',content:'四',attachments:'[]'}
      ]
    };
    await desktopStore.refresh(root);
    expect(desktopStore.snapshots()[root].seq).toBe(11);
    expect(desktopStore.snapshots()[root].messages.map(m=>[m.id,m.content])).toEqual([
      [1,'一'],[2,'更新二'],[3,'三'],[4,'四']
    ]);
  }finally{
    aliveDesktop.set(false);
  }

  // 2) Stale-generation mobile /open returning after reconnect must not overwrite FederationSnapshotStore.
  const offline=signal(false);
  let openCalls=0;
  let releaseOldOpen!:()=>void;
  const oldGenSnap=makeSnap(5,[
    {id:1,requirement:'r1',role:'user',content:'旧代次消息',attachments:'[]'}
  ],10);
  const newGenSnap=makeSnap(5,[
    {id:1,requirement:'r1',role:'user',content:'新代次一',attachments:'[]'},
    {id:2,requirement:'r1',role:'lead',content:'新代次二',attachments:'[]'}
  ],20);

  const mobileReq:RequestFn=async <T,>(route:string)=>{
    if(route==='/projects')return [root] as T;
    if(route==='/open'){
      openCalls++;
      if(openCalls===1){
        await new Promise<void>(resolve=>{releaseOldOpen=resolve;});
        return oldGenSnap as T;
      }
      return newGenSnap as T;
    }
    throw new Error('unexpected '+route);
  };

  const aliveMobile=signal(true);
  let mobileStore!:ReturnType<typeof createRepoStore>;
  effect(()=>{
    if(aliveMobile())mobileStore=createRepoStore({request:mobileReq,readOnly:()=>offline(),storage:emptyKv});
  });

  try{
    await waitForState(()=>openCalls===1);
    offline.set(true);
    await Promise.resolve();
    offline.set(false);
    await Promise.resolve();

    await mobileStore.refresh(root);
    await waitForState(()=>mobileStore.snapshots()[root]?.messages.length===2);

    releaseOldOpen();
    await new Promise(resolve=>setTimeout(resolve,0));

    expect(mobileStore.snapshots()[root].messages.map(m=>m.content)).toEqual(['新代次一','新代次二']);
    const nativeSnap=mobileStore.snapshotStore()!.snapshot('local',root) as RepoSnapshot;
    expect(nativeSnap.messages.map(m=>m.content)).toEqual(['新代次一','新代次二']);
    expect(mobileStore.snapshotStore()!.cursor('local',root)).toMatchObject({seq:5,afterMessage:2,afterTimeline:20});
  }finally{
    aliveMobile.set(false);
  }
});

test('repoStore supports boardPosts incremental deltas, wakeTask, and peerStore attention inbox',async()=>{
  const root='/repo/board-e2e';
  const makePost=(id:number,overrides:Partial<BoardPost>={}):BoardPost=>({
    id,requirement:'r1',rev:1,authorKind:'coordinator',authorTaskId:null,authorKey:'coordinator',
    kind:'contract',body:'契约 '+id,mentions:[],replyTo:null,supersedes:null,pinned:true,createdAt:2000+id,
    ...overrides
  });
  const baseTask:TaskRow={
    id:'t-sleep',requirement:'r1',plan_key:'worker-a',
    definition:'{"key":"worker-a","title":"休眠任务"}',
    enabled:1,ordinal:0,state:'sleeping',stage:'休眠等待中',current_attempt:'a1',dir:root+'/wt',error:null,
    view:{
      durationSum:500,startedAt:100,endedAt:600,stages:[],summary:'',latestReasoning:'',
      changedFiles:[],commands:[],failedCommandCount:0,liveChangeSeq:0,
      sleep:{reason:'等待用户拍板',waitFor:['user'],sincePostId:1},
      unreadMentions:0
    }
  };
  const baseSnap:RepoSnapshot={
    seq:1,stateHash:'hb1',
    repo:{root,branch:'main',head:'aaa',changes:[]},
    project:{root},spaces:[],timeline:[],messages:[],
    requirements:[
      {
        id:'r1',rev:1,goal:'公告板联动会话',state:'paused',executionState:'paused',
        plan:null,error:'Watchdog L3 已暂停会话：全员休眠死锁',question:null,
        base:'aaa',branch:'main',candidate:null,dir:null
      }
    ],
    tasks:[baseTask],
    boardPosts:[
      makePost(1,{kind:'contract',body:'初版契约',pinned:true}),
      makePost(2,{authorKind:'worker',authorTaskId:'t-sleep',authorKey:'worker-a',kind:'blocker',body:'请确认字段',mentions:['user'],pinned:false})
    ]
  };

  // 1) Pure applyRepoSnapshotResponse preserves boardPosts identity when unchanged and merges incremental boardPosts deltas
  const noBoardChange=applyRepoSnapshotResponse(baseSnap,{
    delta:true,seq:2,stateHash:'hb1',
    messages:[{id:1,requirement:'r1',role:'lead',content:'同步状态',attachments:'[]'}]
  });
  expect(noBoardChange.boardPosts).toBe(baseSnap.boardPosts);
  expect(boardPostCursor(noBoardChange.boardPosts)).toBe(2);

  const boardDelta=applyRepoSnapshotResponse(noBoardChange,{
    delta:true,seq:3,stateHash:'hb1',
    boardPosts:[
      makePost(2,{authorKind:'worker',authorTaskId:'t-sleep',authorKey:'worker-a',kind:'blocker',body:'请确认字段',mentions:['user'],pinned:true}),
      makePost(3,{authorKind:'user',authorKey:'user',kind:'answer',body:'字段确认完毕',mentions:['worker-a'],replyTo:2,pinned:false})
    ]
  });
  expect(boardDelta.boardPosts?.map(p=>[p.id,p.pinned])).toEqual([[1,true],[2,true],[3,false]]);
  expect(boardPostCursor(boardDelta.boardPosts)).toBe(3);

  // 2) Full repoStore + peerStore lifecycle
  let currentSeq=1;
  let currentPosts=[...baseSnap.boardPosts!];
  let currentTasks=[baseTask];
  let currentReqs=[...baseSnap.requirements];
  const recordedBodies:Array<{route:string;body:Record<string,unknown>}>=[];

  const request:RequestFn=async <T,>(route:string,rawBody:object)=>{
    const body=rawBody as Record<string,unknown>;
    recordedBodies.push({route,body});
    if(route==='/projects' || route==='/projects/migrate')return [root] as T;
    if(route==='/peers/list')return [] as T;
    if(route==='/open'){
      return {...baseSnap,seq:currentSeq,requirements:currentReqs,tasks:currentTasks,boardPosts:currentPosts} as T;
    }
    if(route==='/snapshot'){
      return {seq:currentSeq,unchanged:true,stateHash:'hb'+currentSeq} as T;
    }
    if(route==='/coordinator'){
      if(body.action==='wake-task'){
        currentSeq++;
        currentTasks=currentTasks.map(t=>t.id===body.task?{
          ...t,state:'waiting',stage:'等待人工唤醒',
          view:{...t.view!,sleep:null}
        }:t);
        currentReqs=currentReqs.map(r=>r.id==='r1'?{...r,state:'running',executionState:'running',error:null}:r);
        const note=typeof body.note==='string'?body.note.trim():'';
        const created=note?makePost(3,{
          authorKind:'user',authorKey:'user',kind:'notice',body:note,mentions:['worker-a'],pinned:false
        }):undefined;
        if(created)currentPosts=[...currentPosts,created];
        return {
          delta:true,seq:currentSeq,stateHash:'hb'+currentSeq,requirement:'r1',
          task:String(body.task),tasks:currentTasks,requirements:currentReqs,
          ...(created?{boardPosts:[created],post:created}:{})
        } as T;
      }
    }
    throw new Error('unexpected '+route);
  };
  const emptyKv={getItem:async()=>null,setItem:async()=>{},removeItem:async()=>{}};

  const alive=signal(true);
  let store!:ReturnType<typeof createRepoStore>;
  let peerStore!:ReturnType<typeof createPeerStore>;
  effect(()=>{
    if(!alive())return;
    store=createRepoStore({request,storage:emptyKv});
    peerStore=createPeerStore({localRepo:store,request,storage:emptyKv,pollIntervalMs:0});
  });

  try{
    await waitForState(()=>!!store.snapshots()[root]);
    await store.selectRequirement(root,'r1');

    // Watchdog pause appears in both sessionAttention & peerStore attentionInbox.
    expect(store.sessionAttention().watchdogPaused).toBe(true);
    expect(store.sessionAttention().userMentions.map(p=>p.id)).toEqual([2]);
    expect(peerStore.attentionInbox().some(item=>item.requirementId==='r1' && item.badge==='Watchdog 暂停')).toBe(true);

    // Inspector supports 'board' tab cleanly, and board write helpers are removed.
    store.openBoardInspector(2);
    expect(store.activeInspector()).toEqual({kind:'board',postId:2});
    expect('postToBoard' in store).toBe(false);
    expect('pinBoardPost' in store).toBe(false);

    // wakeTask wakes sleeping task, resumes session, forwards afterBoardPost cursor, and clears attention.
    expect(await store.wakeTask('t-sleep','请继续推进')).toBe(true);
    const wakeCall=recordedBodies.find(c=>c.route==='/coordinator' && c.body.action==='wake-task');
    expect(wakeCall?.body).toMatchObject({root,requirement:'r1',action:'wake-task',task:'t-sleep',note:'请继续推进',afterBoardPost:2});
    expect(store.snapshot()?.tasks.find(t=>t.id==='t-sleep')?.state).toBe('waiting');
    expect(store.boardPosts().map(p=>p.id)).toEqual([1,2,3]);
    expect(store.sessionAttention().hasAttention).toBe(false);
  }finally{
    alive.set(false);
  }
});

test('direct safety selectors, conflict extraction, rollback force flow, and promoteDirectTasks work end-to-end',async()=>{
  const parsed=extractDirectRollbackConflict(
    new Error(`无法回滚直改任务：2 个文件在任务完成后被再次修改\n${DIRECT_ROLLBACK_CONFLICT_MARKER}${JSON.stringify({
      code:DIRECT_ROLLBACK_CONFLICT_CODE,
      conflicts:['src/a.ts','src/b.ts','src/a.ts'],
      detail:'存在二次修改的文件：src/a.ts, src/b.ts'
    })}`)
  );
  expect(parsed).toEqual({
    code:DIRECT_ROLLBACK_CONFLICT_CODE,
    conflicts:['src/a.ts','src/b.ts'],
    detail:'存在二次修改的文件：src/a.ts, src/b.ts'
  });

  const root='/repo/direct-safety';
  let seq=1;
  const recorded:Array<Record<string,unknown>>=[];
  const makeDirectTask=(id:string,key:string,title:string,overrides?:Partial<TaskDirectSafety>):TaskRow=>({
    id,requirement:'r1',plan_key:key,
    definition:JSON.stringify({key,title,delivery:'直改',dependsOn:[],paths:['src/a.ts'],reusePaths:[],workspace:'direct'}),
    enabled:1,ordinal:id==='t1'?0:1,state:'artifact_ready',stage:'已完成',current_attempt:'att-'+id,dir:root,error:null,
    view:{
      durationSum:10,startedAt:100,endedAt:110,stages:['已完成'],summary:'直改完成',latestReasoning:'',
      changedFiles:[{path:'src/a.ts',repoPath:'src/a.ts',kind:'update'}],commands:[],failedCommandCount:0,liveChangeSeq:1,
      sleep:null,unreadMentions:0,
      directSafety:{
        canRollback:true,canPromote:true,rolledBack:false,promoted:false,changedCount:1,paths:['src/a.ts'],
        ...(overrides??{})
      }
    }
  });

  let currentReq:Requirement={
    id:'r1',rev:2,goal:'直改转正与回滚',state:'completed',executionState:'completed',
    plan:null,error:null,question:null,base:'base111',branch:'main',candidate:null,dir:null
  };
  let currentTasks:TaskRow[]=[
    makeDirectTask('t1','d1','直改一'),
    makeDirectTask('t2','d2','直改二')
  ];

  expect(canRollbackDirectTask(currentTasks[0],currentReq)).toBe(true);
  expect(canPromoteDirectTask(currentTasks[0],currentReq)).toBe(true);
  expect(canPromoteDirectTask(currentTasks[0],{...currentReq,state:'merged',executionState:'merged'})).toBe(false);

  const request:RequestFn=async <T,>(route:string,rawBody:object)=>{
    const body=rawBody as Record<string,unknown>;
    if(route==='/projects/migrate' || route==='/projects')return [root] as T;
    if(route==='/open' || route==='/snapshot'){
      return {
        seq,stateHash:'ds-'+seq,
        repo:{root,branch:'main',head:'base111',changes:[' M src/a.ts']},
        project:{root},spaces:[],requirements:[currentReq],tasks:currentTasks,messages:[],timeline:[],boardPosts:[]
      } as T;
    }
    if(route==='/coordinator'){
      recorded.push(body);
      if(body.action==='rollback-direct-task'){
        if(!body.force){
          throw new Error(
            `无法回滚直改任务：1 个文件在任务完成后被再次修改\n${DIRECT_ROLLBACK_CONFLICT_MARKER}${JSON.stringify({
              code:DIRECT_ROLLBACK_CONFLICT_CODE,
              conflicts:['src/a.ts'],
              detail:'存在二次修改的文件：src/a.ts'
            })}`
          );
        }
        seq++;
        currentTasks=currentTasks.map(t=>t.id===body.task?{
          ...t,stage:'已回滚直改',
          view:{...t.view!,directSafety:{...t.view!.directSafety!,canRollback:false,canPromote:false,rolledBack:true}}
        }:t);
        return {
          delta:true,seq,stateHash:'ds-'+seq,requirement:'r1',task:body.task,rolledBackPaths:['src/a.ts'],
          tasks:currentTasks
        } as T;
      }
      if(body.action==='promote-direct'){
        seq++;
        const targetIds=body.task?[String(body.task)]:currentTasks.filter(t=>t.view?.directSafety?.canPromote).map(t=>t.id);
        currentReq={...currentReq,state:'building',executionState:'building',candidate:'cand-999'};
        currentTasks=currentTasks.map(t=>targetIds.includes(t.id)?{
          ...t,
          view:{...t.view!,directSafety:{...t.view!.directSafety!,canPromote:false,promoted:true}}
        }:t);
        return {
          delta:true,seq,stateHash:'ds-'+seq,requirement:'r1',candidate:'cand-999',promotedTasks:targetIds,
          requirements:[currentReq],tasks:currentTasks
        } as T;
      }
    }
    throw new Error('unexpected route '+route);
  };

  const confirmAnswers:Array<{action:string}>=[];
  const confirmCalls:Array<{title:string;description?:string}>=[];
  const notices:Array<{message:string;tone?:string}>=[];
  const emptyKv={getItem:async()=>null,setItem:async()=>{},removeItem:async()=>{}};

  const alive=signal(true);
  let store!:ReturnType<typeof createRepoStore>;
  effect(()=>{
    if(!alive())return;
    store=createRepoStore({
      request,
      storage:emptyKv,
      notify:(message,tone)=>notices.push({message,tone}),
      confirm:async opts=>{
        confirmCalls.push({title:opts.title,description:opts.description});
        return confirmAnswers.shift()??{action:'ok'};
      }
    });
  });

  try{
    await waitForState(()=>!!store.snapshots()[root]);
    await store.selectRequirement(root,'r1');

    // 1) Initial confirmation canceled -> no backend call made.
    confirmAnswers.push({action:'cancel'});
    expect(await store.rollbackDirectTask('t1')).toBe(false);
    expect(recorded.length).toBe(0);

    // 2) Rollback hits secondary-edit conflict; user declines force -> conflict stays recorded for inline UI.
    confirmAnswers.push({action:'ok'},{action:'cancel'});
    expect(await store.rollbackDirectTask('t1')).toBe(false);
    expect(recorded[0]).toMatchObject({action:'rollback-direct-task',task:'t1',expectedRev:2});
    expect(recorded[0].force).toBeUndefined();
    expect(store.directRollbackConflict('t1')?.conflicts).toEqual(['src/a.ts']);
    expect(confirmCalls.at(-1)?.title).toBe('检测到二次修改冲突');

    // 3) User confirms force rollback -> sends force=true, clears conflict, and updates directSafety.
    confirmAnswers.push({action:'ok'},{action:'force'});
    expect(await store.rollbackDirectTask('t1')).toBe(true);
    expect(recorded.at(-1)).toMatchObject({action:'rollback-direct-task',task:'t1',force:true});
    expect(store.directRollbackConflict('t1')).toBeNull();
    expect(store.sessionTasksById().get('t1')?.view?.directSafety?.rolledBack).toBe(true);

    // 4) Promote remaining direct task -> sends action='promote-direct' and updates candidate + directSafety.
    confirmAnswers.push({action:'ok'});
    expect(await store.promoteDirectTasks({task:'t2'})).toBe(true);
    expect(recorded.at(-1)).toMatchObject({action:'promote-direct',task:'t2',expectedRev:2});
    expect(store.selectedRequirement()?.candidate).toBe('cand-999');
    expect(store.sessionTasksById().get('t2')?.view?.directSafety?.promoted).toBe(true);
    expect(notices.some(n=>n.tone==='success' && n.message.includes('已转入候选'))).toBe(true);
  }finally{
    alive.set(false);
  }
});

test('native conversation queue, interrupt, promote, recall draft refill, and delete follow wire contract',async()=>{
  const root='/repo/native-queue';
  let seq=1;
  let nextQueueId=101;
  let nextMsgId=2;
  const recorded:Array<Record<string,unknown>>=[];

  let nativeReq:Requirement={
    id:'r-native',rev:1,nativeLive:true,goal:'原生硬打断测试',state:'planning',executionState:'draft',
    analysis:'att-1',analysisStartedAt:1000,plan:null,error:null,question:null,
    base:'aaa',branch:'main',candidate:null,dir:null,
    queuedMessages:[],interrupting:false
  };
  let orchReq:Requirement={
    id:'r-orch',rev:1,nativeLive:false,goal:'编排模式对照',state:'planning',executionState:'draft',
    analysis:'att-o1',analysisStartedAt:1000,plan:null,error:null,question:null,
    base:'aaa',branch:'main',candidate:null,dir:null
  };
  let currentMessages:RepoMessage[]=[
    {id:1,requirement:'r-native',role:'user',content:'第一轮问题',attachments:'[]',createdAt:1000}
  ];

  let deferNextDiscuss=false;
  let releaseDiscuss:(()=>void)|null=null;
  let failNextDiscuss=false;
  let deferNextPromote=false;
  let releasePromote:(()=>void)|null=null;

  const makeSnap=():RepoSnapshot=>({
    seq,stateHash:'nq-'+seq,
    repo:{root,branch:'main',head:'aaa',changes:[]},
    project:{root},spaces:[],tasks:[],timeline:[],boardPosts:[],
    requirements:[nativeReq,orchReq],
    messages:currentMessages
  });

  const request:RequestFn=async <T,>(route:string,rawBody:object)=>{
    const body=rawBody as Record<string,unknown>;
    if(route==='/projects/migrate' || route==='/projects')return [root] as T;
    if(route==='/open' || route==='/snapshot')return makeSnap() as T;
    if(route==='/attachments/preview')return {mime:'image/png',dataUrl:'data:image/png;base64,AA=='} as T;
    if(route==='/coordinator'){
      recorded.push(body);
      const rid=String(body.requirement??'');
      if(body.action==='discuss'){
        if(deferNextDiscuss){
          deferNextDiscuss=false;
          await new Promise<void>(resolve=>{releaseDiscuss=resolve;});
        }
        if(failNextDiscuss){
          failNextDiscuss=false;
          throw new Error('队列写入失败');
        }
        seq++;
        const targetReq=rid==='r-native'?nativeReq:rid==='r-orch'?orchReq:undefined;
        if(targetReq && (targetReq.nativeLive!==undefined ? (targetReq.nativeLive && typeof body.targetTaskId!=='string') : targetReq.state==='planning')){
          if(body.mode==='interrupt'){
            if(rid==='r-native')nativeReq={...nativeReq,interrupting:true};
            else orchReq={...orchReq,interrupting:true};
            return {...makeSnap(),requirement:rid} as T;
          }
          const rawAtts=Array.isArray(body.attachments)?body.attachments as string[]:[];
          const parsedAtts=rawAtts.map((p,i)=>({
            name:p.split('/').at(-1)||`f${i}.txt`,
            path:p.startsWith('mobile-upload/')?p:`repo-file:q-${nextQueueId}-${i}`,
            mime:p.endsWith('.png')?'image/png':'text/plain',
            bytes:128
          }));
          const qItem:QueuedNativeMessage={
            id:nextQueueId++,
            content:String(body.text??''),
            attachments:JSON.stringify(parsedAtts),
            parsedAttachments:parsedAtts,
            ...(typeof body.targetTaskId==='string'?{targetTaskId:body.targetTaskId}:{}),
            createdAt:2000+seq
          };
          if(rid==='r-native')nativeReq={...nativeReq,queuedMessages:[...(nativeReq.queuedMessages??[]),qItem]};
          else orchReq={...orchReq,queuedMessages:[...(orchReq.queuedMessages??[]),qItem]};
          return {...makeSnap(),requirement:rid} as T;
        }
        const msg:RepoMessage={
          id:nextMsgId++,requirement:rid,role:'user',content:String(body.text??''),attachments:'[]',createdAt:3000+seq
        };
        currentMessages=[...currentMessages,msg];
        return {...makeSnap(),requirement:rid} as T;
      }
      if(body.action==='recall-queued'){
        const qid=Number(body.queueId);
        const target=(nativeReq.queuedMessages??[]).find(item=>item.id===qid);
        if(!target)throw new Error('排队消息不存在');
        seq++;
        nativeReq={...nativeReq,queuedMessages:(nativeReq.queuedMessages??[]).filter(item=>item.id!==qid)};
        const recalledAttachments=qid===102
          ? [
            {name:'log.txt',path:'repo-file:f102',mime:'text/plain',bytes:64},
            {name:'shot.png',path:'mobile-upload/u2/256/shot.png',mime:'image/png',bytes:256}
          ]
          : (target.parsedAttachments??[]);
        return {
          ...makeSnap(),
          requirement:'r-native',
          recalled:{id:qid,content:target.content,attachments:recalledAttachments}
        } as T;
      }
      if(body.action==='promote-queued'){
        const qid=Number(body.queueId);
        if(deferNextPromote){
          deferNextPromote=false;
          await new Promise<void>(resolve=>{releasePromote=resolve;});
        }
        const target=(nativeReq.queuedMessages??[]).find(item=>item.id===qid);
        if(!target)throw new Error('排队消息不存在');
        seq++;
        const wasNativeLive=!!nativeReq.nativeLive;
        nativeReq={
          ...nativeReq,
          state:'planning',
          nativeLive:true,
          interrupting:wasNativeLive,
          queuedMessages:(nativeReq.queuedMessages??[]).filter(item=>item.id!==qid)
        };
        if(!wasNativeLive){
          currentMessages=[...currentMessages,{
            id:nextMsgId++,requirement:'r-native',role:'user',content:target.content,attachments:target.attachments,createdAt:4000+seq
          }];
        }
        return {...makeSnap(),requirement:'r-native'} as T;
      }
      if(body.action==='delete-queued'){
        const qid=Number(body.queueId);
        seq++;
        nativeReq={...nativeReq,queuedMessages:(nativeReq.queuedMessages??[]).filter(item=>item.id!==qid)};
        return {...makeSnap(),requirement:'r-native'} as T;
      }
    }
    throw new Error('unexpected route '+route);
  };

  const mem=new Map<string,string>();
  const kv={
    getItem:async(k:string)=>mem.get(k)??null,
    setItem:async(k:string,v:string)=>{mem.set(k,v);},
    removeItem:async(k:string)=>{mem.delete(k);}
  };

  const alive=signal(true);
  let store!:ReturnType<typeof createRepoStore>;
  effect(()=>{
    if(alive())store=createRepoStore({request,storage:kv});
  });

  try{
    await waitForState(()=>!!store.snapshots()[root]);
    await store.selectRequirement(root,'r-native');
    expect(store.selectedRequirement()?.nativeLive).toBe(true);

    // 1) Default queue send while generating shows optimistic entry in queuedMessages without jumping main messages.
    deferNextDiscuss=true;
    const queuePromise=store.sendDiscussion('排队消息一',['mobile-upload/h1/128/pic.png']);
    await waitForState(()=>releaseDiscuss!==null);

    expect(store.messages().length).toBe(1);
    expect(store.discussing()).toBe(false);
    expect(store.queuedMessages().length).toBe(1);
    expect(store.queuedMessages()[0].id).toBeLessThan(0);
    expect(store.queuedMessages()[0].content).toBe('排队消息一');
    expect(queuedAttachmentCount(store.queuedMessages()[0])).toBe(1);
    // Optimistic negative IDs cannot fire server queue actions yet.
    expect(await store.promoteQueuedMessage(store.queuedMessages()[0].id)).toBe(false);

    releaseDiscuss!();
    releaseDiscuss=null;
    expect(await queuePromise).toBe(true);
    expect(recorded.at(-1)).toMatchObject({action:'discuss',text:'排队消息一'});
    expect('readOnly' in recorded.at(-1)!).toBe(false);
    expect('mode' in recorded.at(-1)!).toBe(false);
    expect(store.messages().length).toBe(1);
    expect(store.queuedMessages().map(q=>q.id)).toEqual([101]);

    // 2) Failed explicit mode='queue' send rolls back optimistic queue entry and reports composerError.
    failNextDiscuss=true;
    expect(await store.sendDiscussion('失败排队',[],undefined,'queue')).toBe(false);
    expect(recorded.at(-1)).toMatchObject({action:'discuss',mode:'queue',text:'失败排队'});
    expect(store.queuedMessages().map(q=>q.id)).toEqual([101]);
    expect(store.composerError()).toContain('队列写入失败');

    // 3) Enqueue item #102 and recall it -> removes from queue and refills draft text + attachments.
    expect(await store.sendDiscussion('补充说明',[],undefined,'queue')).toBe(true);
    expect(store.queuedMessages().map(q=>q.id)).toEqual([101,102]);
    expect(await store.recallQueuedMessage(102)).toBe(true);
    expect(recorded.at(-1)).toMatchObject({action:'recall-queued',queueId:102});
    expect(store.queuedMessages().map(q=>q.id)).toEqual([101]);
    expect(store.draftValue()).toBe('补充说明');
    expect(store.draftAttachments()).toEqual([
      'repo-file:f102/64/log.txt',
      'mobile-upload/u2/256/shot.png'
    ]);

    // 4) Recall when draft already has text merges recalled content ahead of existing draft without data loss.
    expect(await store.sendDiscussion('先撤回这段',[],undefined,'queue')).toBe(true);
    expect(store.queuedMessages().map(q=>q.id)).toEqual([101,103]);
    store.setDraftValue('已有草稿');
    expect(await store.recallQueuedMessage(103)).toBe(true);
    expect(store.draftValue()).toBe('先撤回这段\n\n已有草稿');
    store.setDraftValue('');

    // 5) mode='interrupt' while generating sets interrupting optimistically & preserves queuedMessages order.
    deferNextDiscuss=true;
    const interruptPromise=store.sendDiscussion('紧急修正',[],undefined,'interrupt');
    await waitForState(()=>releaseDiscuss!==null);
    expect(store.messages().length).toBe(1);
    expect(store.discussing()).toBe(false);
    expect(store.interrupting()).toBe(true);
    expect(store.queuedMessages().map(q=>q.id)).toEqual([101]);

    releaseDiscuss!();
    releaseDiscuss=null;
    expect(await interruptPromise).toBe(true);
    expect(recorded.at(-1)).toMatchObject({action:'discuss',mode:'interrupt',text:'紧急修正'});
    expect(store.interrupting()).toBe(true);
    expect(store.queuedMessages().map(q=>q.id)).toEqual([101]);

    // Interrupted assistant reply in snapshot preserves interrupted=true and clears interrupting when turn settles.
    seq++;
    nativeReq={...nativeReq,interrupting:false};
    currentMessages=[
      ...currentMessages,
      {
        id:nextMsgId++,requirement:'r-native',role:'lead',content:'半截回答',attachments:'[]',
        interrupted:true,analysisDurationMs:1400,analysisSteps:[{kind:'tool',label:'读取文件',running:false}]
      },
      {id:nextMsgId++,requirement:'r-native',role:'user',content:'紧急修正',attachments:'[]',createdAt:3500}
    ];
    await store.refresh(root);
    expect(store.interrupting()).toBe(false);
    expect(store.messages()[1].interrupted).toBe(true);

    // 6) promoteQueuedMessage while generating marks interrupting in-flight and removes item from queue.
    deferNextPromote=true;
    const promoteLive=store.promoteQueuedMessage(101);
    await waitForState(()=>releasePromote!==null);
    expect(store.interrupting()).toBe(true);
    releasePromote!();
    releasePromote=null;
    expect(await promoteLive).toBe(true);
    expect(recorded.at(-1)).toMatchObject({action:'promote-queued',queueId:101});
    expect(store.queuedMessages()).toEqual([]);

    // 7) Paused-after-stop queue supports delete and immediate promote without interrupting.
    seq++;
    nativeReq={
      ...nativeReq,
      state:'stopped',executionState:'stopped',nativeLive:false,interrupting:false,
      queuedMessages:[
        {id:104,content:'  暂停后\n  第一条  ',attachments:'[]',createdAt:5001},
        {id:105,content:'',attachments:'[{"name":"a.png","path":"repo-file:a"}]',createdAt:5002}
      ]
    };
    await store.refresh(root);
    expect(summarizeQueuedMessage(store.queuedMessages()[0])).toBe('暂停后 第一条');
    expect(summarizeQueuedMessage(store.queuedMessages()[1])).toBe('仅附件消息');
    expect(queuedAttachmentCount(store.queuedMessages()[1])).toBe(1);

    expect(await store.deleteQueuedMessage(105)).toBe(true);
    expect(recorded.at(-1)).toMatchObject({action:'delete-queued',queueId:105});
    expect(store.queuedMessages().map(q=>q.id)).toEqual([104]);

    deferNextPromote=true;
    const promotePaused=store.promoteQueuedMessage(104);
    await waitForState(()=>releasePromote!==null);
    expect(store.interrupting()).toBe(false);
    releasePromote!();
    releasePromote=null;
    expect(await promotePaused).toBe(true);
    expect(recorded.at(-1)).toMatchObject({action:'promote-queued',queueId:104});
    expect(store.selectedRequirement()?.state).toBe('planning');
    expect(store.queuedMessages()).toEqual([]);

    // 8) Non-nativeLive analysis ignores stale queue actions and keeps optimistic user bubble without mode field,
    //    while planning sessions without nativeLive=false share queue & interrupt wire contract.
    await store.selectRequirement(root,'r-orch');
    expect(store.selectedRequirement()?.nativeLive).toBe(false);
    expect(store.queuedMessages()).toEqual([]);
    const recordedBeforeOrch=recorded.length;
    expect(await store.promoteQueuedMessage(104)).toBe(false);
    expect(await store.recallQueuedMessage(104)).toBe(false);
    expect(await store.deleteQueuedMessage(104)).toBe(false);
    expect(recorded.length).toBe(recordedBeforeOrch);

    deferNextDiscuss=true;
    const nonLiveOrchPromise=store.sendDiscussion('编排追问',[],undefined,'interrupt');
    await waitForState(()=>releaseDiscuss!==null);
    expect(store.discussing()).toBe(true);
    expect(store.messages().at(-1)?.content).toBe('编排追问');
    releaseDiscuss!();
    releaseDiscuss=null;
    expect(await nonLiveOrchPromise).toBe(true);
    expect('mode' in recorded.at(-1)!).toBe(false);
    expect('readOnly' in recorded.at(-1)!).toBe(false);

    seq++;
    orchReq={...orchReq};
    delete orchReq.nativeLive;
    await store.refresh(root);
    deferNextDiscuss=true;
    const orchPromise=store.sendDiscussion('编排热打断',[],undefined,'interrupt');
    await waitForState(()=>releaseDiscuss!==null);
    expect(store.discussing()).toBe(false);
    expect(store.interrupting()).toBe(true);
    releaseDiscuss!();
    releaseDiscuss=null;
    expect(await orchPromise).toBe(true);
    expect(recorded.at(-1)).toMatchObject({action:'discuss',mode:'interrupt',text:'编排热打断'});
    expect('readOnly' in recorded.at(-1)!).toBe(false);
    expect(store.interrupting()).toBe(true);

    // 9) insertComposerNewline delegates to onModEnter handler when bound and falls back to newline otherwise.
    const inserted:string[]=[];
    let intercept=true;
    const fakeInput={
      focus(){},blur(){},setSelection(){},
      insertText(text:string){inserted.push(text);}
    } as unknown as Parameters<typeof store.bindComposer>[0];
    store.bindComposer(fakeInput,()=>{},()=>intercept);
    store.insertComposerNewline();
    expect(inserted).toEqual([]);
    intercept=false;
    store.insertComposerNewline();
    expect(inserted).toEqual(['\n']);
    store.unbindComposer(fakeInput);
  }finally{
    alive.set(false);
  }
});
