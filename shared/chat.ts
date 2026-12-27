export type ChoiceQuestion = {prompt:string;mode:'single'|'multiple';options:string[];recommendedIndex?:number|null;recommendation:string|null};

export function recommendationForOption(question:ChoiceQuestion,index:number){
  if(index!==question.recommendedIndex || !Number.isInteger(index) || index<0 || index>=question.options.length)return null;
  return question.recommendation?.trim() || null;
}

export function isImageFilename(name:string){return /\.(?:png|jpe?g|webp|gif|bmp)$/i.test(name);}
export function isAudioFilename(name:string){return /\.(?:mp3|wav|m4a|aac|ogg|opus|flac)$/i.test(name);}
export function isVideoFilename(name:string){return /\.(?:mp4|m4v|webm|mov|mkv)$/i.test(name);}
export function isMediaFilename(name:string){return isAudioFilename(name) || isVideoFilename(name);}

export type MediaKind='audio'|'video';

const MEDIA_MIME_BY_EXT:Record<string,string>={
  mp3:'audio/mpeg',
  wav:'audio/wav',
  m4a:'audio/mp4',
  aac:'audio/aac',
  ogg:'audio/ogg',
  opus:'audio/opus',
  flac:'audio/flac',
  mp4:'video/mp4',
  m4v:'video/mp4',
  webm:'video/webm',
  mov:'video/quicktime',
  mkv:'video/x-matroska'
};

export function mediaMimeForFilename(name:string):string|undefined{
  const dot=name.lastIndexOf('.');
  if(dot<0 || dot===name.length-1)return undefined;
  return MEDIA_MIME_BY_EXT[name.slice(dot+1).toLowerCase()];
}

export function mediaKindFor(name:string,mime?:string|null):MediaKind|null{
  const lowerMime=mime?.trim().toLowerCase()??'';
  if(lowerMime.startsWith('video/'))return 'video';
  if(lowerMime.startsWith('audio/'))return 'audio';
  if(isVideoFilename(name))return 'video';
  if(isAudioFilename(name))return 'audio';
  return null;
}

export const mobileUploadPrefix='mobile-upload/';
export const repoFilePrefix='repo-file:';
export const ATTACHMENT_MAX_FILE_BYTES=8*1024*1024;
export const ATTACHMENT_MAX_TOTAL_BYTES=32*1024*1024;
export const ATTACHMENT_MAX_MEDIA_FILE_BYTES=50*1024*1024;
export const ATTACHMENT_MAX_MEDIA_TOTAL_BYTES=128*1024*1024;
export const ATTACHMENT_MAX_FILES=16;

export type ParsedMobileUploadRef={
  handle:string;
  bytes:number;
  name:string;
};

export function parseMobileUploadRef(path:string):ParsedMobileUploadRef|null{
  if(!path.startsWith(mobileUploadPrefix))return null;
  const rest=path.slice(mobileUploadPrefix.length);
  const firstSlash=rest.indexOf('/');
  if(firstSlash<=0)return null;
  const handle=rest.slice(0,firstSlash);
  const afterHandle=rest.slice(firstSlash+1);
  const secondSlash=afterHandle.indexOf('/');
  if(secondSlash<=0)return null;
  const sizeToken=afterHandle.slice(0,secondSlash);
  if(!/^\d+$/.test(sizeToken))return null;
  const bytes=Number(sizeToken);
  if(!Number.isSafeInteger(bytes))return null;
  const name=afterHandle.slice(secondSlash+1);
  if(!name)return null;
  return {handle,bytes,name};
}

export function mobileUploadHandle(path:string):string|null{
  return parseMobileUploadRef(path)?.handle??null;
}

export function formatMobileUploadPath(handle:string,bytes:number,name:string):string{
  const safeBytes=Number.isFinite(bytes) && bytes>=0?Math.floor(bytes):0;
  const cleanedName=(name.split(/[\\/]/).pop() || name).trim() || handle;
  return mobileUploadPrefix+handle+'/'+safeBytes+'/'+cleanedName;
}

export type ParsedRepoFileRef={
  id:string;
  canonicalPath:string;
  bytes:number;
  name:string;
  isImage:boolean;
  isAudio:boolean;
  isVideo:boolean;
  legacy:boolean;
};

