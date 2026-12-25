import {effect,signal} from 'nsh';
import {TextView} from 'nsh/base';
import {expect,test} from 'nsh/test';
import {FederationSnapshotStore,SnapshotEngine} from 'workbench-native';
import {registerNativeEngines} from '../shared/nativeEngines';
import type {RequestFn} from '../shared/request';
import {
  isSharedPreviewUrl,resolveThumbnail,type PreviewImage
} from './components/AttachmentPreviewDialog';
import {
  collectDocumentImages,isHttpUrl,isInlineImageDataUrl,isRelativePathLike,
  mapAbsolutePathToRepoRelative,normalizeRepoRootKey,parseFileUrlToPath,parseLineSpecFromFragment,
  resolveMarkdownImage,resolveMarkdownTarget,safeDecodeURIComponent,stripLineSpecFromPath
} from './markdownLinks';
import {createScopedPeerRequest} from './store/peerStore';
import {
  createRepoStore,messagePreviewCacheKey,type RepoInspectorItem,type RepoSnapshot,type RepoStore
} from './store/repoStore';
import {dispatchMarkdownImage,dispatchMarkdownLink,resolveCachedPreviewThumbnail} from './WorkbenchUI';

registerNativeEngines({FederationSnapshotStore,SnapshotEngine});

const SAMPLE_PNG_DATA_URL='data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+X2dIAAAAASUVORK5CYII=';
const SAMPLE_PNG_DATA_URL_ALT='data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==';

async function waitFor(pred:()=>boolean,timeoutMs=2000){
  const start=Date.now();
  while(!pred()){
    if(Date.now()-start>timeoutMs)throw new Error('Timed out waiting for condition');
    await new Promise<void>(resolve=>{setTimeout(resolve,5);});
  }
}

test('classifies http(s) links, remote images, anchors, and dangerous protocols',()=>{
  expect(isHttpUrl('https://example.com/docs?a=1#top')).toBe(true);
  expect(isHttpUrl('http://localhost:3000/test')).toBe(true);
  expect(isHttpUrl('file:///D:/a.png')).toBe(false);
  expect(isHttpUrl('javascript:alert(1)')).toBe(false);

  expect(resolveMarkdownTarget('https://example.com/guide')).toEqual({
    kind:'external',
    url:'https://example.com/guide',
    raw:'https://example.com/guide'
  });
  // External image link clicked as a link still routes externally.
  expect(resolveMarkdownTarget('https://example.com/banner.png')).toEqual({
    kind:'external',
    url:'https://example.com/banner.png',
    raw:'https://example.com/banner.png'
  });
  // External image rendered in image context resolves as remote image.
  expect(resolveMarkdownImage({src:'https://example.com/dir/banner.png',alt:'Banner'})).toEqual({
    kind:'image',
    source:'remote',
    path:'https://example.com/dir/banner.png',
    name:'Banner',
    displayPath:'https://example.com/dir/banner.png',
    raw:'https://example.com/dir/banner.png'
  });

  // In-page anchors are handled gracefully without external-link errors.
  expect(resolveMarkdownTarget('#section-2')).toEqual({
    kind:'anchor',
    anchor:'section-2',
    raw:'#section-2'
  });

  // Dangerous and unsupported protocols are blocked.
  const jsRes=resolveMarkdownTarget('javascript:alert(1)');
  expect(jsRes.kind).toBe('blocked');
  if(jsRes.kind==='blocked')expect(jsRes.protocol).toBe('javascript:');

  const vbsRes=resolveMarkdownTarget('vbscript:msgbox(1)');
  expect(vbsRes.kind).toBe('blocked');
  if(vbsRes.kind==='blocked')expect(vbsRes.protocol).toBe('vbscript:');

  const htmlData=resolveMarkdownTarget('data:text/html,<script>alert(1)</script>');
  expect(htmlData.kind).toBe('blocked');
  if(htmlData.kind==='blocked')expect(htmlData.protocol).toBe('data:');

  const svgData=resolveMarkdownTarget('data:image/svg+xml,<svg onload=alert(1)/>');
  expect(svgData.kind).toBe('blocked');

  const ftpRes=resolveMarkdownTarget('ftp://example.com/a.zip');
  expect(ftpRes.kind).toBe('blocked');
  if(ftpRes.kind==='blocked')expect(ftpRes.protocol).toBe('ftp:');
});

test('parses file:// URLs with percent-decoding, query/fragment stripping, Windows drive, Unix paths, and rejects remote hosts',()=>{
  expect(safeDecodeURIComponent('My%20File%20%E6%B5%8B%E8%AF%95%ZZ.png')).toBe('My File 测试%ZZ.png');

  expect(parseFileUrlToPath('file:///D:/work/My%20Shot%20%E5%9B%BE.png?v=2#top')).toEqual({
    path:'D:/work/My Shot 图.png',
    query:'v=2',
    fragment:'top'
  });
  expect(parseFileUrlToPath('file://localhost/D:/rust/agent/desktop/WorkbenchUI.tsx#L52-L89')).toEqual({
    path:'D:/rust/agent/desktop/WorkbenchUI.tsx',
    query:'',
    fragment:'L52-L89'
  });
  expect(parseFileUrlToPath('file:///Users/alice/project/src/main.rs#L10')).toEqual({
    path:'/Users/alice/project/src/main.rs',
    query:'',
    fragment:'L10'
  });
  expect(parseFileUrlToPath('file://D:/rust/agent/README.md')).toEqual({
    path:'D:/rust/agent/README.md',
    query:'',
    fragment:''
  });
  expect(parseFileUrlToPath('file://remote-host/share/secret.png')).toBe(null);
  expect(resolveMarkdownTarget('file://remote-host/share/secret.png').kind).toBe('blocked');
  expect(resolveMarkdownTarget('file://localhost').kind).toBe('invalid');
  expect(resolveMarkdownTarget('file:').kind).toBe('invalid');
});

