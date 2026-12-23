import {batch,cleanup,effect,signal,untracked} from 'nsh';
import {
  ATTACHMENT_MAX_FILES,base64ToBytes,bytesToBase64,canonicalRepoFilePath,
  formatMobileUploadPath,isImageFilename,isReusableRepoFile,
  mobileUploadPrefix,releasePreviewUrl,repoFilePrefix,sniffImageFormat
} from '../../shared/chat';
import type {RequestFn} from '../../shared/request';
import {
  boardAuthorLabel,boardPostKindLabel,extractCandidateVisualEvidence,getBoardPostAttachments,
  getBoardPostImages,isBoardImageAttachment
} from './repoSelectors';
import type {BoardPost,BoardPostAttachment,Requirement,StoreNotifyFn} from './repoTypes';

export const boardFilePrefix='board-file:';

const MAX_CONCURRENT_BOARD_PREVIEWS=4;
const MAX_CACHED_BOARD_PREVIEWS=64;
const BOARD_PREVIEW_MAX_DIMENSION=360;
const DRAFT_PREVIEW_MAX_DIMENSION=240;

export type ParsedBoardFileRef={
  id:string;
  canonicalPath:string;
  bytes:number;
  name:string;
  isImage:boolean;
};

export function parseBoardFileRef(path:string):ParsedBoardFileRef|null{
  if(!path.startsWith(boardFilePrefix))return null;
  const rest=path.slice(boardFilePrefix.length);
  if(!rest)return null;
  const firstSlash=rest.indexOf('/');
  if(firstSlash<0){
    return {id:rest,canonicalPath:boardFilePrefix+rest,bytes:0,name:boardFilePrefix+rest,isImage:false};
  }
  const id=rest.slice(0,firstSlash);
  if(!id)return null;
  const afterId=rest.slice(firstSlash+1);
  const secondSlash=afterId.indexOf('/');
  if(secondSlash<0){
    const fallbackName=afterId || (boardFilePrefix+id);
    return {
      id,
      canonicalPath:boardFilePrefix+id,
      bytes:0,
      name:fallbackName,
      isImage:isImageFilename(fallbackName)
    };
  }
  const sizeToken=afterId.slice(0,secondSlash);
  const imgFlag=sizeToken.endsWith(':img');
  const rawBytes=Number(imgFlag?sizeToken.slice(0,-4):sizeToken);
  const bytes=Number.isFinite(rawBytes) && rawBytes>=0?Math.floor(rawBytes):0;
  const name=afterId.slice(secondSlash+1) || (boardFilePrefix+id);
  return {
    id,
    canonicalPath:boardFilePrefix+id,
    bytes,
    name,
    isImage:imgFlag || isImageFilename(name)
  };
}

export function isBoardFilePath(path:string):boolean{
  return path.startsWith(boardFilePrefix);
}

export function isReusableBoardFile(path:string):boolean{
  const parsed=parseBoardFileRef(path);
  return !!parsed && parsed.id.length>0;
}

export function canonicalBoardFilePath(path:string):string{
  const parsed=parseBoardFileRef(path);
  return parsed?parsed.canonicalPath:path;
}

export function canonicalAttachmentPath(path:string):string{
  if(path.startsWith(boardFilePrefix))return canonicalBoardFilePath(path);
  return canonicalRepoFilePath(path);
}

export function isReusableSessionFile(path:string):boolean{
  return isReusableRepoFile(path) || isReusableBoardFile(path);
}

export function formatAttachmentSize(bytes:number):string{
  if(!Number.isFinite(bytes) || bytes<0)return '';
  if(bytes<1024)return `${Math.round(bytes)} B`;
  if(bytes<1024*1024)return `${(bytes/1024).toFixed(bytes<10*1024?1:0)} KB`;
  return `${(bytes/(1024*1024)).toFixed(1)} MB`;
}

export type QuoteBoardPostMode='reference'|'rework';

function clipQuoteBody(body:string,maxChars:number):string{
  const clean=body.replace(/\r\n?/g,'\n').trim();
  if(!clean)return '';
  const compact=clean.replace(/\n{3,}/g,'\n\n');
  const chars=Array.from(compact);
  if(chars.length<=maxChars)return compact;
  return chars.slice(0,Math.max(1,maxChars-1)).join('').trimEnd()+'…';
}

