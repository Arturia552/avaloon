import {signal} from 'nsh';
import {expect,test} from 'nsh/test';
import type {RequestFn,RequestOptions} from '../../shared/request';
import {
  REPO_MEMORY_CATEGORIES,REPO_MEMORY_KINDS,REPO_MEMORY_ROUTES,REPO_MEMORY_TABS,
  boardPostKindToMemoryKind,buildRetroRuleDraft,createRepoMemoryStore,
  deriveMemoryTitleFromBoardPost,exportScopeForMemoryTab,formatMemoryTagsInput,
  matchesMemoryCategory,matchesMemorySearch,matchesMemoryTab,normalizeRepoMemory,
  parseMemoryTagsInput,repoMemoryAuthorLabel,repoMemoryKindLabel,repoMemoryKindTone,
  repoMemoryStatusLabel,repoMemoryStatusTone,sortRepoMemories,
  type RepoMemory,type RepoMemoryKind,type RepoMemoryStatus,type RetroRuleDraftSource
} from './repoMemoryStore';
import {applyIngestedSnapshotDelta} from './repoSnapshot';
import type {RepoSnapshot,RepoSnapshotDelta,StoreNoticeTone} from './repoTypes';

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
    calls,
    listenerCount:()=>listeners.size,
    emit:(topic:string)=>{for(const fn of [...listeners])fn(topic);}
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

test('memory metadata, category mapping, tag parsing, sorting, and normalization work cleanly',()=>{
  expect(REPO_MEMORY_TABS.map(t=>t.value)).toEqual(['active','proposed','archived']);
  expect(REPO_MEMORY_CATEGORIES.map(c=>c.value)).toEqual(['all','architecture','contract','pitfall','workflow']);

  // Every backend RepoMemoryKind maps to exactly one of the 4 filter categories.
  const fourCats=REPO_MEMORY_CATEGORIES.filter(c=>c.value!=='all');
  for(const kind of REPO_MEMORY_KINDS){
    const matched=fourCats.filter(c=>matchesMemoryCategory(kind,c.value));
    expect(matched.length).toBe(1);
    expect(matchesMemoryCategory(kind,'all')).toBe(true);
    expect(repoMemoryKindLabel(kind).length).toBeGreaterThan(0);
    expect(repoMemoryKindTone(kind)).toBeTruthy();
  }

  expect(repoMemoryStatusLabel('proposed')).toBe('待审核');
  expect(repoMemoryStatusTone('proposed')).toBe('warning');
  expect(repoMemoryStatusTone('active')).toBe('success');
  expect(repoMemoryStatusTone('archived')).toBe('muted');
  expect(repoMemoryAuthorLabel({authorKind:'user',authorKey:'user'})).toBe('你');
  expect(repoMemoryAuthorLabel({authorKind:'coordinator',authorKey:'coordinator'})).toBe('协调员');
  expect(repoMemoryAuthorLabel({authorKind:'system',authorKey:'system'})).toBe('系统');
  expect(repoMemoryAuthorLabel({authorKind:'worker',authorKey:'ui-task'})).toBe('ui-task');

  expect(matchesMemoryTab('active','active')).toBe(true);
  expect(matchesMemoryTab('proposed','proposed')).toBe(true);
  expect(matchesMemoryTab('archived','archived')).toBe(true);
  expect(matchesMemoryTab('superseded','archived')).toBe(true);
  expect(matchesMemoryTab('rejected','archived')).toBe(true);
  expect(matchesMemoryTab('active','archived')).toBe(false);

  expect(boardPostKindToMemoryKind('contract')).toBe('contract');
  expect(boardPostKindToMemoryKind('decision')).toBe('decision');
  expect(boardPostKindToMemoryKind('blocker')).toBe('pitfall');
  expect(boardPostKindToMemoryKind('handoff')).toBe('architecture');
  expect(boardPostKindToMemoryKind('answer')).toBe('architecture');
  expect(boardPostKindToMemoryKind('notice')).toBe('convention');

  expect(deriveMemoryTitleFromBoardPost({id:9,body:'\n##  接口统一 camelCase \n详细内容'})).toBe('接口统一 camelCase');
  expect(deriveMemoryTitleFromBoardPost({id:10,body:'   \n  '})).toBe('公告板记忆 #10');
  const longDerived=deriveMemoryTitleFromBoardPost({id:11,body:'a'.repeat(120)});
  expect(Array.from(longDerived).length).toBe(80);
  expect(longDerived.endsWith('...')).toBe(true);

  expect(parseMemoryTagsInput('#SQLite, api，API  #db; ##workflow')).toEqual(['sqlite','api','db','workflow']);
  expect(formatMemoryTagsInput(['sqlite','api'])).toBe('sqlite, api');
  expect(parseMemoryTagsInput(Array.from({length:24},(_,i)=>`tag-${i}`).join(' ')).length).toBe(16);

  expect(exportScopeForMemoryTab('active')).toBe('active_only');
  expect(exportScopeForMemoryTab('proposed')).toBe('active_and_proposed');
  expect(exportScopeForMemoryTab('archived')).toBe('all');

  const sorted=sortRepoMemories([
    makeMemory('m1',{pinned:false,updatedAt:5000}),
    makeMemory('m2',{pinned:true,updatedAt:1000}),
    makeMemory('m3',{pinned:true,updatedAt:3000}),
    makeMemory('m4',{pinned:false,updatedAt:5000,createdAt:9000})
  ]);
  expect(sorted.map(m=>m.id)).toEqual(['m3','m2','m4','m1']);

  expect(normalizeRepoMemory(null)).toBeNull();
  expect(normalizeRepoMemory({id:'x',root:'/r',kind:'invalid',status:'active',title:'t',body:'b'})).toBeNull();
  const normalized=normalizeRepoMemory({
    id:'m9',root:'/repo-a',kind:'contract',status:'proposed',
    title:'API',body:'Body',tags:['a',123,''],pinned:0,
    sourceSessionId:'s1',sourcePostId:42,supersedesId:'',
    authorKind:'coordinator',authorKey:'coordinator',createdAt:10,updatedAt:20
  });
  expect(normalized).toEqual({
    id:'m9',root:'/repo-a',kind:'contract',status:'proposed',
    title:'API',body:'Body',tags:['a'],pinned:false,
    sourceSessionId:'s1',sourcePostId:42,supersedesId:null,
    authorKind:'coordinator',authorKey:'coordinator',createdAt:10,updatedAt:20
  });

  const searchable=makeMemory('m-s',{
    title:'移动端布局约定',
    body:'使用 surface="canvas"',
    tags:['mobile'],
    authorKind:'coordinator',
    authorKey:'coordinator',
    sourceSessionId:'sess-42',
    sourcePostId:77
  });
  expect(matchesMemorySearch(searchable,'canvas')).toBe(true);
  expect(matchesMemorySearch(searchable,'#mobile')).toBe(true);
  expect(matchesMemorySearch(searchable,'#77')).toBe(true);
  expect(matchesMemorySearch(searchable,'sess-42')).toBe(true);
  expect(matchesMemorySearch(searchable,'不存在')).toBe(false);
});