test('blocks UNC shares, protocol-relative URLs, mixed leading slashes, and Windows device/verbatim paths',()=>{
  const ctx={repoRoot:'D:/rust/agent'};
  const blockedBarePaths=[
    '\\\\host\\share\\secret.png',
    '//host/share/secret.png',
    '\\\\?\\UNC\\host\\share\\secret.png',
    '//?/UNC/host/share/secret.png',
    '//cdn.example.com/assets/logo.png',
    '//cdn.example.com/guide',
    '\\/host/share/a.png',
    '/\\host\\share\\a.png',
    '\\\\.\\PhysicalDrive0',
    '\\\\.\\C:\\secret.png',
    '//./COM1',
    '\\\\?\\C:\\Windows\\win.ini',
    '//?/C:/Windows/win.ini',
    '%5C%5Chost%5Cshare%5Csecret.png',
    '%2F%2Fcdn.example.com/assets/logo.png',
    '%5C%5C%3F%5CUNC%5Chost%5Cshare%5Csecret.png',
    '%5C%5C.%5Cpipe%5Cfoo',
    '/%2Fcdn.example.com/assets/logo.png',
    '/%5Chost%5Cshare%5Ca.png',
    '\\%2Fhost/share/a.png',
    '//D:/rust/agent/a.png',
    '\\\\D:\\rust\\agent\\a.png'
  ];

  for(const input of blockedBarePaths){
    expect(isRelativePathLike(input)).toBe(false);
    expect(resolveMarkdownTarget(input,{context:ctx}).kind).toBe('blocked');
    expect(resolveMarkdownImage({src:input,alt:'Blocked'},ctx).kind).toBe('blocked');
  }

  const blockedFileUrls=[
    'file://remote-host/share/secret.png',
    'file:////host/share/secret.png',
    'file:///\\\\host\\share\\secret.png',
    'file://localhost//host/share/secret.png',
    'file://localhost/\\\\host\\share\\secret.png',
    'file://localhost/%5C%5Chost%5Cshare%5Csecret.png',
    'file:///%5C%5Chost%5Cshare%5Csecret.png',
    'file:///%2Fcdn.example.com/assets/logo.png',
    'file:///%5C%5C%3F%5CUNC%5Chost%5Cshare%5Csecret.png',
    'file:////?/C:/Windows/win.ini',
    'file:////?/UNC/host/share/secret.png',
    'file:///\\\\?\\UNC\\host\\share\\secret.png',
    'file:////./COM1',
    'file:///\\\\.\\PhysicalDrive0',
    'file://localhost//./pipe/foo',
    'file://localhost//?/C:/Windows/win.ini',
    'file://?/C:/Windows/win.ini',
    'file://./COM1',
    'file://%3F/C:/Windows/win.ini',
    'file:///?/C:/Windows/win.ini',
    'file:\\\\host\\share\\a.png',
    'file:/\\host\\share\\a.png',
    'file:\\/host/share/a.png',
    'file://%5C%5Chost%5Cshare%5Ca.png'
  ];

  for(const url of blockedFileUrls){
    expect(parseFileUrlToPath(url)).toBe(null);
    expect(isRelativePathLike(url)).toBe(false);
    expect(resolveMarkdownTarget(url,{context:ctx}).kind).toBe('blocked');
    expect(resolveMarkdownImage({src:url,alt:'Blocked'},ctx).kind).toBe('blocked');
  }

  // Blocked protocol-relative / UNC / device images must never enter extracted galleries.
  const doc=TextView.parse(
    [
      '![ProtoRel](//cdn.example.com/assets/logo.png)',
      '![Unc](\\\\host\\share\\secret.png)',
      '![Dev](file:////./COM1)',
      '![Valid](./assets/ok.png)'
    ].join('\n'),
    {math:false,html:false}
  );
  const extracted=collectDocumentImages(doc,{context:ctx,includeRemote:true});
  expect(extracted.map(img=>[img.path,img.source])).toEqual([['assets/ok.png','relative']]);
});

test('resolves root-level file:line relative links while continuing to block schemes and Windows drive-relative paths',()=>{
  const ctx={repoRoot:'D:/rust/agent'};

  const rootLineCases:Array<[string,string,number,number|undefined,string]>=[
    ['README.md:42','README.md',42,undefined,'README.md#L42'],
    ['App.tsx:10-20','App.tsx',10,20,'App.tsx#L10-L20'],
    ['App.tsx:10-L20','App.tsx',10,20,'App.tsx#L10-L20'],
    ['Cargo.toml:15','Cargo.toml',15,undefined,'Cargo.toml#L15'],
    ['Makefile:8','Makefile',8,undefined,'Makefile#L8'],
    ['main.rs:10:5','main.rs',10,undefined,'main.rs#L10'],
    ['README.md:42#top','README.md',42,undefined,'README.md#L42']
  ];

  for(const [input,file,line,endLine,displayPath] of rootLineCases){
    expect(isRelativePathLike(input)).toBe(true);
    expect(resolveMarkdownTarget(input,{context:ctx})).toEqual({
      kind:'repo-file',
      file,
      line,
      ...(endLine!==undefined?{endLine}:{}),
      displayPath,
      raw:input
    });
  }

  const blockedSchemesAndDriveRelative=[
    'custom://host:80',
    'ftp://example.com:21',
    'ssh://git@example.com:22',
    'javascript:1',
    'javascript:alert(1)',
    'vbscript:10',
    'jscript:1',
    'livescript:1',
    'mocha:1',
    'data:10',
    'blob:10',
    'about:10',
    'chrome:10',
    'ms-msdt:10',
    'cmd:10',
    'shell:8',
    'mailto:alice@example.com',
    'mailto:10',
    'tel:10086',
    'tel:10-20',
    'sms:10086',
    'urn:123',
    'geo:37',
    'sip:100',
    'sips:100',
    'ftp:21',
    'ftps:990',
    'ssh:22',
    'git:9418',
    'ws:80',
    'wss:443',
    'vscode:open',
    'custom:item:42',
    'README.md:0',
    'D:10',
    'D:foo',
    'c:README.md',
    'D:foo/bar.ts',
    'D:10#top'
  ];

  for(const input of blockedSchemesAndDriveRelative){
    expect(isRelativePathLike(input)).toBe(false);
    expect(resolveMarkdownTarget(input,{context:ctx}).kind).toBe('blocked');
  }
});

