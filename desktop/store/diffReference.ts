import type {DiffFile,DiffHunk,DiffLine,DiffLineRange,DiffSide,DiffViewRef} from 'nsh/base';
import {
  getNativeDiffIndex,
  getNativeTextEngine,
  type NativeDiffFileStat,
  type NativeDiffIndex
} from '../../shared/nativeEngines';
import type {RequestFn,RequestOptions} from '../../shared/request';

type Line={number:number;text:string};
type FileLines={path:string;old:Line[];new:Line[]};

export type CodeReference={id:string;path:string;label:string;text:string};
export type CodeReferenceTarget={kind:'diff'|'source';path:string;line?:number;side?:DiffSide};
export type SourceSelection={path:string;startLine:number;endLine:number;text:string};
export type PatchFileStat={path:string;added:number;removed:number;binary?:boolean};
export type DiffAnnotationTarget={side:DiffSide;line:number};
export type DiffSourceLineSpan={startLine:number;endLine:number};
export type DiffSourceRange=DiffSourceLineSpan & {path:string};

type DiffLineReader={
  lineInfo(side:DiffSide,line:number):Promise<(DiffLine & {file?:number|null})|null>;
};

export async function diffSourceRange(
  view:DiffViewRef|DiffLineReader,range:DiffLineRange,files:readonly {path:string;binary?:boolean}[]
):Promise<DiffSourceRange|null>{
  const {side,start,end}=range;
  if(!('lineInfo' in view) || start<0 || end<start)return null;
  const first=view.lineInfo(side,start);
  const [from,to]=await Promise.all([first,start===end?first:view.lineInfo(side,end)]);
  if(!from || !to || from.file==null || from.file!==to.file || from.number<1 || to.number<from.number)return null;
  const file=files[from.file];
  if(!file?.path || file.binary)return null;
  return {path:file.path,startLine:from.number,endLine:to.number};
}

export interface SingleFileDiffLineMap{
  toAnnotationTarget(startLine:number,endLine?:number,side?:DiffSide):DiffAnnotationTarget|null;
  toSourceRange(range:DiffLineRange):DiffSourceLineSpan|null;
  dispose?:()=>void;
}

export interface DiffPatchIndex{
  stats():PatchFileStat[];
  fileDiff(targetPath:string):string;
  hunkCodeReference(h:DiffHunk):CodeReference|null;
  lineCodeReference(range:DiffLineRange):CodeReference|null;
  dispose():void;
}

export function createDiffViewIndex(current:DiffViewRef,text:string,path:string){
  let files:Promise<DiffFile[]>|undefined;
  let index:DiffPatchIndex|undefined;
  let map:SingleFileDiffLineMap|undefined;
  let last:{range:DiffLineRange;source:Promise<DiffSourceRange|null>}|undefined;
  const lineMap=()=>map??=createSingleFileDiffLineMap(text);

  async function resolve(range:DiffLineRange,list:DiffFile[]){
    const source=await diffSourceRange(current,range,list).catch(()=>null);
    const singlePath=list[0]?.path || path;
    if(source || list.length>1 || !singlePath || list[0]?.binary)return source;
    const span=lineMap().toSourceRange(range);
    return span?{path:singlePath,...span}:null;
  }

  return {
    current,lineMap,
    files:()=>files??=current.files().catch(()=>[]),
    index:(list:DiffFile[])=>index??=createDiffIndex(text,list.map(f=>f.path)),
    fileDiff:(target:string)=>index?.fileDiff(target)??extractFileDiff(text,target),
    source(range:DiffLineRange,list:DiffFile[]){
      if(!last || last.range.side!==range.side || last.range.start!==range.start || last.range.end!==range.end){
        last={range,source:resolve(range,list)};
      }
      return last.source;
    },
    dispose:()=>{index?.dispose();map?.dispose?.();}
  };
}

const utf8Encoder=new TextEncoder();
const utf8Decoder=new TextDecoder();

function normalizeStat(stat:NativeDiffFileStat):PatchFileStat{
  return stat.binary
    ? {path:stat.path,added:stat.added,removed:stat.removed,binary:true}
    : {path:stat.path,added:stat.added,removed:stat.removed};
}

function stripPrefix(value:string,prefix:string):string{
  return value.startsWith(prefix)?value.slice(prefix.length):value;
}

function trimEndTabs(s:string):string{
  let end=s.length;
  while(end>0 && s.charCodeAt(end-1)===9)end--;
  return end===s.length?s:s.slice(0,end);
}

