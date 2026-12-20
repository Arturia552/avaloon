import type {DiffHunk,DiffLineRange,DiffSide} from 'nsh/base';
import {expect,test} from 'nsh/test';
import {DiffIndex,TextEngine} from 'workbench-native';
import {
  getNativeTextEngine,
  registerNativeEngines,
  type NativeTextEngine
} from '../../shared/nativeEngines';
import {
  filterSkills,
  prepareOutgoingSkills,
  removeSkillMention,
  skillAtCaret,
  skillMentions,
  splitLeadingSkills,
  type ChatSkill
} from '../../shared/skills';
import {
  createDiffIndex,
  createSingleFileDiffLineMap,
  diffSourceRange,
  extractFileDiff,
  hunkCodeReference,
  lineCodeReference,
  parsePatchStats,
  patchLines,
  selectedLineCodeReference
} from './diffReference';

const samplePatch=[
  'preamble text ignored before first header',
  'diff --git a/src/lib.rs b/src/lib.rs',
  'index 1111111..2222222 100644',
  '--- a/src/lib.rs',
  '+++ b/src/lib.rs',
  '@@ -1,3 +1,4 @@',
  ' fn a() {}',
  '-fn old() {}',
  '+fn new_one() {}',
  '+fn new_two() {}',
  ' fn tail() {}',
  '@@ -20,2 +21,2 @@',
  '-let before = "旧值";',
  '+let after = "新值 🚀";',
  ' // end',
  'diff --git a/old_name.txt b/new_name.txt',
  'similarity index 100%',
  'rename from old_name.txt',
  'rename to new_name.txt',
  'diff --git a/deleted.rs b/deleted.rs',
  'deleted file mode 100644',
  '--- a/deleted.rs',
  '+++ /dev/null',
  '@@ -1,2 +0,0 @@',
  '-gone_one',
  '-gone_two',
  'diff --git a/assets/logo.png b/assets/logo.png',
  'Binary files a/assets/logo.png and b/assets/logo.png differ',
  'diff --git "a/docs/\\344\\270\\255\\346\\226\\207 \\360\\237\\232\\200.md" "b/docs/\\344\\270\\255\\346\\226\\207 \\360\\237\\232\\200.md"',
  '--- "a/docs/\\344\\270\\255\\346\\226\\207 \\360\\237\\232\\200.md"',
  '+++ "b/docs/\\344\\270\\255\\346\\226\\207 \\360\\237\\232\\200.md"',
  '@@ -1 +1,3 @@',
  '-```',
  '+````',
  '+hello',
  '+````',
  ''
].join('\n');

const sampleCatalog:(ChatSkill & {tag:string})[]=[
  {name:'alpha',description:'包含 review 描述',tag:'t-alpha'},
  {name:'code-review-bot',description:'段前缀',tag:'t-seg'},
  {name:'myreview',description:'子串',tag:'t-sub'},
  {
    name:'review',
    description:'精确审查',
    workflows:[{name:'diff',description:'审查差异',deprecated:false}],
    tag:'t-review'
  },
  {name:'review-fast',description:'前缀',tag:'t-prefix'},
  {name:'simplify',description:'简化代码',tag:'t-simplify'}
];

test('DiffView endpoints use side-specific file offsets and keep existing reference ids',async()=>{
  const files=[{path:'new.ts'},{path:'deleted.ts'},{path:'logo.png',binary:true},{path:'dir:L9/renamed.ts'}];
  const calls:number[]=[];
  const view={
    async lineInfo(side:DiffSide,line:number){
      calls.push(line);
      if(line>2)return null;
      const file=line===0?(side==='new'?0:1):3;
      return {side,line,file,number:line===0?1:(side==='new'?40:18)+line};
    }
  };
  const single={side:'old',start:0,end:0} as const;
  expect(await diffSourceRange(view,single,files)).toEqual({path:'deleted.ts',startLine:1,endLine:1});
  expect(calls).toEqual([0]);
  expect(await diffSourceRange(view,{...single,side:'new'},files)).toEqual({path:'new.ts',startLine:1,endLine:1});
  const range={side:'new',start:1,end:2} as const;
  const source=await diffSourceRange(view,range,files);
  expect(source).toEqual({path:'dir:L9/renamed.ts',startLine:41,endLine:42});
  expect(await diffSourceRange(view,{...range,side:'old'},files)).toEqual({path:'dir:L9/renamed.ts',startLine:19,endLine:20});
  expect(await diffSourceRange(view,{...range,start:0},files)).toBeNull();
  expect(await diffSourceRange(view,{...range,end:3},files)).toBeNull();
  expect(await diffSourceRange(view,single,[files[0],files[2]])).toBeNull();
  const patch='diff --git a/before.ts b/dir:L9/renamed.ts\nrename from before.ts\nrename to dir:L9/renamed.ts\n@@ -19,2 +41,2 @@\n-old\n+```\n tail\n';
  const index=createDiffIndex(patch);
  expect(selectedLineCodeReference(source!,'new','```\ntail')).toEqual(index.lineCodeReference({...range,start:0,end:1}));
  index.dispose();
});