test('parses line specs from fragments and :line suffixes without corrupting Windows drive letters',()=>{
  expect(parseLineSpecFromFragment('#L10')).toEqual({line:10});
  expect(parseLineSpecFromFragment('L10-L20')).toEqual({line:10,endLine:20});
  expect(parseLineSpecFromFragment('l12-18')).toEqual({line:12,endLine:18});
  expect(parseLineSpecFromFragment('L10C4-L20C8')).toEqual({line:10,endLine:20});
  expect(parseLineSpecFromFragment('42')).toEqual({line:42});
  expect(parseLineSpecFromFragment('heading-2')).toBe(null);

  expect(stripLineSpecFromPath('desktop/WorkbenchUI.tsx:52')).toEqual({
    path:'desktop/WorkbenchUI.tsx',
    line:52
  });
  expect(stripLineSpecFromPath('desktop/WorkbenchUI.tsx:52-89')).toEqual({
    path:'desktop/WorkbenchUI.tsx',
    line:52,
    endLine:89
  });
  expect(stripLineSpecFromPath('D:/rust/agent/desktop/WorkbenchUI.tsx:52:4')).toEqual({
    path:'D:/rust/agent/desktop/WorkbenchUI.tsx',
    line:52
  });
  expect(stripLineSpecFromPath('D:/')).toEqual({path:'D:/'});
  expect(stripLineSpecFromPath('D:')).toEqual({path:'D:'});
});

test('maps repo files, managed worktree paths, /D:/ paths, and relative paths accurately',()=>{
  const ctx={
    repoRoot:'D:/rust/agent',
    worktreeDirs:['C:/Users/dev/AppData/worktrees/legacy-1234']
  };

  expect(resolveMarkdownTarget('file:///D:/rust/agent/desktop/WorkbenchUI.tsx#L52-L89',{context:ctx})).toEqual({
    kind:'repo-file',
    file:'desktop/WorkbenchUI.tsx',
    line:52,
    endLine:89,
    displayPath:'desktop/WorkbenchUI.tsx#L52-L89',
    raw:'file:///D:/rust/agent/desktop/WorkbenchUI.tsx#L52-L89'
  });

  expect(resolveMarkdownTarget('/d:/rust/agent/desktop/store/repoStore.ts:120-130',{context:ctx})).toEqual({
    kind:'repo-file',
    file:'desktop/store/repoStore.ts',
    line:120,
    endLine:130,
    displayPath:'desktop/store/repoStore.ts#L120-L130',
    raw:'/d:/rust/agent/desktop/store/repoStore.ts:120-130'
  });

  expect(resolveMarkdownTarget(
    'file:///D:/rust/.worktrees/agent/frontend-markdown-links-f8884a99/desktop/markdownLinks.ts#L10',
    {context:ctx}
  )).toEqual({
    kind:'repo-file',
    file:'desktop/markdownLinks.ts',
    line:10,
    displayPath:'desktop/markdownLinks.ts#L10',
    raw:'file:///D:/rust/.worktrees/agent/frontend-markdown-links-f8884a99/desktop/markdownLinks.ts#L10'
  });

  expect(mapAbsolutePathToRepoRelative('C:\\Users\\dev\\AppData\\worktrees\\legacy-1234\\shared\\chat.ts',ctx))
    .toBe('shared/chat.ts');

  // Worktree belonging to a DIFFERENT repo must NOT map into current repo.
  expect(resolveMarkdownTarget(
    'file:///D:/rust/.worktrees/other-repo/task-1/src/lib.rs',
    {context:ctx}
  )).toEqual({
    kind:'local-path',
    path:'D:/rust/.worktrees/other-repo/task-1/src/lib.rs',
    displayPath:'D:/rust/.worktrees/other-repo/task-1/src/lib.rs',
    raw:'file:///D:/rust/.worktrees/other-repo/task-1/src/lib.rs'
  });

  expect(resolveMarkdownTarget('./desktop/components/../WorkbenchUI.tsx:88',{context:ctx})).toEqual({
    kind:'repo-file',
    file:'desktop/WorkbenchUI.tsx',
    line:88,
    displayPath:'desktop/WorkbenchUI.tsx#L88',
    raw:'./desktop/components/../WorkbenchUI.tsx:88'
  });

  expect(resolveMarkdownTarget('C:\\Users\\dev\\Documents\\notes.pdf',{context:ctx})).toEqual({
    kind:'local-path',
    path:'C:/Users/dev/Documents/notes.pdf',
    displayPath:'C:/Users/dev/Documents/notes.pdf',
    raw:'C:\\Users\\dev\\Documents\\notes.pdf'
  });

  expect(resolveMarkdownTarget('file:///D:/rust/agent/desktop/',{context:ctx})).toEqual({
    kind:'local-path',
    path:'D:/rust/agent/desktop',
    displayPath:'D:/rust/agent/desktop',
    isDirectory:true,
    raw:'file:///D:/rust/agent/desktop/'
  });

  expect(resolveMarkdownTarget('../../secret.txt',{context:ctx}).kind).toBe('blocked');
  expect(resolveMarkdownTarget('.git/config',{context:ctx}).kind).toBe('blocked');
  expect(resolveMarkdownTarget('file:///D:/rust/agent/.git/HEAD',{context:ctx}).kind).toBe('blocked');
});

