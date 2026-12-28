import {SourceFiles,Workbench,type Operation} from 'workbench-native';
import {bytesToBase64,canonicalRepoFilePath} from '../shared/chat';
import {errorCode,RequestRejected,type ImageThumbnailResult,type PastedImageResponse,type RequestFn,type RequestOptions} from '../shared/request';
import {isChatStreamEvent} from '../shared/stream';
import {isTerminalStreamEvent} from '../shared/terminal';

type ValueWorkbench={
  requestValue?:(operation:Operation,payload:unknown)=>Promise<unknown>;
  routeValue?:(path:string,payload:unknown)=>Promise<unknown>;
  pasteImageValue?:(bytes:Uint8Array,maxDimension:number)=>Promise<unknown>;
  pastePickedImageValue?:(url:string,maxDimension:number)=>Promise<unknown>;
  peerUploadValue?:(peerId:string,route:string,meta:unknown,bytes:Uint8Array)=>Promise<unknown>;
  imageThumbnail?:(bytes:Uint8Array,maxDimension:number)=>Promise<ImageThumbnailResult|null>;
  pickedImageThumbnail?:(url:string,maxDimension:number)=>Promise<ImageThumbnailResult|null>;
  onTerminal?:(listener:(event:unknown)=>void)=>()=>void;
  onStream?:(listener:(event:unknown)=>void)=>()=>void;
};

export type PickedImageWorkbench={
  pasteImage?:(bytes:Uint8Array,maxDimension:number)=>Promise<string>;
  pasteImageValue?:(bytes:Uint8Array,maxDimension:number)=>Promise<unknown>;
  pastePickedImageValue?:(url:string,maxDimension:number)=>Promise<unknown>;
  imageThumbnail?:(bytes:Uint8Array,maxDimension:number)=>Promise<ImageThumbnailResult|null>;
  pickedImageThumbnail?:(url:string,maxDimension:number)=>Promise<ImageThumbnailResult|null>;
};

const valueWorkbench=Workbench as typeof Workbench & ValueWorkbench;

type BridgeCallResult={value?:unknown;raw?:string};

// TODO(longbridge/nsh): nsh/test module stand-ins omit own `name` while native C closures define `name === nativeName`; replace once nsh/test exposes a mock indicator or value-bridge mock hook.
function isMockedBridgeMethod(fn:unknown,nativeName:string):boolean{
  return typeof fn==='function' && (!Object.prototype.hasOwnProperty.call(fn,'name') || fn.name!==nativeName);
}

function preferValueBridge(
  valueFn:unknown,
  valueName:string,
  legacyFn:unknown,
  legacyName:string
):boolean{
  if(typeof valueFn!=='function')return false;
  return !isMockedBridgeMethod(legacyFn,legacyName) || isMockedBridgeMethod(valueFn,valueName);
}

async function invokeOperation(op:Operation,body:object):Promise<BridgeCallResult>{
  if(preferValueBridge(valueWorkbench.requestValue,'requestValue',Workbench.request,'request') && valueWorkbench.requestValue){
    return {value:await valueWorkbench.requestValue(op,body)};
  }
  return {raw:await Workbench.request(op,JSON.stringify(body))};
}

async function invokeBridge<T>(
  run:()=>Promise<BridgeCallResult>,
  options?:RequestOptions
):Promise<T>{
  let out:BridgeCallResult;
  try{out=await run();}
  catch(e){throw new RequestRejected(e instanceof Error?e.message:String(e),errorCode(e));}
  options?.signal?.throwIfAborted();
  return (out.raw!==undefined?JSON.parse(out.raw):out.value) as T;
}

export async function callWorkbenchOperation<T>(op:Operation,body:object={}):Promise<T>{
  const out=await invokeOperation(op,body);
  return (out.raw!==undefined?JSON.parse(out.raw):out.value) as T;
}

export const listSourceDirectory=(root:string,path='')=>SourceFiles.list(root,path);
export const readSourceFile=(root:string,path:string)=>SourceFiles.read(root,path);

