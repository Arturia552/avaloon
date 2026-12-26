import {effect,signal} from 'nsh';
import {expect,test} from 'nsh/test';
import {FederationSnapshotStore,SnapshotEngine} from 'workbench-native';
import {recommendationForOption,type ChoiceQuestion} from '../../shared/chat';
import {registerNativeEngines} from '../../shared/nativeEngines';
import type {RequestFn} from '../../shared/request';
import {taskWorkspace,taskWorkspaceLabel} from '../../shared/tasks';
import type {TerminalStreamEvent} from '../../shared/terminal';
import {
  diffSelectedTaskEmptyStatus,diffTaskId,diffableTasksFor,formatTaskSleepSummary,inspectorEmptyHint,
  stageToneClass,taskActivity,taskStage,taskTone
} from '../components/inspectorShared';
import {requirementInlineStatus} from '../components/RepoSidebar';
import {queuedAttachmentCount,summarizeQueuedMessage} from '../components/NativeQueueTray';
import {createPeerStore,createScopedPeerRequest} from './peerStore';
import {boardPostCursor,messageAppendBase,messageCursor,messageDelta} from './repoSnapshot';
import {
  applyRepoSnapshotResponse,boardAuthorLabel,boardPostKindLabel,boardPostKindTone,canPromoteDirectTask,
  canReviewCandidate,canRollbackDirectTask,canWakeSleepingTask,createRepoStore,DIRECT_ROLLBACK_CONFLICT_CODE,
  DIRECT_ROLLBACK_CONFLICT_MARKER,extractDirectRollbackConflict,filterBoardPosts,getMessageAttachments,
  getSessionBoardAttention,getTaskSpec,isControlAction,isTaskActive,isTaskSleeping,pinnedActiveBoardPosts,
  reqStateLabels,requirementStateLabel,shouldDemoteCandidateDelivery,supersededBoardPostMap,
  type BoardPost,type QueuedNativeMessage,type RepoMessage,type RepoSnapshot,type RepoSnapshotResponse,type Requirement,type TaskDirectSafety,type TaskRow
} from './repoStore';

registerNativeEngines({FederationSnapshotStore,SnapshotEngine});

async function waitForState(pred:()=>boolean,timeoutMs=2000){
  const start=Date.now();
  while(!pred()){
    if(Date.now()-start>timeoutMs)throw Error('Timed out waiting for store state');
    await new Promise(r=>setTimeout(r,5));
  }
}

test('createScopedPeerRequest subscribeTerminal forwards global wildcard resync, targeted resync, and state.interacted while filtering other peers and local non-wildcard events',()=>{
  const listeners=new Set<(event:TerminalStreamEvent)=>void>();
  const baseReq:RequestFn=async <T,>()=>{throw Error('unused');};
  baseReq.subscribeTerminal=listener=>{
    listeners.add(listener);
    return ()=>{listeners.delete(listener);};
  };
  const emit=(event:TerminalStreamEvent)=>{for(const fn of listeners)fn(event);};

  const scoped=createScopedPeerRequest('pc-a',baseReq);
  const received:TerminalStreamEvent[]=[];
  const stop=scoped.subscribeTerminal!(event=>{received.push(event);});

  try{
    // Global bridge-lagged wildcard resync (no peerId) passes through cleanly.
    emit({kind:'resync',root:'*',generation:0});
    expect(received).toEqual([{kind:'resync',root:'*',generation:0}]);
    expect('peerId' in received[0]).toBe(false);

    // Targeted and wildcard resync events for the matching peer pass with peerId stripped.
    emit({kind:'resync',root:'/repo/a',generation:2,peerId:'pc-a'});
    emit({kind:'resync',root:'*',generation:0,peerId:'pc-a'});
    expect(received.slice(1)).toEqual([
      {kind:'resync',root:'/repo/a',generation:2},
      {kind:'resync',root:'*',generation:0}
    ]);
    expect('peerId' in received[1]).toBe(false);
    expect('peerId' in received[2]).toBe(false);

    // State events preserve optional interacted (true, false, omitted) while stripping peerId.
    emit({
      kind:'state',root:'/repo/a',generation:2,status:'running',exitCode:null,
      shell:'pwsh',cols:100,rows:30,activeClientId:'c1',interacted:true,peerId:'pc-a'
    });
    emit({
      kind:'state',root:'/repo/a',generation:2,status:'running',exitCode:null,
      shell:'pwsh',cols:100,rows:30,activeClientId:'c1',interacted:false,peerId:'pc-a'
    });
    emit({
      kind:'state',root:'/repo/a',generation:2,status:'exited',exitCode:0,
      shell:'pwsh',cols:100,rows:30,activeClientId:null,peerId:'pc-a'
    });
    expect(received[3]).toEqual({
      kind:'state',root:'/repo/a',generation:2,status:'running',exitCode:null,
      shell:'pwsh',cols:100,rows:30,activeClientId:'c1',interacted:true
    });
    expect(received[4]).toEqual({
      kind:'state',root:'/repo/a',generation:2,status:'running',exitCode:null,
      shell:'pwsh',cols:100,rows:30,activeClientId:'c1',interacted:false
    });
    expect(received[5]).toEqual({
      kind:'state',root:'/repo/a',generation:2,status:'exited',exitCode:0,
      shell:'pwsh',cols:100,rows:30,activeClientId:null
    });
    expect('interacted' in received[5]).toBe(false);
    expect('peerId' in received[3]).toBe(false);

    // Matching output and closed events pass with peerId stripped.
    emit({kind:'output',root:'/repo/a',generation:2,startOffset:0,cursor:3,data:'ok\n',peerId:'pc-a'});
    emit({kind:'closed',root:'/repo/a',generation:2,peerId:'pc-a'});
    expect(received.slice(6)).toEqual([
      {kind:'output',root:'/repo/a',generation:2,startOffset:0,cursor:3,data:'ok\n'},
      {kind:'closed',root:'/repo/a',generation:2}
    ]);

    const countBeforeBlocked=received.length;
    // Other peer events and local (no peerId) non-wildcard events remain filtered out.
    emit({kind:'resync',root:'*',generation:0,peerId:'pc-b'});
    emit({kind:'resync',root:'/repo/b',generation:1,peerId:'pc-b'});
    emit({kind:'resync',root:'/repo/local',generation:1});
    emit({kind:'output',root:'/repo/local',generation:1,startOffset:0,cursor:4,data:'loc\n'});
    emit({
      kind:'state',root:'/repo/local',generation:1,status:'running',exitCode:null,
      shell:'pwsh',cols:80,rows:24,activeClientId:'c1',interacted:true
    });
    emit({kind:'closed',root:'/repo/local',generation:1});
    emit({kind:'output',root:'/repo/b',generation:1,startOffset:0,cursor:4,data:'oth\n',peerId:'pc-b'});
    emit({
      kind:'state',root:'/repo/b',generation:1,status:'running',exitCode:null,
      shell:'pwsh',cols:80,rows:24,activeClientId:'c2',interacted:true,peerId:'pc-b'
    });
    emit({kind:'closed',root:'/repo/b',generation:1,peerId:'pc-b'});
    expect(received.length).toBe(countBeforeBlocked);
  }finally{
    stop();
  }
  expect(listeners.size).toBe(0);
});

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

test('delta message replacement clears omitted analysis keys and stale parsedAttachments',()=>{
  const root='/repo/delta-replace';
  const base:RepoSnapshot={
    seq:1,stateHash:'h1',
    repo:{root,branch:'main',head:'aaa',changes:[]},
    project:{root},spaces:[],tasks:[],timeline:[],
    requirements:[{
      id:'r1',rev:1,goal:'消息替换测试',state:'planning',
      plan:null,error:null,question:null,base:'aaa',branch:'main',candidate:null,dir:null
    }],
    messages:[{
      id:1,requirement:'r1',role:'user',content:'排查问题',
      attachments:'[{"name":"old.png","path":"repo-file:old"}]',
      parsedAttachments:[{name:'old.png',path:'repo-file:old'}],
      analysisState:'running',
      analysisSteps:[{kind:'tool',label:'读取',running:true}],
      analysisGroups:[{key:'g0',index:0,kind:'tool',summary:'读取',running:true,details:[]}]
    }]
  };

  const cleared=applyRepoSnapshotResponse(base,{
    delta:true,seq:2,
    messages:[{
      id:1,requirement:'r1',role:'user',content:'排查问题',
      attachments:'[{"name":"old.png","path":"repo-file:old"}]',
      parsedAttachments:[{name:'old.png',path:'repo-file:old'}],
      analysisState:null
    }]
  });
  expect(cleared.messages[0].analysisSteps).toBe(undefined);
  expect(cleared.messages[0].analysisGroups).toBe(undefined);
  expect(cleared.messages[0].parsedAttachments).toBe(base.messages[0].parsedAttachments);

  const repeated=applyRepoSnapshotResponse(cleared,{
    delta:true,seq:3,
    messages:[{
      id:1,requirement:'r1',role:'user',content:'排查问题',
      attachments:'[{"name":"old.png","path":"repo-file:old"}]',
      parsedAttachments:[{name:'old.png',path:'repo-file:old'}],
      analysisState:null
    }]
  });
  expect(repeated.messages).toBe(cleared.messages);

  const attUpdated=applyRepoSnapshotResponse(repeated,{
    delta:true,seq:4,
    messages:[{
      id:1,requirement:'r1',role:'user',content:'排查问题',
      attachments:'[{"name":"new.png","path":"repo-file:new"}]',
      analysisState:null
    }]
  });
  expect(attUpdated.messages[0].parsedAttachments).toBe(undefined);
  expect(getMessageAttachments(attUpdated.messages[0])).toEqual([{name:'new.png',path:'repo-file:new'}]);
});