function splitQuotedToken(s:string):[string,string]|null{
  if(!s.startsWith('"'))return null;
  let escaped=false;
  for(let i=1;i<s.length;i++){
    if(escaped){
      escaped=false;
    }else if(s[i]==='\\'){
      escaped=true;
    }else if(s[i]==='"'){
      return [s.slice(0,i+1),s.slice(i+1)];
    }
  }
  return null;
}

function unquoteGitPath(s:string):string{
  if(s.length<2 || s[0]!=='"' || s[s.length-1]!=='"')return s;
  const inner=s.slice(1,-1);
  const out:number[]=[];
  for(let i=0;i<inner.length;i++){
    if(inner[i]==='\\' && i+1<inner.length){
      const next=inner[++i];
      if(next==='"')out.push(0x22);
      else if(next==='\\')out.push(0x5c);
      else if(next==='t')out.push(0x09);
      else if(next==='n')out.push(0x0a);
      else if(next==='r')out.push(0x0d);
      else if(next==='a')out.push(0x07);
      else if(next==='b')out.push(0x08);
      else if(next==='f')out.push(0x0c);
      else if(next==='v')out.push(0x0b);
      else if(
        next>='0' && next<='7'
        && i+2<inner.length
        && inner[i+1]>='0' && inner[i+1]<='7'
        && inner[i+2]>='0' && inner[i+2]<='7'
      ){
        out.push(((next.charCodeAt(0)-48)<<6)|((inner.charCodeAt(i+1)-48)<<3)|(inner.charCodeAt(i+2)-48));
        i+=2;
      }else{
        for(const b of utf8Encoder.encode(next))out.push(b);
      }
    }else{
      const code=inner.charCodeAt(i);
      if(code<0x80){
        out.push(code);
      }else{
        const cp=inner.codePointAt(i)!;
        const ch=String.fromCodePoint(cp);
        if(cp>0xffff)i++;
        for(const b of utf8Encoder.encode(ch))out.push(b);
      }
    }
  }
  return utf8Decoder.decode(new Uint8Array(out));
}

type PathPairSeps={
  sep:string;
  quotedB:string;
  plainB:string;
  allowUnseparatedQuoted:boolean;
};

const diffGitPairSeps:PathPairSeps={
  sep:' ',
  quotedB:' "b/',
  plainB:' b/',
  allowUnseparatedQuoted:true
};

const binaryPairSeps:PathPairSeps={
  sep:' and ',
  quotedB:' and "b/',
  plainB:' and b/',
  allowUnseparatedQuoted:false
};

function unquotePrefixed(raw:string,prefix:string):string{
  return stripPrefix(unquoteGitPath(raw),prefix);
}

function splitGitPathPair(s:string,seps:PathPairSeps):[string,string,boolean]|null{
  if(s.startsWith('"')){
    const quoted=splitQuotedToken(s);
    if(quoted){
      if(quoted[1].startsWith(seps.sep))return [quoted[0],quoted[1].slice(seps.sep.length),true];
      if(seps.allowUnseparatedQuoted)return [quoted[0],quoted[1],true];
    }
  }
  const sepLen=seps.sep.length;
  if(s.startsWith('a/') && s.length>=sepLen+6 && (s.length-sepLen)%2===0){
    const mid=(s.length-sepLen)/2;
    if(s.slice(mid,mid+sepLen)===seps.sep){
      const left=s.slice(0,mid),right=s.slice(mid+sepLen);
      if(left.startsWith('a/') && right.startsWith('b/')){
        const l=left.slice(2);
        if(l && l===right.slice(2))return [left,right,true];
      }
    }
  }
  const idx=s.lastIndexOf(seps.quotedB);
  const split=idx>=0?idx:s.lastIndexOf(seps.plainB);
  return split>=0?[s.slice(0,split),s.slice(split+sepLen),false]:null;
}

function parseDiffGitPaths(rest:string):[string,string]{
  const pair=splitGitPathPair(rest,diffGitPairSeps);
  return pair?[unquotePrefixed(pair[0],'a/'),unquotePrefixed(pair[1],'b/')]:['',''];
}