export function parseRepoFileRef(path:string):ParsedRepoFileRef|null{
  if(!path.startsWith(repoFilePrefix))return null;
  const rest=path.slice(repoFilePrefix.length);
  if(!rest)return null;
  if(rest.startsWith('legacy/') || rest.startsWith('legacy:')){
    return {id:rest,canonicalPath:path,bytes:0,name:path,isImage:false,isAudio:false,isVideo:false,legacy:true};
  }
  const firstSlash=rest.indexOf('/');
  if(firstSlash<0){
    return {id:rest,canonicalPath:repoFilePrefix+rest,bytes:0,name:repoFilePrefix+rest,isImage:false,isAudio:false,isVideo:false,legacy:false};
  }
  const id=rest.slice(0,firstSlash);
  if(!id)return null;
  const afterId=rest.slice(firstSlash+1);
  const secondSlash=afterId.indexOf('/');
  if(secondSlash<0){
    const fallbackName=afterId || (repoFilePrefix+id);
    return {
      id,
      canonicalPath:repoFilePrefix+id,
      bytes:0,
      name:fallbackName,
      isImage:isImageFilename(fallbackName),
      isAudio:isAudioFilename(fallbackName),
      isVideo:isVideoFilename(fallbackName),
      legacy:false
    };
  }
  const sizeToken=afterId.slice(0,secondSlash);
  const imgFlag=sizeToken.endsWith(':img');
  const audFlag=sizeToken.endsWith(':aud');
  const vidFlag=sizeToken.endsWith(':vid');
  const rawBytes=Number((imgFlag || audFlag || vidFlag)?sizeToken.slice(0,-4):sizeToken);
  const bytes=Number.isFinite(rawBytes) && rawBytes>=0?Math.floor(rawBytes):0;
  const name=afterId.slice(secondSlash+1) || (repoFilePrefix+id);
  const hasExplicitTag=imgFlag || audFlag || vidFlag;
  return {
    id,
    canonicalPath:repoFilePrefix+id,
    bytes,
    name,
    isImage:imgFlag || (!hasExplicitTag && isImageFilename(name)),
    isAudio:audFlag || (!hasExplicitTag && isAudioFilename(name)),
    isVideo:vidFlag || (!hasExplicitTag && isVideoFilename(name)),
    legacy:false
  };
}

export function isReusableRepoFile(path:string):boolean{
  const parsed=parseRepoFileRef(path);
  return !!parsed && !parsed.legacy && parsed.id.length>0;
}

export function canonicalRepoFilePath(path:string):string{
  const parsed=parseRepoFileRef(path);
  return parsed?parsed.canonicalPath:path;
}

export function formatRepoFileDraftPath(path:string,name:string,bytes?:number,mime?:string):string{
  const parsed=parseRepoFileRef(path);
  if(!parsed || parsed.legacy)return path;
  const cleaned=(name.split(/[\\/]/).pop() || name).trim() || parsed.id;
  const safeBytes=typeof bytes==='number' && Number.isFinite(bytes) && bytes>=0?Math.floor(bytes):parsed.bytes;
  const lowerMime=mime?.trim().toLowerCase()??'';
  let tag='';
  if(lowerMime.startsWith('image/')){
    if(!isImageFilename(cleaned))tag=':img';
  }else if(lowerMime.startsWith('audio/')){
    if(!isAudioFilename(cleaned))tag=':aud';
  }else if(lowerMime.startsWith('video/')){
    if(!isVideoFilename(cleaned))tag=':vid';
  }else if(!lowerMime){
    if(parsed.isImage && !isImageFilename(cleaned))tag=':img';
    else if(parsed.isAudio && !isAudioFilename(cleaned))tag=':aud';
    else if(parsed.isVideo && !isVideoFilename(cleaned))tag=':vid';
  }
  return repoFilePrefix+parsed.id+'/'+safeBytes+tag+'/'+cleaned;
}

export function draftAttachmentName(path:string):string{
  if(path.startsWith(repoFilePrefix)){
    const parsed=parseRepoFileRef(path);
    if(parsed && !parsed.legacy)return parsed.name;
  }
  if(path.startsWith(mobileUploadPrefix)){
    const parsed=parseMobileUploadRef(path);
    if(parsed)return parsed.name;
  }
  return path.split(/[\\/]/).pop() || path;
}

export function draftAttachmentBytes(path:string):number{
  if(path.startsWith(mobileUploadPrefix)){
    const parsed=parseMobileUploadRef(path);
    return parsed?parsed.bytes:Number.NaN;
  }
  if(path.startsWith(repoFilePrefix)){
    const parsed=parseRepoFileRef(path);
    if(!parsed || parsed.legacy)return Number.NaN;
    return parsed.bytes;
  }
  return Number.NaN;
}

export function attachedBytes(attached:readonly string[]):number{
  return attached.reduce((sum,path)=>sum+draftAttachmentBytes(path),0);
}

export function remainingAttachmentSlots(attached:readonly string[]):number{
  return Math.max(0,ATTACHMENT_MAX_FILES-attached.length);
}

export type AttachmentQuotaItem=number|{size:number;name?:string;mime?:string;media?:boolean};
export type AttachmentQuotaError='count'|'file_size'|'media_file_size'|'total_size'|'media_total_size';

export function checkAttachmentBatchQuota(
  attached:readonly string[],
  incoming:readonly AttachmentQuotaItem[]
):AttachmentQuotaError|null{
  if(incoming.length>remainingAttachmentSlots(attached))return 'count';
  let hasMedia=attached.some(isDraftMediaAttachment);
  let incomingTotal=0;
  for(const item of incoming){
    const size=typeof item==='number'?item:item.size;
    const isMedia=typeof item==='number'
      ? false
      : (item.media ?? (mediaKindFor(item.name??'',item.mime)!==null));
    if(isMedia)hasMedia=true;
    const maxSingle=isMedia?ATTACHMENT_MAX_MEDIA_FILE_BYTES:ATTACHMENT_MAX_FILE_BYTES;
    if(!Number.isFinite(size) || size<0 || size>maxSingle){
      return isMedia?'media_file_size':'file_size';
    }
    incomingTotal+=size;
  }
  const previous=attachedBytes(attached);
  const maxTotal=hasMedia?ATTACHMENT_MAX_MEDIA_TOTAL_BYTES:ATTACHMENT_MAX_TOTAL_BYTES;
  if(!Number.isFinite(previous) || previous+incomingTotal>maxTotal){
    return hasMedia?'media_total_size':'total_size';
  }
  return null;
}