test('stop-candidate and submitFindings preserve full FederationSnapshotStore state after switching away from the repo',async()=>{
  const repoA='/repo/switch-a';
  const repoB='/repo/switch-b';
  const snapA:RepoSnapshot={
    seq:1,stateHash:'ha1',
    repo:{root:repoA,branch:'main',head:'aaa',changes:[]},
    project:{root:repoA},
    spaces:[{id:'sp-a',dir:repoA,status:'候选',requirement:'r1'}],
    requirements:[{
      id:'r1',rev:1,goal:'切换仓库保护测试',state:'building',executionState:'building',
      candidateRun:'run-1',candidate:'cand-1',
      plan:null,error:null,question:null,base:'aaa',branch:'main',dir:repoA,
      candidateReview:{
        version:'rv-1',rev:1,base:'aaa',candidate:'cand-1',status:'succeeded',
        error:null,summary:null,
        findings:[{id:'f1',title:'修复边界',body:'处理空输入',path:'a.ts',startLine:1,endLine:1}]
      }
    }],
    tasks:[{
      id:'t1',requirement:'r1',plan_key:'k1',definition:'{"title":"任务一"}',
      enabled:1,ordinal:0,state:'artifact_ready',stage:'已完成',current_attempt:'a1',dir:repoA,error:null
    }],
    messages:[
      {id:1,requirement:'r1',role:'user',content:'完整消息一',attachments:'[]'},
      {id:2,requirement:'r1',role:'lead',content:'完整消息二',attachments:'[]'}
    ],
    timeline:[{id:10,requirement:'r1',task:'t1',attempt:'a1',at:1,event:{kind:'step',text:'步骤一'}}]
  };
  const snapB:RepoSnapshot={
    seq:1,stateHash:'hb1',
    repo:{root:repoB,branch:'main',head:'bbb',changes:[]},
    project:{root:repoB},spaces:[],tasks:[],messages:[],timeline:[],
    requirements:[{
      id:'rb1',rev:1,goal:'另一仓库',state:'draft',
      plan:null,error:null,question:null,base:'bbb',branch:'main',candidate:null,dir:null
    }]
  };

  let releaseStop!:()=>void;
  let stopRequested=false;
  let releaseReview!:()=>void;
  let reviewRequested=false;
  let snapshotPolls=0;

  const request:RequestFn=async <T,>(route:string,rawBody:object)=>{
    const body=rawBody as Record<string,unknown>;
    if(route==='/projects' || route==='/projects/migrate')return [repoA,repoB] as T;
    if(route==='/open'){
      const target=body.path===repoB?snapB:snapA;
      if(body.sinceSeq===target.seq && body.stateHash===target.stateHash){
        return {seq:target.seq,unchanged:true,stateHash:target.stateHash} as T;
      }
      return target as T;
    }
    if(route==='/snapshot'){
      snapshotPolls++;
      if(body.root===repoA)return {seq:1,unchanged:true,stateHash:'ha1'} as T;
      return {seq:1,unchanged:true,stateHash:'hb1'} as T;
    }
    if(route==='/coordinator' && body.action==='stop-candidate'){
      stopRequested=true;
      await new Promise<void>(resolve=>{releaseStop=resolve;});
      return {ok:true} as T;
    }
    if(route==='/review/submit'){
      reviewRequested=true;
      await new Promise<void>(resolve=>{releaseReview=resolve;});
      const updatedSnap:RepoSnapshot={
        ...snapA,
        seq:2,
        stateHash:'ha2',
        requirements:snapA.requirements.map(r=>r.id==='r1'?{
          ...r,
          state:'planning',
          executionState:'planning',
          candidateReview:r.candidateReview?{
            ...r.candidateReview,
            submission:{sourceMessage:2,findingIds:['f1'],status:'submitted'}
          }:null
        }:r)
      };
      return {...updatedSnap,requirement:'r1',submission:'submitted'} as T;
    }
    throw new Error('unexpected '+route);
  };

  const mem=new Map<string,string>([['lastRepository',repoA]]);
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
    await waitForState(()=>!!store.snapshots()[repoA] && !!store.snapshots()[repoB]);
    expect(store.snapshots()[repoA].messages.length).toBe(2);
    expect(store.snapshots()[repoB].messages.length).toBe(0);

    await store.selectRequirement(repoA,'r1');
    const stopPromise=store.sendCoordinator('stop','');
    await waitForState(()=>stopRequested);

    await store.selectRequirement(repoB,'rb1');
    await waitForState(()=>store.snapshots()[repoA].messages.length===0);

    const pollsBeforeStop=snapshotPolls;
    releaseStop();
    await stopPromise;
    await waitForState(()=>snapshotPolls>pollsBeforeStop);

    expect(store.snapshotStore()!.cursor('local',repoA)).toMatchObject({seq:1,afterMessage:2,afterTimeline:10});
    const sliceAfterStop=store.activeSessionSlice(repoA,'r1');
    expect(sliceAfterStop?.messages.length).toBe(2);
    expect(sliceAfterStop?.timeline.length).toBe(1);
    expect((sliceAfterStop?.requirement as {stopping?:boolean})?.stopping).toBe(true);

    await store.selectRequirement(repoA,'r1');
    await waitForState(()=>store.snapshots()[repoA].messages.length===2);
    expect(store.selectedRequirement()?.stopping).toBe(true);

    const reviewPromise=store.submitFindings({
      root:repoA,requirement:'r1',candidate:'cand-1',expectedRev:1,candidateVersion:'rv-1'
    },['f1']);
    await waitForState(()=>reviewRequested);

    await store.selectRequirement(repoB,'rb1');
    await waitForState(()=>store.snapshots()[repoA].messages.length===0);

    releaseReview();
    await reviewPromise;

    expect(store.snapshotStore()!.cursor('local',repoA)).toMatchObject({seq:2,afterMessage:2,afterTimeline:10});
    const sliceAfterReview=store.activeSessionSlice(repoA,'r1');
    expect(sliceAfterReview?.messages.length).toBe(2);

    await store.selectRequirement(repoA,'r1');
    await waitForState(()=>store.snapshots()[repoA].messages.length===2);
    expect(store.selectedRequirement()?.candidateReview?.submission?.findingIds).toEqual(['f1']);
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

test('single and multiple choice recommendations follow only the supplied option index',()=>{
  const reasons=(q:ChoiceQuestion)=>q.options.map((_,index)=>recommendationForOption(q,index));
  for(const mode of ['single','multiple'] as const){
    const question={mode,prompt:'选择方案',options:['甲','乙','丙'],recommendation:'建议选乙'};
    expect(reasons({...question,recommendedIndex:1})).toEqual([null,'建议选乙',null]);
    expect(reasons({...question,recommendedIndex:0,recommendation:'成本低'})).toEqual(['成本低',null,null]);
    expect(reasons(question)).toEqual([null,null,null]);
    for(const recommendedIndex of [null,-1,0.5,3]){
      expect(reasons({...question,recommendedIndex})).toEqual([null,null,null]);
    }
    expect(reasons({...question,recommendedIndex:1,recommendation:null})).toEqual([null,null,null]);
    expect(reasons({...question,recommendedIndex:1,recommendation:'  '})).toEqual([null,null,null]);
  }
});

test('a manual answer is sent unchanged and does not hide a question with a different recommended index',async()=>{
  const root='/repo/choice';
  const makeSnap=(seq:number,recommendedIndex:number):RepoSnapshot=>({
    seq,stateHash:'h'+seq,repo:{root,branch:'main',head:'aaa',changes:[]},
    project:{root},spaces:[],tasks:[],messages:[],timeline:[],
    requirements:[{
      id:'r1',rev:1,goal:'选择方案',state:'draft',plan:null,error:null,base:'aaa',branch:'main',candidate:null,dir:null,
      question:{mode:'single',prompt:'选择方案',options:['甲','乙'],recommendedIndex,recommendation:'成本低'}
    }]
  });
  let snap=makeSnap(1,1);
  const answers:object[]=[];
  const request:RequestFn=async <T,>(route:string,body:object)=>{
    if(route==='/projects' || route==='/projects/migrate')return [root] as T;
    if(route==='/open' || route==='/snapshot')return snap as T;
    if(route==='/coordinator'){
      answers.push(body);
      snap=makeSnap(2,0);
      return snap as T;
    }
    throw new Error('unexpected '+route);
  };
  const storage={getItem:async()=>null,setItem:async()=>{},removeItem:async()=>{}};
  const alive=signal(true);
  let store!:ReturnType<typeof createRepoStore>;
  effect(()=>{
    if(alive())store=createRepoStore({request,storage});
  });
  try{
    await waitForState(()=>!!store.snapshots()[root]);
    await store.selectRequirement(root,'r1');
    expect(store.activeQuestion()?.recommendedIndex).toBe(1);
    const key=store.questionKey();
    expect(await store.sendDiscussion(store.activeQuestion()!.options[0],[])).toBe(true);
    expect(answers[0]).toMatchObject({action:'discuss',text:'甲'});
    expect(store.questionKey()===key).toBe(false);
    expect(store.activeQuestion()?.recommendedIndex).toBe(0);
  }finally{
    alive.set(false);
  }
});

test('canReviewCandidate and isControlAction validate candidate review preconditions and control actions',()=>{
  const baseReq:Requirement={
    id:'r1',rev:2,goal:'审查选择器测试',state:'artifact_ready',executionState:'artifact_ready',
    plan:null,error:null,question:null,base:'aaa',branch:'main',candidate:'cand-1',dir:'/repo/sel',
    candidateReview:null
  };
  const baseReview:NonNullable<Requirement['candidateReview']>={
    version:'rv-1',rev:2,base:'aaa',candidate:'cand-1',status:'succeeded',
    error:null,summary:null,findings:[]
  };

  expect(canReviewCandidate(undefined)).toBe(false);
  expect(canReviewCandidate(baseReq)).toBe(true);
  expect(canReviewCandidate({...baseReq,executionState:undefined})).toBe(true);
  expect(canReviewCandidate({...baseReq,candidateReview:{...baseReview,status:'failed',error:'审查失败'}})).toBe(true);
  expect(canReviewCandidate({...baseReq,candidateReview:{...baseReview,submission:{sourceMessage:1,findingIds:['f1'],status:'submitted'}}})).toBe(true);
  expect(canReviewCandidate({...baseReq,candidateReview:{...baseReview,submission:{sourceMessage:1,findingIds:['f1'],status:'failed'}}})).toBe(true);

  expect(canReviewCandidate({...baseReq,readOnly:true})).toBe(false);
  expect(canReviewCandidate({...baseReq,candidate:null})).toBe(false);
  expect(canReviewCandidate({...baseReq,candidate:''})).toBe(false);
  expect(canReviewCandidate({...baseReq,state:'running',executionState:'running'})).toBe(false);
  expect(canReviewCandidate({...baseReq,executionState:'building'})).toBe(false);
  expect(canReviewCandidate({...baseReq,plan:'{"tasks":[]}'})).toBe(false);
  expect(canReviewCandidate({...baseReq,question:{prompt:'继续？',mode:'single',options:['是'],recommendation:null}})).toBe(false);
  expect(canReviewCandidate({...baseReq,candidateReview:{...baseReview,submission:{sourceMessage:1,findingIds:['f1'],status:'pending'}}})).toBe(false);

  expect(isControlAction('stop-review')).toBe(true);
  expect(isControlAction('review')).toBe(false);
});

test('sendCoordinator review and stop-review forward expected payloads and respect read-only sessions',async()=>{
  const root='/repo/review-controls';
  const makeSnap=(seq:number,review:Requirement['candidateReview']):RepoSnapshot=>({
    seq,stateHash:'h'+seq,
    repo:{root,branch:'main',head:'aaa',changes:[]},
    project:{root},spaces:[],tasks:[],messages:[],timeline:[],
    requirements:[
      {
        id:'r-edit',rev:4,goal:'手动审查测试',state:'artifact_ready',executionState:'artifact_ready',
        plan:null,error:null,question:null,base:'aaa',branch:'main',candidate:'cand-42',dir:root,
        candidateReview:review
      },
      {
        id:'r-ro',rev:2,readOnly:true,goal:'只读会话测试',state:'artifact_ready',executionState:'artifact_ready',
        plan:null,error:null,question:null,base:'aaa',branch:'main',candidate:'cand-ro',dir:root,
        candidateReview:{
          version:'rv-ro',rev:2,base:'aaa',candidate:'cand-ro',status:'running',
          error:null,summary:null,findings:[]
        }
      }
    ]
  });

  let currentSnap=makeSnap(1,null);
  const coordinatorBodies:Record<string,unknown>[]=[];
  const request:RequestFn=async <T,>(route:string,rawBody:object)=>{
    const body=rawBody as Record<string,unknown>;
    if(route==='/projects' || route==='/projects/migrate')return [root] as T;
    if(route==='/open')return currentSnap as T;
    if(route==='/snapshot'){
      return {seq:currentSnap.seq,unchanged:true,stateHash:currentSnap.stateHash} as T;
    }
    if(route==='/coordinator'){
      coordinatorBodies.push(body);
      if(body.action==='review'){
        currentSnap=makeSnap(2,{
          version:'rv-9',rev:4,base:'aaa',candidate:'cand-42',status:'running',
          error:null,summary:null,findings:[]
        });
        return {...currentSnap,requirement:'r-edit'} as T;
      }
      if(body.action==='stop-review'){
        currentSnap=makeSnap(3,null);
        return {...currentSnap,requirement:'r-edit'} as T;
      }
    }
    throw new Error('unexpected '+route);
  };
  const emptyKv={getItem:async()=>null,setItem:async()=>{},removeItem:async()=>{}};

  const alive=signal(true);
  let store!:ReturnType<typeof createRepoStore>;
  effect(()=>{
    if(alive())store=createRepoStore({request,storage:emptyKv});
  });

  try{
    await waitForState(()=>!!store.snapshots()[root]);
    await store.selectRequirement(root,'r-edit');

    const reviewOk=await store.sendCoordinator('review','');
    expect(reviewOk).toBe(true);
    expect(coordinatorBodies.length).toBe(1);
    expect(coordinatorBodies[0]).toMatchObject({
      root,requirement:'r-edit',rev:4,expectedRev:4,candidate:'cand-42',action:'review'
    });
    expect('candidateVersion' in coordinatorBodies[0]).toBe(false);
    expect(store.selectedRequirement()?.candidateReview?.version).toBe('rv-9');

    const stopOk=await store.sendCoordinator('stop-review','');
    expect(stopOk).toBe(true);
    expect(coordinatorBodies.length).toBe(2);
    expect(coordinatorBodies[1]).toMatchObject({
      root,requirement:'r-edit',rev:4,candidateVersion:'rv-9',action:'stop-review'
    });
    expect('expectedRev' in coordinatorBodies[1]).toBe(false);
    expect('candidate' in coordinatorBodies[1]).toBe(false);
    expect(store.selectedRequirement()?.candidateReview).toBe(null);

    await store.selectRequirement(root,'r-ro');
    expect(store.sessionReadOnly()).toBe(true);
    expect(await store.sendCoordinator('review','')).toBe(false);
    expect(await store.sendCoordinator('stop-review','')).toBe(false);
    expect(coordinatorBodies.length).toBe(2);
  }finally{
    alive.set(false);
  }
});

test('shouldDemoteCandidateDelivery demotes delivery button while review runs or inspector has unsubmitted findings',()=>{
  const baseReq:Requirement={
    id:'r1',rev:3,goal:'主按钮降级测试',state:'artifact_ready',executionState:'artifact_ready',
    plan:null,error:null,question:null,base:'aaa',branch:'main',candidate:'cand-1',dir:'/repo/demote',
    candidateReview:null
  };
  const finding={id:'f1',title:'修复边界',body:'处理空值',path:'a.ts',startLine:1,endLine:2};
  const makeReview=(
    overrides:Partial<NonNullable<Requirement['candidateReview']>>
  ):NonNullable<Requirement['candidateReview']>=>({
    version:'rv-1',rev:3,base:'aaa',candidate:'cand-1',status:'succeeded',
    error:null,summary:null,findings:[],...overrides
  });

  // No requirement or no review
  expect(shouldDemoteCandidateDelivery(undefined,false)).toBe(false);
  expect(shouldDemoteCandidateDelivery(undefined,true)).toBe(false);
  expect(shouldDemoteCandidateDelivery(baseReq,false)).toBe(false);
  expect(shouldDemoteCandidateDelivery(baseReq,true)).toBe(false);

  // Review running: demote in both conversation card and inspector
  const runningReq:Requirement={...baseReq,candidateReview:makeReview({status:'running'})};
  expect(shouldDemoteCandidateDelivery(runningReq,false)).toBe(true);
  expect(shouldDemoteCandidateDelivery(runningReq,true)).toBe(true);

  // Unsubmitted findings: keep primary on conversation card, demote inside inspector
  const findingsReq:Requirement={...baseReq,candidateReview:makeReview({status:'succeeded',findings:[finding],submission:null})};
  expect(shouldDemoteCandidateDelivery(findingsReq,false)).toBe(false);
  expect(shouldDemoteCandidateDelivery(findingsReq,true)).toBe(true);

  // Clean pass: do not demote
  const cleanPassReq:Requirement={...baseReq,candidateReview:makeReview({status:'succeeded',findings:[],submission:null})};
  expect(shouldDemoteCandidateDelivery(cleanPassReq,false)).toBe(false);
  expect(shouldDemoteCandidateDelivery(cleanPassReq,true)).toBe(false);

  // Failed review: do not demote
  const failedReq:Requirement={...baseReq,candidateReview:makeReview({status:'failed',error:'审查超时'})};
  expect(shouldDemoteCandidateDelivery(failedReq,false)).toBe(false);
  expect(shouldDemoteCandidateDelivery(failedReq,true)).toBe(false);

  // Submitted / pending / failed submission: do not demote
  for(const status of ['submitted','pending','failed'] as const){
    const submittedReq:Requirement={
      ...baseReq,
      candidateReview:makeReview({
        status:'succeeded',
        findings:[finding],
        submission:{sourceMessage:1,findingIds:['f1'],status}
      })
    };
    expect(shouldDemoteCandidateDelivery(submittedReq,false)).toBe(false);
    expect(shouldDemoteCandidateDelivery(submittedReq,true)).toBe(false);
  }
});

test('getTaskSpec parses workspace with worktree default and reqStateLabels exposes completed',()=>{
  expect(reqStateLabels.completed).toBe('已完成');
  expect(requirementStateLabel({state:'completed'})).toBe('已完成');
  expect(requirementInlineStatus({state:'completed'})).toBe('已完成');

  expect(taskWorkspaceLabel('readonly')).toBe('只读');
  expect(taskWorkspaceLabel('direct')).toBe('主工作区');
  expect(taskWorkspaceLabel('worktree')).toBe('隔离工作区');
  expect(taskWorkspaceLabel(undefined)).toBe('隔离工作区');
  expect(taskWorkspace('invalid')).toBe('worktree');

  const makeTask=(overrides:Partial<TaskRow>):TaskRow=>({
    id:'t1',requirement:'r1',plan_key:'k1',definition:'{}',enabled:1,ordinal:0,
    state:'artifact_ready',stage:'已完成',current_attempt:'a1',dir:'/repo/ws',error:null,
    ...overrides
  });

  expect(getTaskSpec(makeTask({definition:'{"key":"k-ro","title":"调研","workspace":"readonly"}'})).workspace).toBe('readonly');
  expect(getTaskSpec(makeTask({definition:'{"key":"k-direct","title":"原地改","workspace":"direct"}'})).workspace).toBe('direct');
  expect(getTaskSpec(makeTask({definition:'{"key":"k-wt","title":"隔离改","workspace":"worktree"}'})).workspace).toBe('worktree');
  expect(getTaskSpec(makeTask({definition:'{"key":"k-default","title":"默认"}'})).workspace).toBe('worktree');
  expect(getTaskSpec(makeTask({definition:'{"key":"k-bad","title":"非法","workspace":"sandbox"}'})).workspace).toBe('worktree');
  expect(getTaskSpec(makeTask({definition:'{not-json'})).workspace).toBe('worktree');

  const directSpec={key:'k-spec',title:'预解析',delivery:'',dependsOn:[],paths:[],reusePaths:[],workspace:'direct' as const};
  expect(getTaskSpec(makeTask({spec:directSpec}))).toBe(directSpec);
  const missingWsSpec={key:'k-spec-default',title:'缺省',delivery:'',dependsOn:[],paths:[],reusePaths:[]};
  expect(getTaskSpec(makeTask({spec:missingWsSpec})).workspace).toBe('worktree');
  const parsedSpec=getTaskSpec(makeTask({definition:'{"key":"k-clean","title":"清理","handoff":"legacy"}'}));
  expect('handoff' in parsedSpec).toBe(false);
  expect('handoff' in getTaskSpec(makeTask({definition:'{not-json'}))).toBe(false);
});

test('diffableTasksFor excludes readonly tasks and retains direct and worktree tasks',()=>{
  const root='/repo/diffable';
  const makeTask=(id:string,overrides:Partial<TaskRow>):TaskRow=>({
    id,requirement:'r1',plan_key:id,definition:'{"title":"'+id+'"}',enabled:1,ordinal:0,
    state:'artifact_ready',stage:'已完成',current_attempt:'a1',dir:root,artifact:null,error:null,
    ...overrides
  });
  const snap:RepoSnapshot={
    seq:1,stateHash:'hd1',
    repo:{root,branch:'main',head:'aaa',changes:[]},
    project:{root},spaces:[],messages:[],timeline:[],
    requirements:[{
      id:'r1',rev:1,goal:'Diff 过滤测试',state:'completed',executionState:'completed',
      plan:null,error:null,question:null,base:'aaa',branch:'main',candidate:null,dir:null
    }],
    tasks:[
      makeTask('t-ro-def',{ordinal:0,definition:'{"title":"只读调研","workspace":"readonly"}',dir:root,artifact:'sha-ro'}),
      makeTask('t-ro-spec',{ordinal:1,dir:root,spec:{key:'t-ro-spec',title:'只读验证',delivery:'',dependsOn:[],paths:[],reusePaths:[],workspace:'readonly'}}),
      makeTask('t-direct',{ordinal:3,definition:'{"title":"主工作区直改","workspace":"direct"}',dir:root,artifact:null}),
      makeTask('t-wt',{ordinal:2,definition:'{"title":"隔离工作区"}',dir:null,artifact:'sha-wt'}),
      makeTask('t-disabled',{ordinal:4,enabled:0,definition:'{"title":"已替换","workspace":"direct"}',dir:root}),
      makeTask('t-empty',{ordinal:5,definition:'{"title":"无产物","workspace":"direct"}',dir:null,artifact:null}),
      makeTask('t-other-req',{requirement:'r2',ordinal:0,definition:'{"title":"其他会话","workspace":"direct"}',dir:root})
    ]
  };
  const diffable=diffableTasksFor({snapshot:()=>snap,requirement:()=>'r1'});
  expect(diffable.map(t=>t.id)).toEqual(['t-wt','t-direct']);
});

test('sessionModeError enforces bidirectional idle rules and keeps historical task inspector open in native dialog',async()=>{
  const root='/repo/mode-switch';
  const makeReq=(id:string,overrides:Partial<Requirement>):Requirement=>({
    id,rev:1,goal:id,state:'draft',executionState:'draft',
    plan:null,error:null,question:null,base:'aaa',branch:'main',candidate:null,dir:null,
    ...overrides
  });
  const makeTask=(id:string,requirement:string,overrides:Partial<TaskRow>={}):TaskRow=>({
    id,requirement,plan_key:id,definition:'{"title":"'+id+'","workspace":"direct"}',enabled:1,ordinal:0,
    state:'artifact_ready',stage:'已完成',current_attempt:'a1',dir:root,artifact:null,error:null,
    ...overrides
  });

  let currentSnap:RepoSnapshot={
    seq:1,stateHash:'hm1',
    repo:{root,branch:'main',head:'aaa',changes:[]},
    project:{root},spaces:[],timeline:[],
    requirements:[
      makeReq('r-completed',{state:'completed',executionState:'completed',candidate:null}),
      makeReq('r-merged',{state:'merged',executionState:'merged',candidate:'cand-merged'}),
      makeReq('r-applied',{state:'applied',executionState:'applied',candidate:'cand-applied'}),
      makeReq('r-artifact',{state:'artifact_ready',executionState:'artifact_ready',candidate:'cand-open'}),
      makeReq('r-failed-cand',{state:'failed',executionState:'failed',candidate:'cand-fail'}),
      makeReq('r-failed-idle',{state:'failed',executionState:'failed',candidate:null}),
      makeReq('r-planning',{state:'planning',executionState:'draft',candidate:null}),
      makeReq('r-queued-analysis',{state:'draft',executionState:'draft',candidate:null}),
      makeReq('r-plan',{state:'ready',executionState:'draft',plan:'{"tasks":[]}',candidate:null}),
      makeReq('r-running-task',{state:'paused',executionState:'paused',candidate:null}),
      makeReq('r-disabled-running',{state:'stopped',executionState:'stopped',candidate:null}),
      makeReq('r-building',{state:'building',executionState:'building',candidateRun:'run-1'}),
      makeReq('r-no-tasks',{state:'draft',executionState:'draft',candidate:null})
    ],
    tasks:[
      makeTask('t-completed-ro','r-completed',{ordinal:0,definition:'{"title":"只读","workspace":"readonly"}'}),
      makeTask('t-completed-direct','r-completed',{ordinal:1,definition:'{"title":"直改","workspace":"direct"}'}),
      makeTask('t-merged','r-merged',{definition:'{"title":"已合并"}'}),
      makeTask('t-failed','r-failed-idle',{state:'failed'}),
      makeTask('t-waiting','r-running-task',{state:'waiting',enabled:1}),
      makeTask('t-disabled-run','r-disabled-running',{state:'running',enabled:0})
    ],
    messages:[
      {id:1,requirement:'r-queued-analysis',role:'user',content:'排队分析中',attachments:'[]',analysisState:'queued'}
    ]
  };

  const modePayloads:Record<string,unknown>[]=[];
  const request:RequestFn=async <T,>(route:string,rawBody:object)=>{
    const body=rawBody as Record<string,unknown>;
    if(route==='/projects' || route==='/projects/migrate')return [root] as T;
    if(route==='/open')return currentSnap as T;
    if(route==='/snapshot'){
      return {seq:currentSnap.seq,unchanged:true,stateHash:currentSnap.stateHash} as T;
    }
    if(route==='/coordinator' && body.action==='set-read-only'){
      modePayloads.push(body);
      const rid=String(body.requirement);
      const nextReadOnly=Boolean(body.readOnly);
      const nextSeq=currentSnap.seq+1;
      currentSnap={
        ...currentSnap,
        seq:nextSeq,
        stateHash:'hm'+nextSeq,
        requirements:currentSnap.requirements.map(r=>r.id===rid?{...r,rev:r.rev+1,readOnly:nextReadOnly}:r)
      };
      return {...currentSnap,requirement:rid} as T;
    }
    throw new Error('unexpected '+route);
  };
  const emptyKv={getItem:async()=>null,setItem:async()=>{},removeItem:async()=>{}};

  const alive=signal(true);
  let store!:ReturnType<typeof createRepoStore>;
  effect(()=>{
    if(alive())store=createRepoStore({request,storage:emptyKv});
  });

  try{
    await waitForState(()=>!!store.snapshots()[root]);

    // Idle completed session with historical tasks allows bidirectional switch and keeps inspector open.
    await store.selectRequirement(root,'r-completed');
    expect(store.sessionModeError(true)).toBe('');
    expect(store.sessionModeError(false)).toBe('');
    store.openInspector({kind:'tasks'});
    expect(store.activeInspector()).toEqual({kind:'tasks'});
    expect(await store.setSessionReadOnly(true)).toBe(true);
    expect(store.sessionReadOnly()).toBe(true);
    expect(store.hasSessionTasks()).toBe(true);
    expect(store.canInspectTasks()).toBe(true);
    expect(store.activeInspector()).toEqual({kind:'tasks'});
    store.openInspector({kind:'diff'});
    expect(store.activeInspector()).toEqual({kind:'diff'});
    expect(await store.setSessionReadOnly(false)).toBe(true);
    expect(store.sessionReadOnly()).toBe(false);

    // Delivered merged and applied sessions allow switching to native dialog even with candidate SHA.
    for(const rid of ['r-merged','r-applied']){
      await store.selectRequirement(root,rid);
      expect(store.sessionModeError(true)).toBe('');
      expect(store.sessionModeError(false)).toBe('');
    }
    await store.selectRequirement(root,'r-merged');
    expect(await store.setSessionReadOnly(true)).toBe(true);
    expect(store.sessionReadOnly()).toBe(true);
    expect(modePayloads.at(-1)).toMatchObject({requirement:'r-merged',action:'set-read-only',readOnly:true});

    // Undelivered candidate blocks switching into native dialog (true) but allows switching back (false).
    for(const rid of ['r-artifact','r-failed-cand']){
      await store.selectRequirement(root,rid);
      expect(store.sessionModeError(true)).toContain('未交付候选');
      expect(store.sessionModeError(false)).toBe('');
    }

    // Idle failed session without candidate and session with only disabled running tasks allow switching.
    for(const rid of ['r-failed-idle','r-disabled-running']){
      await store.selectRequirement(root,rid);
      expect(store.sessionModeError(true)).toBe('');
      expect(store.sessionModeError(false)).toBe('');
    }

    // Analyzing, pending plan, running/waiting enabled task, and building block both directions.
    for(const rid of ['r-planning','r-queued-analysis','r-plan','r-running-task','r-building']){
      await store.selectRequirement(root,rid);
      expect(store.sessionModeError(true).length).toBeGreaterThan(0);
      expect(store.sessionModeError(false).length).toBeGreaterThan(0);
    }

    // Session without historical tasks still closes task inspector when entering native dialog.
    await store.selectRequirement(root,'r-no-tasks');
    store.openInspector({kind:'tasks'});
    expect(store.activeInspector()).toEqual({kind:'tasks'});
    expect(await store.setSessionReadOnly(true)).toBe(true);
    expect(store.hasSessionTasks()).toBe(false);
    expect(store.canInspectTasks()).toBe(false);
    expect(store.activeInspector()).toBe(null);
    store.openInspector({kind:'tasks'});
    expect(store.activeInspector()).toBe(null);
    store.openInspector({kind:'source'});
    expect(store.activeInspector()).toEqual({kind:'source'});
  }finally{
    alive.set(false);
  }
});

test('diffTaskId ignores readonly and non-diffable explicit tasks and falls back to diffable task or candidate',()=>{
  const root='/repo/diff-fallback';
  const makeTask=(id:string,overrides:Partial<TaskRow>):TaskRow=>({
    id,requirement:'r1',plan_key:id,definition:'{"title":"'+id+'"}',enabled:1,ordinal:0,
    state:'artifact_ready',stage:'已完成',current_attempt:'a1',dir:root,artifact:null,error:null,
    ...overrides
  });
  const makeReq=(candidate:string|null):Requirement=>({
    id:'r1',rev:1,goal:'只读切 Diff 测试',state:candidate?'artifact_ready':'running',
    executionState:candidate?'artifact_ready':'running',
    plan:null,error:null,question:null,base:'aaa',branch:'main',candidate,dir:null
  });
  const runDiffTaskId=(tasks:TaskRow[],candidate:string|null,explicitTask?:string)=>{
    const req=makeReq(candidate);
    const snap:RepoSnapshot={
      seq:1,stateHash:'hf1',
      repo:{root,branch:'main',head:'aaa',changes:[]},
      project:{root},spaces:[],messages:[],timeline:[],
      requirements:[req],
      tasks
    };
    return diffTaskId({
      snapshot:()=>snap,
      requirement:()=>'r1',
      activeInspector:()=>explicitTask?{kind:'diff',task:explicitTask}:{kind:'diff'},
      selectedRequirement:()=>req
    });
  };

  const roTask=makeTask('t-ro',{ordinal:0,definition:'{"title":"只读调研","workspace":"readonly"}',dir:root,artifact:'sha-ro'});
  const directTask=makeTask('t-direct',{ordinal:1,definition:'{"title":"主工作区实现","workspace":"direct"}',dir:root});
  const runningWtTask=makeTask('t-wt-run',{ordinal:2,state:'running',definition:'{"title":"隔离实现","workspace":"worktree"}',dir:root+'/wt'});
  const disabledWtTask=makeTask('t-disabled',{ordinal:3,enabled:0,definition:'{"title":"已替换","workspace":"worktree"}',dir:root+'/old'});

  // Readonly + single direct task without candidate: falls back to the direct task instead of getting stuck on readonly.
  expect(runDiffTaskId([roTask,directTask],null,'t-ro')).toBe('t-direct');

  // Readonly + completed direct + running worktree without candidate: falls back to the running diffable task.
  expect(runDiffTaskId([roTask,directTask,runningWtTask],null,'t-ro')).toBe('t-wt-run');

  // Mixed session with candidate: explicit readonly task falls back to candidate (undefined).
  expect(runDiffTaskId([roTask,directTask,runningWtTask],'cand-1','t-ro')).toBe(undefined);

  // Explicit diffable task is preserved even when candidate exists.
  expect(runDiffTaskId([roTask,directTask,runningWtTask],'cand-1','t-direct')).toBe('t-direct');

  // Disabled/non-diffable explicit task is ignored and falls back properly.
  expect(runDiffTaskId([roTask,directTask,disabledWtTask],null,'t-disabled')).toBe('t-direct');

  // Only readonly tasks and no candidate: returns undefined rather than the readonly task id.
  expect(runDiffTaskId([roTask],null,'t-ro')).toBe(undefined);
});

test('inspectorEmptyHint distinguishes direct and worktree running states without unreachable branches',()=>{
  const makeTask=(overrides:Partial<TaskRow>):TaskRow=>({
    id:'t1',requirement:'r1',plan_key:'k1',definition:'{}',enabled:1,ordinal:0,
    state:'running',stage:'执行中',current_attempt:'a1',dir:'/repo/empty-hint',artifact:null,error:null,
    ...overrides
  });

  const directRunning=makeTask({definition:'{"title":"直改","workspace":"direct"}',state:'running'});
  const wtExplicitRunning=makeTask({definition:'{"title":"隔离","workspace":"worktree"}',state:'running'});
  const wtDefaultRunning=makeTask({definition:'{"title":"默认"}',state:'running'});
  const directWaiting=makeTask({definition:'{"title":"等待直改","workspace":"direct"}',state:'waiting'});

  expect(inspectorEmptyHint({kind:'diff',running:true,task:directRunning}))
    .toBe('任务正在主工作区运行。有改动后可逐文件审查，引用代码行或修改块。');
  expect(inspectorEmptyHint({kind:'diff',running:true,task:wtExplicitRunning}))
    .toBe('任务正在隔离工作区运行。有改动后可逐文件审查，引用代码行或修改块。');
  expect(inspectorEmptyHint({kind:'diff',running:true,task:wtDefaultRunning}))
    .toBe('任务正在隔离工作区运行。有改动后可逐文件审查，引用代码行或修改块。');
  expect(inspectorEmptyHint({kind:'diff',running:false,task:directWaiting}))
    .toBe('有改动后可逐文件审查，引用代码行或修改块。');
  expect(inspectorEmptyHint({kind:'diff',running:true}))
    .toBe('任务正在运行。有改动后可逐文件审查，引用代码行或修改块。');
  expect(inspectorEmptyHint({kind:'diff',running:false,task:makeTask({state:'artifact_ready'})}))
    .toBe('可切换到其他任务或候选查看改动。');
  expect(inspectorEmptyHint({kind:'diff',running:false,task:makeTask({state:'stopped'})}))
    .toBe('可切换到其他任务或重新执行。');
  expect(inspectorEmptyHint({kind:'diff',running:false,task:makeTask({state:'failed'})}))
    .toBe('可在任务详情查看异常原因。');
  expect(inspectorEmptyHint({kind:'diff',running:false,task:makeTask({state:'sleeping'})}))
    .toBe('任务正在休眠等待协作消息，唤醒继续执行后可查看代码改动。');
  expect(diffSelectedTaskEmptyStatus(makeTask({state:'sleeping'})))
    .toBe('所选任务休眠等待中，暂无代码改动');
});

test('board selectors filter kinds, resolve superseded pinned contracts, and compute attention',()=>{
  const makePost=(id:number,overrides:Partial<BoardPost>={}):BoardPost=>({
    id,
    requirement:'r1',
    rev:1,
    authorKind:'coordinator',
    authorTaskId:null,
    authorKey:'coordinator',
    kind:'notice',
    body:'帖子 '+id,
    mentions:[],
    replyTo:null,
    supersedes:null,
    pinned:false,
    createdAt:1000+id,
    ...overrides
  });
  const tasks:TaskRow[]=[
    {
      id:'t-api',requirement:'r1',plan_key:'api-server',
      definition:'{"key":"api-server","title":"后端接口"}',
      enabled:1,ordinal:0,state:'running',stage:'执行中',current_attempt:'a1',dir:'/repo/a',error:null
    },
    {
      id:'t-ui',requirement:'r1',plan_key:'ui-board',
      definition:'{"key":"ui-board","title":"前端公告板"}',
      enabled:1,ordinal:1,state:'sleeping',stage:'',current_attempt:'a2',dir:'/repo/b',error:null,
      view:{
        durationSum:1000,startedAt:100,endedAt:1100,stages:[],summary:'',latestReasoning:'',
        changedFiles:[],commands:[],failedCommandCount:0,liveChangeSeq:0,
        sleep:{reason:'等待接口字段定稿',waitFor:['api-server'],sincePostId:2},
        unreadMentions:1
      }
    }
  ];

  // Sleeping task helpers & inspector presentation
  expect(isTaskSleeping('sleeping')).toBe(true);
  expect(isTaskSleeping('running')).toBe(false);
  expect(isTaskActive('sleeping')).toBe(true);
  expect(isTaskActive('waiting')).toBe(true);
  expect(isTaskActive('running')).toBe(true);
  expect(isTaskActive('artifact_ready')).toBe(false);
  expect(taskActivity(tasks[1])).toBe('waiting');
  expect(taskTone('sleeping')).toBe('lead');
  expect(stageToneClass('sleeping')).toBe('text-lead-ink font-medium');
  expect(taskStage(tasks[1])).toBe('休眠等待中');
  expect(formatTaskSleepSummary(tasks[1])).toBe('等待 @api-server · 等待接口字段定稿');

  const runningReq:Requirement={
    id:'r1',rev:2,goal:'公告板测试',state:'running',executionState:'running',
    plan:null,error:null,question:null,base:'aaa',branch:'main',candidate:null,dir:null
  };
  expect(canWakeSleepingTask(tasks[1],runningReq)).toBe(true);
  expect(canWakeSleepingTask(tasks[1],{...runningReq,state:'paused',executionState:'paused'})).toBe(true);
  expect(canWakeSleepingTask(tasks[0],runningReq)).toBe(false);
  expect(canWakeSleepingTask(tasks[1],{...runningReq,readOnly:true})).toBe(false);
  expect(canWakeSleepingTask(tasks[1],{...runningReq,state:'merged',executionState:'merged'})).toBe(false);
  expect(canWakeSleepingTask(tasks[1],{...runningReq,handoffToPc:'pc-2'})).toBe(false);

  // Board post kinds, authors, pinned contracts, superseded chains, and filters
  const posts:BoardPost[]=[
    makePost(1,{kind:'contract',body:'接口契约 v1',pinned:true}),
    makePost(2,{kind:'contract',body:'接口契约 v2',pinned:true,supersedes:1}),
    makePost(3,{kind:'decision',body:'统一使用 camelCase',pinned:true}),
    makePost(4,{authorKind:'worker',authorTaskId:'t-api',authorKey:'api-server',kind:'handoff',body:'API 已完成'}),
    makePost(5,{authorKind:'worker',authorTaskId:'t-ui',authorKey:'ui-board',kind:'blocker',body:'缺少分页字段',mentions:['user']}),
    makePost(6,{authorKind:'system',authorKey:'system',kind:'notice',body:'[Watchdog L1 提醒] 请及时推进'}),
    makePost(7,{authorKind:'user',authorKey:'user',kind:'answer',body:'按 v2 字段处理',replyTo:5,mentions:['ui-board']})
  ];
  expect(boardPostKindLabel('contract')).toBe('契约');
  expect(boardPostKindLabel('blocker')).toBe('阻塞');
  expect(boardPostKindTone('blocker')).toBe('danger');
  expect(boardPostKindTone('contract')).toBe('primary');
  expect(boardPostKindTone('handoff')).toBe('success');
  expect(boardAuthorLabel(posts[3],tasks)).toBe('后端接口');
  expect(boardAuthorLabel(posts[0],tasks)).toBe('协调员');
  expect(boardAuthorLabel(posts[5],tasks)).toBe('系统');
  expect(boardAuthorLabel(posts[6],tasks)).toBe('你');

  expect(supersededBoardPostMap(posts).get(1)).toBe(2);
  expect(pinnedActiveBoardPosts(posts).map(p=>p.id)).toEqual([2,3]);
  expect(filterBoardPosts(posts,'all').map(p=>p.id)).toEqual([1,2,3,4,5,6,7]);
  expect(filterBoardPosts(posts,'contract').map(p=>p.id)).toEqual([1,2,3]);
  expect(filterBoardPosts(posts,'alert').map(p=>p.id)).toEqual([5,6]);
  expect(filterBoardPosts(posts,'handoff').map(p=>p.id)).toEqual([4]);

  // Human board control actions keep wake-task and exclude removed board-post/board-pin.
  expect(isControlAction('wake-task')).toBe(true);
  expect(isControlAction('board-post')).toBe(false);
  expect(isControlAction('board-pin')).toBe(false);

  // Session attention: @user mention before user reply vs after user reply
  const pendingMention=getSessionBoardAttention(runningReq,tasks,posts.slice(0,6));
  expect(pendingMention.hasAttention).toBe(true);
  expect(pendingMention.tone).toBe('warning');
  expect(pendingMention.badge).toBe('公告板 @你');
  expect(pendingMention.userMentions.map(p=>p.id)).toEqual([5]);

  const answeredMention=getSessionBoardAttention(runningReq,tasks,posts);
  expect(answeredMention.hasAttention).toBe(false);

  // Main-chat user message timestamp clears older @user posts, ignores non-user/other-session/non-positive/older messages, and re-alerts on newer @user posts
  const unresolvedPosts=posts.slice(0,6);
  const ignoredMessages:Pick<RepoMessage,'requirement'|'role'|'content'|'createdAt'>[]=[
    {requirement:'r2',role:'user',content:'其他会话回复',createdAt:2000},
    {requirement:'r1',role:'lead',content:'引用公告板 #5 协调员消息不应清除',createdAt:2000},
    {requirement:'r1',role:'user',content:'旧消息',createdAt:1005},
    {requirement:'r1',role:'user',content:'无效时间戳',createdAt:0},
    {requirement:'r1',role:'user',content:'空时间戳',createdAt:null}
  ];
  expect(getSessionBoardAttention(runningReq,tasks,unresolvedPosts,ignoredMessages).userMentions.map(p=>p.id)).toEqual([5]);

  const chatReplyMessages:Pick<RepoMessage,'requirement'|'role'|'content'|'createdAt'>[]=[
    {requirement:'r1',role:'user',content:'收到，按新分页方案处理',createdAt:1006}
  ];
  expect(getSessionBoardAttention(runningReq,tasks,unresolvedPosts,chatReplyMessages).hasAttention).toBe(false);

  const newerMentionPost=makePost(9,{
    authorKind:'worker',authorTaskId:'t-ui',authorKey:'ui-board',kind:'question',
    body:'新发现接口字段歧义，请确认',mentions:['user'],createdAt:1010
  });
  const reAlertAfterChat=getSessionBoardAttention(runningReq,tasks,[...unresolvedPosts,newerMentionPost],chatReplyMessages);
  expect(reAlertAfterChat.hasAttention).toBe(true);
  expect(reAlertAfterChat.badge).toBe('公告板 @你');
  expect(reAlertAfterChat.userMentions.map(p=>p.id)).toEqual([9]);

  // Explicit quote in a user message clears matching @user posts even without a newer createdAt (including post.createdAt=0)
  const zeroTsMention=makePost(10,{
    authorKind:'worker',authorTaskId:'t-ui',authorKey:'ui-board',kind:'blocker',
    body:'无时间戳阻塞帖',mentions:['user'],createdAt:0
  });
  expect(getSessionBoardAttention(runningReq,tasks,[zeroTsMention],chatReplyMessages).userMentions.map(p=>p.id)).toEqual([10]);
  const explicitQuoteMessages:Pick<RepoMessage,'requirement'|'role'|'content'|'createdAt'>[]=[
    {requirement:'r1',role:'user',content:'引用公告板 #5（前端公告板 · 阻塞）：\n> 缺少分页字段\n按分页对象返回',createdAt:null},
    {requirement:'r1',role:'user',content:'请基于公告板 #10（前端公告板 · 阻塞）的视觉截图返修：',createdAt:1000}
  ];
  expect(getSessionBoardAttention(runningReq,tasks,[...unresolvedPosts,zeroTsMention],explicitQuoteMessages).hasAttention).toBe(false);
  expect(getSessionBoardAttention(runningReq,tasks,[...unresolvedPosts,newerMentionPost,zeroTsMention],explicitQuoteMessages).userMentions.map(p=>p.id)).toEqual([9]);

  // Coordinator replyTo clears the targeted @user post while leaving non-coordinator replies and newer @user posts active
  const workerReply=makePost(8,{
    authorKind:'worker',authorTaskId:'t-api',authorKey:'api-server',kind:'answer',
    body:'子任务附议',replyTo:5,createdAt:1008
  });
  expect(getSessionBoardAttention(runningReq,tasks,[...unresolvedPosts,workerReply]).userMentions.map(p=>p.id)).toEqual([5]);
  const coordinatorReply=makePost(8,{
    authorKind:'coordinator',authorKey:'coordinator',kind:'answer',
    body:'已由协调员补充字段契约',replyTo:5,createdAt:1008
  });
  expect(getSessionBoardAttention(runningReq,tasks,[...unresolvedPosts,coordinatorReply]).hasAttention).toBe(false);
  expect(getSessionBoardAttention(runningReq,tasks,[...unresolvedPosts,coordinatorReply,newerMentionPost]).userMentions.map(p=>p.id)).toEqual([9]);

  // Watchdog L3 pause attention takes precedence with danger tone, and clears when session resumes
  const watchdogPost=makePost(8,{
    authorKind:'system',authorKey:'system',kind:'notice',
    body:'[Watchdog L3 暂停通知] Watchdog L3 已暂停会话：检测到任务互等环路，请人工介入处理。',
    mentions:['user']
  });
  const pausedReq:Requirement={
    ...runningReq,
    state:'paused',executionState:'paused',
    error:'Watchdog L3 已暂停会话：检测到任务互等环路，请人工介入处理。'
  };
  const wdAttention=getSessionBoardAttention(pausedReq,tasks,[...posts,watchdogPost]);
  expect(wdAttention.hasAttention).toBe(true);
  expect(wdAttention.watchdogPaused).toBe(true);
  expect(wdAttention.tone).toBe('danger');
  expect(wdAttention.badge).toBe('Watchdog 暂停');
  expect(wdAttention.watchdogPost?.id).toBe(8);

  const resumedAttention=getSessionBoardAttention(runningReq,tasks,[...posts,watchdogPost]);
  expect(resumedAttention.hasAttention).toBe(false);
  expect(resumedAttention.watchdogPaused).toBe(false);

  // Sleeping task waiting on user surfaces attention even without explicit @user post
  const waitUserTask:TaskRow={
    ...tasks[1],
    view:{...tasks[1].view!,sleep:{reason:'等待用户确认方案',waitFor:['user'],sincePostId:7}}
  };
  const sleepUserAttention=getSessionBoardAttention(runningReq,[tasks[0],waitUserTask],posts);
  expect(sleepUserAttention.hasAttention).toBe(true);
  expect(sleepUserAttention.badge).toBe('等待你回应');
  expect(sleepUserAttention.sleepingForUser.map(t=>t.id)).toEqual(['t-ui']);

  // Unresolved @user mention and sleepingForUser task can coexist on a non-watchdog session
  const coexistAttention=getSessionBoardAttention(runningReq,[tasks[0],waitUserTask],unresolvedPosts);
  expect(coexistAttention.hasAttention).toBe(true);
  expect(coexistAttention.watchdogPaused).toBe(false);
  expect(coexistAttention.badge).toBe('公告板 @你');
  expect(coexistAttention.userMentions.map(p=>p.id)).toEqual([5]);
  expect(coexistAttention.latestUserMention?.id).toBe(5);
  expect(coexistAttention.sleepingForUser.map(t=>t.id)).toEqual(['t-ui']);

  // Terminal / read-only / handed-off sessions suppress attention
  expect(getSessionBoardAttention({...pausedReq,readOnly:true},tasks,[...posts,watchdogPost]).hasAttention).toBe(false);
  expect(getSessionBoardAttention({...pausedReq,handoffToPc:'pc-2'},tasks,[...posts,watchdogPost]).hasAttention).toBe(false);
  expect(getSessionBoardAttention({...runningReq,state:'merged'},tasks,posts.slice(0,6)).hasAttention).toBe(false);
});

test('repoStore supports boardPosts incremental deltas, sleeping mode lock, wakeTask, and peerStore attention inbox',async()=>{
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
      },
      {
        id:'r-ro',rev:1,readOnly:true,goal:'只读会话',state:'draft',executionState:'draft',
        plan:null,error:null,question:null,base:'aaa',branch:'main',candidate:null,dir:null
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

    // Sleeping task blocks switching to native dialog, and Watchdog pause appears in both sessionAttention & peerStore attentionInbox.
    expect(store.sessionModeError(true)).toContain('休眠');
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

    // Read-only session rejects wakeTask.
    await store.selectRequirement(root,'r-ro');
    expect(await store.wakeTask('t-sleep')).toBe(false);
  }finally{
    alive.set(false);
  }
});

test('repoStore and peerStore.attentionInbox clear readonly @user reminders via main-chat replies, explicit quotes, and coordinator replyTo while preserving sleepingForUser and newer alerts',async()=>{
  const root='/repo/board-readonly-attention';
  const makePost=(id:number,overrides:Partial<BoardPost>={}):BoardPost=>({
    id,requirement:'r1',rev:1,authorKind:'worker',authorTaskId:'t-sleep',authorKey:'worker-a',
    kind:'blocker',body:'请确认字段 '+id,mentions:['user'],replyTo:null,supersedes:null,pinned:false,createdAt:2000+id,
    ...overrides
  });
  let currentSeq=1;
  let nextMsgId=1;
  let currentPosts:BoardPost[]=[makePost(1,{createdAt:2001})];
  let currentMessages:RepoMessage[]=[];
  let currentTasks:TaskRow[]=[{
    id:'t-sleep',requirement:'r1',plan_key:'worker-a',
    definition:'{"key":"worker-a","title":"休眠任务"}',
    enabled:1,ordinal:0,state:'sleeping',stage:'休眠等待中',current_attempt:'a1',dir:root+'/wt',error:null,
    view:{
      durationSum:500,startedAt:100,endedAt:600,stages:[],summary:'',latestReasoning:'',
      changedFiles:[],commands:[],failedCommandCount:0,liveChangeSeq:0,
      sleep:{reason:'等待用户确认方案',waitFor:['user'],sincePostId:1},
      unreadMentions:0
    }
  }];
  const baseReq:Requirement={
    id:'r1',rev:1,goal:'只读公告板提醒清除',state:'running',executionState:'running',
    plan:null,error:null,question:null,base:'aaa',branch:'main',candidate:null,dir:null
  };
  let nextChatTimestamp=2010;
  let pendingSnapshotPosts:BoardPost[]=[];

  const request:RequestFn=async <T,>(route:string,rawBody:object)=>{
    const body=rawBody as Record<string,unknown>;
    if(route==='/projects' || route==='/projects/migrate')return [root] as T;
    if(route==='/peers/list')return [] as T;
    if(route==='/open'){
      return {
        seq:currentSeq,stateHash:'hra'+currentSeq,
        repo:{root,branch:'main',head:'aaa',changes:[]},
        project:{root},spaces:[],timeline:[],
        requirements:[baseReq],tasks:currentTasks,messages:currentMessages,boardPosts:currentPosts
      } as T;
    }
    if(route==='/snapshot'){
      if(pendingSnapshotPosts.length){
        const deltaPosts=pendingSnapshotPosts;
        pendingSnapshotPosts=[];
        currentSeq++;
        currentPosts=[...currentPosts,...deltaPosts];
        return {delta:true,seq:currentSeq,stateHash:'hra'+currentSeq,requirement:'r1',boardPosts:deltaPosts} as T;
      }
      return {seq:currentSeq,unchanged:true,stateHash:'hra'+currentSeq} as T;
    }
    if(route==='/coordinator'){
      if(body.action==='discuss'){
        currentSeq++;
        const msg:RepoMessage={
          id:nextMsgId++,requirement:'r1',role:'user',content:String(body.text??''),
          attachments:'[]',createdAt:nextChatTimestamp
        };
        currentMessages=[...currentMessages,msg];
        return {delta:true,seq:currentSeq,stateHash:'hra'+currentSeq,requirement:'r1',messages:[msg]} as T;
      }
      if(body.action==='wake-task'){
        currentSeq++;
        currentTasks=currentTasks.map(t=>t.id===body.task?{
          ...t,state:'waiting',stage:'等待人工唤醒',
          view:{...t.view!,sleep:null}
        }:t);
        return {
          delta:true,seq:currentSeq,stateHash:'hra'+currentSeq,requirement:'r1',
          task:String(body.task),tasks:currentTasks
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

    // 1) Coexisting @user mention and sleepingForUser task surface both fields in sessionAttention and show in peerStore.attentionInbox.
    expect(store.sessionAttention().watchdogPaused).toBe(false);
    expect(store.sessionAttention().userMentions.map(p=>p.id)).toEqual([1]);
    expect(store.sessionAttention().sleepingForUser.map(t=>t.id)).toEqual(['t-sleep']);
    expect(peerStore.attentionInbox().some(item=>item.requirementId==='r1' && item.badge==='公告板 @你')).toBe(true);

    // 2) Quoting #1 in main chat clears userMentions immediately in repoStore & peerStore while sleepingForUser remains visible.
    nextChatTimestamp=2001;
    expect(await store.sendDiscussion('引用公告板 #1（休眠任务 · 阻塞）：\n请按新字段处理',[])).toBe(true);
    expect(store.sessionAttention().userMentions).toEqual([]);
    expect(store.sessionAttention().sleepingForUser.map(t=>t.id)).toEqual(['t-sleep']);
    expect(store.sessionAttention().badge).toBe('等待你回应');
    expect(peerStore.attentionInbox().some(item=>item.requirementId==='r1' && item.badge==='等待你回应')).toBe(true);

    // 3) Waking the sleeping task without note clears remaining attention across both stores.
    expect(await store.wakeTask('t-sleep')).toBe(true);
    expect(store.sessionAttention().hasAttention).toBe(false);
    expect(peerStore.attentionInbox().some(item=>item.requirementId==='r1')).toBe(false);

    // 4) A newer @user post re-triggers attention in both stores, and a coordinator replyTo clears it.
    pendingSnapshotPosts=[makePost(2,{createdAt:2020})];
    await store.refresh(root);
    expect(store.sessionAttention().userMentions.map(p=>p.id)).toEqual([2]);
    expect(peerStore.attentionInbox().some(item=>item.requirementId==='r1' && item.badge==='公告板 @你')).toBe(true);

    pendingSnapshotPosts=[makePost(3,{authorKind:'coordinator',authorTaskId:null,authorKey:'coordinator',kind:'answer',body:'协调员已回复',mentions:[],replyTo:2,createdAt:2025})];
    await store.refresh(root);
    expect(store.sessionAttention().hasAttention).toBe(false);
    expect(peerStore.attentionInbox().some(item=>item.requirementId==='r1')).toBe(false);

    // 5) Another newer @user post re-triggers attention, and a later plain main-chat reply clears it by timestamp.
    pendingSnapshotPosts=[makePost(4,{createdAt:2030})];
    await store.refresh(root);
    expect(store.sessionAttention().userMentions.map(p=>p.id)).toEqual([4]);
    expect(peerStore.attentionInbox().some(item=>item.requirementId==='r1' && item.badge==='公告板 @你')).toBe(true);

    nextChatTimestamp=2040;
    expect(await store.sendDiscussion('收到，继续推进',[])).toBe(true);
    expect(store.sessionAttention().hasAttention).toBe(false);
    expect(peerStore.attentionInbox().some(item=>item.requirementId==='r1')).toBe(false);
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
  expect(canRollbackDirectTask(currentTasks[0],{...currentReq,readOnly:true})).toBe(false);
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
    id:'r-native',rev:1,readOnly:true,goal:'原生硬打断测试',state:'planning',executionState:'draft',
    analysis:'att-1',analysisStartedAt:1000,plan:null,error:null,question:null,
    base:'aaa',branch:'main',candidate:null,dir:null,
    queuedMessages:[],interrupting:false
  };
  let orchReq:Requirement={
    id:'r-orch',rev:1,readOnly:false,goal:'编排模式对照',state:'planning',executionState:'draft',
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
        if((rid==='r-native' && nativeReq.state==='planning') || (rid==='r-orch' && orchReq.state==='planning')){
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
        const wasPlanning=nativeReq.state==='planning';
        nativeReq={
          ...nativeReq,
          state:'planning',
          interrupting:wasPlanning,
          queuedMessages:(nativeReq.queuedMessages??[]).filter(item=>item.id!==qid)
        };
        if(!wasPlanning){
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
    expect(store.sessionReadOnly()).toBe(true);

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
    expect(recorded.at(-1)).toMatchObject({action:'discuss',readOnly:true,text:'排队消息一'});
    expect('mode' in recorded.at(-1)!).toBe(false);
    expect(store.messages().length).toBe(1);
    expect(store.queuedMessages().map(q=>q.id)).toEqual([101]);

    // 2) Failed explicit mode='queue' send rolls back optimistic queue entry and reports composerError.
    failNextDiscuss=true;
    expect(await store.sendDiscussion('失败排队',[],undefined,'queue')).toBe(false);
    expect(recorded.at(-1)).toMatchObject({action:'discuss',readOnly:true,mode:'queue',text:'失败排队'});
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
    expect(recorded.at(-1)).toMatchObject({action:'discuss',readOnly:true,mode:'interrupt',text:'紧急修正'});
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

    // 7) Paused-after-stop queue blocks mode switch, supports delete and immediate promote without interrupting.
    seq++;
    nativeReq={
      ...nativeReq,
      state:'stopped',executionState:'stopped',interrupting:false,
      queuedMessages:[
        {id:104,content:'  暂停后\n  第一条  ',attachments:'[]',createdAt:5001},
        {id:105,content:'',attachments:'[{"name":"a.png","path":"repo-file:a"}]',createdAt:5002}
      ]
    };
    await store.refresh(root);
    expect(store.sessionModeError(false)).toContain('待发送队列');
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

    // 8) Orchestration mode shares queue & interrupt wire contract while planning.
    await store.selectRequirement(root,'r-orch');
    expect(store.sessionReadOnly()).toBe(false);
    expect(store.queuedMessages()).toEqual([]);

    deferNextDiscuss=true;
    const orchPromise=store.sendDiscussion('编排追问',[],undefined,'interrupt');
    await waitForState(()=>releaseDiscuss!==null);
    expect(store.discussing()).toBe(false);
    expect(store.interrupting()).toBe(true);
    releaseDiscuss!();
    releaseDiscuss=null;
    expect(await orchPromise).toBe(true);
    expect(recorded.at(-1)).toMatchObject({action:'discuss',readOnly:false,mode:'interrupt',text:'编排追问'});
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
