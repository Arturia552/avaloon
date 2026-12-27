import {expect,test} from 'nsh/test';
import {
  FederationSnapshotStore,
  MobileNative,
  SnapshotEngine
} from 'workbench-mobile-native';
import {registerNativeEngines} from '../shared/nativeEngines';
import {OfflineCache} from './offlineCache';

registerNativeEngines({FederationSnapshotStore,SnapshotEngine});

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
