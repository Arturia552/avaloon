import type {TextViewBlock,TextViewDocument,TextViewImage,TextViewInline} from 'nsh/base';
import {
  isImageFilename,mobileUploadPrefix,parseMobileUploadRef,parseRepoFileRef,repoFilePrefix
} from '../shared/chat';
import {boardFilePrefix,parseBoardFileRef} from './store/boardAttachments';

export interface MarkdownLinkContext{
  repoRoot?:string|null;
  worktreeDirs?:readonly (string|null|undefined)[];
}

export type MarkdownImageSourceKind='data'|'board-file'|'repo-file'|'mobile-upload'|'local'|'relative'|'remote';

export type ResolvedMarkdownTarget=
  | {kind:'external';url:string;raw:string}
  | {kind:'anchor';anchor:string;raw:string}
  | {kind:'blocked';protocol:string;reason:string;raw:string}
  | {kind:'invalid';reason:string;raw:string}
  | {
      kind:'image';
      source:MarkdownImageSourceKind;
      path:string;
      name:string;
      displayPath:string;
      raw:string;
    }
  | {
      kind:'repo-file';
      file:string;
      line?:number;
      endLine?:number;
      displayPath:string;
      raw:string;
    }
  | {
      kind:'local-path';
      path:string;
      displayPath:string;
      line?:number;
      endLine?:number;
      isDirectory?:boolean;
      raw:string;
    };

export interface ExtractedMarkdownImage{
  src:string;
  path:string;
  name:string;
  displayPath:string;
  source:MarkdownImageSourceKind;
  alt?:string;
  title?:string;
}

const SAFE_DATA_IMAGE_RE=/^data:image\/(png|jpe?g|webp|gif|bmp)(?:;[^,]*)?,/i;
const URI_SCHEME_RE=/^([A-Za-z][A-Za-z0-9+.-]+):/;
const WINDOWS_DRIVE_RE=/^[A-Za-z]:(?:\/|$)/;
const WINDOWS_DRIVE_RELATIVE_RE=/^[A-Za-z]:(?![\\/]|$)/;
const LEADING_SLASH_DRIVE_RE=/^\/(?=[A-Za-z]:(?:\/|$))/;
const FORBIDDEN_LEADING_SLASH_PAIR_RE=/^[\\/]{2}/;
const FORBIDDEN_SINGLE_SLASH_VERBATIM_RE=/^[\\/]\?[\\/]/;
const FORBIDDEN_FILE_AUTHORITY_DEVICE_RE=/^(?:\?|\.)[\\/]/;
const BLOCKED_UNC_DEVICE_REASON='不支持访问网络共享、设备或协议相对路径';
const DANGEROUS_SCHEMES=new Set([
  'javascript:','vbscript:','jscript:','livescript:','mocha:',
  'data:','blob:','about:','chrome:','ms-msdt:','cmd:','shell:'
]);
const KNOWN_NON_FILE_SCHEMES=new Set([
  'http:','https:','file:','repo-file:','board-file:',
  'mailto:','tel:','sms:','urn:','geo:','sip:','sips:',
  'ftp:','ftps:','ssh:','git:','ws:','wss:'
]);

export function isInlineImageDataUrl(raw:string):boolean{
  return SAFE_DATA_IMAGE_RE.test(raw.trim());
}