test('buildRetroRuleDraft derives pitfall vs workflow rule drafts from retrospective data',()=>{
  const failedRetro:RetroRuleDraftSource={
    id:'req-fail',
    title:'修复 SQLite 迁移锁定',
    state:'failed',
    error:'database is locked',
    metrics:{
      wallMs:45_000,taskCount:2,succeededTasks:1,failedTasks:1,retryCount:2,
      commandCount:8,failedCommandCount:1,conflictCount:1
    },
    spans:[
      {
        label:'迁移测试',state:'failed',durationMs:12_000,critical:true,
        failure:{phase:'test',firstFailedCase:'migrate_v130',lastObservedState:'locked'}
      }
    ],
    slowCommands:[{owner:'worker',command:'cargo test',durationMs:10_000}],
    failedCommands:[{owner:'worker',command:'cargo test migrate_v130',durationMs:3000,error:'SQLITE_BUSY'}]
  };
  const pitfallDraft=buildRetroRuleDraft(failedRetro);
  expect(pitfallDraft.kind).toBe('pitfall');
  expect(pitfallDraft.title).toContain('修复 SQLite 迁移锁定');
  expect(pitfallDraft.sourceSessionId).toBe('req-fail');
  expect(pitfallDraft.tags).toEqual(['retrospective','failure','conflict']);
  expect(pitfallDraft.body).toContain('migrate_v130');
  expect(pitfallDraft.body).toContain('SQLITE_BUSY');

  const cleanRetro:RetroRuleDraftSource={
    id:'req-ok',
    title:'优化列表渲染性能',
    state:'merged',
    metrics:{
      wallMs:12_000,taskCount:1,succeededTasks:1,failedTasks:0,retryCount:0,
      commandCount:2,failedCommandCount:0,conflictCount:0
    },
    spans:[{label:'渲染优化',state:'artifact_ready',durationMs:8000,critical:true,decisions:['避免每帧重算布局']}],
    slowCommands:[{owner:'ui',command:'tsc --noEmit',durationMs:4000}],
    failedCommands:[]
  };
  const workflowDraft=buildRetroRuleDraft(cleanRetro);
  expect(workflowDraft.kind).toBe('workflow');
  expect(workflowDraft.tags).toEqual(['retrospective']);
  expect(workflowDraft.body).toContain('避免每帧重算布局');
  expect(workflowDraft.body).toContain('tsc --noEmit');
});