function applyBinaryFiles(inner:string,state:{path:string;oldPath:string;deleted:boolean}){
  const setOld=(token:string)=>{
    const raw=unquoteGitPath(token);
    if(raw!=='/dev/null')state.oldPath=stripPrefix(raw,'a/');
  };
  const setNew=(token:string)=>{
    const raw=unquoteGitPath(token);
    if(raw==='/dev/null')state.deleted=true;
    else state.path=stripPrefix(raw,'b/');
  };
  if(inner.endsWith(' and /dev/null')){
    state.deleted=true;
    setOld(inner.slice(0,-14));
    return;
  }
  if(inner.startsWith('/dev/null and ')){
    const right=unquoteGitPath(inner.slice(14));
    if(right!=='/dev/null')state.path=stripPrefix(right,'b/');
    return;
  }
  const pair=splitGitPathPair(inner,binaryPairSeps);
  if(!pair)return;
  if(pair[2]){
    setOld(pair[0]);
    setNew(pair[1]);
  }else if(!state.path){
    state.path=unquotePrefixed(pair[1],'b/');
  }
}

function parseSectionHeader(section:string):{path:string;binary:boolean;hunkStart:number}{
  const state={path:'',oldPath:'',deleted:false};
  let binary=false;
  let start=0;
  let hunkStart=section.length;
  let first=true;
  while(start<section.length){
    const nl=section.indexOf('\n',start);
    const rawEnd=nl<0?section.length:nl;
    const end=rawEnd>start && section[rawEnd-1]==='\r'?rawEnd-1:rawEnd;
    const line=section.slice(start,end);
    start=nl<0?section.length:nl+1;
    if(first){
      first=false;
      if(line.startsWith('diff --git ')){
        [state.oldPath,state.path]=parseDiffGitPaths(line.slice(11));
        continue;
      }
    }
    if(line.startsWith('@@ ')){
      hunkStart=start;
      break;
    }
    if(line.startsWith('rename to '))state.path=unquoteGitPath(line.slice(10));
    else if(line.startsWith('rename from '))state.oldPath=unquoteGitPath(line.slice(12));
    else if(line.startsWith('copy to '))state.path=unquoteGitPath(line.slice(8));
    else if(line.startsWith('copy from '))state.oldPath=unquoteGitPath(line.slice(10));
    else if(line.startsWith('--- ')){
      const raw=unquoteGitPath(trimEndTabs(line.slice(4)));
      if(raw!=='/dev/null')state.oldPath=stripPrefix(raw,'a/');
    }else if(line.startsWith('+++ ')){
      const raw=unquoteGitPath(trimEndTabs(line.slice(4)));
      if(raw==='/dev/null')state.deleted=true;
      else state.path=stripPrefix(raw,'b/');
    }else if(line==='GIT binary patch'){
      binary=true;
    }else if(line.startsWith('Binary files ') && line.endsWith(' differ')){
      binary=true;
      applyBinaryFiles(line.slice(13,-7),state);
    }
  }
  const resolved=state.deleted && state.oldPath?state.oldPath:(state.path || state.oldPath);
  return {path:resolved,binary,hunkStart};
}

function splitDiffSections(patch:string):string[]{
  if(!patch)return [];
  const marker='\ndiff --git ';
  let pos=0;
  if(!patch.startsWith('diff --git ')){
    const first=patch.indexOf(marker);
    if(first<0)return [];
    pos=first+1;
  }
  const sections:string[]=[];
  while(pos<patch.length){
    const next=patch.indexOf(marker,pos);
    if(next<0){
      sections.push(patch.slice(pos));
      break;
    }
    sections.push(patch.slice(pos,next+1));
    pos=next+1;
  }
  return sections;
}

function resolveSectionHeader(
  section:string,
  index:number,
  pathOverrides?:readonly string[]|null
):{path:string;binary:boolean;hunkStart:number}{
  const header=parseSectionHeader(section);
  if(pathOverrides && index<pathOverrides.length){
    return {path:pathOverrides[index]??header.path,binary:header.binary,hunkStart:header.hunkStart};
  }
  return header;
}

function parsePatchStatsFallback(patch:string,pathOverrides?:readonly string[]|null):PatchFileStat[]{
  if(!patch)return [];
  const out:PatchFileStat[]=[];
  const sections=splitDiffSections(patch);
  for(let index=0;index<sections.length;index++){
    const section=sections[index];
    const {path,binary,hunkStart}=resolveSectionHeader(section,index,pathOverrides);
    if(!path)continue;
    let added=0,removed=0;
    let pos=hunkStart;
    while(pos<section.length){
      const nl=section.indexOf('\n',pos);
      const rawEnd=nl<0?section.length:nl;
      const end=rawEnd>pos && section[rawEnd-1]==='\r'?rawEnd-1:rawEnd;
      const line=section.slice(pos,end);
      pos=nl<0?section.length:nl+1;
      if(line.startsWith('@@ '))continue;
      if(line.startsWith('+'))added++;
      else if(line.startsWith('-'))removed++;
    }
    out.push(binary?{path,added,removed,binary:true}:{path,added,removed});
  }
  return out;
}