export function isHttpUrl(raw:string):boolean{
  const trimmed=raw.trim();
  if(!/^https?:\/\//i.test(trimmed))return false;
  try{
    const parsed=new URL(trimmed);
    return (parsed.protocol==='http:' || parsed.protocol==='https:') && !!parsed.hostname;
  }catch{
    return false;
  }
}

export function safeDecodeURIComponent(value:string):string{
  if(!value.includes('%'))return value;
  try{
    return decodeURIComponent(value);
  }catch{
    return value.replace(/(?:%[0-9A-Fa-f]{2})+/g,match=>{
      try{return decodeURIComponent(match);}
      catch{return match;}
    });
  }
}

function isForbiddenUncOrDevicePath(raw:string):boolean{
  if(!raw)return false;
  if(FORBIDDEN_LEADING_SLASH_PAIR_RE.test(raw))return true;
  if(raw.includes('%')){
    const decoded=safeDecodeURIComponent(raw);
    if(FORBIDDEN_LEADING_SLASH_PAIR_RE.test(decoded))return true;
  }
  return false;
}

function isWindowsDriveRelativePath(raw:string):boolean{
  return WINDOWS_DRIVE_RELATIVE_RE.test(raw);
}

function isRootFileLineRelativeCandidate(trimmed:string):boolean{
  const {base}=stripQueryAndFragment(trimmed);
  if(!base || base.includes('://'))return false;
  const schemeMatch=URI_SCHEME_RE.exec(base);
  if(!schemeMatch)return false;
  const protocol=schemeMatch[0].toLowerCase();
  if(DANGEROUS_SCHEMES.has(protocol) || KNOWN_NON_FILE_SCHEMES.has(protocol))return false;
  const stripped=stripLineSpecFromPath(base);
  return stripped.line!==undefined && stripped.path===schemeMatch[1];
}

export function isRelativePathLike(path:string):boolean{
  const trimmed=stripOuterAngles(path);
  if(!trimmed)return false;
  if(trimmed.startsWith('#'))return false;
  if(trimmed.startsWith(repoFilePrefix) || trimmed.startsWith(boardFilePrefix) || trimmed.startsWith(mobileUploadPrefix))return false;
  if(isInlineImageDataUrl(trimmed) || isHttpUrl(trimmed) || /^file:/i.test(trimmed))return false;
  if(isForbiddenUncOrDevicePath(trimmed))return false;
  const {base}=stripQueryAndFragment(trimmed);
  if(!base)return false;
  if(isWindowsDriveRelativePath(base))return false;
  if(URI_SCHEME_RE.test(trimmed) && !isRootFileLineRelativeCandidate(trimmed))return false;
  const decodedBase=safeDecodeURIComponent(base);
  if(isForbiddenUncOrDevicePath(decodedBase) || isWindowsDriveRelativePath(decodedBase))return false;
  const slashes=decodedBase.replace(/\\/g,'/').replace(LEADING_SLASH_DRIVE_RE,'');
  return !WINDOWS_DRIVE_RE.test(slashes) && !slashes.startsWith('/');
}

function stripOuterAngles(raw:string):string{
  const trimmed=raw.trim();
  if(trimmed.length>=2 && trimmed.startsWith('<') && trimmed.endsWith('>')){
    return trimmed.slice(1,-1).trim();
  }
  return trimmed;
}

function stripQueryAndFragment(input:string):{base:string;query:string;fragment:string}{
  const hashIdx=input.indexOf('#');
  const beforeHash=hashIdx>=0?input.slice(0,hashIdx):input;
  const fragment=hashIdx>=0?input.slice(hashIdx+1):'';
  const queryIdx=beforeHash.indexOf('?');
  const base=queryIdx>=0?beforeHash.slice(0,queryIdx):beforeHash;
  const query=queryIdx>=0?beforeHash.slice(queryIdx+1):'';
  return {base,query,fragment};
}

function normalizeAbsoluteFsPath(rawPath:string):{path:string;isDir:boolean}|null{
  if(isForbiddenUncOrDevicePath(rawPath))return null;
  let p=rawPath.replace(/\\/g,'/').replace(LEADING_SLASH_DRIVE_RE,'');
  if(!p || p.startsWith('//'))return null;

  let prefix='';
  let rest='';
  if(WINDOWS_DRIVE_RE.test(p)){
    prefix=p.slice(0,2);
    rest=p.slice(2);
    if(rest.startsWith('/'))rest=rest.slice(1);
    else if(rest.length>0)return null;
  }else if(p.startsWith('/')){
    prefix='/';
    rest=p.slice(1);
  }else{
    return null;
  }

  const trailingSlash=p.endsWith('/') || rest==='';
  const segments:string[]=[];
  for(const seg of rest.split('/')){
    if(!seg || seg==='.')continue;
    if(seg==='..'){
      if(segments.length>0)segments.pop();
      continue;
    }
    segments.push(seg);
  }

  let normalized:string;
  if(prefix==='/'){
    normalized='/'+segments.join('/');
  }else{
    normalized=segments.length?prefix+'/'+segments.join('/'):prefix+'/';
  }
  const isDir=trailingSlash || segments.length===0;
  return {path:normalized,isDir};
}

function normalizeRelativeSegments(rawPath:string):{path:string;escaped:boolean;isDir:boolean}{
  const slashes=rawPath.replace(/\\/g,'/');
  const isDir=slashes.endsWith('/') || slashes==='.' || slashes==='./';
  const parts:string[]=[];
  let escaped=false;
  for(const seg of slashes.split('/')){
    if(!seg || seg==='.')continue;
    if(seg==='..'){
      if(parts.length>0)parts.pop();
      else escaped=true;
      continue;
    }
    parts.push(seg);
  }
  return {path:parts.join('/'),escaped,isDir:isDir && parts.length>=0};
}

function isGitInternalPath(relPath:string):boolean{
  return relPath.split('/').some(seg=>seg.toLowerCase()==='.git');
}

function isWindowsFsPath(path:string):boolean{
  return WINDOWS_DRIVE_RE.test(path);
}

function trimTrailingSlash(dir:string):string{
  if(dir==='/')return '/';
  if(/^[A-Za-z]:\/$/.test(dir))return dir.slice(0,2);
  return dir.replace(/\/+$/,'');
}

export function normalizeRepoRootKey(root:string):string{
  const trimmed=root.trim();
  if(!trimmed)return '';
  const norm=normalizeAbsoluteFsPath(trimmed);
  const cleaned=norm
    ? trimTrailingSlash(norm.path)
    : trimTrailingSlash(trimmed.replace(/\\/g,'/').replace(LEADING_SLASH_DRIVE_RE,''));
  if(!cleaned)return '';
  return isWindowsFsPath(cleaned)?cleaned.toLowerCase():cleaned;
}

export function sameNormalizedRepoRoot(a:string,b:string):boolean{
  const na=normalizeRepoRootKey(a);
  const nb=normalizeRepoRootKey(b);
  return Boolean(na && nb && na===nb);
}

function matchDirPrefix(targetPath:string,dirPath:string):string|null{
  const normDirObj=normalizeAbsoluteFsPath(dirPath);
  if(!normDirObj)return null;
  const dir=trimTrailingSlash(normDirObj.path);
  const target=trimTrailingSlash(targetPath);
  const ci=isWindowsFsPath(dir) || isWindowsFsPath(target);
  const cmpDir=ci?dir.toLowerCase():dir;
  const cmpTarget=ci?target.toLowerCase():target;
  if(cmpTarget===cmpDir)return '';
  const prefix=cmpDir==='/'?'/':cmpDir+'/';
  if(cmpTarget.startsWith(prefix)){
    return target.slice(prefix.length);
  }
  return null;
}

export function mapAbsolutePathToRepoRelative(absPath:string,context?:MarkdownLinkContext):string|null{
  const normTargetObj=normalizeAbsoluteFsPath(absPath);
  if(!normTargetObj)return null;
  const normTarget=normTargetObj.path;

  const explicitDirs:string[]=[];
  const seen=new Set<string>();
  for(const rawDir of context?.worktreeDirs??[]){
    if(!rawDir)continue;
    const norm=normalizeAbsoluteFsPath(rawDir);
    if(!norm)continue;
    const key=isWindowsFsPath(norm.path)?norm.path.toLowerCase():norm.path;
    if(seen.has(key))continue;
    seen.add(key);
    explicitDirs.push(norm.path);
  }
  explicitDirs.sort((a,b)=>b.length-a.length);
  for(const wtDir of explicitDirs){
    const rel=matchDirPrefix(normTarget,wtDir);
    if(rel!==null)return rel;
  }

  const rawRoot=context?.repoRoot?.trim();
  if(!rawRoot)return null;
  const normRootObj=normalizeAbsoluteFsPath(rawRoot);
  if(!normRootObj)return null;
  const normRoot=trimTrailingSlash(normRootObj.path);

  const directRel=matchDirPrefix(normTarget,normRoot);
  if(directRel!==null)return directRel;

  const lastSlash=normRoot.lastIndexOf('/');
  if(lastSlash>0){
    const parent=normRoot.slice(0,lastSlash);
    const repoName=normRoot.slice(lastSlash+1);
    if(parent && repoName){
      const wtContainer=`${parent}/.worktrees/${repoName}`;
      const afterContainer=matchDirPrefix(normTarget,wtContainer);
      if(afterContainer){
        const slashIdx=afterContainer.indexOf('/');
        if(slashIdx<0)return '';
        return afterContainer.slice(slashIdx+1);
      }
    }
  }
  return null;
}

type ParsedFileUrlResult=
  | {kind:'ok';path:string;query:string;fragment:string}
  | {kind:'blocked';reason:string}
  | {kind:'invalid'};

function parseFileUrlInternal(raw:string):ParsedFileUrlResult{
  const trimmed=stripOuterAngles(raw);
  if(!/^file:/i.test(trimmed))return {kind:'invalid'};
  const rest=trimmed.slice(5);
  if(!rest)return {kind:'invalid'};

  let rawPath='';
  let query='';
  let fragment='';

  if(rest.startsWith('///')){
    const afterAuthority=rest.slice(2);
    const decodedAfterAuthority=afterAuthority.includes('%')?safeDecodeURIComponent(afterAuthority):afterAuthority;
    if(
      isForbiddenUncOrDevicePath(afterAuthority)
      || FORBIDDEN_SINGLE_SLASH_VERBATIM_RE.test(afterAuthority)
      || FORBIDDEN_SINGLE_SLASH_VERBATIM_RE.test(decodedAfterAuthority)
    ){
      return {kind:'blocked',reason:BLOCKED_UNC_DEVICE_REASON};
    }
    const split=stripQueryAndFragment(afterAuthority);
    rawPath=split.base;
    query=split.query;
    fragment=split.fragment;
  }else if(rest.startsWith('//')){
    const afterSlashes=rest.slice(2);
    if(!afterSlashes)return {kind:'invalid'};
    const decodedAfterSlashes=afterSlashes.includes('%')?safeDecodeURIComponent(afterSlashes):afterSlashes;
    if(
      /^[\\/]/.test(afterSlashes)
      || /^[\\/]/.test(decodedAfterSlashes)
      || FORBIDDEN_FILE_AUTHORITY_DEVICE_RE.test(afterSlashes)
      || FORBIDDEN_FILE_AUTHORITY_DEVICE_RE.test(decodedAfterSlashes)
    ){
      return {kind:'blocked',reason:BLOCKED_UNC_DEVICE_REASON};
    }
    if(/^[A-Za-z]:[\\/]/.test(afterSlashes)){
      const split=stripQueryAndFragment(afterSlashes);
      rawPath=split.base;
      query=split.query;
      fragment=split.fragment;
    }else{
      const split=stripQueryAndFragment(afterSlashes);
      if(!split.base)return {kind:'invalid'};
      const sepMatch=/[\\/]/.exec(split.base);
      if(!sepMatch || sepMatch.index===undefined){
        const host=safeDecodeURIComponent(split.base).toLowerCase();
        if(host && host!=='localhost'){
          return {kind:'blocked',reason:BLOCKED_UNC_DEVICE_REASON};
        }
        return {kind:'invalid'};
      }
      const host=safeDecodeURIComponent(split.base.slice(0,sepMatch.index)).toLowerCase();
      if(!host || host!=='localhost'){
        return {kind:'blocked',reason:BLOCKED_UNC_DEVICE_REASON};
      }
      const rawPathWithSuffix=afterSlashes.slice(sepMatch.index);
      const decodedPathWithSuffix=rawPathWithSuffix.includes('%')?safeDecodeURIComponent(rawPathWithSuffix):rawPathWithSuffix;
      if(
        isForbiddenUncOrDevicePath(rawPathWithSuffix)
        || FORBIDDEN_SINGLE_SLASH_VERBATIM_RE.test(rawPathWithSuffix)
        || FORBIDDEN_SINGLE_SLASH_VERBATIM_RE.test(decodedPathWithSuffix)
      ){
        return {kind:'blocked',reason:BLOCKED_UNC_DEVICE_REASON};
      }
      if(split.base[sepMatch.index]!=='/'){
        return {kind:'invalid'};
      }
      rawPath=split.base.slice(sepMatch.index);
      query=split.query;
      fragment=split.fragment;
    }
  }else{
    const decodedRest=rest.includes('%')?safeDecodeURIComponent(rest):rest;
    if(
      isForbiddenUncOrDevicePath(rest)
      || FORBIDDEN_SINGLE_SLASH_VERBATIM_RE.test(rest)
      || FORBIDDEN_SINGLE_SLASH_VERBATIM_RE.test(decodedRest)
    ){
      return {kind:'blocked',reason:BLOCKED_UNC_DEVICE_REASON};
    }
    const split=stripQueryAndFragment(rest);
    if(split.base.startsWith('/') || /^[A-Za-z]:[\\/]/.test(split.base)){
      rawPath=split.base;
      query=split.query;
      fragment=split.fragment;
    }else{
      return {kind:'invalid'};
    }
  }

  const decoded=safeDecodeURIComponent(rawPath);
  if(isForbiddenUncOrDevicePath(rawPath) || isForbiddenUncOrDevicePath(decoded)){
    return {kind:'blocked',reason:BLOCKED_UNC_DEVICE_REASON};
  }
  const normalized=decoded.replace(/\\/g,'/').replace(LEADING_SLASH_DRIVE_RE,'');
  if(!normalized)return {kind:'invalid'};
  if(isForbiddenUncOrDevicePath(normalized)){
    return {kind:'blocked',reason:BLOCKED_UNC_DEVICE_REASON};
  }
  return {kind:'ok',path:normalized,query,fragment};
}

export function parseFileUrlToPath(raw:string):{path:string;query:string;fragment:string}|null{
  const res=parseFileUrlInternal(raw);
  return res.kind==='ok'?{path:res.path,query:res.query,fragment:res.fragment}:null;
}

export function parseLineSpecFromFragment(fragment:string):{line:number;endLine?:number}|null{
  const clean=fragment.trim().replace(/^#/,'');
  if(!clean)return null;
  const lMatch=/^L(\d+)(?:(?:C|:)\d+)?(?:-L?(\d+)(?:(?:C|:)\d+)?)?$/i.exec(clean);
  if(lMatch){
    const line=Number(lMatch[1]);
    const endLine=lMatch[2]?Number(lMatch[2]):undefined;
    if(!Number.isSafeInteger(line) || line<1)return null;
    if(endLine!==undefined && (!Number.isSafeInteger(endLine) || endLine<line))return {line};
    return endLine!==undefined?{line,endLine}:{line};
  }
  const numMatch=/^(\d+)(?:-(\d+))?$/.exec(clean);
  if(numMatch){
    const line=Number(numMatch[1]);
    const endLine=numMatch[2]?Number(numMatch[2]):undefined;
    if(!Number.isSafeInteger(line) || line<1)return null;
    if(endLine!==undefined && (!Number.isSafeInteger(endLine) || endLine<line))return {line};
    return endLine!==undefined?{line,endLine}:{line};
  }
  return null;
}

export function stripLineSpecFromPath(path:string):{path:string;line?:number;endLine?:number}{
  const match=/:(\d+)(?::\d+)?(?:-L?(\d+)(?::\d+)?)?$/i.exec(path);
  if(!match || match.index===undefined)return {path};
  const prefix=path.slice(0,match.index);
  // Protect Windows drive letter (e.g. `D:`) and trailing slash.
  if(!prefix || prefix.endsWith('/') || /^[A-Za-z]$/.test(prefix))return {path};
  const line=Number(match[1]);
  const endLine=match[2]?Number(match[2]):undefined;
  if(!Number.isSafeInteger(line) || line<1)return {path};
  if(endLine!==undefined && (!Number.isSafeInteger(endLine) || endLine<line)){
    return {path:prefix,line};
  }
  return endLine!==undefined?{path:prefix,line,endLine}:{path:prefix,line};
}

function pathBasename(path:string):string{
  const cleaned=path.replace(/[\\/]+$/,'');
  const idx=Math.max(cleaned.lastIndexOf('/'),cleaned.lastIndexOf('\\'));
  return idx>=0?cleaned.slice(idx+1):cleaned;
}

function hasExplicitNonImageExtension(name:string):boolean{
  const base=pathBasename(name);
  const dot=base.lastIndexOf('.');
  if(dot<=0 || dot===base.length-1)return false;
  return !isImageFilename(base);
}

function pickImageName(label:string|undefined,fallback:string,rawFallback:string):string{
  const cleanLabel=label?.trim();
  if(cleanLabel)return cleanLabel;
  const cleanFallback=fallback.trim();
  if(cleanFallback)return cleanFallback;
  return rawFallback;
}

function remoteImageName(url:string,label?:string):string{
  const cleanLabel=label?.trim();
  if(cleanLabel)return cleanLabel;
  try{
    const parsed=new URL(url);
    const base=safeDecodeURIComponent(pathBasename(parsed.pathname));
    if(base)return base;
    return parsed.hostname || url;
  }catch{
    return url;
  }
}

export function formatRepoFileDisplay(file:string,line?:number,endLine?:number):string{
  if(line===undefined)return file;
  if(endLine!==undefined && endLine>line)return `${file}#L${line}-L${endLine}`;
  return `${file}#L${line}`;
}

export function resolveMarkdownTarget(
  raw:string,
  options?:{context?:MarkdownLinkContext;asImage?:boolean;label?:string}
):ResolvedMarkdownTarget{
  const trimmed=stripOuterAngles(raw);
  if(!trimmed)return {kind:'invalid',reason:'链接地址为空',raw};

  const asImage=Boolean(options?.asImage);
  const label=options?.label;
  const context=options?.context;

  if(trimmed.startsWith('#')){
    return {kind:'anchor',anchor:trimmed.slice(1),raw:trimmed};
  }

  if(/^data:/i.test(trimmed)){
    const dataMatch=SAFE_DATA_IMAGE_RE.exec(trimmed);
    if(dataMatch){
      const subtype=dataMatch[1].toLowerCase();
      const ext=subtype==='jpeg'?'jpg':subtype;
      return {
        kind:'image',
        source:'data',
        path:trimmed,
        name:pickImageName(label,`inline-image.${ext}`,`inline-image.${ext}`),
        displayPath:`data:image/${subtype}`,
        raw:trimmed
      };
    }
    return {kind:'blocked',protocol:'data:',reason:'已拦截不安全的 data: 链接',raw:trimmed};
  }

  if(trimmed.startsWith(boardFilePrefix)){
    const parsed=parseBoardFileRef(trimmed);
    if(!parsed)return {kind:'invalid',reason:'公告板附件标识无效',raw:trimmed};
    if(asImage || parsed.isImage || isImageFilename(parsed.name) || !hasExplicitNonImageExtension(parsed.name)){
      return {
        kind:'image',
        source:'board-file',
        path:parsed.canonicalPath,
        name:pickImageName(label,parsed.name,parsed.canonicalPath),
        displayPath:parsed.canonicalPath,
        raw:trimmed
      };
    }
    return {kind:'invalid',reason:'暂不支持直接打开非图片公告板附件',raw:trimmed};
  }

  if(trimmed.startsWith(repoFilePrefix)){
    const parsed=parseRepoFileRef(trimmed);
    if(!parsed)return {kind:'invalid',reason:'仓库附件标识无效',raw:trimmed};
    if(asImage || parsed.isImage || parsed.legacy || isImageFilename(parsed.name) || !hasExplicitNonImageExtension(parsed.name)){
      return {
        kind:'image',
        source:'repo-file',
        path:parsed.canonicalPath,
        name:pickImageName(label,parsed.name,parsed.canonicalPath),
        displayPath:parsed.canonicalPath,
        raw:trimmed
      };
    }
    return {kind:'invalid',reason:'暂不支持直接打开该仓库附件',raw:trimmed};
  }

  if(trimmed.startsWith(mobileUploadPrefix)){
    const parsed=parseMobileUploadRef(trimmed);
    if(!parsed)return {kind:'invalid',reason:'附件标识无效',raw:trimmed};
    if(asImage || isImageFilename(parsed.name)){
      return {
        kind:'image',
        source:'mobile-upload',
        path:trimmed,
        name:pickImageName(label,parsed.name,trimmed),
        displayPath:parsed.name,
        raw:trimmed
      };
    }
    return {kind:'invalid',reason:'暂不支持直接打开该附件',raw:trimmed};
  }

  if(/^https?:/i.test(trimmed)){
    if(!isHttpUrl(trimmed))return {kind:'invalid',reason:'链接地址格式无效',raw:trimmed};
    if(asImage){
      return {
        kind:'image',
        source:'remote',
        path:trimmed,
        name:remoteImageName(trimmed,label),
        displayPath:trimmed,
        raw:trimmed
      };
    }
    return {kind:'external',url:trimmed,raw:trimmed};
  }

  let localCandidatePath='';
  let fragment='';
  let fromFileUrl=false;

  if(/^file:/i.test(trimmed)){
    const parsed=parseFileUrlInternal(trimmed);
    if(parsed.kind==='blocked'){
      return {kind:'blocked',protocol:'file:',reason:parsed.reason,raw:trimmed};
    }
    if(parsed.kind!=='ok'){
      return {kind:'invalid',reason:'本地文件链接格式无效',raw:trimmed};
    }
    localCandidatePath=parsed.path;
    fragment=parsed.fragment;
    fromFileUrl=true;
  }else{
    if(isForbiddenUncOrDevicePath(trimmed)){
      return {kind:'blocked',protocol:'path',reason:BLOCKED_UNC_DEVICE_REASON,raw:trimmed};
    }
    const split=stripQueryAndFragment(trimmed);
    if(isWindowsDriveRelativePath(split.base)){
      return {kind:'blocked',protocol:'path',reason:'不支持 Windows 相对盘符路径',raw:trimmed};
    }
    const schemeMatch=URI_SCHEME_RE.exec(trimmed);
    if(schemeMatch && !isRootFileLineRelativeCandidate(trimmed)){
      const protocol=schemeMatch[0].toLowerCase();
      if(DANGEROUS_SCHEMES.has(protocol)){
        return {kind:'blocked',protocol,reason:`已拦截不安全的 ${protocol} 链接`,raw:trimmed};
      }
      return {kind:'blocked',protocol,reason:`不支持的链接协议（${protocol}）`,raw:trimmed};
    }
    const decodedBase=safeDecodeURIComponent(split.base);
    if(isForbiddenUncOrDevicePath(decodedBase)){
      return {kind:'blocked',protocol:'path',reason:BLOCKED_UNC_DEVICE_REASON,raw:trimmed};
    }
    if(isWindowsDriveRelativePath(decodedBase)){
      return {kind:'blocked',protocol:'path',reason:'不支持 Windows 相对盘符路径',raw:trimmed};
    }
    localCandidatePath=decodedBase.replace(/\\/g,'/').replace(LEADING_SLASH_DRIVE_RE,'');
    fragment=split.fragment;
  }

  const fragLine=parseLineSpecFromFragment(fragment);
  const pathWithLine=stripLineSpecFromPath(localCandidatePath);
  const cleanPath=pathWithLine.path;
  const line=fragLine?.line??pathWithLine.line;
  const endLine=fragLine?.endLine??pathWithLine.endLine;

  if(!cleanPath)return {kind:'invalid',reason:'文件路径无效',raw:trimmed};
  if(isForbiddenUncOrDevicePath(cleanPath)){
    return {kind:'blocked',protocol:fromFileUrl?'file:':'path',reason:BLOCKED_UNC_DEVICE_REASON,raw:trimmed};
  }

  const isAbsolute=fromFileUrl
    || WINDOWS_DRIVE_RE.test(cleanPath)
    || cleanPath.startsWith('/');

  if(isAbsolute){
    const normAbs=normalizeAbsoluteFsPath(cleanPath);
    if(!normAbs)return {kind:'invalid',reason:'本地文件路径无效',raw:trimmed};
    const {path:absPath,isDir}=normAbs;
    const mappedRel=mapAbsolutePathToRepoRelative(absPath,context);
    if(mappedRel && isGitInternalPath(mappedRel)){
      return {kind:'blocked',protocol:fromFileUrl?'file:':'path',reason:'无法访问 .git 内部文件',raw:trimmed};
    }
    if(!isDir && (asImage || isImageFilename(absPath))){
      return {
        kind:'image',
        source:'local',
        path:absPath,
        name:pickImageName(label,pathBasename(absPath),absPath),
        displayPath:absPath,
        raw:trimmed
      };
    }
    if(mappedRel!==null){
      if(!mappedRel || isDir){
        return {
          kind:'local-path',
          path:absPath,
          displayPath:absPath,
          isDirectory:true,
          raw:trimmed
        };
      }
      return {
        kind:'repo-file',
        file:mappedRel,
        ...(line!==undefined?{line}:{}),
        ...(endLine!==undefined?{endLine}:{}),
        displayPath:formatRepoFileDisplay(mappedRel,line,endLine),
        raw:trimmed
      };
    }
    return {
      kind:'local-path',
      path:absPath,
      displayPath:absPath,
      ...(line!==undefined?{line}:{}),
      ...(endLine!==undefined?{endLine}:{}),
      ...(isDir?{isDirectory:true}:{}),
      raw:trimmed
    };
  }

  const relNorm=normalizeRelativeSegments(cleanPath);
  if(relNorm.escaped){
    return {kind:'blocked',protocol:'relative',reason:'路径超出仓库目录范围',raw:trimmed};
  }
  if(!relNorm.path){
    const root=context?.repoRoot?.trim();
    if(root){
      const normRoot=normalizeAbsoluteFsPath(root);
      if(normRoot){
        return {
          kind:'local-path',
          path:normRoot.path,
          displayPath:normRoot.path,
          isDirectory:true,
          raw:trimmed
        };
      }
    }
    return {kind:'invalid',reason:'无法解析相对路径',raw:trimmed};
  }
  if(isGitInternalPath(relNorm.path)){
    return {kind:'blocked',protocol:'relative',reason:'无法访问 .git 内部文件',raw:trimmed};
  }
  if(!relNorm.isDir && (asImage || isImageFilename(relNorm.path))){
    return {
      kind:'image',
      source:'relative',
      path:relNorm.path,
      name:pickImageName(label,pathBasename(relNorm.path),relNorm.path),
      displayPath:relNorm.path,
      raw:trimmed
    };
  }
  if(relNorm.isDir){
    return {
      kind:'local-path',
      path:relNorm.path,
      displayPath:relNorm.path,
      isDirectory:true,
      raw:trimmed
    };
  }
  return {
    kind:'repo-file',
    file:relNorm.path,
    ...(line!==undefined?{line}:{}),
    ...(endLine!==undefined?{endLine}:{}),
    displayPath:formatRepoFileDisplay(relNorm.path,line,endLine),
    raw:trimmed
  };
}

export function resolveMarkdownImage(
  image:Pick<TextViewImage,'src'|'alt'|'title'>,
  context?:MarkdownLinkContext
):ResolvedMarkdownTarget{
  return resolveMarkdownTarget(image.src,{
    context,
    asImage:true,
    label:image.alt?.trim() || image.title?.trim() || undefined
  });
}

function readLinkUrl(node:Extract<TextViewInline,{type:'link'}>):string{
  const rec=node as unknown as Record<string,unknown>;
  if(typeof rec.url==='string')return rec.url;
  if(typeof rec.href==='string')return rec.href;
  return '';
}

function collectInlinesImages(
  inlines:readonly TextViewInline[]|undefined,
  context:MarkdownLinkContext|undefined,
  includeRemote:boolean,
  inNonImageLink:boolean,
  out:ExtractedMarkdownImage[],
  seenPaths:Set<string>
){
  if(!inlines?.length)return;
  for(const node of inlines){
    if(node.type==='image'){
      if(inNonImageLink)continue;
      const resolved=resolveMarkdownImage(node,context);
      if(resolved.kind!=='image')continue;
      if(resolved.source==='remote' && !includeRemote)continue;
      if(seenPaths.has(resolved.path))continue;
      seenPaths.add(resolved.path);
      out.push({
        src:node.src,
        path:resolved.path,
        name:resolved.name,
        displayPath:resolved.displayPath,
        source:resolved.source,
        alt:node.alt,
        title:node.title
      });
      continue;
    }
    if(node.type==='link'){
      const linkUrl=readLinkUrl(node);
      const linkTarget=linkUrl?resolveMarkdownTarget(linkUrl,{context}):{kind:'invalid' as const,reason:'',raw:''};
      const childInNonImageLink=inNonImageLink || linkTarget.kind!=='image';
      collectInlinesImages(node.content,context,includeRemote,childInNonImageLink,out,seenPaths);
      continue;
    }
    if('content' in node && Array.isArray(node.content)){
      collectInlinesImages(node.content,context,includeRemote,inNonImageLink,out,seenPaths);
    }
  }
}

function collectBlockImages(
  blocks:readonly TextViewBlock[]|undefined,
  context:MarkdownLinkContext|undefined,
  includeRemote:boolean,
  out:ExtractedMarkdownImage[],
  seenPaths:Set<string>
){
  if(!blocks?.length)return;
  for(const block of blocks){
    switch(block.type){
      case 'paragraph':
      case 'heading':
        collectInlinesImages(block.content,context,includeRemote,false,out,seenPaths);
        break;
      case 'blockquote':
        collectBlockImages(block.children,context,includeRemote,out,seenPaths);
        break;
      case 'list':
        for(const item of block.items){
          collectBlockImages(item.children,context,includeRemote,out,seenPaths);
        }
        break;
      case 'table':
        for(const cell of block.head){
          collectInlinesImages(cell.content,context,includeRemote,false,out,seenPaths);
        }
        for(const row of block.rows??[]){
          for(const cell of row){
            collectInlinesImages(cell.content,context,includeRemote,false,out,seenPaths);
          }
        }
        break;
      case 'details':
        collectInlinesImages(block.summary,context,includeRemote,false,out,seenPaths);
        collectBlockImages(block.children,context,includeRemote,out,seenPaths);
        break;
      case 'custom':
        if(block.content)collectInlinesImages(block.content,context,includeRemote,false,out,seenPaths);
        if(block.children)collectBlockImages(block.children,context,includeRemote,out,seenPaths);
        break;
      case 'codeBlock':
      case 'math':
      case 'rule':
        break;
    }
  }
}

export function collectDocumentImages(
  doc:TextViewDocument|null|undefined,
  options?:{context?:MarkdownLinkContext;includeRemote?:boolean}
):ExtractedMarkdownImage[]{
  if(!doc?.blocks?.length)return [];
  const out:ExtractedMarkdownImage[]=[];
  const seen=new Set<string>();
  collectBlockImages(doc.blocks,options?.context,Boolean(options?.includeRemote),out,seen);
  return out;
}
