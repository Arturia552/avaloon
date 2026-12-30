import {batch,computed,effect,signal,untracked,type PasteEvent,type Signal} from 'nsh';
import {
  isDraftImageAttachment,isImageFilename,isReusableRepoFile,mobileUploadPrefix,releasePreviewUrl
} from '../../../shared/chat';
import {formatAccessError,type RequestFn} from '../../../shared/request';
import {isHttpUrl,isInlineImageDataUrl,isRelativePathLike,normalizeRepoRootKey,sameNormalizedRepoRoot} from '../../markdownLinks';
import {canonicalAttachmentPath,createBoardAttachmentController,isBoardFilePath} from '../boardAttachments';
import {createAttachmentPaste} from '../pasteImage';
import {getMessageAttachments} from '../repoSelectors';
import {messageDelta} from '../repoSnapshot';
import type {
  BoardPost,QueuedNativeMessage,RepoMessage,RepoMessageAttachment,RepoSnapshot,
  Requirement,StoreNotifyFn
} from '../repoTypes';

export type MessagePreviewScope={root?:string;requirement?:string};
export type MediaPlaybackOptions=MessagePreviewScope & {force?:boolean};
export type MediaPlaybackResult={
  mime:string;
  url:string;
  name?:string;
  bytes?:number;
};

const MAX_MEDIA_PLAYBACK_CACHE=32;
const MAX_MOBILE_MEDIA_BLOB_ITEM_BYTES=8*1024*1024;
const MAX_MOBILE_MEDIA_BLOB_TOTAL_BYTES=16*1024*1024;
const SCOPED_RELATIVE_PREVIEW_PREFIX='rel-preview\0';

function isScopedRelativePreviewKey(key:string):boolean{
  return key.startsWith(SCOPED_RELATIVE_PREVIEW_PREFIX);
}

function parseScopedRelativePreviewKey(key:string):{normRoot:string;normReq:string;path:string}|null{
  if(!key.startsWith(SCOPED_RELATIVE_PREVIEW_PREFIX))return null;
  const rest=key.slice(SCOPED_RELATIVE_PREVIEW_PREFIX.length);
  const firstSep=rest.indexOf('\0');
  if(firstSep<0)return null;
  const secondSep=rest.indexOf('\0',firstSep+1);
  if(secondSep<0)return null;
  return {
    normRoot:rest.slice(0,firstSep),
    normReq:rest.slice(firstSep+1,secondSep),
    path:rest.slice(secondSep+1)
  };
}

export function resolveMessagePreviewScope(
  override:MessagePreviewScope|undefined,
  activeRoot:string,
  activeRequirement:string
):MessagePreviewScope{
  const overrideRoot=override?.root?.trim() || '';
  const root=overrideRoot || activeRoot.trim();
  const sameRepo=!overrideRoot || (!!activeRoot && sameNormalizedRepoRoot(root,activeRoot));
  const rid=override?.requirement!==undefined
    ? override.requirement.trim()
    : sameRepo?activeRequirement.trim():'';
  return {
    ...(root?{root}:{}),
    ...(rid?{requirement:rid}:{})
  };
}

export function messagePreviewCacheKey(filePath:string,scope?:MessagePreviewScope):string{
  if(!filePath || !isRelativePathLike(filePath))return filePath;
  const normRoot=scope?.root?normalizeRepoRootKey(scope.root):'';
  const normReq=scope?.requirement?.trim() || '';
  return SCOPED_RELATIVE_PREVIEW_PREFIX+normRoot+'\0'+normReq+'\0'+filePath;
}

export type AttachmentsDeps={
  request:RequestFn;
  mobile:boolean;
  isRemotePeer:boolean;
  isClosed:()=>boolean;
  optionsLifetimeSignal:AbortSignal;
  notify:StoreNotifyFn;
  repos:Signal<string[]>;
  activeRepo:Signal<string>;
  snapshots:Signal<Record<string,RepoSnapshot>>;
  requirement:Signal<string>;
  currentDraftKey:()=>string;
  draftKey:()=>string;
  draftFiles:Signal<Record<string,string[]>>;
  draftAttachments:()=>string[];
  pending:Signal<Record<string,RepoSnapshot['messages']>>;
  pendingQueued:Signal<Record<string,QueuedNativeMessage[]>>;
  busy:()=>boolean;
  readOnly:()=>boolean;
  networkOffline:()=>boolean;
  isDisconnected:()=>boolean;
  sessionBoardPosts:()=>BoardPost[];
  selectedRequirement:()=>Requirement|undefined;
  setComposerError:(message:string,key?:string)=>void;
  bumpFillDraftSeq:()=>void;
  persistDrafts:(immediate?:boolean)=>void;
  applyQuotedDraft:(key:string,quoteText:string,stagedPaths:string[],stagedPreviews:Record<string,string>)=>void;
};

