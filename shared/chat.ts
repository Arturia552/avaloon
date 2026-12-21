export type ChoiceQuestion = {prompt:string;mode:'single'|'multiple';options:string[];recommendedIndex?:number|null;recommendation:string|null};

export function recommendationForOption(question:ChoiceQuestion,index:number){
  if(index!==question.recommendedIndex || !Number.isInteger(index) || index<0 || index>=question.options.length)return null;
  return question.recommendation?.trim() || null;
}

export function isImageFilename(name:string){return /\.(?:png|jpe?g|webp|gif|bmp)$/i.test(name);}
export const mobileUploadPrefix='mobile-upload/';
export const repoFilePrefix='repo-file:';
export const ATTACHMENT_MAX_FILE_BYTES=8*1024*1024;
export const ATTACHMENT_MAX_TOTAL_BYTES=32*1024*1024;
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
  legacy:boolean;
};

export function parseRepoFileRef(path:string):ParsedRepoFileRef|null{
  if(!path.startsWith(repoFilePrefix))return null;
  const rest=path.slice(repoFilePrefix.length);
  if(!rest)return null;
  if(rest.startsWith('legacy/') || rest.startsWith('legacy:')){
    return {id:rest,canonicalPath:path,bytes:0,name:path,isImage:false,legacy:true};
  }
  const firstSlash=rest.indexOf('/');
  if(firstSlash<0){
    return {id:rest,canonicalPath:repoFilePrefix+rest,bytes:0,name:repoFilePrefix+rest,isImage:false,legacy:false};
  }
  const id=rest.slice(0,firstSlash);
  if(!id)return null;
  const afterId=rest.slice(firstSlash+1);
  const secondSlash=afterId.indexOf('/');
  if(secondSlash<0){
    const fallbackName=afterId || (repoFilePrefix+id);
    return {id,canonicalPath:repoFilePrefix+id,bytes:0,name:fallbackName,isImage:isImageFilename(fallbackName),legacy:false};
  }
  const sizeToken=afterId.slice(0,secondSlash);
  const imgFlag=sizeToken.endsWith(':img');
  const rawBytes=Number(imgFlag?sizeToken.slice(0,-4):sizeToken);
  const bytes=Number.isFinite(rawBytes) && rawBytes>=0?Math.floor(rawBytes):0;
  const name=afterId.slice(secondSlash+1) || (repoFilePrefix+id);
  return {
    id,
    canonicalPath:repoFilePrefix+id,
    bytes,
    name,
    isImage:imgFlag || isImageFilename(name),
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
  const needImgFlag=!!mime?.startsWith('image/') && !isImageFilename(cleaned);
  return repoFilePrefix+parsed.id+'/'+safeBytes+(needImgFlag?':img':'')+'/'+cleaned;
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

export type AttachmentQuotaError='count'|'file_size'|'total_size';

export function checkAttachmentBatchQuota(
  attached:readonly string[],
  incomingSizes:readonly number[]
):AttachmentQuotaError|null{
  if(incomingSizes.length>remainingAttachmentSlots(attached))return 'count';
  let incomingTotal=0;
  for(const size of incomingSizes){
    if(!Number.isFinite(size) || size<0 || size>ATTACHMENT_MAX_FILE_BYTES)return 'file_size';
    incomingTotal+=size;
  }
  const previous=attachedBytes(attached);
  if(!Number.isFinite(previous) || previous+incomingTotal>ATTACHMENT_MAX_TOTAL_BYTES)return 'total_size';
  return null;
}

export function attachmentQuotaErrorMessage(error:AttachmentQuotaError):string{
  if(error==='count')return `最多支持添加 ${ATTACHMENT_MAX_FILES} 个附件，请先移除部分附件`;
  if(error==='file_size')return `单个附件不能超过 ${ATTACHMENT_MAX_FILE_BYTES/(1024*1024)} MB`;
  return `附件总大小不能超过 ${ATTACHMENT_MAX_TOTAL_BYTES/(1024*1024)} MB，请减少附件后重试`;
}

export function isDraftImageAttachment(path:string):boolean{
  if(path.startsWith(repoFilePrefix)){
    const parsed=parseRepoFileRef(path);
    if(parsed && !parsed.legacy)return parsed.isImage;
  }
  return isImageFilename(draftAttachmentName(path));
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