function extractFileDiffFallback(patch:string,targetPath:string,pathOverrides?:readonly string[]|null):string{
  if(!patch || !targetPath)return '';
  const sections=splitDiffSections(patch);
  for(let index=0;index<sections.length;index++){
    const section=sections[index];
    if(resolveSectionHeader(section,index,pathOverrides).path===targetPath)return section;
  }
  return '';
}

type HunkLines={first:number;offset:number;count:number};

// Count only rows present in the patch. The last hunk may be truncated.
function indexSection(section:string,rows?:{old:Line[];new:Line[]}){
  const runs:{old:HunkLines[];new:HunkLines[]}={old:[],new:[]};
  const offsets={old:0,new:0};
  let inside=false;
  for(let pos=0;pos<section.length;){
    const nl=section.indexOf('\n',pos);
    const end=nl<0?section.length:nl;
    const prefix=section[pos];
    if(prefix==='@'){
      const header=/^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@/.exec(section.slice(pos,end));
      if(header){
        inside=true;
        runs.old.push({first:Number(header[1]),offset:offsets.old,count:0});
        runs.new.push({first:Number(header[2]),offset:offsets.new,count:0});
      }
    }else if(inside && (prefix===' ' || prefix==='-' || prefix==='+')){
      const text=rows?section.slice(pos+1,section[end-1]==='\r'?end-1:end):'';
      if(prefix!=='+')add('old',text);
      if(prefix!=='-')add('new',text);
    }
    pos=end+1;
  }
  function add(side:DiffSide,text:string){
    const run=runs[side].at(-1)!;
    rows?.[side].push({number:run.first+run.count,text});
    run.count++;
    offsets[side]++;
  }
  return runs;
}

export function patchLines(patch:string,paths:string[]):FileLines[]{
  return splitDiffSections(patch).map((section,index)=>{
    const file:FileLines={path:paths[index]??parseSectionHeader(section).path,old:[],new:[]};
    indexSection(section,file);
    return file;
  });
}

export function createSingleFileDiffLineMap(patch:string):SingleFileDiffLineMap{
  if(!patch){
    return {
      toAnnotationTarget:()=>null,
      toSourceRange:()=>null,
      dispose(){}
    };
  }
  const NativeDiffIndexCtor=getNativeDiffIndex();
  if(NativeDiffIndexCtor){
    let instance:NativeDiffIndex|null=new NativeDiffIndexCtor(patch);
    if(typeof instance.annotationTarget==='function' && typeof instance.sourceRange==='function'){
      return {
        toAnnotationTarget(startLine,endLine=startLine,side){
          if(!instance || !Number.isFinite(startLine))return null;
          const start=Math.max(1,Math.trunc(startLine));
          const end=Number.isFinite(endLine)?Math.max(start,Math.trunc(endLine)):start;
          return instance.annotationTarget(start,end,side??null);
        },
        toSourceRange({side,start,end}){
          if(!instance || !Number.isFinite(start) || !Number.isFinite(end))return null;
          const lo=Math.max(0,Math.trunc(Math.min(start,end)));
          const hi=Math.trunc(Math.max(start,end));
          if(hi<0)return null;
          return instance.sourceRange(side,lo,hi);
        },
        dispose(){
          const target=instance;
          instance=null;
          target?.dispose();
        }
      };
    }
    instance.dispose();
  }
  const sections=splitDiffSections(patch);
  const runs=indexSection(sections.length>1?'':sections[0]??patch);
  let disposed=false;

  function target(side:DiffSide,start:number,end:number):DiffAnnotationTarget|null{
    const run=runs[side].findLast(r=>r.count>0 && r.first<=end);
    if(!run)return null;
    const number=Math.min(end,run.first+run.count-1);
    return number<start?null:{side,line:run.offset+number-run.first};
  }

  return {
    toAnnotationTarget(startLine,endLine=startLine,side){
      if(disposed || !Number.isFinite(startLine))return null;
      const start=Math.max(1,Math.trunc(startLine));
      const end=Number.isFinite(endLine)?Math.max(start,Math.trunc(endLine)):start;
      if(side)return target(side,start,end);
      return target('new',end,end)??target('old',end,end)
        ??(end>start?target('new',start,end)??target('old',start,end):null);
    },
    toSourceRange({side,start,end}){
      if(disposed || !Number.isFinite(start) || !Number.isFinite(end))return null;
      const lo=Math.max(0,Math.trunc(Math.min(start,end)));
      const hi=Math.trunc(Math.max(start,end));
      const first=runs[side].findLast(r=>r.count>0 && r.offset<=lo);
      const last=runs[side].findLast(r=>r.count>0 && r.offset<=hi);
      if(!first || !last || lo>=first.offset+first.count)return null;
      return {startLine:first.first+lo-first.offset,endLine:last.first+Math.min(last.count-1,hi-last.offset)};
    },
    dispose(){disposed=true;}
  };
}

