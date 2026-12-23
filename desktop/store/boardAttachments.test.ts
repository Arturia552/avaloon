import {effect,signal} from 'nsh';
import {expect,test} from 'nsh/test';
import {FederationSnapshotStore,SnapshotEngine} from 'workbench-native';
import {registerNativeEngines} from '../../shared/nativeEngines';
import type {RequestFn} from '../../shared/request';
import {
  canonicalAttachmentPath,canonicalBoardFilePath,
  createBoardAttachmentController,formatAttachmentSize,formatBoardPostQuote,
  isBoardFilePath,isReusableBoardFile,isReusableSessionFile,
  parseBoardFileRef
} from './boardAttachments';
import {
  applyRepoSnapshotResponse,createRepoStore,extractCandidateVisualEvidence,filterBoardPosts,
  getBoardPostAttachments,getBoardPostImages,hasBoardPostAttachments,hasBoardPostImages,
  isBoardImageAttachment,matchesBoardFilter,
  type BoardPost,type BoardPostAttachment,type RepoSnapshot,type Requirement,type StoreNoticeTone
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

function makeFile(id:string,name='report.log',bytes=512):BoardPostAttachment{
  return {path:`board-file:${id}`,name,mime:'text/plain',bytes};
}

test('board-file path helpers, size formatting, and quote formatting handle all attachment forms',()=>{
  expect(isBoardFilePath('board-file:bf1')).toBe(true);
  expect(isBoardFilePath('repo-file:rf1')).toBe(false);
  expect(isReusableBoardFile('board-file:bf1')).toBe(true);
  expect(isReusableBoardFile('board-file:')).toBe(false);
  expect(isReusableSessionFile('board-file:bf1')).toBe(true);
  expect(isReusableSessionFile('repo-file:rf1')).toBe(true);
  expect(isReusableSessionFile('repo-file:legacy/1/0')).toBe(false);

  expect(parseBoardFileRef('board-file:bf1')).toEqual({
    id:'bf1',
    canonicalPath:'board-file:bf1',
    bytes:0,
    name:'board-file:bf1',
    isImage:false
  });
  expect(parseBoardFileRef('board-file:bf2/4096/ui.png')).toEqual({
    id:'bf2',
    canonicalPath:'board-file:bf2',
    bytes:4096,
    name:'ui.png',
    isImage:true
  });
  expect(parseBoardFileRef('board-file:bf3/1024:img/capture')).toEqual({
    id:'bf3',
    canonicalPath:'board-file:bf3',
    bytes:1024,
    name:'capture',
    isImage:true
  });

  expect(canonicalBoardFilePath('board-file:bf2/4096/ui.png')).toBe('board-file:bf2');
  expect(canonicalAttachmentPath('board-file:bf2/4096/ui.png')).toBe('board-file:bf2');
  expect(canonicalAttachmentPath('repo-file:rf9/100/a.png')).toBe('repo-file:rf9');

  expect(formatAttachmentSize(512)).toBe('512 B');
  expect(formatAttachmentSize(2048)).toBe('2.0 KB');
  expect(formatAttachmentSize(2*1024*1024)).toBe('2.0 MB');

  const post=makePost(12,{
    body:'移动端 375px 下主按钮换行错位\n\n\n请检查 padding 与间距',
    attachments:[makeImg('f1','mobile.png'),makeFile('f2','layout.log')]
  });
  const refQuote=formatBoardPostQuote(post,{authorName:'前端实现',mode:'reference'});
  expect(refQuote).toContain('引用公告板 #12（前端实现 · 交接）：');
  expect(refQuote).toContain('> 移动端 375px 下主按钮换行错位');
  expect(refQuote).toContain('关联附件：layout.log');

  const reworkQuote=formatBoardPostQuote(post,{authorName:'前端实现',mode:'rework',excerptChars:12});
  expect(reworkQuote).toContain('请基于公告板 #12（前端实现 · 交接）的视觉截图返修：');
  expect(reworkQuote).toContain('…');
});

test('visual filter and extractCandidateVisualEvidence isolate current rev non-superseded image posts',()=>{
  const req:Requirement={
    id:'r1',rev:3,goal:'视觉验证闭环',state:'artifact_ready',executionState:'artifact_ready',
    plan:null,error:null,question:null,base:'aaa',branch:'main',candidate:'cand-3',dir:null
  };
  const posts:BoardPost[]=[
    // Older rev image post: should match visual filter, but excluded from rev 3 visual evidence.
    makePost(1,{rev:2,attachments:[makeImg('old-rev','old.png')]}),
    // Current rev image post, later superseded by #4: excluded from visual evidence.
    makePost(2,{rev:3,attachments:[makeImg('superseded-img','v1.png')]}),
    // Current rev text-only attachment post: matches visual/attachment filter, excluded from image evidence.
    makePost(3,{rev:3,attachments:[makeFile('txt-only','verify.log')]}),
    // Current rev post superseding #2 with two images + one text file.
    makePost(4,{rev:3,supersedes:2,attachments:[makeImg('cur-a','desktop.png'),makeFile('cur-txt','note.md'),makeImg('cur-b','mobile.png')]}),
    // Newer current rev image post (should appear first in evidence strip).
    makePost(5,{rev:3,kind:'status',attachments:[makeImg('cur-c','dark-mode.png')]}),
    // Another requirement's post: ignored by extractCandidateVisualEvidence.
    makePost(6,{requirement:'r2',rev:3,attachments:[makeImg('other-req','other.png')]}),
    // Plain text post without attachments.
    makePost(7,{rev:3,attachments:[]})
  ];

  expect(isBoardImageAttachment(makeImg('x','a.png'))).toBe(true);
  expect(isBoardImageAttachment({name:'no-ext',mime:'image/webp'})).toBe(true);
  expect(isBoardImageAttachment(makeFile('x','a.txt'))).toBe(false);
  expect(getBoardPostAttachments(posts[6])).toEqual([]);
  expect(hasBoardPostAttachments(posts[2])).toBe(true);
  expect(hasBoardPostImages(posts[2])).toBe(false);
  expect(getBoardPostImages(posts[3]).map(a=>a.path)).toEqual(['board-file:cur-a','board-file:cur-b']);

  expect(matchesBoardFilter(posts[2],'visual')).toBe(true);
  expect(matchesBoardFilter(posts[6],'visual')).toBe(false);
  expect(filterBoardPosts(posts.slice(0,5),'visual').map(p=>p.id)).toEqual([1,2,3,4,5]);

  const evidence=extractCandidateVisualEvidence(req,posts);
  expect(evidence.rev).toBe(3);
  expect(evidence.posts.map(p=>p.id)).toEqual([5,4]);
  expect(evidence.items.map(i=>[i.post.id,i.attachment.path,i.attachmentIndex])).toEqual([
    [5,'board-file:cur-c',0],
    [4,'board-file:cur-a',0],
    [4,'board-file:cur-b',1]
  ]);

  // If #5 is superseded by a text-only post #8, #5 drops out of visual evidence immediately.
  const updated=extractCandidateVisualEvidence(req,[...posts,makePost(8,{rev:3,supersedes:5,attachments:[]})]);
  expect(updated.posts.map(p=>p.id)).toEqual([4]);
  expect(updated.items.map(i=>i.attachment.path)).toEqual(['board-file:cur-a','board-file:cur-b']);
  expect(extractCandidateVisualEvidence(null,posts).items).toEqual([]);
});

test('createBoardAttachmentController preloads board-file thumbnails with priority and bounded concurrency',async()=>{
  const reqSig=signal<Requirement|undefined>({
    id:'r1',rev:2,goal:'预览测试',state:'artifact_ready',executionState:'artifact_ready',
    plan:null,error:null,question:null,base:'aaa',branch:'main',candidate:'c1',dir:null
  });
  const postsSig=signal<BoardPost[]>([]);
  const disconnectedSig=signal(false);

  let inFlight=0;
  let maxInFlight=0;
  const requestedPaths:string[]=[];
  const pendingResolvers:Array<()=>void>=[];

  const request:RequestFn=async <T,>(route:string,rawBody:object)=>{
    const body=rawBody as Record<string,unknown>;
    if(route==='/attachments/preview'){
      inFlight++;
      if(inFlight>maxInFlight)maxInFlight=inFlight;
      const path=String(body.path);
      requestedPaths.push(path);
      await new Promise<void>(resolve=>{pendingResolvers.push(resolve);});
      inFlight--;
      return {mime:'image/png',dataUrl:`data:image/png;base64,thumb-${path}`} as T;
    }
    throw new Error('unexpected '+route);
  };

  const alive=signal(true);
  let controller!:ReturnType<typeof createBoardAttachmentController>;
  effect(()=>{
    if(!alive())return;
    controller=createBoardAttachmentController({
      request,
      mobile:false,
      isRemotePeer:false,
      draftKey:()=>JSON.stringify(['/repo/a','r1']),
      boardPosts:()=>postsSig(),
      selectedRequirement:()=>reqSig(),
      disconnected:()=>disconnectedSig(),
      readOnly:()=>false,
      notify:()=>{},
      draftAttachments:()=>[],
      applyQuotedDraft:()=>{}
    });
  });

  try{
    postsSig.set([
      makePost(1,{rev:1,attachments:[makeImg('old-1'),makeImg('old-2'),makeImg('old-3')]}),
      makePost(2,{rev:2,attachments:[makeImg('cur-1'),makeImg('cur-2'),makeImg('cur-3')]})
    ]);

    await waitFor(()=>pendingResolvers.length===4);
    // Current rev visual evidence is queued ahead of older rev posts, capped at 4 concurrent loads.
    expect(maxInFlight).toBe(4);
    expect(requestedPaths.slice(0,3)).toEqual([
      'board-file:cur-1',
      'board-file:cur-2',
      'board-file:cur-3'
    ]);
    expect(controller.previewLoading('board-file:cur-1')).toBe(true);

    // Calling loadPreview again for already in-flight or queued items does not duplicate requests.
    controller.loadPreview('board-file:cur-1');
    controller.loadPreview('board-file:old-1');
    expect(requestedPaths.length).toBe(4);

    // Drain all 6 previews.
    while(Object.keys(controller.previews()).length<6){
      const next=pendingResolvers.shift();
      if(next)next();
      await flush(5);
    }
    expect(maxInFlight).toBe(4);
    expect(requestedPaths.length).toBe(6);
    expect(controller.previews()['board-file:cur-1']).toBe('data:image/png;base64,thumb-board-file:cur-1');
    expect(controller.previewLoading('board-file:cur-1')).toBe(false);
  }finally{
    alive.set(false);
  }
});

test('createBoardAttachmentController supports desktop/remote/mobile quotePost materialization and session-switch cancellation',async()=>{
  const calls:Array<{route:string;body:Record<string,unknown>}>=[];
  const notices:Array<{message:string;tone?:StoreNoticeTone}>=[];
  const appliedQuotes:Array<{key:string;text:string;paths:string[];previews:Record<string,string>}>=[];
  const draftKeySig=signal(JSON.stringify(['/repo/a','r1']));
  const mainDraftFiles=signal<string[]>([]);

  const makeMockReq=():RequestFn=>{
    return async <T,>(route:string,rawBody:object)=>{
      const body=rawBody as Record<string,unknown>;
      calls.push({route,body});
      if(route==='/attachments/preview'){
        const path=String(body.path);
        if(path==='board-file:broken')throw new Error('附件损坏');
        return {mime:'image/png',dataUrl:SAMPLE_PNG_DATA_URL} as T;
      }
      if(route==='/attachments/paste'){
        return {
          found:true,
          path:'/tmp/pasted-images/quoted.png',
          name:'quoted.png',
          mime:'image/png',
          dataUrl:'data:image/png;base64,pasted-thumb'
        } as T;
      }
      if(route==='/attachments/upload'){
        return {handle:'h-quoted-1'} as T;
      }
      if(route==='/attachments/cancel'){
        return {} as T;
      }
      throw new Error('unexpected '+route);
    };
  };

  // 1) Desktop/remote quotePost materializes valid board images, warns on broken images, and omits board composer draft APIs.
  const aliveRemote=signal(true);
  let remoteCtrl!:ReturnType<typeof createBoardAttachmentController>;
  effect(()=>{
    if(!aliveRemote())return;
    remoteCtrl=createBoardAttachmentController({
      request:makeMockReq(),
      mobile:false,
      isRemotePeer:true,
      draftKey:()=>draftKeySig(),
      boardPosts:()=>[],
      selectedRequirement:()=>undefined,
      disconnected:()=>false,
      readOnly:()=>false,
      notify:(message,tone)=>{notices.push({message,tone});},
      draftAttachments:()=>mainDraftFiles(),
      applyQuotedDraft:(key,text,paths,previews)=>{appliedQuotes.push({key,text,paths,previews});}
    });
  });

  try{
    expect('draftFiles' in remoteCtrl).toBe(false);
    expect('pickFiles' in remoteCtrl).toBe(false);
    expect('pasteFromEvent' in remoteCtrl).toBe(false);
    expect('attachPaths' in remoteCtrl).toBe(false);

    const quotedPost=makePost(20,{
      body:'按钮对比度偏低，详见截图',
      attachments:[makeImg('ok-1','ok.png'),makeImg('broken','broken.png')]
    });
    expect(await remoteCtrl.quotePost(quotedPost,{authorName:'视觉检查',mode:'rework'})).toBe(true);
    expect(appliedQuotes.length).toBe(1);
    expect(appliedQuotes[0].text).toContain('请基于公告板 #20（视觉检查 · 交接）的视觉截图返修：');
    expect(appliedQuotes[0].paths).toEqual(['/tmp/pasted-images/quoted.png']);
    expect(appliedQuotes[0].previews['/tmp/pasted-images/quoted.png']).toBe('data:image/png;base64,pasted-thumb');
    expect(notices.at(-1)?.tone).toBe('warning');
  }finally{
    aliveRemote.set(false);
  }

  // 2) Mobile: quotePost uploads via /attachments/upload with sniffed PNG name/mime and formats mobile-upload path.
  calls.length=0;
  appliedQuotes.length=0;
  const aliveMobile=signal(true);
  let mobileCtrl!:ReturnType<typeof createBoardAttachmentController>;
  effect(()=>{
    if(!aliveMobile())return;
    mobileCtrl=createBoardAttachmentController({
      request:makeMockReq(),
      mobile:true,
      isRemotePeer:false,
      draftKey:()=>draftKeySig(),
      boardPosts:()=>[],
      selectedRequirement:()=>undefined,
      disconnected:()=>false,
      readOnly:()=>false,
      notify:(message,tone)=>{notices.push({message,tone});},
      draftAttachments:()=>mainDraftFiles(),
      applyQuotedDraft:(key,text,paths,previews)=>{appliedQuotes.push({key,text,paths,previews});}
    });
  });

  try{
    const mobilePost=makePost(21,{
      body:'移动端头部遮挡',
      attachments:[makeImg('m-1','header.jpg')]
    });
    expect(await mobileCtrl.quotePost(mobilePost,{mode:'reference'})).toBe(true);
    const uploadCall=calls.find(c=>c.route==='/attachments/upload');
    expect(uploadCall?.body.name).toBe('header.png');
    expect(uploadCall?.body.mime).toBe('image/png');
    expect(appliedQuotes[0].paths[0]).toMatch(/^mobile-upload\/h-quoted-1\/\d+\/header\.png$/);
  }finally{
    aliveMobile.set(false);
  }

  // 3) Switching sessions mid-quote cancels newly staged remote uploads and does not pollute the new session.
  const switchCalls:Array<{route:string;body:Record<string,unknown>}>=[];
  let releasePreview!:()=>void;
  const switchApplied:string[]=[];
  const switchDraftKey=signal(JSON.stringify(['/repo/a','r1']));
  const switchReq:RequestFn=async <T,>(route:string,rawBody:object)=>{
    const body=rawBody as Record<string,unknown>;
    switchCalls.push({route,body});
    if(route==='/attachments/preview'){
      await new Promise<void>(resolve=>{releasePreview=resolve;});
      return {mime:'image/png',dataUrl:SAMPLE_PNG_DATA_URL} as T;
    }
    if(route==='/attachments/upload')return {handle:'h-aborted'} as T;
    if(route==='/attachments/cancel')return {} as T;
    throw new Error('unexpected '+route);
  };
  const aliveSwitch=signal(true);
  let switchCtrl!:ReturnType<typeof createBoardAttachmentController>;
  effect(()=>{
    if(!aliveSwitch())return;
    switchCtrl=createBoardAttachmentController({
      request:switchReq,
      mobile:true,
      isRemotePeer:false,
      draftKey:()=>switchDraftKey(),
      boardPosts:()=>[],
      selectedRequirement:()=>undefined,
      disconnected:()=>false,
      readOnly:()=>false,
      notify:()=>{},
      draftAttachments:()=>[],
      applyQuotedDraft:(key)=>{switchApplied.push(key);}
    });
  });

  try{
    const quotePromise=switchCtrl.quotePost(makePost(30,{attachments:[makeImg('sw-1','shot.png')]}));
    await waitFor(()=>typeof releasePreview==='function');
    switchDraftKey.set(JSON.stringify(['/repo/a','r2']));
    releasePreview();
    expect(await quotePromise).toBe(false);
    expect(switchApplied).toEqual([]);
    expect(switchCalls.some(c=>c.route==='/attachments/cancel')).toBe(true);
    expect(switchCtrl.quotingPostId()).toBe(null);
  }finally{
    aliveSwitch.set(false);
  }
});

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
