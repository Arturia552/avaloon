import {TextView} from 'nsh/base';
import {expect,test} from 'nsh/test';
import {
  collectDocumentImages,isHttpUrl,isRelativePathLike,
  mapAbsolutePathToRepoRelative,parseFileUrlToPath,
  resolveMarkdownImage,resolveMarkdownTarget
} from './markdownLinks';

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