export function attachmentQuotaErrorMessage(error:AttachmentQuotaError):string{
  if(error==='count')return `最多支持添加 ${ATTACHMENT_MAX_FILES} 个附件，请先移除部分附件`;
  if(error==='file_size')return `单个附件不能超过 ${ATTACHMENT_MAX_FILE_BYTES/(1024*1024)} MB`;
  if(error==='media_file_size')return `单个音视频附件不能超过 ${ATTACHMENT_MAX_MEDIA_FILE_BYTES/(1024*1024)} MB`;
  if(error==='media_total_size')return `附件总大小不能超过 ${ATTACHMENT_MAX_MEDIA_TOTAL_BYTES/(1024*1024)} MB，请减少附件后重试`;
  return `附件总大小不能超过 ${ATTACHMENT_MAX_TOTAL_BYTES/(1024*1024)} MB，请减少附件后重试`;
}

export function isDraftImageAttachment(path:string):boolean{
  if(path.startsWith(repoFilePrefix)){
    const parsed=parseRepoFileRef(path);
    if(parsed && !parsed.legacy)return parsed.isImage;
  }
  return isImageFilename(draftAttachmentName(path));
}

export function isDraftAudioAttachment(path:string):boolean{
  if(path.startsWith(repoFilePrefix)){
    const parsed=parseRepoFileRef(path);
    if(parsed && !parsed.legacy)return parsed.isAudio;
  }
  return isAudioFilename(draftAttachmentName(path));
}

export function isDraftVideoAttachment(path:string):boolean{
  if(path.startsWith(repoFilePrefix)){
    const parsed=parseRepoFileRef(path);
    if(parsed && !parsed.legacy)return parsed.isVideo;
  }
  return isVideoFilename(draftAttachmentName(path));
}

export function isDraftMediaAttachment(path:string):boolean{
  return isDraftAudioAttachment(path) || isDraftVideoAttachment(path);
}

export function formatAttachmentBytes(bytes:number):string{
  if(!Number.isFinite(bytes) || bytes<0)return '';
  if(bytes<1024)return `${Math.floor(bytes)} B`;
  if(bytes<1024*1024){
    const kb=bytes/1024;
    return `${kb<10?kb.toFixed(1).replace(/\.0$/,''):Math.round(kb)} KB`;
  }
  const mb=bytes/(1024*1024);
  return `${mb>=100?Math.round(mb):mb.toFixed(1).replace(/\.0$/,'')} MB`;
}

export function releasePreviewUrl(uri:string|null|undefined){
  if(uri?.startsWith('blob:'))URL.revokeObjectURL(uri);
}
export const newId=()=>Date.now().toString(36)+'-'+Math.random().toString(36).slice(2);

export function bytesToBase64(bytes:Uint8Array):string{
  let binary='';
  const chunk=0x8000;
  for(let i=0;i<bytes.length;i+=chunk){
    binary+=String.fromCharCode(...bytes.subarray(i,i+chunk));
  }
  return btoa(binary);
}

export function base64ToBytes(b64:string):Uint8Array{
  const binary=atob(b64);
  const out=new Uint8Array(binary.length);
  for(let i=0;i<binary.length;i++)out[i]=binary.charCodeAt(i);
  return out;
}

export function sniffImageFormat(bytes:Uint8Array,fallbackName='screenshot.png'):{name:string;mime:string}{
  let ext='png',mime='image/png';
  if(bytes.length>=3 && bytes[0]===0xff && bytes[1]===0xd8 && bytes[2]===0xff){
    ext='jpg';mime='image/jpeg';
  }else if(bytes.length>=8 && bytes[0]===0x89 && bytes[1]===0x50 && bytes[2]===0x4e && bytes[3]===0x47){
    ext='png';mime='image/png';
  }else if(bytes.length>=6 && bytes[0]===0x47 && bytes[1]===0x49 && bytes[2]===0x46 && bytes[3]===0x38){
    ext='gif';mime='image/gif';
  }else if(bytes.length>=12 && bytes[0]===0x52 && bytes[1]===0x49 && bytes[2]===0x46 && bytes[3]===0x46
    && bytes[8]===0x57 && bytes[9]===0x45 && bytes[10]===0x42 && bytes[11]===0x50){
    ext='webp';mime='image/webp';
  }else if(bytes.length>=2 && bytes[0]===0x42 && bytes[1]===0x4d){
    ext='bmp';mime='image/bmp';
  }
  const stem=fallbackName.replace(/\.(?:png|jpe?g|webp|gif|bmp)$/i,'').trim() || 'screenshot';
  return {name:`${stem}.${ext}`,mime};
}