export function formatBoardPostQuote(
  post:BoardPost,
  options?:{authorName?:string;mode?:QuoteBoardPostMode;excerptChars?:number}
):string{
  const author=(options?.authorName?.trim() || boardAuthorLabel(post)).trim();
  const kindLabel=boardPostKindLabel(post.kind);
  const mode=options?.mode??'reference';
  const header=mode==='rework'
    ? `请基于公告板 #${post.id}（${author} · ${kindLabel}）的视觉截图返修：`
    : `引用公告板 #${post.id}（${author} · ${kindLabel}）：`;
  const excerpt=clipQuoteBody(post.body,options?.excerptChars??240);
  const quotedBody=excerpt
    ? excerpt.split('\n').map(line=>`> ${line}`).join('\n')
    : '';
  const nonImageFiles=getBoardPostAttachments(post).filter(item=>!isBoardImageAttachment(item));
  const filesLine=nonImageFiles.length
    ? `关联附件：${nonImageFiles.map(item=>item.name).join('、')}`
    : '';
  return [header,quotedBody,filesLine].filter(Boolean).join('\n');
}

type DecodedPreviewPayload={
  mime:string;
  base64:string;
  bytes:Uint8Array|null;
};

async function decodePreviewDataUrl(dataUrl:string,fallbackMime:string):Promise<DecodedPreviewPayload>{
  const dataMatch=/^data:([^;,]+);base64,([\s\S]+)$/.exec(dataUrl);
  if(dataMatch){
    return {
      mime:dataMatch[1] || fallbackMime || 'image/png',
      base64:dataMatch[2].replace(/\s+/g,''),
      bytes:null
    };
  }
  try{
    const response=await fetch(dataUrl);
    if(!response.ok)throw new Error('无法读取图片预览数据');
    const bytes=new Uint8Array(await response.arrayBuffer());
    if(!bytes.length)throw new Error('图片内容为空');
    return {
      mime:fallbackMime || 'image/png',
      base64:bytesToBase64(bytes),
      bytes
    };
  }finally{
    releasePreviewUrl(dataUrl);
  }
}

export type BoardAttachmentDeps={
  request:RequestFn;
  mobile:boolean;
  isRemotePeer:boolean;
  draftKey:()=>string;
  boardPosts:()=>BoardPost[];
  selectedRequirement:()=>Requirement|undefined;
  disconnected:()=>boolean;
  readOnly:()=>boolean;
  notify:StoreNotifyFn;
  draftAttachments:()=>string[];
  applyQuotedDraft:(key:string,quoteText:string,stagedPaths:string[],stagedPreviews:Record<string,string>)=>void;
};

