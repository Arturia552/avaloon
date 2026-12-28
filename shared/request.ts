import type {ChatStreamEvent} from './stream';
import type {TerminalStreamEvent} from './terminal';

export class RequestRejected extends Error {
  code?:string;
  constructor(message?:string,code?:string){
    super(message);
    this.name='RequestRejected';
    if(code!==undefined)this.code=code;
  }
}

export type CandidateReviewTarget={
  root:string;
  requirement:string;
  candidate:string|null;
  expectedRev:number;
  candidateVersion?:string;
};

export interface RequestOptions{
  signal?:AbortSignal;
  forceRefresh?:boolean;
  onUploadProgress?:(index:number,total:number)=>void;
}

export type PastedImageResponse={
  found?:boolean;
  path:string;
  name:string;
  mime:string;
  dataUrl?:string;
};

export type ImageThumbnailResult={
  name:string;
  mime:string;
  dataUrl:string;
};

export type RequestFn={
  <T>(route:string,body:object,options?:RequestOptions):Promise<T>;
  subscribe?:(listener:(topic:string)=>void)=>()=>void;
  subscribeRemote?:(listener:()=>void)=>()=>void;
  subscribeTerminal?:(listener:(event:TerminalStreamEvent)=>void)=>()=>void;
  subscribeStream?:(listener:(event:ChatStreamEvent)=>void)=>()=>void;
  foregroundRevision?:()=>number;
  pasteImage?:(bytes:Uint8Array,maxDimension?:number,options?:RequestOptions)=>Promise<PastedImageResponse>;
  pasteImageBlob?:(url:string,maxDimension?:number,options?:RequestOptions)=>Promise<PastedImageResponse|null>;
  imageThumbnail?:(bytes:Uint8Array,maxDimension?:number,options?:RequestOptions)=>Promise<ImageThumbnailResult|null>;
  imageThumbnailBlob?:(url:string,maxDimension?:number,options?:RequestOptions)=>Promise<ImageThumbnailResult|null>;
  peerUpload?:<T={handle:string}>(peerId:string,route:string,meta:{name:string;mime:string;[key:string]:unknown},bytes:Uint8Array,options?:RequestOptions)=>Promise<T>;
};

/** Reads a non-empty structured error code (`error.code`) if present on an unknown error value. */
export function errorCode(error:unknown):string|undefined{
  if(!error || typeof error!=='object' || !('code' in error))return undefined;
  const code=(error as {code?:unknown}).code;
  return typeof code==='string' && code?code:undefined;
}

/** Creates an Error tagged with a stable structured error code. */
export function codedError(message:string,code:string):Error & {code:string}{
  return Object.assign(new Error(message),{code});
}

/** Returns true when the error represents a cancelled or aborted operation. */
export function isAbortError(error:unknown):boolean{
  return error instanceof Error && (error.name==='AbortError' || errorCode(error)==='ABORT_ERR');
}

/** Returns true when NSH denied access to a capability (`ERR_ACCESS_DENIED`). */
export function isAccessDeniedError(error:unknown):boolean{
  return errorCode(error)==='ERR_ACCESS_DENIED';
}

/** Formats capability denial or generic request errors into user-facing text. */
export function formatAccessError(error:unknown,fallback?:string):string{
  if(isAccessDeniedError(error)){
    const permission=(error as {permission?:unknown}).permission;
    const resource=(error as {resource?:unknown}).resource;
    const detail=[permission?String(permission):'',resource?String(resource):''].filter(Boolean).join(' / ');
    return '无权执行此操作'+(detail?'（'+detail+'）':'')+'。请核对设备授权范围';
  }
  if(error instanceof Error && error.message)return error.message;
  return fallback || String(error);
}