test('createRepoMemoryStore covers tabs, 4 categories, CRUD, proposals, supersede, promote, export, and subscriptions',async()=>{
  const rootSig=signal('/repo-a');
  const openSig=signal(false);
  const offlineSig=signal(false);
  const readOnlySig=signal(false);
  const toasts:Array<{message:string;tone?:StoreNoticeTone}>=[];
  const mutatedRoots:string[]=[];

  let db:RepoMemory[]=[
    makeMemory('m1',{kind:'architecture',status:'active',pinned:true,title:'STRICT SQLite',updatedAt:3000}),
    makeMemory('m2',{kind:'decision',status:'active',pinned:false,title:'使用分段筛选',updatedAt:2500}),
    makeMemory('m3',{kind:'contract',status:'active',pinned:false,title:'camelCase 字段',updatedAt:2000}),
    makeMemory('m4',{kind:'pitfall',status:'proposed',pinned:false,title:'避免锁内 IO',authorKind:'coordinator',authorKey:'coordinator',updatedAt:4000}),
    makeMemory('m5',{kind:'workflow',status:'archived',pinned:false,title:'旧发布流程',updatedAt:1000})
  ];

  let nextCreatedId=0;
  const mock=createMockRequest((route,body)=>{
    if(route===REPO_MEMORY_ROUTES.list){
      return db.filter(m=>m.root===body.root);
    }
    if(route===REPO_MEMORY_ROUTES.create){
      nextCreatedId++;
      const created=makeMemory(nextCreatedId===1?'m-new':`m-new-${nextCreatedId}`,{
        root:String(body.root),
        kind:body.kind as RepoMemoryKind,
        status:(body.status as RepoMemoryStatus|undefined)??'active',
        title:String(body.title),
        body:String(body.body),
        tags:Array.isArray(body.tags)?body.tags as string[]:[],
        pinned:Boolean(body.pinned),
        sourceSessionId:typeof body.sourceSessionId==='string'?body.sourceSessionId:null,
        updatedAt:5000+nextCreatedId
      });
      db=[...db,created];
      return created;
    }
    if(route===REPO_MEMORY_ROUTES.update){
      const target=db.find(m=>m.id===body.id)!;
      const updated:RepoMemory={
        ...target,
        ...(body.kind!==undefined?{kind:body.kind as RepoMemoryKind}:{}),
        ...(body.title!==undefined?{title:String(body.title)}:{}),
        ...(body.body!==undefined?{body:String(body.body)}:{}),
        ...(body.tags!==undefined?{tags:body.tags as string[]}:{}),
        updatedAt:5100
      };
      db=db.map(m=>m.id===updated.id?updated:m);
      return updated;
    }
    if(route===REPO_MEMORY_ROUTES.pin){
      const target=db.find(m=>m.id===body.id)!;
      const updated:RepoMemory={...target,pinned:Boolean(body.pinned),updatedAt:5200};
      db=db.map(m=>m.id===updated.id?updated:m);
      return updated;
    }
    if(route===REPO_MEMORY_ROUTES.setStatus){
      const target=db.find(m=>m.id===body.id)!;
      const nextStatus=body.status as RepoMemoryStatus;
      const updated:RepoMemory={
        ...target,
        status:nextStatus,
        pinned:nextStatus==='active'?target.pinned:false,
        updatedAt:5300
      };
      db=db.map(m=>m.id===updated.id?updated:m);
      return updated;
    }
    if(route===REPO_MEMORY_ROUTES.supersede){
      const target=db.find(m=>m.id===body.id)!;
      const superseded:RepoMemory={...target,status:'superseded',pinned:false,updatedAt:5400};
      const replacement=makeMemory('m-v2',{
        root:target.root,
        kind:(body.kind as RepoMemoryKind|undefined)??target.kind,
        status:'active',
        title:String(body.title),
        body:String(body.body),
        tags:Array.isArray(body.tags)?body.tags as string[]:target.tags,
        pinned:typeof body.pinned==='boolean'?body.pinned:target.pinned,
        supersedesId:target.id,
        updatedAt:5401
      });
      db=[...db.map(m=>m.id===superseded.id?superseded:m),replacement];
      return {superseded,replacement};
    }
    if(route===REPO_MEMORY_ROUTES.promoteBoardPost){
      const promoted=makeMemory('m-promoted',{
        root:String(body.root),
        kind:(body.kind as RepoMemoryKind|undefined)??'contract',
        status:'active',
        title:String(body.title??'公告板契约'),
        body:String(body.body??'契约正文'),
        tags:Array.isArray(body.tags)?body.tags as string[]:[],
        pinned:Boolean(body.pinned),
        sourceSessionId:String(body.requirement),
        sourcePostId:Number(body.postId),
        updatedAt:5500
      });
      db=[...db,promoted];
      return promoted;
    }
    if(route===REPO_MEMORY_ROUTES.exportMarkdown){
      return {markdown:`# 仓库记忆 (${String(body.scope)})`};
    }
    throw new Error('unexpected route '+route);
  });

  const store=createRepoMemoryStore({
    request:()=>mock.request,
    root:()=>rootSig(),
    open:()=>openSig(),
    offline:()=>offlineSig(),
    readOnly:()=>readOnlySig(),
    notify:(message,tone)=>{toasts.push({message,tone});},
    onMutated:r=>{mutatedRoots.push(r);}
  });

  // Closed initially: does not fetch until opened.
  await flush(20);
  expect(mock.calls.length).toBe(0);

  // Open dialog -> auto-loads.
  openSig.set(true);
  await waitFor(()=>store.items().length===5);
  expect(store.tabCounts()).toEqual({active:3,proposed:1,archived:1});
  expect(store.pendingCount()).toBe(1);
  expect(store.activeCount()).toBe(3);

  // 4-category counts on active tab: architecture(2: architecture+decision), contract(1), pitfall(0), workflow(0).
  expect(store.categoryCounts()).toEqual({all:3,architecture:2,contract:1,pitfall:0,workflow:0});
  store.category.set('architecture');
  expect(store.filteredItems().map(m=>m.id)).toEqual(['m1','m2']);
  store.pinnedOnly.set(true);
  expect(store.filteredItems().map(m=>m.id)).toEqual(['m1']);
  store.resetFilters();
  expect(store.filteredItems().map(m=>m.id)).toEqual(['m1','m2','m3']);

  // Create memory.
  const created=await store.createMemory({
    kind:'convention',title:'使用纯连字符',body:'避免装饰符号',tags:['style'],pinned:false
  });
  expect(created?.id).toBe('m-new');
  expect(store.activeCount()).toBe(4);
  expect(mutatedRoots.at(-1)).toBe('/repo-a');

  // Update & pin memory.
  const updated=await store.updateMemory('m-new',{title:'使用纯连字符与直引号'});
  expect(updated?.title).toBe('使用纯连字符与直引号');
  const pinned=await store.setPinned('m-new',true);
  expect(pinned?.pinned).toBe(true);
  expect(store.filteredItems()[0].id).toBe('m-new');

  // Accept and reject coordinator proposals -> update pending/active/archived counts.
  const proposed2=await store.createMemory({
    kind:'pitfall',status:'proposed',title:'待忽略提议',body:'次要建议'
  });
  expect(proposed2).not.toBeNull();
  store.tab.set('proposed');
  expect(store.filteredItems().map(m=>m.id)).toContain('m4');
  const accepted=await store.acceptProposal('m4');
  expect(accepted?.status).toBe('active');
  const rejected=await store.rejectProposal(proposed2!.id);
  expect(rejected?.status).toBe('rejected');
  expect(store.pendingCount()).toBe(0);
  expect(store.filteredItems()).toEqual([]);

  // Archive & restore memory.
  const archived=await store.archiveMemory('m3');
  expect(archived?.status).toBe('archived');
  store.tab.set('archived');
  expect(store.filteredItems().map(m=>m.id)).toContain('m3');
  expect(store.filteredItems().map(m=>m.id)).toContain(proposed2!.id);
  const restored=await store.restoreMemory('m3');
  expect(restored?.status).toBe('active');

  // Supersede active memory -> links replacement and moves target to superseded (archived tab).
  const sup=await store.supersedeMemory('m1',{title:'STRICT SQLite v2',body:'附带外键索引'});
  expect(sup?.superseded.status).toBe('superseded');
  expect(sup?.superseded.pinned).toBe(false);
  expect(sup?.replacement.supersedesId).toBe('m1');
  expect(sup?.replacement.pinned).toBe(true);
  expect(store.supersededByMap().get('m1')?.id).toBe('m-v2');

  // Promote board post preserves provenance.
  const promoted=await store.promoteBoardPost({
    requirement:'s-1',postId:88,kind:'contract',title:'契约 #88',body:'正文',pinned:true
  });
  expect(promoted?.sourceSessionId).toBe('s-1');
  expect(promoted?.sourcePostId).toBe(88);

  // Export markdown calls /memory/export-markdown with requested scope.
  const md=await store.exportMarkdown('active_only');
  expect(md).toBe('# 仓库记忆 (active_only)');

  // Subscription refreshes when matching repo topic arrives while open.
  const listCallsBeforePush=mock.calls.filter(c=>c.route===REPO_MEMORY_ROUTES.list).length;
  mock.emit('/other-repo');
  await flush(15);
  expect(mock.calls.filter(c=>c.route===REPO_MEMORY_ROUTES.list).length).toBe(listCallsBeforePush);

  mock.emit('/repo-a');
  await waitFor(()=>mock.calls.filter(c=>c.route===REPO_MEMORY_ROUTES.list).length===listCallsBeforePush+1);

  // Offline / readOnly guard blocks mutations without sending RPC.
  const callsBeforeOffline=mock.calls.length;
  offlineSig.set(true);
  expect(store.canMutate()).toBe(false);
  expect(await store.createMemory({kind:'workflow',title:'x',body:'y'})).toBeNull();
  expect(mock.calls.length).toBe(callsBeforeOffline);
  expect(toasts.at(-1)?.tone).toBe('warning');

  const listCallsBeforeReconnect=mock.calls.filter(c=>c.route===REPO_MEMORY_ROUTES.list).length;
  const statusCallsBeforeReadOnly=mock.calls.filter(c=>c.route===REPO_MEMORY_ROUTES.setStatus).length;
  offlineSig.set(false);
  readOnlySig.set(true);
  expect(store.canMutate()).toBe(false);
  expect(await store.rejectProposal('m4')).toBeNull();
  expect(mock.calls.filter(c=>c.route===REPO_MEMORY_ROUTES.setStatus).length).toBe(statusCallsBeforeReadOnly);
  await waitFor(()=>mock.calls.filter(c=>c.route===REPO_MEMORY_ROUTES.list).length===listCallsBeforeReconnect+1);

  store.dispose();
});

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