test('blocks absolute and file:// .git paths across outside repos, cross-repo views, and missing context while allowing .github and .gitignore',()=>{
  const activeCtx={repoRoot:'D:/rust/agent'};
  const otherRepoCtx={repoRoot:'D:/rust/other-repo'};

  const blockedGitTargets:Array<[string,string]>=[
    ['D:/other-repo/.git','path'],
    ['D:/other-repo/.git/','path'],
    ['D:\\other-repo\\.git\\config','path'],
    ['D:/other-repo/sub/../.git/description.txt','path'],
    ['/Users/dev/other-repo/.GIT/HEAD','path'],
    ['file:///D:/other-repo/.git','file:'],
    ['file:///D:/other-repo/.git/','file:'],
    ['file:///D:/other-repo/.git/config','file:'],
    ['file:///D:/other-repo/.git/hooks/evil.png','file:'],
    ['file:///D:/rust/agent/.git/config','file:'],
    ['file:///D:/rust/agent/.git/evil.png','file:']
  ];

  for(const [input,expectedProtocol] of blockedGitTargets){
    for(const ctx of [activeCtx,otherRepoCtx,undefined]){
      expect(resolveMarkdownTarget(input,{context:ctx})).toEqual({
        kind:'blocked',
        protocol:expectedProtocol,
        reason:'无法访问 .git 内部文件',
        raw:input
      });
      expect(resolveMarkdownImage({src:input,alt:'GitSecret'},ctx)).toEqual({
        kind:'blocked',
        protocol:expectedProtocol,
        reason:'无法访问 .git 内部文件',
        raw:input
      });
    }
  }

  // Blocked outside-repo .git images must never enter extracted galleries.
  const doc=TextView.parse(
    '![OutGit](file:///D:/other-repo/.git/logo.png) ![GhBadge](file:///D:/other-repo/.github/badge.png)',
    {math:false,html:false}
  );
  expect(collectDocumentImages(doc,{context:activeCtx}).map(img=>[img.path,img.source])).toEqual([
    ['D:/other-repo/.github/badge.png','local']
  ]);

  // Non-.git dotfiles and directories (.github, .gitignore) continue resolving normally.
  expect(resolveMarkdownTarget('file:///D:/rust/agent/.github/workflows/ci.yml',{context:activeCtx})).toEqual({
    kind:'repo-file',
    file:'.github/workflows/ci.yml',
    displayPath:'.github/workflows/ci.yml',
    raw:'file:///D:/rust/agent/.github/workflows/ci.yml'
  });
  expect(resolveMarkdownTarget('file:///D:/rust/agent/.gitignore',{context:activeCtx})).toEqual({
    kind:'repo-file',
    file:'.gitignore',
    displayPath:'.gitignore',
    raw:'file:///D:/rust/agent/.gitignore'
  });
  expect(resolveMarkdownTarget('file:///D:/other-repo/.github/workflows/ci.yml',{context:activeCtx})).toEqual({
    kind:'local-path',
    path:'D:/other-repo/.github/workflows/ci.yml',
    displayPath:'D:/other-repo/.github/workflows/ci.yml',
    raw:'file:///D:/other-repo/.github/workflows/ci.yml'
  });
  expect(resolveMarkdownTarget('D:/other-repo/.gitignore')).toEqual({
    kind:'local-path',
    path:'D:/other-repo/.gitignore',
    displayPath:'D:/other-repo/.gitignore',
    raw:'D:/other-repo/.gitignore'
  });
  expect(resolveMarkdownTarget('.github/workflows/ci.yml',{context:activeCtx})).toEqual({
    kind:'repo-file',
    file:'.github/workflows/ci.yml',
    displayPath:'.github/workflows/ci.yml',
    raw:'.github/workflows/ci.yml'
  });
  expect(resolveMarkdownTarget('.gitignore',{context:activeCtx})).toEqual({
    kind:'repo-file',
    file:'.gitignore',
    displayPath:'.gitignore',
    raw:'.gitignore'
  });
});

test('resolves local, relative, board-file, repo-file, and data:image/ targets',()=>{
  const ctx={repoRoot:'D:/rust/agent'};

  expect(isInlineImageDataUrl(SAMPLE_PNG_DATA_URL)).toBe(true);
  expect(isInlineImageDataUrl('data:image/webp;base64,UklGR==')).toBe(true);
  expect(isInlineImageDataUrl('data:text/html,hi')).toBe(false);

  expect(resolveMarkdownTarget(SAMPLE_PNG_DATA_URL,{label:'Inline'})).toEqual({
    kind:'image',
    source:'data',
    path:SAMPLE_PNG_DATA_URL,
    name:'Inline',
    displayPath:'data:image/png',
    raw:SAMPLE_PNG_DATA_URL
  });

  expect(resolveMarkdownTarget('board-file:bf-42')).toEqual({
    kind:'image',
    source:'board-file',
    path:'board-file:bf-42',
    name:'board-file:bf-42',
    displayPath:'board-file:bf-42',
    raw:'board-file:bf-42'
  });

  expect(resolveMarkdownTarget('repo-file:rf-9/1024/shot.png')).toEqual({
    kind:'image',
    source:'repo-file',
    path:'repo-file:rf-9',
    name:'shot.png',
    displayPath:'repo-file:rf-9',
    raw:'repo-file:rf-9/1024/shot.png'
  });

  expect(resolveMarkdownTarget('./.local/out.png',{context:ctx})).toEqual({
    kind:'image',
    source:'relative',
    path:'.local/out.png',
    name:'out.png',
    displayPath:'.local/out.png',
    raw:'./.local/out.png'
  });

  expect(resolveMarkdownTarget('file:///C:/Users/dev/brain/gen%20img.png?t=1',{context:ctx})).toEqual({
    kind:'image',
    source:'local',
    path:'C:/Users/dev/brain/gen img.png',
    name:'gen img.png',
    displayPath:'C:/Users/dev/brain/gen img.png',
    raw:'file:///C:/Users/dev/brain/gen%20img.png?t=1'
  });

  expect(isRelativePathLike('assets/a.png')).toBe(true);
  expect(isRelativePathLike('./.local/out.png')).toBe(true);
  expect(isRelativePathLike('D:/rust/agent/a.png')).toBe(false);
  expect(isRelativePathLike('/Users/a/b.png')).toBe(false);
  expect(isRelativePathLike('board-file:1')).toBe(false);
  expect(isRelativePathLike('repo-file:1')).toBe(false);
  expect(isRelativePathLike(SAMPLE_PNG_DATA_URL)).toBe(false);
});

test('collectDocumentImages extracts deduplicated previewable images and skips badge images inside external links',()=>{
  const doc=TextView.parse(
    [
      '![First](./assets/first.png) [![CI](https://img.shields.io/badge.png)](https://example.com/ci)',
      '',
      '> ![Second](file:///D:/tmp/second.webp) ![First duplicate](./assets/first.png) ![Remote](https://cdn.example.com/photo.jpg)'
    ].join('\n'),
    {math:false,html:false}
  );

  const localOnly=collectDocumentImages(doc,{context:{repoRoot:'D:/rust/agent'},includeRemote:false});
  expect(localOnly.map(img=>[img.path,img.name,img.source])).toEqual([
    ['assets/first.png','First','relative'],
    ['D:/tmp/second.webp','Second','local']
  ]);

  const withRemote=collectDocumentImages(doc,{context:{repoRoot:'D:/rust/agent'},includeRemote:true});
  expect(withRemote.map(img=>[img.path,img.name,img.source])).toEqual([
    ['assets/first.png','First','relative'],
    ['D:/tmp/second.webp','Second','local'],
    ['https://cdn.example.com/photo.jpg','Remote','remote']
  ]);
});

