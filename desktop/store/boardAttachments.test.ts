import {effect,signal} from 'nsh';
import {expect,test} from 'nsh/test';
import {FederationSnapshotStore,SnapshotEngine} from 'workbench-native';
import {registerNativeEngines} from '../../shared/nativeEngines';
import type {RequestFn} from '../../shared/request';
import {
  applyRepoSnapshotResponse,createRepoStore,
  type BoardPost,type BoardPostAttachment,type RepoSnapshot
} from './repoStore';

registerNativeEngines({FederationSnapshotStore,SnapshotEngine});

// Minimal valid 1x1 PNG encoded in base64 for image sniffing tests.
const SAMPLE_PNG_BASE64='iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+X2dIAAAAASUVORK5CYII=';
const SAMPLE_PNG_DATA_URL=`data:image/png;base64,${SAMPLE_PNG_BASE64}`;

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

function makePost(id:number,overrides:Partial<BoardPost>={}):BoardPost{
  return {
    id,
    requirement:'r1',
    rev:2,
    authorKind:'worker',
    authorTaskId:'t-ui',
    authorKey:'ui-task',
    kind:'handoff',
    body:`帖子正文 ${id}`,
    mentions:[],
    replyTo:null,
    supersedes:null,
    pinned:false,
    createdAt:1000+id,
    attachments:[],
    ...overrides
  };
}

function makeImg(id:string,name='shot.png',bytes=2048):BoardPostAttachment{
  return {path:`board-file:${id}`,name,mime:'image/png',bytes};
}

test('repoStore wires BoardPost.attachments, board-file preload & full preview, and quotePost into chat draft',async()=>{
  const root='/repo/visual-loop';
  const seq=1;
  const posts:BoardPost[]=[
    makePost(1,{
      rev:2,
      kind:'handoff',
      body:'登录页暗色模式验收截图',
      attachments:[makeImg('bf-init','dark-login.png',3456)]
    })
  ];
  const baseSnap:RepoSnapshot={
    seq:1,stateHash:'hv1',
    repo:{root,branch:'main',head:'aaa',changes:[]},
    project:{root},spaces:[],timeline:[],messages:[],
    requirements:[{
      id:'r1',rev:2,goal:'暗色模式视觉验收',state:'artifact_ready',executionState:'artifact_ready',
      plan:null,error:null,question:null,base:'aaa',branch:'main',candidate:'cand-1',dir:null
    }],
    tasks:[],
    boardPosts:posts
  };

  // SnapshotEngine delta preserves BoardPost.attachments.
  const deltaApplied=applyRepoSnapshotResponse(baseSnap,{
    delta:true,seq:2,stateHash:'hv1',
    boardPosts:[makePost(2,{rev:2,body:'新增对比图',attachments:[makeImg('bf-2','compare.png',1024)]})]
  });
  expect(deltaApplied.boardPosts?.map(p=>p.attachments?.map(a=>a.path))).toEqual([
    ['board-file:bf-init'],
    ['board-file:bf-2']
  ]);

  const request:RequestFn=async <T,>(route:string)=>{
    if(route==='/projects' || route==='/projects/migrate')return [root] as T;
    if(route==='/open')return {...baseSnap,seq,boardPosts:posts} as T;
    if(route==='/snapshot')return {seq,unchanged:true,stateHash:'hv1'} as T;
    if(route==='/attachments/preview'){
      return {mime:'image/png',dataUrl:SAMPLE_PNG_DATA_URL} as T;
    }
    if(route==='/attachments/paste'){
      return {
        found:true,
        path:'/tmp/pasted-images/rework.png',
        name:'rework.png',
        mime:'image/png',
        dataUrl:'data:image/png;base64,rework-thumb'
      } as T;
    }
    throw new Error('unexpected '+route);
  };
  const emptyKv={getItem:async()=>null,setItem:async()=>{},removeItem:async()=>{}};

  const alive=signal(true);
  let store!:ReturnType<typeof createRepoStore>;
  let mobileStore!:ReturnType<typeof createRepoStore>;
  effect(()=>{
    if(!alive())return;
    store=createRepoStore({request,storage:emptyKv});
    mobileStore=createRepoStore({request,storage:emptyKv,mobile:true});
  });

  try{
    await waitFor(()=>!!store.snapshots()[root]);
    await store.selectRequirement(root,'r1');

    // Auto-preload fetches board-file:bf-init thumbnail for the active session.
    await waitFor(()=>!!store.boardAttachments.previews()['board-file:bf-init']);
    expect(store.boardAttachments.previews()['board-file:bf-init']).toBe(SAMPLE_PNG_DATA_URL);

    // loadFullImagePreview supports board-file: on both desktop and mobile stores.
    expect(await store.loadFullImagePreview('board-file:bf-init')).toBe(SAMPLE_PNG_DATA_URL);
    expect(await mobileStore.loadFullImagePreview('board-file:bf-init')).toBe(SAMPLE_PNG_DATA_URL);

    // Quoting a visual post appends to existing draft without clobbering user text and attaches staged image.
    store.setDraftValue('优先调整暗色模式边框',true);
    expect(await store.boardAttachments.quotePost(store.boardPosts()[0],{mode:'rework'})).toBe(true);
    expect(store.draftValue()).toContain('优先调整暗色模式边框');
    expect(store.draftValue()).toContain('请基于公告板 #1（ui-task · 交接）的视觉截图返修：');
    expect(store.draftAttachments()).toEqual(['/tmp/pasted-images/rework.png']);
    expect(store.imagePreviews()['/tmp/pasted-images/rework.png']).toBe('data:image/png;base64,rework-thumb');
  }finally{
    alive.set(false);
  }
});
