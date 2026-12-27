import {Picker} from 'nsh';
import {AlertDialog} from 'nsh/base';
import {MobileNative} from 'workbench-mobile-native';
import {
  ATTACHMENT_MAX_MEDIA_FILE_BYTES,attachedBytes,attachmentQuotaErrorMessage,canonicalRepoFilePath,
  checkAttachmentBatchQuota,formatMobileUploadPath,isImageFilename,isReusableRepoFile,
  mediaKindFor,mediaMimeForFilename,mobileUploadHandle,mobileUploadPrefix,releasePreviewUrl,
  remainingAttachmentSlots
} from '../shared/chat';
import type {RequestFn,RequestOptions} from '../shared/request';
import type {UploadBinaryFn,UploadFileFn} from './remoteClient';

const thumbnailMaxDimension=224;
type UploadMethods={request:RequestFn;uploadBinary?:UploadBinaryFn;uploadFile?:UploadFileFn;trackTransfer?:<T>(work:Promise<T>)=>Promise<T>};
export type UploadTransport=RequestFn|UploadMethods;
export type PickUploadsResult={paths:string[];previews?:Record<string,string>};
export {attachedBytes};
export function attachmentHandle(path:string){
  const handle=mobileUploadHandle(path);
  if(!handle)throw Error('请在手机上重新选择附件');
  return handle;
}
export function coordinatorAttachment(path:string){
  if(isReusableRepoFile(path))return canonicalRepoFilePath(path);
  return attachmentHandle(path);
}
export type MobileMediaRequestInput={
  path?:string;
  handle?:string;
  root?:string;
  requirement?:string;
};
export function buildMobileMediaRequestBody(
  body:object,
  canonicalPath:(path:string)=>string=canonicalRepoFilePath
):Record<string,unknown>{
  const {path,handle,root,requirement}=body as MobileMediaRequestInput;
  const scope={
    ...(root?{root}:{}),
    ...(requirement?{requirement}:{})
  };
  if(handle)return {handle,...scope,binary:true};
  if(path?.startsWith(mobileUploadPrefix))return {handle:attachmentHandle(path),...scope,binary:true};
  if(path)return {path:canonicalPath(path),...scope,binary:true};
  return {...scope,binary:true};
}
export async function pickUploads(transport:UploadTransport,signal:AbortSignal,attached:string[],progress?:RequestOptions['onUploadProgress'],uploadBinary?:UploadBinaryFn):Promise<PickUploadsResult>{
  signal.throwIfAborted();
  const {request,uploadBinary:defaultUpload,uploadFile,trackTransfer}:UploadMethods=typeof transport==='function'?{request:transport}:transport;
  const methods={request,uploadBinary:uploadBinary??defaultUpload,uploadFile};
  let cancel!:()=>void;
  const aborted=new Promise<never>((_,reject)=>{
    cancel=()=>reject(signal.reason);
    signal.addEventListener('abort',cancel,{once:true});
  });
  // Cancellation returns early, but cleanup of staged handles still needs this connection.
  const transfer=selectAndUpload(methods,signal,attached,progress);
  try{return await Promise.race([trackTransfer?trackTransfer(transfer):transfer,aborted]);}
  finally{signal.removeEventListener('abort',cancel);}
}
const MEDIA_PICKER_EXTENSIONS=['mp4','m4v','webm','mov','mkv','mp3','wav','m4a','aac','ogg','opus','flac'];