test('createRepoStore forwards root and requirement to /attachments/preview, serves data:image/ directly, and unblocks mobile session images',async()=>{
  const root='D:/rust/agent';
  const previewCalls:Array<Record<string,unknown>>=[];
  let failRelativeOnce=true;

  const snap:RepoSnapshot={
    seq:1,
    stateHash:'h1',
    repo:{root,branch:'main',head:'aaa',changes:[]},
    project:{root},
    spaces:[],
    tasks:[],
    timeline:[],
    requirements:[
      {
        id:'req-1',rev:1,goal:'session 1',state:'completed',plan:null,error:null,question:null,
        base:'aaa',branch:'main',candidate:null,dir:null
      },
      {
        id:'req-2',rev:1,goal:'session 2',state:'completed',plan:null,error:null,question:null,
        base:'aaa',branch:'main',candidate:null,dir:null
      }
    ],
    messages:[]
  };

  const request:RequestFn=async <T,>(route:string,body:object)=>{
    if(route==='/projects' || route==='/projects/migrate')return [root] as T;
    if(route==='/open' || route==='/snapshot')return snap as T;
    if(route==='/attachments/preview'){
      const rec=body as Record<string,unknown>;
      previewCalls.push(rec);
      if(rec.path==='assets/retry.png' && failRelativeOnce){
        failRelativeOnce=false;
        throw new Error('图片暂不可用');
      }
      return {mime:'image/png',dataUrl:SAMPLE_PNG_DATA_URL} as T;
    }
    throw new Error('unexpected '+route);
  };
  const emptyKv={getItem:async()=>null,setItem:async()=>{},removeItem:async()=>{}};

  const alive=signal(true);
  let mobileStore!:RepoStore;
  effect(()=>{
    if(!alive())return;
    mobileStore=createRepoStore({request,storage:emptyKv,mobile:true});
  });

  try{
    await waitFor(()=>!!mobileStore.snapshots()[root]);
    await mobileStore.selectRequirement(root,'req-1');

    // data:image/ resolves immediately without backend RPC.
    expect(await mobileStore.loadFullImagePreview(SAMPLE_PNG_DATA_URL)).toBe(SAMPLE_PNG_DATA_URL);
    mobileStore.loadMessagePreview(SAMPLE_PNG_DATA_URL);
    expect(mobileStore.messagePreviews()[SAMPLE_PNG_DATA_URL]).toBe(SAMPLE_PNG_DATA_URL);
    expect(previewCalls.length).toBe(0);

    // Mobile store loads relative session image with root & requirement forwarded under scoped cache key.
    mobileStore.loadMessagePreview('assets/out.png');
    await waitFor(()=>mobileStore.messagePreview('assets/out.png')===SAMPLE_PNG_DATA_URL);
    expect(mobileStore.messagePreviews()['assets/out.png']).toBe(undefined);
    expect(previewCalls[0]).toEqual({
      path:'assets/out.png',
      maxDimension:360,
      root,
      requirement:'req-1'
    });

    // Mobile store loads full local session image with root & requirement forwarded.
    const full=await mobileStore.loadFullImagePreview('D:/generated/shot.png');
    expect(full).toBe(SAMPLE_PNG_DATA_URL);
    expect(previewCalls[1]).toEqual({
      path:'D:/generated/shot.png',
      root,
      requirement:'req-1'
    });

    // Failed thumbnail records error and allows explicit force retry.
    mobileStore.loadMessagePreview('assets/retry.png');
    await waitFor(()=>mobileStore.messagePreviewError('assets/retry.png')==='图片暂不可用');
    mobileStore.loadMessagePreview('assets/retry.png',{force:true});
    await waitFor(()=>mobileStore.messagePreview('assets/retry.png')===SAMPLE_PNG_DATA_URL);
    expect(mobileStore.messagePreviewError('assets/retry.png')).toBe('');

    // Switching sessions evicts relative-path thumbnails so stale session images are never reused.
    await mobileStore.selectRequirement(root,'req-2');
    expect(mobileStore.messagePreview('assets/out.png')).toBe(undefined);
    expect(mobileStore.messagePreview('assets/out.png',{root,requirement:'req-1'})).toBe(undefined);
    expect(mobileStore.messagePreviews()[SAMPLE_PNG_DATA_URL]).toBe(SAMPLE_PNG_DATA_URL);

    // Cross-repo root override without explicit requirement must NOT leak the active repo's requirement.
    const otherRoot='D:/rust/other-repo';
    const countBeforeCrossRepo=previewCalls.length;
    mobileStore.loadMessagePreview('assets/cross.png',{root:otherRoot});
    await waitFor(()=>mobileStore.messagePreview('assets/cross.png',{root:otherRoot})===SAMPLE_PNG_DATA_URL);
    expect(mobileStore.messagePreview('assets/cross.png')).toBe(undefined);
    expect(previewCalls[countBeforeCrossRepo]).toEqual({
      path:'assets/cross.png',
      maxDimension:360,
      root:otherRoot
    });
    expect('requirement' in previewCalls[countBeforeCrossRepo]).toBe(false);

    const crossFull=await mobileStore.loadFullImagePreview('assets/cross-full.png',undefined,{root:otherRoot});
    expect(crossFull).toBe(SAMPLE_PNG_DATA_URL);
    expect(previewCalls[countBeforeCrossRepo+1]).toEqual({
      path:'assets/cross-full.png',
      root:otherRoot
    });
    expect('requirement' in previewCalls[countBeforeCrossRepo+1]).toBe(false);

    // Same repo root override with different casing/slashes keeps the active requirement.
    const sameRootFull=await mobileStore.loadFullImagePreview('assets/same.png',undefined,{root:'d:\\rust\\agent\\'});
    expect(sameRootFull).toBe(SAMPLE_PNG_DATA_URL);
    expect(previewCalls[countBeforeCrossRepo+2]).toEqual({
      path:'assets/same.png',
      root:'d:\\rust\\agent\\',
      requirement:'req-2'
    });
  }finally{
    alive.set(false);
  }
});