test('desktop native DiffIndex and TextEngine match pure JS fallback across diff queries',()=>{
  const hunk:DiffHunk={index:0,file:0,oldStart:1,oldLines:1,newStart:1,newLines:2};
  const delHunk:DiffHunk={index:1,file:2,oldStart:0,oldLines:2,newStart:0,newLines:0};
  const multiSpan:DiffLineRange={side:'new',start:3,end:8};
  const inverted:DiffLineRange={side:'new',start:5,end:4};
  const unicodePath='docs/中文 🚀.md';

  try{
    registerNativeEngines(null);
    const jsStats=parsePatchStats(samplePatch);
    const jsExtracted=extractFileDiff(samplePatch,unicodePath);
    const jsRenamed=extractFileDiff(samplePatch,'new_name.txt');
    const jsMissing=extractFileDiff(samplePatch,'missing.rs');
    const jsFiles=patchLines(samplePatch,[]);
    const jsHunk=hunkCodeReference(jsFiles,hunk);
    const jsDelHunk=hunkCodeReference(jsFiles,delHunk);
    const jsSpan=lineCodeReference(jsFiles,multiSpan);
    const jsInverted=lineCodeReference(jsFiles,inverted);

    const jsIndex=createDiffIndex(samplePatch);
    expect(jsIndex.stats()).toEqual(jsStats);
    expect(jsIndex.fileDiff(unicodePath)).toBe(jsExtracted);
    expect(jsIndex.hunkCodeReference(hunk)).toEqual(jsHunk);
    expect(jsIndex.lineCodeReference(multiSpan)).toEqual(jsSpan);
    jsIndex.dispose();
    expect(jsIndex.lineCodeReference(multiSpan)).toBe(null);

    registerNativeEngines({DiffIndex,TextEngine});
    expect(parsePatchStats(samplePatch)).toEqual(jsStats);
    expect(extractFileDiff(samplePatch,unicodePath)).toBe(jsExtracted);
    expect(extractFileDiff(samplePatch,'new_name.txt')).toBe(jsRenamed);
    expect(extractFileDiff(samplePatch,'missing.rs')).toBe(jsMissing);

    const nativeIndex=createDiffIndex(samplePatch);
    expect(nativeIndex.stats()).toEqual(jsStats);
    expect(nativeIndex.fileDiff(unicodePath)).toBe(jsExtracted);
    expect(nativeIndex.hunkCodeReference(hunk)).toEqual(jsHunk);
    expect(nativeIndex.hunkCodeReference(delHunk)).toEqual(jsDelHunk);
    expect(nativeIndex.lineCodeReference(multiSpan)).toEqual(jsSpan);
    expect(nativeIndex.lineCodeReference(inverted)).toEqual(jsInverted);
    nativeIndex.dispose();
    nativeIndex.dispose();
    expect(nativeIndex.lineCodeReference(multiSpan)).toBe(null);

    const rawNative=new DiffIndex(
      'diff --git a/a.rs b/a.rs\r\n--- a/a.rs\r\n+++ b/a.rs\r\n@@ -1 +1 @@\r\n-old\r\n+new\r\n',
      ['custom/path.rs']
    );
    expect(rawNative.fileCount).toBe(1);
    expect(rawNative.lineCodeReference({side:'new',start:0,end:0})).toEqual({
      id:'custom/path.rs:L1#new',
      path:'custom/path.rs',
      label:'custom/path.rs:L1',
      text:'custom/path.rs:L1\n```\nnew\n```'
    });
    rawNative.dispose();
    expect(()=>rawNative.fileCount).toThrow();
  }finally{
    registerNativeEngines(null);
  }
});