async function selectAndUpload({request,uploadBinary,uploadFile}:UploadMethods,signal:AbortSignal,attached:string[],progress?:RequestOptions['onUploadProgress']):Promise<PickUploadsResult>{
  const remaining=remainingAttachmentSlots(attached);
  if(remaining<=0)throw Error(attachmentQuotaErrorMessage('count'));
  const choice=await AlertDialog.show({title:'添加附件',presentation:'actionSheet',actions:[
    {id:'images',label:'从相册选择'},{id:'media',label:'选择音视频'},{id:'files',label:'选择文件'},{id:'cancel',label:'取消',role:'cancel'}
  ]});
  if(choice.action!=='images' && choice.action!=='media' && choice.action!=='files')return {paths:[]};
  signal.throwIfAborted();
  const picked=choice.action==='images'
    ? await Picker.pickImages({multiple:true,limit:remaining,format:'compatible'})
    : choice.action==='media'
      ? await Picker.pickFiles({
        multiple:true,
        limit:remaining,
        maxSize:ATTACHMENT_MAX_MEDIA_FILE_BYTES,
        filters:[{name:'音视频',extensions:MEDIA_PICKER_EXTENSIONS}]
      })
      : await Picker.pickFiles({multiple:true,limit:remaining,maxSize:ATTACHMENT_MAX_MEDIA_FILE_BYTES});
  signal.throwIfAborted();
  const files=picked.map(item=>{
    if(!item.file){
      const name='name' in item?item.name:'';
      const mime='type' in item?item.type:'';
      const isMedia=choice.action==='media' || mediaKindFor(name,mime)!==null;
      throw Error(attachmentQuotaErrorMessage(isMedia?'media_file_size':'file_size'));
    }
    return item.file;
  });
  const quotaError=checkAttachmentBatchQuota(
    attached,
    files.map(f=>({size:f.size,name:f.name,mime:f.type}))
  );
  if(quotaError)throw Error(attachmentQuotaErrorMessage(quotaError));
  const paths:string[]=[];
  const previews:Record<string,string>={};
  const canPreview=typeof MobileNative.isPickedImagePreviewable==='function';
  try{
    for(const file of files){
      signal.throwIfAborted();
      progress?.(paths.length+1,files.length);
      const mime=file.type || mediaMimeForFilename(file.name) || '';
      const isMedia=mediaKindFor(file.name,mime)!==null;
      const isImg:boolean=!isMedia && (choice.action==='images' || mime.startsWith('image/') || isImageFilename(file.name));
      let uri:string|undefined;
      if(uploadFile || (isImg && canPreview)){
        try{uri=URL.createObjectURL(file);}catch{/* Older runtimes use the byte transport. */}
      }
      try{
        let bytes:Uint8Array|undefined;
        let uploaded=uri && uploadFile?await uploadFile(file,uri,signal):null;
        if(!uploaded){
          signal.throwIfAborted();
          bytes=new Uint8Array(await file.arrayBuffer());
          signal.throwIfAborted();
          const meta={name:file.name,mime};
          uploaded=uploadBinary
            ? await uploadBinary<{handle:string}>('/attachments/upload',meta,bytes,{signal})
            : await request<{handle:string}>('/attachments/upload',{...meta,data:MobileNative.base64Encode(bytes)},{signal});
        }
        const path=formatMobileUploadPath(uploaded.handle,file.size,file.name);
        paths.push(path);
        signal.throwIfAborted();
        if(isImg && file.size){
          try{
            let preview:string|null|undefined;
            if(uri && canPreview){
              if(MobileNative.isPickedImagePreviewable(uri)){
                preview=uri;
              }
            }else{
              bytes??=new Uint8Array(await file.arrayBuffer());
              preview=await MobileNative.imageThumbnail(bytes,thumbnailMaxDimension);
            }
            if(preview)previews[path]=preview;
            if(preview===uri)uri=undefined;
          }catch{/* Keep the attachment card. */}
        }
      }finally{
        releasePreviewUrl(uri);
      }
      signal.throwIfAborted();
    }
    return Object.keys(previews).length?{paths,previews}:{paths};
  }catch(e){
    Object.values(previews).forEach(releasePreviewUrl);
    await Promise.allSettled(paths.map(path=>request('/attachments/cancel',{handle:attachmentHandle(path)})));
    throw e;
  }
}