test('isolates relative preview thumbnails, loading states, and errors by normalized (root, requirement) scope',async()=>{
  const rootA='D:/rust/agent';
  const rootB='D:/rust/other-repo';
  let listed=[rootA,rootB];
  let releaseRootB:(()=>void)|undefined;
  let rootBShouldFail=true;

  const makeSnap=(root:string,reqIds:string[]):RepoSnapshot=>({
    seq:1,
    stateHash:'h-'+root,
    repo:{root,branch:'main',head:'aaa',changes:[]},
    project:{root},
    spaces:[],
    tasks:[],
    timeline:[],
    requirements:reqIds.map(id=>({
      id,rev:1,goal:'goal '+id,state:'completed',plan:null,error:null,question:null,
      base:'aaa',branch:'main',candidate:null,dir:null
    })),
    messages:[]
  });

  const snaps:Record<string,RepoSnapshot>={
    [rootA]:makeSnap(rootA,['req-1','req-2']),
    [rootB]:makeSnap(rootB,['req-b1'])
  };

  const request:RequestFn=async <T,>(route:string,body:object)=>{
    const rec=body as Record<string,unknown>;
    if(route==='/projects' || route==='/projects/migrate')return listed as T;
    if(route==='/projects/remove'){
      listed=listed.filter(item=>item!==rec.root);
      return listed as T;
    }
    if(route==='/open' || route==='/snapshot'){
      const target=String(rec.path??rec.root??rootA);
      return snaps[target] as T;
    }
    if(route==='/attachments/preview'){
      const path=String(rec.path??'');
      const reqRoot=String(rec.root??'');
      if(path==='repo-file:rf-1' || path==='D:/shared/pic.png'){
        return {mime:'image/png',dataUrl:SAMPLE_PNG_DATA_URL} as T;
      }
      if(normalizeRepoRootKey(reqRoot)===normalizeRepoRootKey(rootB)){
        if(rootBShouldFail){
          await new Promise<void>(resolve=>{releaseRootB=resolve;});
          rootBShouldFail=false;
          throw new Error('仓库 B 图片不存在');
        }
        return {mime:'image/png',dataUrl:SAMPLE_PNG_DATA_URL_ALT} as T;
      }
      return {mime:'image/png',dataUrl:SAMPLE_PNG_DATA_URL} as T;
    }
    throw new Error('unexpected '+route);
  };
  const emptyKv={getItem:async()=>null,setItem:async()=>{},removeItem:async()=>{}};

  const alive=signal(true);
  let store!:RepoStore;
  effect(()=>{
    if(!alive())return;
    store=createRepoStore({request,storage:emptyKv,mobile:false});
  });

  try{
    await waitFor(()=>!!store.snapshots()[rootA] && !!store.snapshots()[rootB]);
    await store.selectRequirement(rootA,'req-1');

    // Normalized scope keys match across casing/slashes, while non-relative keys stay bare.
    expect(messagePreviewCacheKey('assets/arch.png',{root:rootA,requirement:'req-1'}))
      .toBe(messagePreviewCacheKey('assets/arch.png',{root:'d:\\rust\\agent\\',requirement:'req-1'}));
    expect(messagePreviewCacheKey('assets/arch.png',{root:rootA,requirement:'req-1'}))
      .not.toBe(messagePreviewCacheKey('assets/arch.png',{root:rootB}));
    expect(messagePreviewCacheKey('repo-file:rf-1',{root:rootA,requirement:'req-1'})).toBe('repo-file:rf-1');
    expect(messagePreviewCacheKey('D:/shared/pic.png',{root:rootA,requirement:'req-1'})).toBe('D:/shared/pic.png');

    // Load active repo relative image and non-relative images.
    store.loadMessagePreview('assets/arch.png');
    store.loadMessagePreview('repo-file:rf-1');
    store.loadMessagePreview('D:/shared/pic.png');
    await waitFor(()=>store.messagePreview('assets/arch.png')===SAMPLE_PNG_DATA_URL
      && store.messagePreviews()['repo-file:rf-1']===SAMPLE_PNG_DATA_URL
      && store.messagePreviews()['D:/shared/pic.png']===SAMPLE_PNG_DATA_URL);
    expect(store.messagePreviews()['assets/arch.png']).toBe(undefined);

    // Start cross-repo load for the SAME relative path: loading state must stay isolated to rootB.
    store.loadMessagePreview('assets/arch.png',{root:rootB});
    await waitFor(()=>Boolean(releaseRootB));
    expect(store.messagePreviewLoading('assets/arch.png',{root:rootB})).toBe(true);
    expect(store.messagePreviewLoading('assets/arch.png',{root:'d:\\rust\\other-repo\\'})).toBe(true);
    expect(store.messagePreviewLoading('assets/arch.png')).toBe(false);
    expect(store.messagePreview('assets/arch.png')).toBe(SAMPLE_PNG_DATA_URL);

    // Let rootB fail: error state must stay isolated to rootB and not pollute active rootA.
    releaseRootB!();
    await waitFor(()=>store.messagePreviewError('assets/arch.png',{root:rootB})==='仓库 B 图片不存在');
    expect(store.messagePreviewError('assets/arch.png',{root:'d:\\rust\\other-repo\\'})).toBe('仓库 B 图片不存在');
    expect(store.messagePreviewError('assets/arch.png')).toBe('');
    expect(store.messagePreview('assets/arch.png')).toBe(SAMPLE_PNG_DATA_URL);
    expect(store.messagePreview('assets/arch.png',{root:rootB})).toBe(undefined);

    // Retry rootB with a distinct thumbnail: both repos coexist without cross-talk.
    store.loadMessagePreview('assets/arch.png',{root:rootB,force:true});
    await waitFor(()=>store.messagePreview('assets/arch.png',{root:rootB})===SAMPLE_PNG_DATA_URL_ALT);
    expect(store.messagePreview('assets/arch.png',{root:'d:\\rust\\other-repo\\'})).toBe(SAMPLE_PNG_DATA_URL_ALT);
    expect(store.messagePreview('assets/arch.png')).toBe(SAMPLE_PNG_DATA_URL);
    expect(store.messagePreview('assets/arch.png',{root:'d:\\rust\\agent\\'})).toBe(SAMPLE_PNG_DATA_URL);
    expect(store.messagePreview('assets/arch.png',{root:rootA,requirement:'req-2'})).toBe(undefined);

    // WorkbenchUI and AttachmentPreviewDialog helpers resolve isolated thumbnails and shared-URL ownership.
    expect(resolveCachedPreviewThumbnail(store,'assets/arch.png',{root:rootA,requirement:'req-1'})).toBe(SAMPLE_PNG_DATA_URL);
    expect(resolveCachedPreviewThumbnail(store,'assets/arch.png',{root:rootB})).toBe(SAMPLE_PNG_DATA_URL_ALT);

    const dispatchedPreviews:Array<{images:PreviewImage[];index:number}>=[];
    await dispatchMarkdownImage({src:'assets/arch.png',alt:'ArchA'},{
      repo:store,
      onPreview:(images,index)=>{dispatchedPreviews.push({images,index});}
    });
    await dispatchMarkdownImage({src:'assets/arch.png',alt:'ArchB'},{
      repo:store,
      repoRoot:rootB,
      onPreview:(images,index)=>{dispatchedPreviews.push({images,index});}
    });
    expect(dispatchedPreviews).toEqual([
      {images:[{name:'ArchA',path:'assets/arch.png',thumbnail:SAMPLE_PNG_DATA_URL,root:rootA,requirement:'req-1'}],index:0},
      {images:[{name:'ArchB',path:'assets/arch.png',thumbnail:SAMPLE_PNG_DATA_URL_ALT,root:rootB}],index:0}
    ]);

    const imgA:PreviewImage={name:'arch.png',path:'assets/arch.png',root:rootA,requirement:'req-1'};
    const imgB:PreviewImage={name:'arch.png',path:'assets/arch.png',root:rootB};
    expect(resolveThumbnail(store,imgA)).toBe(SAMPLE_PNG_DATA_URL);
    expect(resolveThumbnail(store,imgB)).toBe(SAMPLE_PNG_DATA_URL_ALT);
    expect(isSharedPreviewUrl(store,imgB,SAMPLE_PNG_DATA_URL_ALT)).toBe(true);
    expect(isSharedPreviewUrl(store,imgB,SAMPLE_PNG_DATA_URL)).toBe(false);
    expect(isSharedPreviewUrl(store,imgA,SAMPLE_PNG_DATA_URL)).toBe(true);

    // Removing rootB prunes rootB's scoped relative preview while preserving live rootA's scoped preview.
    await store.removeRepo(rootB);
    expect(store.messagePreview('assets/arch.png',{root:rootB})).toBe(undefined);
    expect(store.messagePreview('assets/arch.png',{root:rootA,requirement:'req-1'})).toBe(SAMPLE_PNG_DATA_URL);

    // Switching sessions clears scoped relative previews while leaving non-relative bare keys intact.
    store.loadMessagePreview('D:/shared/pic.png');
    await waitFor(()=>store.messagePreviews()['D:/shared/pic.png']===SAMPLE_PNG_DATA_URL);
    await store.selectRequirement(rootA,'req-2');
    expect(store.messagePreview('assets/arch.png',{root:rootA,requirement:'req-1'})).toBe(undefined);
    expect(store.messagePreviews()['D:/shared/pic.png']).toBe(SAMPLE_PNG_DATA_URL);
  }finally{
    alive.set(false);
  }
});

