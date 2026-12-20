import {batch,cleanup,Clipboard,signal,type PasteEvent} from 'nsh';
import {bytesToBase64,isImageFilename} from '../../shared/chat';
import {formatAccessError,type RequestFn} from '../../shared/request';

export function fileUriToPath(uri:string){
  if(!uri.startsWith('file:'))return uri;
  try{
    const parsed=new URL(uri);
    const decoded=decodeURIComponent(parsed.pathname);
    if(/^\/[A-Za-z]:\//.test(decoded))return decoded.slice(1).replaceAll('/','\\');
    return parsed.host?'\\\\'+parsed.host+decoded.replaceAll('/','\\'):decoded;
  }catch{return '';}
}

export function basename(file:string){
  return file.split(/[\\/]/).pop()||file;
}

export type PastedImageResult={
  paths:string[];
  previews:Record<string,string>;
  errors:string[];
};

export type PasteImageDeps={
  readClipboardImage?:()=>Promise<{url?:string}|null|undefined>;
  fetchImpl?:(url:string)=>Promise<{ok:boolean;arrayBuffer:()=>Promise<ArrayBuffer>}>;
  createObjectUrl?:(blob:Blob)=>string;
  revokeObjectUrl?:(url:string)=>void;
};

const maxPasteBytes=48*1024*1024;
const pastePreviewMaxDimension=240;

type SavedPaste={path:string;name:string;mime:string;dataUrl?:string};
type ClipboardPaste={found:false}|({found:true} & SavedPaste);

function createObjectUrl(file:Blob,deps?:PasteImageDeps):string|undefined{
  try{
    if(deps?.createObjectUrl)return deps.createObjectUrl(file);
    if(typeof URL!=='undefined' && typeof URL.createObjectURL==='function'){
      return URL.createObjectURL(file);
    }
  }catch{/* Runtimes or test doubles without Blob backing fall back to arrayBuffer. */}
  return undefined;
}

function revokeObjectUrl(url:string|undefined,deps?:PasteImageDeps){
  if(!url)return;
  try{
    if(deps?.revokeObjectUrl){
      deps.revokeObjectUrl(url);
      return;
    }
    if(typeof URL!=='undefined' && typeof URL.revokeObjectURL==='function'){
      URL.revokeObjectURL(url);
    }
  }catch{/* Ignore cleanup failures when revoking temporary object URLs. */}
}

async function uploadBlobUrl(url:string,request:RequestFn):Promise<{path:string;preview:string}|null>{
  if(!url || !request.pasteImageBlob)return null;
  const saved=await request.pasteImageBlob(url,pastePreviewMaxDimension);
  if(!saved || saved.found===false || !saved.path)return null;
  return {
    path:saved.path,
    preview:saved.dataUrl || ''
  };
}

async function uploadBytes(name:string,bytes:Uint8Array,request:RequestFn,blobUrl?:string){
  if(request.pasteImage){
    const saved=await request.pasteImage(bytes,pastePreviewMaxDimension);
    return {
      path:saved.path,
      preview:saved.dataUrl || ''
    };
  }
  const thumb=blobUrl && request.imageThumbnailBlob
    ? (await request.imageThumbnailBlob(blobUrl,pastePreviewMaxDimension).catch(()=>null))
      ?? (request.imageThumbnail?await request.imageThumbnail(bytes,pastePreviewMaxDimension).catch(()=>null):null)
    : request.imageThumbnail
      ? await request.imageThumbnail(bytes,pastePreviewMaxDimension).catch(()=>null)
      : null;
  const base64=bytesToBase64(bytes);
  const saved=await request<SavedPaste>('/attachments/paste',{name:thumb?.name || name,data:base64,maxDimension:pastePreviewMaxDimension});
  return {
    path:saved.path,
    preview:saved.dataUrl || thumb?.dataUrl || ''
  };
}

async function pasteFromSystemClipboard(request:RequestFn):Promise<{path:string;preview:string}|null>{
  try{
    const saved=await request<ClipboardPaste>('/attachments/paste-clipboard',{maxDimension:pastePreviewMaxDimension});
    if(saved.found && saved.path){
      return {path:saved.path,preview:saved.dataUrl || ''};
    }
  }catch{/* desktop-only endpoint or unavailable */}
  return null;
}

export async function pasteImagesFromEvent(
  event:Partial<Pick<PasteEvent,'files'|'uris'|'text'|'tooLarge'>>,
  request:RequestFn,
  deps?:PasteImageDeps
):Promise<PastedImageResult>{
  const paths:string[]=[];
  const previews:Record<string,string>={};
  const errors:string[]=[];
  const wantsBlobUrl=Boolean(request.pasteImageBlob || (!request.pasteImage && request.imageThumbnailBlob));

  for(const file of event.files??[]){
    const isImage=(file.type || '').startsWith('image/') || isImageFilename(file.name || '') || !file.type;
    if(!isImage)continue;
    if(file.size===0)continue;
    if(file.size>maxPasteBytes){
      errors.push((file.name || '截图')+' 超过 48 MB 大小上限，请压缩后再粘贴');
      continue;
    }
    let blobUrl:string|undefined;
    try{
      if(wantsBlobUrl)blobUrl=createObjectUrl(file,deps);
      let saved=blobUrl?await uploadBlobUrl(blobUrl,request):null;
      if(!saved){
        const bytes=new Uint8Array(await file.arrayBuffer());
        if(!bytes.length)continue;
        saved=await uploadBytes(file.name || 'screenshot.png',bytes,request,blobUrl);
      }
      paths.push(saved.path);
      if(saved.preview)previews[saved.path]=saved.preview;
    }catch(err){
      // Some Windows screenshot tools (e.g. Snipaste) expose raw DIB/bitmap formats that
      // the native OS clipboard reader handles directly; fall back before reporting an error.
      const fallback=await pasteFromSystemClipboard(request);
      if(fallback){
        paths.push(fallback.path);
        if(fallback.preview)previews[fallback.path]=fallback.preview;
      }else{
        errors.push(formatAccessError(err));
      }
    }finally{
      revokeObjectUrl(blobUrl,deps);
    }
  }

  if(!paths.length && ((event.tooLarge?.length??0)>0 || (!(event.uris?.length) && !event.text))){
    try{
      const img=await (deps?.readClipboardImage?deps.readClipboardImage():Clipboard.readImage());
      if(img?.url){
        let saved=await uploadBlobUrl(img.url,request);
        if(!saved){
          const res=await (deps?.fetchImpl?deps.fetchImpl(img.url):fetch(img.url));
          if(res.ok){
            const bytes=new Uint8Array(await res.arrayBuffer());
            if(bytes.length && bytes.length<=maxPasteBytes){
              saved=await uploadBytes('screenshot.png',bytes,request,img.url);
            }
          }
        }
        if(saved){
          paths.push(saved.path);
          if(saved.preview)previews[saved.path]=saved.preview;
        }
      }
    }catch{/* fall through to OS clipboard */}

    if(!paths.length){
      const fallback=await pasteFromSystemClipboard(request);
      if(fallback){
        paths.push(fallback.path);
        if(fallback.preview)previews[fallback.path]=fallback.preview;
      }else if(event.tooLarge?.length && !errors.length){
        errors.push('剪贴板图片超过 48 MB 大小上限，无法粘贴，请压缩后重试');
      }
    }
  }

  return {paths,previews,errors};
}

export function createAttachmentPaste(
  request:RequestFn,
  busy:()=>boolean,
  attachPaths:(paths:string[])=>void,
  setError:(message:string)=>void,
  deps?:PasteImageDeps
){
  const pasting=signal(false);
  const imagePreviews=signal<Record<string,string>>({});
  let closed=false;
  function dispose(){
    closed=true;
  }
  cleanup(dispose);

  async function pasteFromEvent(e:PasteEvent){
    const uriPaths=(e.uris??[]).map(fileUriToPath).filter(Boolean);
    if(uriPaths.length)attachPaths(uriPaths);
    if(!(e.files?.length) && !(e.tooLarge?.length) && (uriPaths.length || e.text))return;
    if(pasting() || busy())return;
    batch(()=>{pasting.set(true);setError('');});
    try{
      const result=await pasteImagesFromEvent(e,request,deps);
      if(closed)return;
      if(Object.keys(result.previews).length){
        imagePreviews.set({...imagePreviews(),...result.previews});
      }
      if(result.paths.length)attachPaths(result.paths);
      if(result.errors.length)setError(result.errors.join('；'));
    }catch(err){
      if(!closed)setError(formatAccessError(err));
    }finally{
      if(!closed)pasting.set(false);
    }
  }
  return {pasteFromEvent,pasting,imagePreviews,dispose};
}