test('applyIngestedSnapshotDelta preserves and updates pendingMemoryCount and activeMemoryCount',()=>{
  const base:RepoSnapshot={
    seq:1,
    stateHash:'h1',
    repo:{root:'/repo-a',branch:'main',head:'abc',changes:[]},
    project:{root:'/repo-a'},
    spaces:[],
    requirements:[],
    tasks:[],
    messages:[],
    timeline:[],
    boardPosts:[],
    pendingMemoryCount:2,
    activeMemoryCount:5
  };
  const ingest={
    kind:'updated' as const,
    seq:2,
    stateHash:'h2',
    messagesChanged:false,
    canTrackDelta:false,
    updated:[],
    attachmentsChanged:[],
    cursor:0,
    timelineChanged:false,
    afterTimeline:0,
    boardPostsChanged:false,
    afterBoardPost:0,
    updatedMessages:[],
    appendedMessages:[]
  };

  // Delta omitting counts preserves prior values.
  const keepDelta:RepoSnapshotDelta={delta:true,seq:2,stateHash:'h2'};
  const kept=applyIngestedSnapshotDelta(base,true,keepDelta,ingest,()=>null);
  expect(kept?.pendingMemoryCount).toBe(2);
  expect(kept?.activeMemoryCount).toBe(5);

  // Delta carrying updated counts (including 0) replaces prior values.
  const updateDelta:RepoSnapshotDelta={
    delta:true,seq:3,stateHash:'h3',pendingMemoryCount:0,activeMemoryCount:7
  };
  const updated=applyIngestedSnapshotDelta(kept,true,updateDelta,{...ingest,seq:3,stateHash:'h3'},()=>null);
  expect(updated?.pendingMemoryCount).toBe(0);
  expect(updated?.activeMemoryCount).toBe(7);
});