export function createBoardAttachmentController(deps:BoardAttachmentDeps){
  let closed=false;

  // 1) Board post `board-file:` thumbnail cache & bounded preloader.
  const previews=signal<Record<string,string>>({});
  const previewReads=signal<string[]>([]);
  const previewSeq=new Map<string,number>();
  const cacheOrder:string[]=[];
  const preloadQueue:string[]=[];
  const queuedSet=new Set<string>();
  let activeLoads=0;

  function touchCacheOrder(path:string){
    const idx=cacheOrder.indexOf(path);
    if(idx>=0)cacheOrder.splice(idx,1);
    cacheOrder.push(path);
  }

  function evictOverflowPreviews(protectedPaths:ReadonlySet<string>){
    if(cacheOrder.length<=MAX_CACHED_BOARD_PREVIEWS)return;
    const current=untracked(previews);
    let next:Record<string,string>|undefined;
    for(let i=0;i<cacheOrder.length && cacheOrder.length>MAX_CACHED_BOARD_PREVIEWS;){
      const candidate=cacheOrder[i];
      if(protectedPaths.has(candidate)){
        i++;
        continue;
      }
      cacheOrder.splice(i,1);
      previewSeq.set(candidate,(previewSeq.get(candidate)??0)+1);
      if(current[candidate]){
        next??={...current};
        releasePreviewUrl(current[candidate]);
        delete next[candidate];
      }
    }
    if(next)previews.set(next);
  }

  function pumpPreviewQueue(){
    if(closed || deps.disconnected())return;
    while(activeLoads<MAX_CONCURRENT_BOARD_PREVIEWS && preloadQueue.length>0){
      const path=preloadQueue.shift()!;
      queuedSet.delete(path);
      if(untracked(previews)[path] || untracked(previewReads).includes(path))continue;
      const seq=(previewSeq.get(path)??0)+1;
      previewSeq.set(path,seq);
      previewReads.set([...untracked(previewReads),path]);
      activeLoads++;
      void (async()=>{
        let dataUrl='';
        try{
          const res=await deps.request<{mime:string;dataUrl:string}>('/attachments/preview',{
            path,
            maxDimension:BOARD_PREVIEW_MAX_DIMENSION
          });
          dataUrl=res?.dataUrl??'';
        }catch{/* Graceful fallback handled by tile */}
        activeLoads--;
        const isCurrent=!closed && previewSeq.get(path)===seq;
        if(!isCurrent || !dataUrl){
          releasePreviewUrl(dataUrl);
          if(previewSeq.get(path)===seq){
            previewReads.update(list=>list.filter(item=>item!==path));
          }
        }else{
          batch(()=>{
            const prev=untracked(previews)[path];
            if(prev && prev!==dataUrl)releasePreviewUrl(prev);
            previews.set({...untracked(previews),[path]:dataUrl});
            touchCacheOrder(path);
            previewReads.update(list=>list.filter(item=>item!==path));
          });
        }
        pumpPreviewQueue();
      })();
    }
  }

  function loadPreview(rawPath:string){
    if(closed || deps.disconnected())return;
    const path=canonicalAttachmentPath(rawPath);
    if(!path)return;
    if(deps.mobile && !isBoardFilePath(path) && !path.startsWith(repoFilePrefix))return;
    if(untracked(previews)[path] || untracked(previewReads).includes(path) || queuedSet.has(path))return;
    queuedSet.add(path);
    preloadQueue.push(path);
    pumpPreviewQueue();
  }

  function preloadPosts(posts:readonly BoardPost[],req?:Pick<Requirement,'id'|'rev'>|null){
    if(closed || deps.disconnected() || !posts.length)return;
    const ordered:string[]=[];
    const seen=new Set<string>();
    const push=(raw:string)=>{
      const path=canonicalAttachmentPath(raw);
      if(!path || seen.has(path))return;
      seen.add(path);
      ordered.push(path);
    };
    const evidence=extractCandidateVisualEvidence(req,posts);
    for(const item of evidence.items)push(item.attachment.path);
    for(let i=posts.length-1;i>=0;i--){
      for(const img of getBoardPostImages(posts[i]))push(img.path);
    }
    evictOverflowPreviews(seen);
    for(const path of ordered)loadPreview(path);
  }

  effect(()=>{
    if(closed)return;
    const posts=deps.boardPosts();
    const req=deps.selectedRequirement();
    if(!posts.length || deps.disconnected())return;
    let cancelled=false;
    queueMicrotask(()=>{
      if(cancelled || closed)return;
      untracked(()=>preloadPosts(posts,req));
    });
    return ()=>{cancelled=true;};
  });

  // 2) Quote board post (with visual image materialization) to main conversation composer.
  const quotingPostId=signal<number|null>(null);

  async function materializeBoardImage(att:BoardPostAttachment):Promise<{path:string;preview?:string}>{
    const canonical=canonicalBoardFilePath(att.path);
    const cachedThumb=untracked(previews)[canonical];
    const full=await deps.request<{mime:string;dataUrl:string}>('/attachments/preview',{path:canonical});
    if(!full?.dataUrl)throw new Error('无法读取公告板图片');
    const payload=await decodePreviewDataUrl(full.dataUrl,full.mime || att.mime);
    if(deps.mobile){
      const bytes=payload.bytes??base64ToBytes(payload.base64);
      const sniffed=sniffImageFormat(bytes,att.name || 'screenshot.png');
      const uploaded=await deps.request<{handle:string}>('/attachments/upload',{
        name:sniffed.name,
        mime:sniffed.mime,
        data:payload.base64
      });
      const stagedPath=formatMobileUploadPath(uploaded.handle,bytes.length,sniffed.name);
      return {path:stagedPath,preview:cachedThumb};
    }
    if(deps.request.pasteImage){
      const bytes=payload.bytes??base64ToBytes(payload.base64);
      const saved=await deps.request.pasteImage(bytes,DRAFT_PREVIEW_MAX_DIMENSION);
      if(!saved?.path)throw new Error('未能保存引用图片');
      return {
        path:saved.path,
        preview:saved.dataUrl || cachedThumb || (full.dataUrl.startsWith('data:')?full.dataUrl:undefined)
      };
    }
    const saved=await deps.request<{path:string;dataUrl?:string}>('/attachments/paste',{
      name:att.name || 'screenshot.png',
      data:payload.base64,
      mime:payload.mime || att.mime || 'image/png',
      maxDimension:DRAFT_PREVIEW_MAX_DIMENSION
    });
    if(!saved?.path)throw new Error('未能保存引用图片');
    return {
      path:saved.path,
      preview:saved.dataUrl || cachedThumb || (full.dataUrl.startsWith('data:')?full.dataUrl:undefined)
    };
  }

  async function quotePost(
    post:BoardPost,
    options?:{authorName?:string;mode?:QuoteBoardPostMode;onDone?:()=>void}
  ):Promise<boolean>{
    if(closed || deps.readOnly() || deps.disconnected() || untracked(quotingPostId)!==null)return false;
    const key=deps.draftKey();
    const quoteText=formatBoardPostQuote(post,{authorName:options?.authorName,mode:options?.mode});
    const images=getBoardPostImages(post);
    const remainingSlots=Math.max(0,ATTACHMENT_MAX_FILES-deps.draftAttachments().length);
    const toStage=images.slice(0,remainingSlots);
    const skippedSlots=images.length-toStage.length;

    const stagedPaths:string[]=[];
    const stagedPreviews:Record<string,string>={};
    let failedImages=0;

    if(toStage.length>0){
      quotingPostId.set(post.id);
      try{
        for(const att of toStage){
          if(closed || deps.draftKey()!==key)break;
          try{
            const staged=await materializeBoardImage(att);
            if(closed || deps.draftKey()!==key){
              if((deps.mobile || deps.isRemotePeer) && staged.path.startsWith(mobileUploadPrefix)){
                void deps.request('/attachments/cancel',{path:staged.path}).catch(()=>{});
              }
              break;
            }
            stagedPaths.push(staged.path);
            if(staged.preview && !staged.preview.startsWith('blob:')){
              stagedPreviews[staged.path]=staged.preview;
            }
          }catch{
            failedImages++;
          }
        }
      }finally{
        if(!closed && untracked(quotingPostId)===post.id)quotingPostId.set(null);
      }
    }

    if(closed || deps.draftKey()!==key){
      for(const path of stagedPaths){
        if((deps.mobile || deps.isRemotePeer) && path.startsWith(mobileUploadPrefix)){
          void deps.request('/attachments/cancel',{path}).catch(()=>{});
        }
      }
      return false;
    }

    deps.applyQuotedDraft(key,quoteText,stagedPaths,stagedPreviews);
    if(failedImages>0 || skippedSlots>0){
      const skippedTotal=failedImages+skippedSlots;
      const reason=skippedSlots>0 && failedImages===0
        ? `（附件槽位已满，跳过 ${skippedSlots} 张图片）`
        : `（${skippedTotal} 张图片未能自动附带，已保留原帖引用）`;
      deps.notify(`已引用公告板 #${post.id} 到对话${reason}`,'warning');
    }else if(stagedPaths.length>0){
      deps.notify(`已引用公告板 #${post.id} 及 ${stagedPaths.length} 张图片到对话`,'success');
    }else{
      deps.notify(`已引用公告板 #${post.id} 到对话`,'success');
    }
    options?.onDone?.();
    return true;
  }

  function dispose(){
    if(closed)return;
    closed=true;
    preloadQueue.length=0;
    queuedSet.clear();
    Object.values(untracked(previews)).forEach(releasePreviewUrl);
  }
  cleanup(dispose);

  return {
    previews,
    previewLoading:(path:string)=>previewReads().includes(canonicalAttachmentPath(path)),
    loadPreview,
    preloadPosts,
    quotePost,
    quotingPostId,
    dispose
  };
}

export type BoardAttachmentController=ReturnType<typeof createBoardAttachmentController>;
