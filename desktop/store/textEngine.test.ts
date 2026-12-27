import type {DiffHunk,DiffLineRange} from 'nsh/base';
import {expect,test} from 'nsh/test';
import {DiffIndex,TextEngine} from 'workbench-native';
import {registerNativeEngines} from '../../shared/nativeEngines';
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
  extractFileDiff,
  hunkCodeReference,
  lineCodeReference,
  parsePatchStats,
  patchLines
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