export function createAttachmentsController(deps:AttachmentsDeps){
  const {
    request,mobile,isRemotePeer,isClosed,optionsLifetimeSignal,notify,repos,activeRepo,
    snapshots,requirement,currentDraftKey,draftKey,draftFiles,draftAttachments,pending,
    pendingQueued,busy,readOnly,networkOffline,isDisconnected,sessionBoardPosts,
    selectedRequirement,setComposerError
  }=deps;

  const pickers=signal<Record<string,{controller:AbortController;status:string}>>({});
  const picking=computed(()=>!!pickers()[currentDraftKey()]);
  const pickStatus=computed(()=>pickers()[currentDraftKey()]?.status??'');

  const previewReads=signal<string[]>([]);
  const previewSeq=new Map<string,number>();
  const pickedOriginals=new Set<string>();
  function releaseDraftPreview(uri:string){
    pickedOriginals.delete(uri);
    releasePreviewUrl(uri);
  }
  const messagePreviews=signal<Record<string,string>>({});
  const messagePreviewReads=signal<string[]>([]);
  const messagePreviewErrors=signal<Record<string,string>>({});
  const messagePreviewSeq=new Map<string,number>();
  const messagePathsByRoot=new Map<string,Map<string,number>>();
  const messagePathRootCounts=new Map<string,number>();
  const fullPreviewReleases=new Set<()=>void>();
  const ephemeralMediaReleases=new Set<()=>void>();
  const mediaPlaybackCache=new Map<string,MediaPlaybackResult>();
  let mediaPlaybackBlobBytes=0;

  function cachedBlobBytes(entry:MediaPlaybackResult):number{
    if(!entry.url.startsWith('blob:'))return 0;
    return typeof entry.bytes==='number' && Number.isFinite(entry.bytes) && entry.bytes>0
      ? entry.bytes
      : 0;
  }
  function deleteMediaPlaybackEntry(key:string){
    const entry=mediaPlaybackCache.get(key);
    if(!entry)return;
    mediaPlaybackCache.delete(key);
    mediaPlaybackBlobBytes=Math.max(0,mediaPlaybackBlobBytes-cachedBlobBytes(entry));
    releasePreviewUrl(entry.url);
  }
  function clearMediaPlaybackCache(){
    for(const entry of mediaPlaybackCache.values()){
      releasePreviewUrl(entry.url);
    }
    mediaPlaybackCache.clear();
    mediaPlaybackBlobBytes=0;
  }
  function canCacheMediaPlayback(entry:MediaPlaybackResult):boolean{
    if(!mobile || !entry.url.startsWith('blob:'))return true;
    const size=entry.bytes;
    return typeof size==='number' && Number.isFinite(size) && size>=0 && size<=MAX_MOBILE_MEDIA_BLOB_ITEM_BYTES;
  }
  function trackEphemeralMediaUrl(url:string,signal?:AbortSignal){
    if(!url.startsWith('blob:'))return;
    if(signal?.aborted){
      releasePreviewUrl(url);
      return;
    }
    let released=false;
    const release=()=>{
      if(released)return;
      released=true;
      ephemeralMediaReleases.delete(release);
      signal?.removeEventListener('abort',release);
      releasePreviewUrl(url);
    };
    ephemeralMediaReleases.add(release);
    if(signal)signal.addEventListener('abort',release,{once:true});
  }
  function cacheMediaPlaybackEntry(key:string,entry:MediaPlaybackResult){
    const existing=mediaPlaybackCache.get(key);
    if(existing){
      mediaPlaybackCache.delete(key);
      mediaPlaybackBlobBytes=Math.max(0,mediaPlaybackBlobBytes-cachedBlobBytes(existing));
      if(existing.url!==entry.url)releasePreviewUrl(existing.url);
    }
    const itemBytes=cachedBlobBytes(entry);
    const enforceBlobBudget=mobile && entry.url.startsWith('blob:');
    while(
      mediaPlaybackCache.size>=MAX_MEDIA_PLAYBACK_CACHE
      || (enforceBlobBudget && mediaPlaybackCache.size>0 && mediaPlaybackBlobBytes+itemBytes>MAX_MOBILE_MEDIA_BLOB_TOTAL_BYTES)
    ){
      const oldest=mediaPlaybackCache.keys().next().value;
      if(oldest===undefined)break;
      deleteMediaPlaybackEntry(oldest);
    }
    mediaPlaybackCache.set(key,entry);
    mediaPlaybackBlobBytes+=itemBytes;
  }
  function liveDraftMediaKeys():Set<string>{
    const keys=new Set<string>();
    for(const path of referencedDraftPaths()){
      keys.add(path);
      if(isReusableRepoFile(path))keys.add(canonicalAttachmentPath(path));
    }
    return keys;
  }

  function clearMessagePreviewErrors(){
    if(Object.keys(untracked(messagePreviewErrors)).length)messagePreviewErrors.set({});
  }
  function clearScopedMessagePreviews(){
    const relEvicted=new Set<string>();
    for(const key of Object.keys(untracked(messagePreviews)))if(isScopedRelativePreviewKey(key))relEvicted.add(key);
    for(const key of untracked(messagePreviewReads))if(isScopedRelativePreviewKey(key))relEvicted.add(key);
    for(const key of Object.keys(untracked(messagePreviewErrors)))if(isScopedRelativePreviewKey(key))relEvicted.add(key);
    for(const key of Array.from(mediaPlaybackCache.keys())){
      if(isScopedRelativePreviewKey(key))deleteMediaPlaybackEntry(key);
    }
    if(relEvicted.size)evictMessagePreviews(relEvicted);
    if(Object.keys(untracked(messagePreviewErrors)).length)messagePreviewErrors.set({});
  }
  function previewScope(override?:MessagePreviewScope,tracked=false):MessagePreviewScope{
    return resolveMessagePreviewScope(
      override,
      tracked?activeRepo():untracked(activeRepo),
      tracked?requirement():untracked(requirement)
    );
  }
  function resolvePreviewKey(filePath:string,scope?:MessagePreviewScope,tracked=false):string{
    if(!filePath || !isRelativePathLike(filePath))return filePath;
    return messagePreviewCacheKey(filePath,previewScope(scope,tracked));
  }

  function referencedDraftPaths(){
    const live=new Set<string>();
    for(const list of Object.values(untracked(draftFiles))){
      for(const path of list)live.add(path);
    }
    for(const list of Object.values(untracked(pending))){
      for(const msg of list){
        for(const item of getMessageAttachments(msg))if(item.path)live.add(item.path);
      }
    }
    for(const list of Object.values(untracked(pendingQueued))){
      for(const msg of list){
        for(const item of getMessageAttachments(msg))if(item.path)live.add(item.path);
      }
    }
    return live;
  }
  function pruneDraftPreviews(){
    const current=untracked(imagePreviews);
    const reading=untracked(previewReads);
    const currentKeys=Object.keys(current);
    let hasMobileMedia=false;
    for(const key of mediaPlaybackCache.keys()){
      if(key.startsWith(mobileUploadPrefix)){
        hasMobileMedia=true;
        break;
      }
    }
    if(!currentKeys.length && !reading.length && !hasMobileMedia)return;
    const live=referencedDraftPaths();
    if(hasMobileMedia){
      for(const key of Array.from(mediaPlaybackCache.keys())){
        if(key.startsWith(mobileUploadPrefix) && !live.has(key)){
          deleteMediaPlaybackEntry(key);
        }
      }
    }
    const evicted=new Set<string>();
    let changed=false;
    const next:Record<string,string>={};
    for(const key of currentKeys){
      if(live.has(key))next[key]=current[key];
      else{
        releaseDraftPreview(current[key]);
        changed=true;
        evicted.add(key);
      }
    }
    for(const key of reading){
      if(!live.has(key))evicted.add(key);
    }
    if(evicted.size){
      for(const key of evicted)previewSeq.set(key,(previewSeq.get(key)??0)+1);
      if(reading.some(key=>evicted.has(key))){
        previewReads.set(reading.filter(key=>!evicted.has(key)));
      }
    }
    if(changed)imagePreviews.set(next);
  }

  function messageAttachments(msg:RepoMessage){
    const items=getMessageAttachments(msg);
    if(!items.length || !(mobile || isRemotePeer) || msg.id==null)return items;
    let rewritten:RepoMessageAttachment[]|undefined;
    for(let i=0;i<items.length;i++){
      const item=items[i];
      if(isImageFilename(item.name) && !item.path.startsWith('repo-file:') && !item.path.startsWith(mobileUploadPrefix)){
        rewritten??=items.slice();
        rewritten[i]={...item,path:'repo-file:legacy/'+msg.id+'/'+i};
      }
    }
    return rewritten??items;
  }

  function updateMessagePreviewPaths(root:string,previous?:RepoMessage[],messages?:RepoMessage[]){
    const oldPaths=messagePathsByRoot.get(root);
    const delta=oldPaths && previous && messages?messageDelta(messages,previous):undefined;
    if(oldPaths && previous && messages && delta){
      const addPath=(path:string)=>{
        const prevCount=oldPaths.get(path)??0;
        oldPaths.set(path,prevCount+1);
        if(prevCount===0)messagePathRootCounts.set(path,(messagePathRootCounts.get(path)??0)+1);
      };
      for(let i=previous.length;i<messages.length;i++){
        for(const {path} of messageAttachments(messages[i])){
          if(path.startsWith('repo-file:'))addPath(path);
        }
      }
      if(!delta.attachmentsChanged.length)return;
      for(const idx of delta.attachmentsChanged){
        for(const {path} of messageAttachments(messages[idx])){
          if(path.startsWith('repo-file:'))addPath(path);
        }
      }
      const evicted=new Set<string>();
      for(const idx of delta.attachmentsChanged){
        for(const {path} of messageAttachments(previous[idx])){
          if(!path.startsWith('repo-file:'))continue;
          const remainingInRoot=(oldPaths.get(path)??0)-1;
          if(remainingInRoot>0){
            oldPaths.set(path,remainingInRoot);
          }else if(oldPaths.delete(path)){
            const remainingRoots=(messagePathRootCounts.get(path)??1)-1;
            if(remainingRoots>0)messagePathRootCounts.set(path,remainingRoots);
            else{
              messagePathRootCounts.delete(path);
              evicted.add(path);
            }
          }
        }
      }
      evictMessagePreviews(evicted);
      return;
    }
    const paths=new Map<string,number>();
    if(messages){
      for(let i=0;i<messages.length;i++){
        for(const {path} of messageAttachments(messages[i])){
          if(!path.startsWith('repo-file:'))continue;
          const prevCount=paths.get(path)??0;
          paths.set(path,prevCount+1);
          if(prevCount===0 && !oldPaths?.has(path)){
            messagePathRootCounts.set(path,(messagePathRootCounts.get(path)??0)+1);
          }
        }
      }
      messagePathsByRoot.set(root,paths);
    }else messagePathsByRoot.delete(root);
    if(!oldPaths?.size)return;
    const evicted=new Set<string>();
    for(const path of oldPaths.keys()){
      if(paths.has(path))continue;
      const remaining=messagePathRootCounts.get(path)!-1;
      if(remaining)messagePathRootCounts.set(path,remaining);
      else{
        messagePathRootCounts.delete(path);
        evicted.add(path);
      }
    }
    evictMessagePreviews(evicted);
  }
  function evictScopedMessagePreviewsForRoots(removedRoots:readonly string[]){
    const removed=new Set(removedRoots.map(normalizeRepoRootKey).filter(Boolean));
    if(!removed.size)return;
    const evicted=new Set<string>();
    const collect=(key:string)=>{
      const parsed=parseScopedRelativePreviewKey(key);
      if(parsed && removed.has(parsed.normRoot))evicted.add(key);
    };
    for(const key of Object.keys(untracked(messagePreviews)))collect(key);
    for(const key of untracked(messagePreviewReads))collect(key);
    for(const key of Object.keys(untracked(messagePreviewErrors)))collect(key);
    for(const key of Array.from(mediaPlaybackCache.keys())){
      const parsed=parseScopedRelativePreviewKey(key);
      if(parsed && removed.has(parsed.normRoot))deleteMediaPlaybackEntry(key);
    }
    evictMessagePreviews(evicted);
  }
  function evictScopedMessagePreviewsForRequirements(root:string,removedReqIds:readonly string[]){
    const normRoot=normalizeRepoRootKey(root);
    if(!normRoot || !removedReqIds.length)return;
    const removed=new Set(removedReqIds);
    const evicted=new Set<string>();
    const collect=(key:string)=>{
      const parsed=parseScopedRelativePreviewKey(key);
      if(parsed && parsed.normRoot===normRoot && parsed.normReq && removed.has(parsed.normReq))evicted.add(key);
    };
    for(const key of Object.keys(untracked(messagePreviews)))collect(key);
    for(const key of untracked(messagePreviewReads))collect(key);
    for(const key of Object.keys(untracked(messagePreviewErrors)))collect(key);
    for(const key of Array.from(mediaPlaybackCache.keys())){
      const parsed=parseScopedRelativePreviewKey(key);
      if(parsed && parsed.normRoot===normRoot && parsed.normReq && removed.has(parsed.normReq)){
        deleteMediaPlaybackEntry(key);
      }
    }
    evictMessagePreviews(evicted);
  }
  function pruneMessagePreviews(){
    const current=untracked(messagePreviews);
    const reading=untracked(messagePreviewReads);
    const errors=untracked(messagePreviewErrors);
    const currentKeys=Object.keys(current);
    const errorKeys=Object.keys(errors);
    const mediaKeys=Array.from(mediaPlaybackCache.keys());
    if(!currentKeys.length && !reading.length && !errorKeys.length && !mediaKeys.length)return;
    const live=new Set<string>();
    const liveRoots=new Set(untracked(repos).map(normalizeRepoRootKey).filter(Boolean));
    const liveReqIdsByRoot=new Map<string,Set<string>>();
    for(const [root,snap] of Object.entries(untracked(snapshots))){
      const normRoot=normalizeRepoRootKey(root);
      if(normRoot){
        liveRoots.add(normRoot);
        liveReqIdsByRoot.set(normRoot,new Set(snap.requirements.map(r=>r.id)));
      }
      for(const msg of snap.messages){
        for(const item of messageAttachments(msg)){
          if(item.path){
            live.add(item.path);
            if(isReusableRepoFile(item.path))live.add(canonicalAttachmentPath(item.path));
          }
        }
      }
    }
    if(mediaKeys.length){
      const draftMediaKeys=liveDraftMediaKeys();
      for(const key of mediaKeys){
        const parsed=parseScopedRelativePreviewKey(key);
        if(parsed){
          if(!parsed.normRoot || !liveRoots.has(parsed.normRoot)){
            deleteMediaPlaybackEntry(key);
            continue;
          }
          if(parsed.normReq){
            const reqIds=liveReqIdsByRoot.get(parsed.normRoot);
            if(reqIds && !reqIds.has(parsed.normReq))deleteMediaPlaybackEntry(key);
          }
          continue;
        }
        if(key.startsWith(mobileUploadPrefix)){
          if(!draftMediaKeys.has(key))deleteMediaPlaybackEntry(key);
          continue;
        }
        if(key.startsWith('repo-file:') && !live.has(key) && !draftMediaKeys.has(key)){
          deleteMediaPlaybackEntry(key);
        }
      }
    }
    const evicted=new Set<string>();
    for(const key of new Set([...currentKeys,...reading,...errorKeys])){
      const parsed=parseScopedRelativePreviewKey(key);
      if(parsed){
        if(!parsed.normRoot || !liveRoots.has(parsed.normRoot)){
          evicted.add(key);
          continue;
        }
        if(parsed.normReq){
          const reqIds=liveReqIdsByRoot.get(parsed.normRoot);
          if(reqIds && !reqIds.has(parsed.normReq))evicted.add(key);
        }
        continue;
      }
      if(!live.has(key))evicted.add(key);
    }
    evictMessagePreviews(evicted);
  }
  function evictMessagePreviews(evicted:Set<string>){
    if(!evicted.size)return;
    const current=untracked(messagePreviews);
    const reading=untracked(messagePreviewReads);
    const errors=untracked(messagePreviewErrors);
    let next:Record<string,string>|undefined;
    let nextErrors:Record<string,string>|undefined;
    let draftMediaKeys:Set<string>|undefined;
    for(const key of evicted){
      if(messagePreviewSeq.has(key))messagePreviewSeq.set(key,messagePreviewSeq.get(key)!+1);
      if(current[key]){
        next??={...current};
        releasePreviewUrl(current[key]);
        delete next[key];
      }
      if(errors[key]){
        nextErrors??={...errors};
        delete nextErrors[key];
      }
      if(mediaPlaybackCache.size){
        const mediaKey=isReusableRepoFile(key)?canonicalAttachmentPath(key):key;
        if(mediaPlaybackCache.has(mediaKey)){
          draftMediaKeys??=liveDraftMediaKeys();
          if(!draftMediaKeys.has(mediaKey))deleteMediaPlaybackEntry(mediaKey);
        }
      }
    }
    if(next)messagePreviews.set(next);
    if(nextErrors)messagePreviewErrors.set(nextErrors);
    if(reading.some(key=>evicted.has(key)))messagePreviewReads.set(reading.filter(key=>!evicted.has(key)));
  }

  function attachReadyPaths(paths:string[],key:string,refresh:boolean,inlinePreviews?:Record<string,string>){
    if(!paths.length)return;
    if(key===draftKey())deps.bumpFillDraftSeq();
    const next=[...new Set([...(draftFiles()[key]??[]),...paths])].slice(0,16);
    batch(()=>{
      if(inlinePreviews && Object.keys(inlinePreviews).length){
        imagePreviews.set({...imagePreviews(),...inlinePreviews});
      }
      draftFiles.set({...draftFiles(),[key]:next});
      if(!mobile){
        for(const filePath of paths){
          if(next.includes(filePath) && isDraftImageAttachment(filePath) && !(inlinePreviews && inlinePreviews[filePath])){
            loadAttachmentPreview(filePath,refresh);
          }
        }
      }
    });
    deps.persistDrafts(true);
  }
  function attachPaths(paths:string[],key=draftKey(),refresh=true){
    if(!paths.length)return;
    if(!isRemotePeer){
      attachReadyPaths(paths,key,refresh);
      return;
    }
    const readyPaths:string[]=[];
    const rawLocalPaths:string[]=[];
    for(const p of paths){
      if(p.startsWith(mobileUploadPrefix) || p.startsWith('repo-file:'))readyPaths.push(p);
      else rawLocalPaths.push(p);
    }
    if(readyPaths.length)attachReadyPaths(readyPaths,key,refresh);
    if(!rawLocalPaths.length)return;
    const remaining=Math.max(0,16-(draftFiles()[key]??[]).length);
    if(remaining<=0){
      setComposerError('最多支持添加 16 个附件，请先移除部分附件',key);
      return;
    }
    setComposerError('',key);
    void request<{files:Array<{path:string;dataUrl?:string}>}>('/attachments/upload-local-paths',{
      paths:rawLocalPaths.slice(0,remaining)
    }).then(res=>{
      if(isClosed())return;
      const uploadedPaths:string[]=[];
      const inlinePreviews:Record<string,string>={};
      for(const item of res?.files??[]){
        if(!item?.path)continue;
        uploadedPaths.push(item.path);
        if(item.dataUrl)inlinePreviews[item.path]=item.dataUrl;
      }
      if(uploadedPaths.length)attachReadyPaths(uploadedPaths,key,refresh,inlinePreviews);
    }).catch(e=>{if(!isClosed())setComposerError(formatAccessError(e),key);});
  }
  function removeAttachment(filePath:string){
    const key=draftKey();
    const canonical=canonicalAttachmentPath(filePath);
    deleteMediaPlaybackEntry(filePath);
    deleteMediaPlaybackEntry(canonical);
    deps.bumpFillDraftSeq();
    batch(()=>{
      draftFiles.set({...draftFiles(),[key]:(draftFiles()[key]??[]).filter(p=>p!==filePath)});
      pruneDraftPreviews();
    });
    if((mobile || isRemotePeer) && filePath.startsWith(mobileUploadPrefix) && !networkOffline()){
      void request('/attachments/cancel',{path:filePath}).catch(e=>setComposerError(formatAccessError(e),key));
    }
    deps.persistDrafts(true);
  }

  const pasteKey=signal('');
  const paste=createAttachmentPaste(request,busy,paths=>attachPaths(paths,pasteKey(),false),message=>setComposerError(message,pasteKey()));
  const {imagePreviews}=paste;
  const pasting=computed(()=>paste.pasting() && pasteKey()===currentDraftKey());
  function pasteFromEvent(event:PasteEvent){
    if(paste.pasting())return;
    pasteKey.set(draftKey());
    return paste.pasteFromEvent(event);
  }
  async function pickFiles(){
    if(picking() || busy() || isDisconnected())return;
    const key=draftKey(),root=activeRepo();
    const picker=new AbortController();
    const report=(status:string)=>{
      const current=pickers();
      if(current[key]?.controller===picker && current[key]?.status===status)return;
      pickers.set({...current,[key]:{controller:picker,status}});
    };
    batch(()=>{report('正在选择附件');setComposerError('',key);});
    let nextPaths:string[]|undefined;
    let nextPreviews:Record<string,string>|undefined;
    let nextError='';
    try{
      const res=await request<{paths:string[];previews?:Record<string,string>}>('/attachments/pick',(mobile || isRemotePeer)?{attached:draftAttachments()}:{},
        {signal:picker.signal,onUploadProgress:(index,total)=>report('正在上传附件 '+index+'/'+total)});
      if(!isClosed() && !picker.signal.aborted && repos().includes(root)){
        nextPaths=res.paths;
        nextPreviews=res.previews;
      }else if(mobile){
        Object.values(res.previews??{}).forEach(releasePreviewUrl);
        for(const path of res.paths)void request('/attachments/cancel',{path}).catch(()=>{});
      }
    }catch(err){
      if(!isClosed() && !picker.signal.aborted)nextError=formatAccessError(err);
    }finally{
      batch(()=>{
        if(nextPaths?.length){
          const hasInlinePreviews=!!nextPreviews && Object.keys(nextPreviews).length>0;
          if(hasInlinePreviews){
            for(const uri of Object.values(nextPreviews!)){
              if(uri.startsWith('blob:'))pickedOriginals.add(uri);
            }
            imagePreviews.set({...untracked(imagePreviews),...nextPreviews});
          }
          attachPaths(nextPaths,key,!hasInlinePreviews);
          if(mobile && hasInlinePreviews)pruneDraftPreviews();
          if(hasInlinePreviews && !mobile){
            for(const filePath of nextPaths){
              if(!nextPreviews![filePath] && isDraftImageAttachment(filePath))loadAttachmentPreview(filePath,true);
            }
          }
        }
        if(nextError)setComposerError(nextError,key);
        const current=pickers();
        if(current[key]?.controller===picker){
          const remaining={...current};
          delete remaining[key];
          pickers.set(remaining);
        }
      });
    }
  }
  function loadAttachmentPreview(filePath:string,force=false){
    if(isInlineImageDataUrl(filePath)){
      if(untracked(imagePreviews)[filePath]!==filePath){
        imagePreviews.set({...untracked(imagePreviews),[filePath]:filePath});
      }
      return;
    }
    const requestPath=canonicalAttachmentPath(filePath);
    if(mobile && !filePath.startsWith(mobileUploadPrefix) && !isReusableRepoFile(filePath) && !isBoardFilePath(requestPath))return;
    const reading=untracked(previewReads);
    if(!force && (untracked(imagePreviews)[filePath] || reading.includes(filePath)))return;
    const seq=(previewSeq.get(filePath)??0)+1;
    previewSeq.set(filePath,seq);
    if(!reading.includes(filePath))previewReads.set([...reading,filePath]);
    const scope=previewScope();
    void request<{mime:string;dataUrl:string}>('/attachments/preview',{path:requestPath,maxDimension:240,...scope}).then(res=>{
      if(isClosed() || previewSeq.get(filePath)!==seq || !referencedDraftPaths().has(filePath)){
        releasePreviewUrl(res.dataUrl);
        return;
      }
      const previous=untracked(imagePreviews)[filePath];
      if(previous && previous!==res.dataUrl && (res.dataUrl || force))releaseDraftPreview(previous);
      if(res.dataUrl){
        imagePreviews.set({...untracked(imagePreviews),[filePath]:res.dataUrl});
      }else if(force && untracked(imagePreviews)[filePath]){
        const next={...untracked(imagePreviews)};
        delete next[filePath];
        imagePreviews.set(next);
      }
    }).catch(()=>{
      if(isClosed() || previewSeq.get(filePath)!==seq || !force)return;
      if(untracked(imagePreviews)[filePath]){
        const next={...untracked(imagePreviews)};
        releaseDraftPreview(next[filePath]);
        delete next[filePath];
        imagePreviews.set(next);
      }
    }).finally(()=>{
      if(previewSeq.get(filePath)===seq){
        previewReads.update(paths=>paths.filter(path=>path!==filePath));
      }
    });
  }
  function loadMessagePreview(filePath:string,options?:{force?:boolean;root?:string;requirement?:string}){
    if(!filePath)return;
    if(isInlineImageDataUrl(filePath)){
      if(untracked(messagePreviews)[filePath]!==filePath){
        messagePreviews.set({...untracked(messagePreviews),[filePath]:filePath});
      }
      return;
    }
    if(isHttpUrl(filePath))return;
    const requestPath=canonicalAttachmentPath(filePath);
    if(!requestPath)return;
    const scope=previewScope(options,false);
    const cacheKey=messagePreviewCacheKey(filePath,scope);
    const reading=untracked(messagePreviewReads);
    if(reading.includes(cacheKey))return;
    if(!options?.force && (untracked(messagePreviews)[cacheKey] || untracked(messagePreviewErrors)[cacheKey]))return;
    const seq=(messagePreviewSeq.get(cacheKey)??0)+1;
    messagePreviewSeq.set(cacheKey,seq);
    batch(()=>{
      if(untracked(messagePreviewErrors)[cacheKey]){
        const nextErrors={...untracked(messagePreviewErrors)};
        delete nextErrors[cacheKey];
        messagePreviewErrors.set(nextErrors);
      }
      messagePreviewReads.set([...reading,cacheKey]);
    });
    void (async()=>{
      let dataUrl='';
      let errMsg='';
      try{
        const res=await request<{mime:string;dataUrl:string}>('/attachments/preview',{
          path:requestPath,
          maxDimension:360,
          ...scope
        });
        dataUrl=res?.dataUrl??'';
        if(!dataUrl)errMsg='图片预览不可用';
      }catch(err){
        errMsg=formatAccessError(err,'图片预览不可用');
      }
      const current=messagePreviewSeq.get(cacheKey)===seq;
      if(isClosed() || !current || !dataUrl){
        releasePreviewUrl(dataUrl);
        if(!isClosed() && current){
          batch(()=>{
            if(errMsg){
              messagePreviewErrors.set({...untracked(messagePreviewErrors),[cacheKey]:errMsg});
            }
            messagePreviewReads.update(paths=>paths.filter(path=>path!==cacheKey));
          });
        }
        return;
      }
      batch(()=>{
        const prev=untracked(messagePreviews);
        const next={...prev};
        if(next[cacheKey] && next[cacheKey]!==dataUrl)releasePreviewUrl(next[cacheKey]);
        delete next[cacheKey];
        next[cacheKey]=dataUrl;
        const keys=Object.keys(next);
        if(keys.length>128){
          const activeReading=new Set(untracked(messagePreviewReads));
          for(const oldKey of keys){
            if(Object.keys(next).length<=128)break;
            if(oldKey===cacheKey || activeReading.has(oldKey))continue;
            releasePreviewUrl(next[oldKey]);
            delete next[oldKey];
          }
        }
        messagePreviews.set(next);
        if(untracked(messagePreviewErrors)[cacheKey]){
          const nextErrors={...untracked(messagePreviewErrors)};
          delete nextErrors[cacheKey];
          messagePreviewErrors.set(nextErrors);
        }
        messagePreviewReads.update(paths=>paths.filter(path=>path!==cacheKey));
      });
    })();
  }
  async function loadFullImagePreview(
    filePath:string,
    signal?:AbortSignal,
    options?:{root?:string;requirement?:string}
  ):Promise<string|null>{
    if(isClosed() || signal?.aborted || !filePath)return null;
    if(isInlineImageDataUrl(filePath))return filePath;
    if(isHttpUrl(filePath))return filePath;
    const requestPath=canonicalAttachmentPath(filePath);
    if(!requestPath)return null;
    const local=untracked(imagePreviews)[filePath];
    if(pickedOriginals.has(local))return local;
    const reqSignal=signal?AbortSignal.any([signal,optionsLifetimeSignal]):optionsLifetimeSignal;
    const scope=previewScope(options);
    let res:{mime:string;dataUrl:string}|undefined;
    try{
      res=await request<{mime:string;dataUrl:string}>('/attachments/preview',{path:requestPath,...scope},{signal:reqSignal});
    }catch(err){
      if(isClosed() || reqSignal.aborted)return null;
      throw err;
    }
    const dataUrl=res?.dataUrl??'';
    if(isClosed() || reqSignal.aborted){
      releasePreviewUrl(dataUrl);
      return null;
    }
    if(dataUrl.startsWith('blob:')){
      let released=false;
      const release=()=>{
        if(released)return;
        released=true;
        fullPreviewReleases.delete(release);
        signal?.removeEventListener('abort',release);
        releasePreviewUrl(dataUrl);
      };
      fullPreviewReleases.add(release);
      if(signal)signal.addEventListener('abort',release,{once:true});
    }
    return dataUrl || null;
  }
  async function loadMediaPlayback(
    filePath:string,
    signal?:AbortSignal,
    options?:MediaPlaybackOptions
  ):Promise<MediaPlaybackResult|null>{
    if(isClosed() || signal?.aborted || !filePath)return null;
    if(isHttpUrl(filePath))return null;
    const requestPath=canonicalAttachmentPath(filePath);
    if(!requestPath)return null;
    const scope=previewScope(options);
    const cacheKey=filePath.startsWith(mobileUploadPrefix)
      ? filePath
      : isReusableRepoFile(filePath)
        ? requestPath
        : messagePreviewCacheKey(requestPath,scope);
    if(options?.force){
      deleteMediaPlaybackEntry(cacheKey);
    }else{
      const cached=mediaPlaybackCache.get(cacheKey);
      if(cached){
        mediaPlaybackCache.delete(cacheKey);
        mediaPlaybackCache.set(cacheKey,cached);
        return cached;
      }
    }
    const reqSignal=signal?AbortSignal.any([signal,optionsLifetimeSignal]):optionsLifetimeSignal;
    let res:MediaPlaybackResult|undefined;
    try{
      res=await request<MediaPlaybackResult>('/attachments/media',{path:requestPath,...scope},{signal:reqSignal});
    }catch(err){
      if(isClosed() || reqSignal.aborted)return null;
      throw err;
    }
    const url=typeof res?.url==='string'?res.url.trim():'';
    if(isClosed() || reqSignal.aborted){
      releasePreviewUrl(url);
      return null;
    }
    if(!url)return null;
    const resolved:MediaPlaybackResult={
      mime:typeof res?.mime==='string'?res.mime:'',
      url,
      ...(typeof res?.name==='string' && res.name?{name:res.name}:{}),
      ...(typeof res?.bytes==='number' && Number.isFinite(res.bytes) && res.bytes>=0?{bytes:res.bytes}:{})
    };
    if(canCacheMediaPlayback(resolved)){
      cacheMediaPlaybackEntry(cacheKey,resolved);
    }else{
      deleteMediaPlaybackEntry(cacheKey);
      trackEphemeralMediaUrl(resolved.url,signal);
    }
    return resolved;
  }

  const boardAttachments=createBoardAttachmentController({
    request,
    mobile,
    isRemotePeer,
    draftKey,
    boardPosts:sessionBoardPosts,
    selectedRequirement,
    disconnected:isDisconnected,
    readOnly,
    notify,
    draftAttachments,
    applyQuotedDraft:deps.applyQuotedDraft
  });

  effect(()=>{
    if(isClosed())return;
    const files=draftAttachments();
    if(!files.length || ((mobile || isRemotePeer) && isDisconnected()))return;
    const targets=files.filter(isDraftImageAttachment);
    if(!targets.length)return;
    queueMicrotask(()=>{
      if(isClosed())return;
      untracked(()=>{
        for(const filePath of targets){
          loadAttachmentPreview(filePath,false);
        }
      });
    });
  });

  function dispose(){
    paste.dispose();
    boardAttachments.dispose();
    for(const picker of Object.values(untracked(pickers)))picker.controller.abort();
    Object.values(untracked(imagePreviews)).forEach(releaseDraftPreview);
    Object.values(untracked(messagePreviews)).forEach(releasePreviewUrl);
    for(const release of Array.from(fullPreviewReleases))release();
    fullPreviewReleases.clear();
    for(const release of Array.from(ephemeralMediaReleases))release();
    ephemeralMediaReleases.clear();
    clearMediaPlaybackCache();
  }

  return {
    pickers,
    picking,
    pickStatus,
    cancelPick:()=>pickers()[draftKey()]?.controller.abort(),
    imagePreviews,
    messagePreviews,
    previewReads,
    messagePreviewReads,
    messagePreviewErrors,
    clearMessagePreviewErrors,
    clearScopedMessagePreviews,
    pruneDraftPreviews,
    updateMessagePreviewPaths,
    evictScopedMessagePreviewsForRoots,
    evictScopedMessagePreviewsForRequirements,
    pruneMessagePreviews,
    attachPaths,
    removeAttachment,
    pasting,
    pasteFromEvent,
    pickFiles,
    loadAttachmentPreview,
    messageAttachments,
    loadMessagePreview,
    loadFullImagePreview,
    loadMediaPlayback,
    boardAttachments,
    messagePreviewKey:(path:string,scope?:MessagePreviewScope)=>resolvePreviewKey(path,scope,true),
    messagePreview:(path:string,scope?:MessagePreviewScope)=>messagePreviews()[resolvePreviewKey(path,scope,true)],
    previewLoading:(path:string,scope?:MessagePreviewScope)=>previewReads().includes(path) || messagePreviewReads().includes(resolvePreviewKey(path,scope,true)),
    messagePreviewLoading:(path:string,scope?:MessagePreviewScope)=>messagePreviewReads().includes(resolvePreviewKey(path,scope,true)),
    messagePreviewError:(path:string,scope?:MessagePreviewScope)=>messagePreviewErrors()[resolvePreviewKey(path,scope,true)]??'',
    dispose
  };
}