test('desktop native TextEngine matches pure JS fallback across skill lexical APIs',()=>{
  const mentionText=
    '请用$review.和🚀$simplify: 忽略 foo$a 1$b _$c $$d \\$e $-bad `$inline` `$unclosed\n$after-nl ```\n$fenced\n``` $tail';
  const caretText='🚀 $rev-iew 吧';
  const leadingText='$review\u3000$review $simplify';
  const outgoingBody='🚀 SKM SKMX 用$review.和$unknown再$simplify `$review`';

  try{
    registerNativeEngines(null);
    const jsMentions=skillMentions(mentionText);
    const jsCaret=skillAtCaret(caretText,7,7);
    const jsBareCaret=skillAtCaret('中文$',3,3);
    const jsCodeCaret=skillAtCaret('```rs\n$rev',10,10);
    const jsLeading=splitLeadingSkills(leadingText,sampleCatalog);
    const jsFiltered=filterSkills(sampleCatalog,'  REVIEW  ');
    const jsOutgoing=prepareOutgoingSkills(outgoingBody,sampleCatalog);
    const jsRemoved=removeSkillMention('$review $simplify 正文','review');

    registerNativeEngines({DiffIndex,TextEngine});
    expect(skillMentions(mentionText)).toEqual(jsMentions);
    expect(skillAtCaret(caretText,7,7)).toEqual(jsCaret);
    expect(skillAtCaret('中文$',3,3)).toEqual(jsBareCaret);
    expect(skillAtCaret('```rs\n$rev',10,10)).toEqual(jsCodeCaret);

    const nativeLeading=splitLeadingSkills(leadingText,sampleCatalog);
    expect(nativeLeading).toEqual(jsLeading);
    expect(nativeLeading.skills[0]).toBe(sampleCatalog[3]);

    const nativeFiltered=filterSkills(sampleCatalog,'  REVIEW  ');
    expect(nativeFiltered).toEqual(jsFiltered);
    expect(nativeFiltered[0]).toBe(sampleCatalog[3]);
    expect(nativeFiltered[0].tag).toBe('t-review');

    const nativeOutgoing=prepareOutgoingSkills(outgoingBody,sampleCatalog);
    expect(nativeOutgoing?.markdown).toBe(jsOutgoing?.markdown);
    expect(nativeOutgoing?.extensions).toEqual(jsOutgoing?.extensions);
    expect([...(nativeOutgoing?.byToken.entries()??[])]).toEqual([...(jsOutgoing?.byToken.entries()??[])]);
    expect(removeSkillMention('$review $simplify 正文','review')).toBe(jsRemoved);
  }finally{
    registerNativeEngines(null);
  }
});

test('desktop native DiffIndex matches pure JS fallback across single-file line mapping',()=>{
  const singleFilePatch=[
    'diff --git a/src/sample.ts b/src/sample.ts',
    'index 1111111..2222222 100644',
    '--- a/src/sample.ts',
    '+++ b/src/sample.ts',
    '@@ -1,3 +1,4 @@',
    ' const a = 1;',
    '-const oldLine = 2;',
    '+const newOne = 2;',
    '+const newTwo = 3;',
    ' const tail = 4;',
    '@@ -20,2 +21,2 @@',
    '-const gone = true;',
    '+const kept = true;',
    ' export {};'
  ].join('\n')+'\n';
  const truncatedRawPatch='@@ -10 +10 @@\r\n-old\r\n+new\r\n@@ -41,0 +42,3 @@\r\n+first\r\n+second';
  const deletionPatch='@@ -27,2 +26,0 @@\n-one\n-two';

  const probe=(patch:string)=>{
    const map=createSingleFileDiffLineMap(patch);
    const out={
      t1:map.toAnnotationTarget(2,2),
      t2:map.toAnnotationTarget(2,3),
      t3:map.toAnnotationTarget(10),
      t4:map.toAnnotationTarget(10,10,'old'),
      t5:map.toAnnotationTarget(20,20),
      t6:map.toAnnotationTarget(21,22),
      t7:map.toAnnotationTarget(1,10),
      t8:map.toAnnotationTarget(28),
      t9:map.toAnnotationTarget(42,42,'old'),
      t10:map.toAnnotationTarget(44),
      t11:map.toAnnotationTarget(42,44),
      t12:map.toAnnotationTarget(99,100),
      t13:map.toAnnotationTarget(Number.NaN),
      t14:map.toAnnotationTarget(0,1),
      r1:map.toSourceRange({side:'new',start:1,end:2}),
      r2:map.toSourceRange({side:'new',start:4,end:5}),
      r3:map.toSourceRange({side:'new',start:5,end:4}),
      r4:map.toSourceRange({side:'old',start:3,end:3}),
      r5:map.toSourceRange({side:'new',start:0,end:99}),
      r6:map.toSourceRange({side:'new',start:-5,end:-1}),
      r7:map.toSourceRange({side:'new',start:-1,end:1}),
      r8:map.toSourceRange({side:'new',start:0,end:Number.NaN})
    };
    map.dispose?.();
    map.dispose?.();
    return {
      ...out,
      afterTarget:map.toAnnotationTarget(2,2),
      afterRange:map.toSourceRange({side:'new',start:0,end:1})
    };
  };

  try{
    registerNativeEngines(null);
    const jsSingle=probe(singleFilePatch);
    const jsTruncated=probe(truncatedRawPatch);
    const jsDeletion=probe(deletionPatch);
    const jsMulti=probe(samplePatch);
    const jsEmpty=probe('');

    registerNativeEngines({DiffIndex,TextEngine});
    expect(probe(singleFilePatch)).toEqual(jsSingle);
    expect(probe(truncatedRawPatch)).toEqual(jsTruncated);
    expect(probe(deletionPatch)).toEqual(jsDeletion);
    expect(probe(samplePatch)).toEqual(jsMulti);
    expect(probe('')).toEqual(jsEmpty);

    expect(jsMulti.t1).toBeNull();
    expect(jsMulti.r1).toBeNull();
    expect(jsSingle.afterTarget).toBeNull();
    expect(jsSingle.afterRange).toBeNull();

    const rawNative=new DiffIndex(truncatedRawPatch);
    expect(rawNative.fileCount).toBe(0);
    expect(rawNative.annotationTarget(10)).toEqual({side:'new',line:0});
    expect(rawNative.annotationTarget(10,10,'old')).toEqual({side:'old',line:0});
    expect(rawNative.annotationTarget(42,44,null)).toEqual({side:'new',line:2});
    expect(rawNative.sourceRange('new',1,2)).toEqual({startLine:42,endLine:43});
    expect(rawNative.sourceRange('new',-5,-1)).toBeNull();
    rawNative.dispose();
    expect(()=>rawNative.annotationTarget(10)).toThrow();
  }finally{
    registerNativeEngines(null);
  }
});