export function parsePatchStats(patch:string):PatchFileStat[]{
  if(!patch)return [];
  const native=getNativeTextEngine();
  if(native)return native.parsePatchStats(patch).map(normalizeStat);
  return parsePatchStatsFallback(patch);
}

export function extractFileDiff(patch:string,targetPath:string):string{
  if(!patch || !targetPath)return '';
  const native=getNativeTextEngine();
  if(native)return native.extractFileDiff(patch,targetPath)??'';
  return extractFileDiffFallback(patch,targetPath);
}

export function createDiffIndex(patch:string,paths?:string[]):DiffPatchIndex{
  const pathOverrides=paths && paths.length?[...paths]:null;
  const NativeDiffIndexCtor=getNativeDiffIndex();
  if(NativeDiffIndexCtor){
    let instance:NativeDiffIndex|null=new NativeDiffIndexCtor(patch,pathOverrides);
    return {
      stats(){return instance?instance.stats().map(normalizeStat):[];},
      fileDiff(targetPath:string){return instance && targetPath?(instance.fileDiff(targetPath)??''):'';},
      hunkCodeReference(h:DiffHunk){return instance?instance.hunkCodeReference(h):null;},
      lineCodeReference(range:DiffLineRange){return instance?instance.lineCodeReference(range):null;},
      dispose(){
        const target=instance;
        instance=null;
        target?.dispose();
      }
    };
  }
  let source:string|null=patch;
  let overrides:string[]|null=pathOverrides;
  let cachedFiles:FileLines[]|null=null;
  const ensureFiles=()=>source===null?[]:(cachedFiles??=patchLines(source,overrides??[]));
  return {
    stats(){return source===null?[]:parsePatchStatsFallback(source,overrides);},
    fileDiff(targetPath:string){return source===null?'':extractFileDiffFallback(source,targetPath,overrides);},
    hunkCodeReference(h:DiffHunk){return source===null?null:hunkCodeReference(ensureFiles(),h);},
    lineCodeReference(range:DiffLineRange){return source===null?null:lineCodeReference(ensureFiles(),range);},
    dispose(){source=null;overrides=null;cachedFiles=null;}
  };
}

function lineSpan(path:string,first:number,last:number){
  return path+':L'+first+(last!==first?'-L'+last:'');
}

export {lineSpan};

export function selectedLineCodeReference({path,startLine,endLine}:DiffSourceRange,side:DiffSide,text:string):CodeReference{
  const label=lineSpan(path,startLine,endLine);
  return {id:label+'#'+side,path,label,text:quote(label,text)};
}