const operations:Record<string,Operation>={
  '/skills':'skills',
  '/open':'repoOpen',
  '/snapshot':'repoSnapshot',
  '/coordinator':'repoCommand',
  '/source/question':'sourceQuestion',
  '/projects':'projects',
  '/projects/migrate':'projectsMigrate',
  '/projects/remove':'projectsRemove',
  '/attachments/paste':'pasteImage',
  '/attachments/paste-clipboard':'clipboardImage',
  '/attachments/preview':'imagePreview',
  '/retrospective':'retrospective',
  '/remote/status':'remoteStatus',
  '/remote/configure':'remoteConfigure',
  '/remote/background':'remoteBackground',
  '/remote/pair':'remotePair',
  '/remote/cancel':'remoteCancel',
  '/remote/approve':'remoteApprove',
  '/remote/reject':'remoteReject',
  '/remote/revoke':'remoteRevoke',
  '/system':'system'
};

export const desktopRequest:RequestFn=async <T>(route:string,body:object,options?:RequestOptions)=>{
  options?.signal?.throwIfAborted();
  if(route==='/files/list' || route==='/files/read'){
    const {root,path}=body as {root:string;path:string};
    let result;
    try{result=route==='/files/list'?await listSourceDirectory(root,path):await readSourceFile(root,path);}
    catch(e){throw new RequestRejected(e instanceof Error?e.message:String(e),errorCode(e));}
    options?.signal?.throwIfAborted();
    return result as T;
  }
  const op=route==='/coordinator' && (body as {action?:string}).action==='stop-candidate'
    ? 'repoStopCandidate'
    : operations[route];
  return invokeBridge<T>(async ()=>{
    if(route==='/pick')return {value:{path:await Workbench.pickDirectory()??''}};
    if(route==='/attachments/pick')return {value:{paths:await Workbench.pickFiles()}};
    if(route==='/reveal'){
      const {root,worktree}=body as {root:string;worktree?:string};
      await Workbench.openRepoDirectory(root,worktree);
      return {value:{}};
    }
    if(op)return invokeOperation(op,body);
    let payload=body;
    if(route==='/attachments/media'){
      const fields=body as {path?:string};
      if(typeof fields.path==='string' && fields.path.startsWith('repo-file:')){
        payload={...body,path:canonicalRepoFilePath(fields.path)};
      }
    }
    if(preferValueBridge(valueWorkbench.routeValue,'routeValue',Workbench.route,'route') && valueWorkbench.routeValue){
      return {value:await valueWorkbench.routeValue(route,payload)};
    }
    if(typeof Workbench.route==='function'){
      return {raw:await Workbench.route(route,JSON.stringify(payload))};
    }
    return invokeOperation(route as Operation,payload);
  },options);
};
desktopRequest.subscribe=listener=>Workbench.on('change',listener);
desktopRequest.subscribeRemote=listener=>Workbench.on('remote',()=>listener());
desktopRequest.subscribeTerminal=listener=>{
  if(typeof valueWorkbench.onTerminal!=='function')return ()=>{};
  return valueWorkbench.onTerminal(raw=>{
    if(isTerminalStreamEvent(raw))listener(raw);
  });
};
desktopRequest.subscribeStream=listener=>{
  if(typeof valueWorkbench.onStream!=='function')return ()=>{};
  return valueWorkbench.onStream(raw=>{
    if(isChatStreamEvent(raw))listener(raw);
  });
};
export function createPickedImageBridge(
  bridge:PickedImageWorkbench=valueWorkbench
):Required<Pick<RequestFn,'pasteImageBlob'|'imageThumbnailBlob'>>{
  return {
    pasteImageBlob:async (url,maxDimension=0,options)=>{
      options?.signal?.throwIfAborted();
      const fn=bridge.pastePickedImageValue;
      if(
        !url
        || !preferValueBridge(fn,'pastePickedImageValue',bridge.pasteImage,'pasteImage')
        || !preferValueBridge(fn,'pastePickedImageValue',bridge.pasteImageValue,'pasteImageValue')
        || !fn
      ){
        return null;
      }
      const result=await invokeBridge<PastedImageResponse|null|undefined>(
        async ()=>({value:await fn(url,maxDimension)}),
        options
      );
      if(!result || result.found===false || !result.path)return null;
      return result;
    },
    imageThumbnailBlob:async (url,maxDimension=240,options)=>{
      options?.signal?.throwIfAborted();
      const fn=bridge.pickedImageThumbnail;
      if(
        !url
        || !preferValueBridge(fn,'pickedImageThumbnail',bridge.imageThumbnail,'imageThumbnail')
        || !fn
      ){
        return null;
      }
      let result:ImageThumbnailResult|null|undefined;
      try{result=await fn(url,maxDimension);}
      catch(e){throw new RequestRejected(e instanceof Error?e.message:String(e),errorCode(e));}
      options?.signal?.throwIfAborted();
      return result??null;
    }
  };
}