test('createScopedPeerRequest forwards root/requirement for /attachments/preview and rejects /open-local-path',async()=>{
  const rpcCalls:Array<{peerId:string;route:string;body:Record<string,unknown>}>=[];
  const baseReq:RequestFn=async <T,>(route:string,body:object)=>{
    if(route==='/peers/rpc'){
      const rec=body as {peerId:string;route:string;body:Record<string,unknown>};
      rpcCalls.push(rec);
      return {mime:'image/png',dataUrl:SAMPLE_PNG_DATA_URL} as T;
    }
    throw new Error('unexpected '+route);
  };
  const scoped=createScopedPeerRequest('pc-1',baseReq);

  await scoped('/attachments/preview',{
    path:'assets/shot.png',
    maxDimension:360,
    root:'D:/rust/agent',
    requirement:'req-1'
  });
  await scoped('/attachments/preview',{
    path:'repo-file:rf-1/200/shot.png',
    maxDimension:360,
    root:'D:/rust/agent',
    requirement:'req-1'
  });
  expect(rpcCalls).toEqual([
    {
      peerId:'pc-1',
      route:'/attachments/preview',
      body:{path:'assets/shot.png',maxDimension:360,root:'D:/rust/agent',requirement:'req-1'}
    },
    {
      peerId:'pc-1',
      route:'/attachments/preview',
      body:{path:'repo-file:rf-1',maxDimension:360,root:'D:/rust/agent',requirement:'req-1'}
    }
  ]);

  let rejected='';
  try{
    await scoped('/open-local-path',{path:'C:/Windows/win.ini'});
  }catch(err){
    rejected=err instanceof Error?err.message:String(err);
  }
  expect(rejected).toContain('主机桌面端');
});