test('desktop native TextEngine.compareVersions enforces SemVer precedence and rejects incomplete engines',()=>{
  const ordered=[
    '0.0.0-0',
    '0.0.0',
    '0.2.9',
    '0.2.10',
    '1.0.0-alpha',
    '1.0.0-alpha.1',
    '1.0.0-alpha.2',
    '1.0.0-alpha.10',
    '1.0.0-alpha.beta',
    '1.0.0-beta',
    '1.0.0-beta.2',
    '1.0.0-beta.11',
    '1.0.0-rc.1',
    '1.0.0',
    '2.0.0',
    '18446744073709551615.0.0',
    '18446744073709551616.0.0'
  ];
  for(let i=0;i<ordered.length;i++){
    expect(TextEngine.compareVersions(ordered[i],ordered[i])).toBe(0);
    for(let j=i+1;j<ordered.length;j++){
      expect(TextEngine.compareVersions(ordered[i],ordered[j])).toBe(-1);
      expect(TextEngine.compareVersions(ordered[j],ordered[i])).toBe(1);
    }
  }
  expect(TextEngine.compareVersions('1.0.0-99','1.0.0-0a')).toBe(-1);
  expect(TextEngine.compareVersions(' 1.2.3+build.1 ','1.2.3+build.2')).toBe(0);
  expect(TextEngine.compareVersions('1.2.3-beta.1+exp.1','1.2.3-beta.1')).toBe(0);
  for(const bad of ['','1.2','01.2.3','1.2.3-01','1.2.3-','1.2.3+','v1.2.3','1.2.3.4']){
    expect(TextEngine.compareVersions(bad,'1.0.0')).toBeNull();
    expect(TextEngine.compareVersions('1.0.0',bad)).toBeNull();
  }

  try{
    const incomplete={
      parsePatchStats:TextEngine.parsePatchStats,
      extractFileDiff:TextEngine.extractFileDiff,
      skillMentions:TextEngine.skillMentions,
      skillAtCaret:TextEngine.skillAtCaret,
      splitLeadingSkills:TextEngine.splitLeadingSkills,
      filterSkills:TextEngine.filterSkills,
      prepareOutgoingSkills:TextEngine.prepareOutgoingSkills,
      searchSnapshotSessions:TextEngine.searchSnapshotSessions
    };
    registerNativeEngines({TextEngine:incomplete as unknown as NativeTextEngine});
    expect(getNativeTextEngine()).toBeNull();

    registerNativeEngines({TextEngine});
    expect(getNativeTextEngine()?.compareVersions('0.2.10','0.2.9')).toBe(1);
  }finally{
    registerNativeEngines(null);
  }
});