function quote(label:string,text:string){
  let fence='```';
  for(const match of text.matchAll(/^ {0,3}(`{3,})[ \t]*\r?$/gm)){
    if(match[1].length>=fence.length)fence=match[1]+'`';
  }
  return label+'\n'+fence+'\n'+text+'\n'+fence;
}

export function sourceCodeReference({path,startLine,endLine,text}:SourceSelection):CodeReference{
  if(!path.trim() || /^([a-z]:|[/\\])/i.test(path) || path.split(/[/\\]/).includes('..')){
    throw new Error('请选择仓库内的文件');
  }
  if(!Number.isSafeInteger(startLine) || !Number.isSafeInteger(endLine) || startLine<1 || endLine<startLine || !text.length){
    throw new Error('所选代码范围无效，请重新选择代码行');
  }
  const label=lineSpan(path,startLine,endLine);
  return {id:label+'#source',path,label,text:quote(label,text)};
}

export async function askSourceQuestion(request:RequestFn,input:SourceSelection & {question:string},options?:RequestOptions):Promise<string>{
  const reference=sourceCodeReference(input);
  const {answer}=await request<{answer:string}>('/source/question',{question:input.question,reference},options);
  return answer;
}

export function hunkCodeReference(files:FileLines[],h:DiffHunk):CodeReference|null{
  const file=files[h.file];
  if(!file?.path)return null;
  const removed=file.old.slice(h.oldStart,h.oldStart+h.oldLines);
  const added=file.new.slice(h.newStart,h.newStart+h.newLines);
  const range=added.length?added:removed;
  if(!range.length)return null;
  const first=range[0].number,last=range[range.length-1].number;
  const label=lineSpan(file.path,first,last);
  const text=quote(label,[...removed.map(l=>'-'+l.text),...added.map(l=>'+'+l.text)].join('\n'));
  const id=label+'#'+[h.oldStart,h.oldLines,h.newStart,h.newLines].join(',');
  return {id,path:file.path,label,text};
}

export function lineCodeReference(files:FileLines[],range:DiffLineRange):CodeReference|null{
  if(range.end<range.start)return null;
  const refs:string[]=[];
  const labels:string[]=[];
  let firstPath='';
  let offset=0;
  for(const file of files){
    const side=file[range.side];
    const rows=side.slice(Math.max(0,range.start-offset),Math.max(0,range.end-offset+1));
    offset+=side.length;
    if(!file.path)continue;
    for(let i=0;i<rows.length;){
      let end=i+1;
      while(end<rows.length && rows[end].number===rows[end-1].number+1)end++;
      if(!firstPath)firstPath=file.path;
      const label=lineSpan(file.path,rows[i].number,rows[end-1].number);
      labels.push(label);
      refs.push(quote(label,rows.slice(i,end).map(l=>l.text).join('\n')));
      i=end;
    }
  }
  if(!refs.length)return null;
  const label=labels.length===1?labels[0]:labels[0]+' (+'+(labels.length-1)+')';
  return {id:labels.join(',')+'#'+range.side,path:firstPath,label,text:refs.join('\n\n')};
}

export function hunkReference(files:FileLines[],h:DiffHunk){
  return hunkCodeReference(files,h)?.text??'';
}

export function lineReference(files:FileLines[],range:DiffLineRange){
  return lineCodeReference(files,range)?.text??'';
}

function parsePositiveLine(raw:string|undefined):number|undefined{
  if(!raw)return undefined;
  const line=Number(raw);
  return Number.isSafeInteger(line) && line>=1?line:undefined;
}

function parseReferenceLine(text:string,path:string,allowMulti:boolean):number|undefined{
  if(!text)return undefined;
  if(path && text.startsWith(path)){
    const match=/^:L(\d+)(?:-L(\d+))?(?: \(\+\d+\))?(?:,|$)/.exec(text.slice(path.length));
    if(match)return parsePositiveLine(match[1]);
  }
  if(allowMulti){
    const multiMatch=/:L(\d+)(?:-L(\d+))?,/.exec(text);
    if(multiMatch)return parsePositiveLine(multiMatch[1]);
  }
  const tailMatch=/:L(\d+)(?:-L(\d+))?(?: \(\+\d+\))?$/.exec(text);
  return parsePositiveLine(tailMatch?.[1]);
}

export function parseCodeReferenceTarget(ref:Pick<CodeReference,'id'|'path'|'label'>):CodeReferenceTarget{
  const id=ref.id??'';
  const hash=id.lastIndexOf('#');
  const suffix=hash>=0?id.slice(hash+1):'';
  let kind:'diff'|'source'='diff';
  let side:DiffSide|undefined='new';
  let idHead=id;
  if(suffix==='source'){
    kind='source';
    side=undefined;
    idHead=id.slice(0,hash);
  }else if(suffix==='old' || suffix==='new'){
    side=suffix;
    idHead=id.slice(0,hash);
  }else{
    const hunk=/^(\d+),(\d+),(\d+),(\d+)$/.exec(suffix);
    if(hunk){
      const oldLines=Number(hunk[2]);
      const newLines=Number(hunk[4]);
      side=newLines===0 && oldLines>0?'old':'new';
      idHead=id.slice(0,hash);
    }
  }
  const rawPath=ref.path??'';
  const line=parseReferenceLine(ref.label??'',rawPath,false)??parseReferenceLine(idHead,rawPath,true);
  let path=rawPath;
  if(!path){
    const sourceText=ref.label || idHead;
    const stripped=sourceText.split(/:L\d+(?:-L\d+)?(?: \(\+\d+\))?(?:,|$)/)[0];
    if(stripped)path=stripped;
  }
  return {
    kind,
    path,
    ...(line!==undefined?{line}:{}),
    ...(side!==undefined?{side}:{})
  };
}