test('dispatchMarkdownLink and dispatchMarkdownImage route repo files, local paths, images, anchors, and blocked URLs',async()=>{
  const openedInspectors:RepoInspectorItem[]=[];
  const openLocalCalls:Array<Record<string,unknown>>=[];
  const previewCalls:Array<{images:PreviewImage[];index:number}>=[];
  let navigated=0;

  const mockRepo={
    mobile:false,
    isRemotePeer:false,
    activeRepo:()=>'D:/rust/agent',
    requirement:()=>'req-1',
    repo:()=>({root:'D:/rust/agent',branch:'main',head:'aaa',changes:[]}),
    selectedRequirement:()=>({
      id:'req-1',rev:1,goal:'demo',state:'running',plan:null,error:null,question:null,
      base:'aaa',branch:'main',candidate:null,dir:'D:/rust/.worktrees/agent/cand-1'
    }),
    sessionTasks:()=>[],
    snapshot:()=>null,
    snapshots:()=>({}),
    messagePreviews:()=>({}),
    imagePreviews:()=>({}),
    boardAttachments:{previews:()=>({})},
    openInspector:(item:RepoInspectorItem)=>{openedInspectors.push(item);},
    request:async <T,>(route:string,body:object)=>{
      if(route==='/open-local-path'){
        openLocalCalls.push(body as Record<string,unknown>);
        return {mode:'opened',path:String((body as {path?:string}).path??'')} as T;
      }
      throw new Error('unexpected '+route);
    }
  } as unknown as RepoStore;

  const onPreview=(images:PreviewImage[],index:number)=>{
    previewCalls.push({images,index});
  };
  const gallery:PreviewImage[]=[
    {name:'first.png',path:'assets/first.png'},
    {name:'second.png',path:'D:/tmp/second.png'}
  ];

  // Repo worktree file link opens SourceReader with mapped repo-relative file and line.
  await dispatchMarkdownLink('file:///D:/rust/.worktrees/agent/cand-1/desktop/WorkbenchUI.tsx#L82-L90',{
    repo:mockRepo,
    onPreview,
    onAfterNavigate:()=>{navigated++;}
  });
  expect(openedInspectors).toEqual([{kind:'source',file:'desktop/WorkbenchUI.tsx',line:82}]);
  expect(navigated).toBe(1);

  // Root-level file:line relative link opens SourceReader with line number.
  await dispatchMarkdownLink('README.md:42',{
    repo:mockRepo,
    onPreview
  });
  expect(openedInspectors).toEqual([
    {kind:'source',file:'desktop/WorkbenchUI.tsx',line:82},
    {kind:'source',file:'README.md',line:42}
  ]);

  // Outside-repo local file calls /open-local-path on local desktop.
  await dispatchMarkdownLink('file:///C:/Users/dev/Documents/report.pdf',{
    repo:mockRepo,
    onPreview
  });
  expect(openLocalCalls).toEqual([{
    path:'C:/Users/dev/Documents/report.pdf',
    root:'D:/rust/agent',
    requirement:'req-1'
  }]);

  // Clicking an inline image opens AttachmentPreviewDialog at matching gallery index.
  await dispatchMarkdownImage({src:'file:///D:/tmp/second.png',alt:'Second'},{
    repo:mockRepo,
    onPreview,
    collectGallery:()=>gallery
  });
  expect(previewCalls.length).toBe(1);
  expect(previewCalls[0].index).toBe(1);
  expect(previewCalls[0].images).toEqual(gallery);

  // Clicking an image link opens AttachmentPreviewDialog.
  await dispatchMarkdownLink('assets/first.png',{
    repo:mockRepo,
    onPreview,
    collectGallery:()=>gallery
  });
  expect(previewCalls.length).toBe(2);
  expect(previewCalls[1].index).toBe(0);

  // In-page anchor, blocked protocols, UNC, device, and protocol-relative targets trigger no action.
  await dispatchMarkdownLink('#section-top',{repo:mockRepo,onPreview});
  await dispatchMarkdownLink('javascript:alert(1)',{repo:mockRepo,onPreview});
  await dispatchMarkdownLink('//cdn.example.com/assets/logo.png',{repo:mockRepo,onPreview});
  await dispatchMarkdownLink('\\\\host\\share\\secret.png',{repo:mockRepo,onPreview});
  await dispatchMarkdownImage({src:'//cdn.example.com/assets/logo.png',alt:'ProtoRel'},{repo:mockRepo,onPreview});
  await dispatchMarkdownImage({src:'\\\\?\\C:\\Windows\\win.ini',alt:'Verbatim'},{repo:mockRepo,onPreview});
  expect(openedInspectors.length).toBe(2);
  expect(openLocalCalls.length).toBe(1);
  expect(previewCalls.length).toBe(2);

  // dispatchMarkdownImage uses repo/worktree context to block .git image paths inside repo and worktree.
  await dispatchMarkdownImage({src:'file:///D:/rust/agent/.git/hooks/evil.png',alt:'GitHook'},{
    repo:mockRepo,
    onPreview
  });
  await dispatchMarkdownImage({src:'file:///D:/rust/.worktrees/agent/cand-1/.git/evil.png',alt:'WtGit'},{
    repo:mockRepo,
    onPreview
  });
  expect(previewCalls.length).toBe(2);
  expect(openLocalCalls.length).toBe(1);

  // Cross-repo repoRoot override must NOT leak active repo's requirement or worktree into preview or /open-local-path.
  const otherRoot='D:/rust/other-repo';
  await dispatchMarkdownImage({src:'assets/other.png',alt:'Other'},{
    repo:mockRepo,
    repoRoot:otherRoot,
    onPreview
  });
  expect(previewCalls.length).toBe(3);
  expect(previewCalls[2]).toEqual({
    images:[{name:'Other',path:'assets/other.png',thumbnail:undefined,root:otherRoot}],
    index:0
  });
  expect('requirement' in previewCalls[2].images[0]).toBe(false);

  await dispatchMarkdownLink('file:///C:/Users/dev/Documents/other.pdf',{
    repo:mockRepo,
    repoRoot:otherRoot,
    onPreview
  });
  expect(openLocalCalls.length).toBe(2);
  expect(openLocalCalls[1]).toEqual({
    path:'C:/Users/dev/Documents/other.pdf',
    root:otherRoot
  });
  expect('requirement' in openLocalCalls[1]).toBe(false);

  // Active repo's worktree dir must NOT be mixed into cross-repo context when repoRoot overrides activeRepo.
  await dispatchMarkdownLink('file:///D:/rust/.worktrees/agent/cand-1/desktop/WorkbenchUI.tsx',{
    repo:mockRepo,
    repoRoot:otherRoot,
    onPreview
  });
  expect(openedInspectors.length).toBe(2);
  expect(openLocalCalls.length).toBe(3);
  expect(openLocalCalls[2]).toEqual({
    path:'D:/rust/.worktrees/agent/cand-1/desktop/WorkbenchUI.tsx',
    root:otherRoot
  });
  expect('requirement' in openLocalCalls[2]).toBe(false);

  // Outside-repo .git paths, cross-repo views pointing at active repo .git, and no-repo context must all be blocked.
  await dispatchMarkdownLink('file:///D:/other-repo/.git/config',{repo:mockRepo,onPreview});
  await dispatchMarkdownLink('D:/other-repo/.git',{repo:mockRepo,onPreview});
  await dispatchMarkdownLink('file:///D:/rust/agent/.git/config',{repo:mockRepo,repoRoot:otherRoot,onPreview});
  await dispatchMarkdownLink('file:///D:/other-repo/.git/config',{onPreview});
  await dispatchMarkdownImage({src:'file:///D:/other-repo/.git/evil.png',alt:'OutGitImg'},{repo:mockRepo,onPreview});
  await dispatchMarkdownImage({src:'file:///D:/rust/agent/.git/evil.png',alt:'CrossGitImg'},{repo:mockRepo,repoRoot:otherRoot,onPreview});
  await dispatchMarkdownImage({src:'file:///D:/other-repo/.git/evil.png',alt:'NoRepoGitImg'},{onPreview});
  expect(openedInspectors.length).toBe(2);
  expect(openLocalCalls.length).toBe(3);
  expect(previewCalls.length).toBe(3);
});