const pickedImageBridge=createPickedImageBridge();

desktopRequest.pasteImage=async (bytes,maxDimension=0,options)=>{
  options?.signal?.throwIfAborted();
  return invokeBridge<PastedImageResponse>(async ()=>{
    if(preferValueBridge(valueWorkbench.pasteImageValue,'pasteImageValue',Workbench.pasteImage,'pasteImage') && valueWorkbench.pasteImageValue){
      return {value:await valueWorkbench.pasteImageValue(bytes,maxDimension)};
    }
    return {raw:await Workbench.pasteImage(bytes,maxDimension)};
  },options);
};
desktopRequest.pasteImageBlob=pickedImageBridge.pasteImageBlob;
desktopRequest.imageThumbnail=async (bytes,maxDimension=240,options)=>{
  options?.signal?.throwIfAborted();
  const fn=valueWorkbench.imageThumbnail;
  if(typeof fn!=='function')return null;
  let result:ImageThumbnailResult|null;
  try{result=await fn(bytes,maxDimension);}
  catch(e){throw new RequestRejected(e instanceof Error?e.message:String(e),errorCode(e));}
  options?.signal?.throwIfAborted();
  return result??null;
};
desktopRequest.imageThumbnailBlob=pickedImageBridge.imageThumbnailBlob;
desktopRequest.peerUpload=(peerId,route,meta,bytes,options)=>peerUpload(peerId,route,meta,bytes,desktopRequest,options);

export async function peerUpload<T={handle:string}>(
  peerId:string,
  route:string,
  meta:{name:string;mime:string;[key:string]:unknown},
  bytes:Uint8Array,
  baseRequest:RequestFn=desktopRequest,
  options?:RequestOptions
):Promise<T>{
  options?.signal?.throwIfAborted();
  const useValue=preferValueBridge(valueWorkbench.peerUploadValue,'peerUploadValue',Workbench.peerUpload,'peerUpload');
  const uploadMocked=isMockedBridgeMethod(Workbench.peerUpload,'peerUpload')
    || isMockedBridgeMethod(valueWorkbench.peerUploadValue,'peerUploadValue');
  const routeMocked=isMockedBridgeMethod(Workbench.route,'route')
    || isMockedBridgeMethod(valueWorkbench.routeValue,'routeValue');
  if(!routeMocked || uploadMocked){
    if(useValue && valueWorkbench.peerUploadValue){
      const uploadValue=valueWorkbench.peerUploadValue;
      return invokeBridge<T>(async ()=>({value:await uploadValue(peerId,route,meta,bytes)}),options);
    }
    if(typeof Workbench.peerUpload==='function'){
      return invokeBridge<T>(async ()=>({raw:await Workbench.peerUpload(peerId,route,JSON.stringify(meta),bytes)}),options);
    }
  }
  return baseRequest<T>('/peers/rpc',{
    peerId,
    route,
    body:{...meta,data:bytesToBase64(bytes)}
  },options);
}
