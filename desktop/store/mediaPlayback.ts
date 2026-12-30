import {AudioPlayer,batch,cleanup,computed,effect,keymap,linkedSignal,signal,untracked} from 'nsh';
import type {SliderValue} from 'nsh/base';
import {
  draftAttachmentBytes,draftAttachmentName,formatAttachmentBytes,
  isDraftAudioAttachment,isDraftImageAttachment,isDraftVideoAttachment,
  isImageFilename,mediaKindFor,mediaMimeForFilename,mobileUploadPrefix,repoFilePrefix,
  type MediaKind
} from '../../shared/chat';
import {formatAccessError} from '../../shared/request';
import type {
  MediaPlaybackResult,MessagePreviewScope,RepoMessageAttachment,RepoStore
} from './repoStore';

export type PreviewItemKind='image'|'audio'|'video';
export type PreviewImage={
  name:string;
  path:string;
  thumbnail?:string;
  root?:string;
  requirement?:string;
  kind?:PreviewItemKind;
  mime?:string;
  bytes?:number;
};
export type PreviewRequest={images:PreviewImage[];initialIndex:number};
export type OpenPreviewFn=(images:PreviewImage[],initialIndex:number)=>void;

export type DraftAttachmentKind='image'|'audio'|'video'|'file';
export type DraftAttachmentViewModel={
  path:string;
  name:string;
  hintPath:string;
  kind:DraftAttachmentKind;
  icon:'image'|'audio'|'video'|'file';
  preview?:string;
  extLabel:string;
  metaLabel:string;
  accessibilityLabel:string;
  removeLabel:string;
  removeHint:string;
};

export type MessageMediaCardModel={
  key:string;
  index:number;
  kind:MediaKind;
  item:RepoMessageAttachment;
  name:string;
  extLabel:string;
  metaLabel:string;
  accessibilityLabel:string;
};

export type AudioPlaybackStatus='idle'|'loading'|'playing'|'paused'|'ended'|'error'|'unavailable';
export type VideoPlaybackStatus='idle'|'loading'|'ready'|'error'|'unavailable';

const EXT_BY_MIME:Record<string,string>={
  'audio/mpeg':'MP3',
  'audio/mp3':'MP3',
  'audio/wav':'WAV',
  'audio/x-wav':'WAV',
  'audio/mp4':'M4A',
  'audio/m4a':'M4A',
  'audio/aac':'AAC',
  'audio/ogg':'OGG',
  'audio/opus':'OPUS',
  'audio/flac':'FLAC',
  'video/mp4':'MP4',
  'video/webm':'WEBM',
  'video/quicktime':'MOV',
  'video/x-matroska':'MKV'
};

type GlobalAudioHandle={
  id:number;
  pause:()=>void;
};

let activeGlobalAudio:GlobalAudioHandle|null=null;
let nextGlobalAudioId=1;

export function pauseGlobalAudioPlayback(exceptId?:number):void{
  const current=activeGlobalAudio;
  if(!current || (exceptId!==undefined && current.id===exceptId))return;
  activeGlobalAudio=null;
  try{current.pause();}catch{}
}

function claimGlobalAudio(id:number,pause:()=>void):void{
  pauseGlobalAudioPlayback(id);
  activeGlobalAudio={id,pause};
}

function releaseGlobalAudio(id:number):void{
  if(activeGlobalAudio?.id===id)activeGlobalAudio=null;
}

export function previewItemScope(item:PreviewImage|null|undefined):MessagePreviewScope|undefined{
  if(!item)return undefined;
  if(!item.root && item.requirement===undefined)return undefined;
  return {
    ...(item.root?{root:item.root}:{}),
    ...(item.requirement!==undefined?{requirement:item.requirement}:{})
  };
}

export function resolvePreviewItemKind(item:PreviewImage|null|undefined):PreviewItemKind{
  if(!item)return 'image';
  if(item.kind==='audio' || item.kind==='video' || item.kind==='image')return item.kind;
  const fromMeta=mediaKindFor(item.name,item.mime);
  if(fromMeta)return fromMeta;
  if(isDraftVideoAttachment(item.path))return 'video';
  if(isDraftAudioAttachment(item.path))return 'audio';
  return 'image';
}

export function isMediaPreviewRequest(request:PreviewRequest|null|undefined):request is PreviewRequest{
  if(!request || !request.images.length)return false;
  const idx=Math.max(0,Math.min(request.images.length-1,Math.trunc(request.initialIndex || 0)));
  return resolvePreviewItemKind(request.images[idx])!=='image';
}

export function isMessageVideoAttachment(
  item:Pick<RepoMessageAttachment,'name'|'mime'> & {path?:string}
):boolean{
  const kind=mediaKindFor(item.name,item.mime);
  if(kind==='video')return true;
  if(kind==='audio')return false;
  return !!item.path && isDraftVideoAttachment(item.path);
}

export function isMessageAudioAttachment(
  item:Pick<RepoMessageAttachment,'name'|'mime'> & {path?:string}
):boolean{
  const kind=mediaKindFor(item.name,item.mime);
  if(kind==='audio')return true;
  if(kind==='video')return false;
  return !!item.path && isDraftAudioAttachment(item.path);
}

export function messageAttachmentMediaKind(
  item:Pick<RepoMessageAttachment,'name'|'mime'> & {path?:string}
):MediaKind|null{
  if(isMessageVideoAttachment(item))return 'video';
  if(isMessageAudioAttachment(item))return 'audio';
  return null;
}

export function isMessageImageAttachment(
  item:Pick<RepoMessageAttachment,'name'|'mime'> & {path?:string}
):boolean{
  if(messageAttachmentMediaKind(item))return false;
  if(isImageFilename(item.name) || !!item.mime?.trim().toLowerCase().startsWith('image/'))return true;
  return !!item.path && isDraftImageAttachment(item.path);
}

export function partitionMessageAttachments(items:readonly RepoMessageAttachment[]):{
  images:RepoMessageAttachment[];
  videos:RepoMessageAttachment[];
  audios:RepoMessageAttachment[];
  files:RepoMessageAttachment[];
}{
  const images:RepoMessageAttachment[]=[];
  const videos:RepoMessageAttachment[]=[];
  const audios:RepoMessageAttachment[]=[];
  const files:RepoMessageAttachment[]=[];
  for(const item of items){
    const mediaKind=messageAttachmentMediaKind(item);
    if(mediaKind==='video')videos.push(item);
    else if(mediaKind==='audio')audios.push(item);
    else if(isMessageImageAttachment(item))images.push(item);
    else files.push(item);
  }
  return {images,videos,audios,files};
}

export function formatMediaDuration(seconds:number|null|undefined):string{
  if(seconds==null || !Number.isFinite(seconds) || seconds<0)return '--:--';
  const total=Math.floor(seconds);
  const hrs=Math.floor(total/3600);
  const mins=Math.floor((total%3600)/60);
  const secs=total%60;
  if(hrs>0){
    return `${hrs}:${String(mins).padStart(2,'0')}:${String(secs).padStart(2,'0')}`;
  }
  return `${mins}:${String(secs).padStart(2,'0')}`;
}

export function formatMediaExtLabel(name:string,mime?:string|null):string{
  const dot=name.lastIndexOf('.');
  if(dot>=0 && dot<name.length-1){
    const raw=name.slice(dot+1).trim();
    if(/^[a-z0-9]{2,5}$/i.test(raw))return raw.toUpperCase();
  }
  const lowerMime=mime?.trim().toLowerCase()??'';
  return EXT_BY_MIME[lowerMime]??'';
}

export function formatMediaMetaLabel(
  kind:MediaKind,
  name:string,
  bytes?:number|null,
  mime?:string|null
):string{
  const ext=formatMediaExtLabel(name,mime);
  const kindLabel=kind==='video'?'视频':'音频';
  const sizeLabel=typeof bytes==='number' && Number.isFinite(bytes) && bytes>0
    ? formatAttachmentBytes(bytes)
    : '';
  return [ext || kindLabel,sizeLabel].filter(Boolean).join(' · ');
}

export function classifyDraftAttachment(path:string,preview?:string):DraftAttachmentKind{
  if(isDraftVideoAttachment(path))return 'video';
  if(isDraftAudioAttachment(path))return 'audio';
  if(isDraftImageAttachment(path) || !!preview)return 'image';
  return 'file';
}

export function buildDraftAttachmentViewModel(
  path:string,
  preview?:string
):DraftAttachmentViewModel{
  const name=draftAttachmentName(path);
  const kind=classifyDraftAttachment(path,preview);
  const hintPath=path.startsWith(repoFilePrefix) || path.startsWith(mobileUploadPrefix)?name:path;
  const rawBytes=draftAttachmentBytes(path);
  const bytes=Number.isFinite(rawBytes) && rawBytes>0?rawBytes:undefined;
  const mime=mediaMimeForFilename(name);
  const extLabel=kind==='audio' || kind==='video'?formatMediaExtLabel(name,mime):'';
  const metaLabel=kind==='audio' || kind==='video'
    ? formatMediaMetaLabel(kind,name,bytes,mime)
    : '';
  const accessibilityLabel=kind==='image'
    ? '预览图片 '+name
    : kind==='video'
      ? '播放视频 '+name
      : kind==='audio'
        ? '播放音频 '+name
        : name;
  return {
    path,
    name,
    hintPath,
    kind,
    icon:kind,
    preview,
    extLabel,
    metaLabel,
    accessibilityLabel,
    removeLabel:'移除 '+name,
    removeHint:kind==='image'?'移除图片 '+name:'从草稿中移除 '+hintPath
  };
}

export function buildDraftPreviewRequest(
  files:readonly string[],
  previews:Record<string,string>,
  targetFile:string
):PreviewRequest|null{
  const targetKind=classifyDraftAttachment(targetFile,previews[targetFile]);
  if(targetKind==='file')return null;
  if(targetKind==='image'){
    const images:PreviewImage[]=files
      .filter(f=>classifyDraftAttachment(f,previews[f])==='image')
      .map(f=>({name:draftAttachmentName(f),path:f,thumbnail:previews[f],kind:'image'}));
    const initialIndex=images.findIndex(item=>item.path===targetFile);
    return initialIndex>=0?{images,initialIndex}:null;
  }
  const mediaItems:PreviewImage[]=[];
  for(const f of files){
    const kind=classifyDraftAttachment(f,previews[f]);
    if(kind!=='audio' && kind!=='video')continue;
    const name=draftAttachmentName(f);
    const rawBytes=draftAttachmentBytes(f);
    mediaItems.push({
      name,
      path:f,
      kind,
      mime:mediaMimeForFilename(name),
      bytes:Number.isFinite(rawBytes) && rawBytes>0?rawBytes:undefined
    });
  }
  const initialIndex=mediaItems.findIndex(item=>item.path===targetFile);
  return initialIndex>=0?{images:mediaItems,initialIndex}:null;
}

export function buildMessageMediaModels(
  items:readonly RepoMessageAttachment[],
  kind:MediaKind
):MessageMediaCardModel[]{
  return items.map((item,index)=>({
    key:`${item.path}\u0000${index}`,
    index,
    kind,
    item,
    name:item.name,
    extLabel:formatMediaExtLabel(item.name,item.mime) || (kind==='video'?'视频':'音频'),
    metaLabel:formatMediaMetaLabel(kind,item.name,item.bytes,item.mime),
    accessibilityLabel:(kind==='video'?'播放视频 ':'播放音频 ')+item.name
  }));
}

export function buildMessageImagePreviewRequest(
  images:readonly RepoMessageAttachment[],
  index:number,
  msgPreviews:Record<string,string>,
  draftPreviews:Record<string,string>
):PreviewRequest|null{
  if(index<0 || index>=images.length)return null;
  const previewImages:PreviewImage[]=images.map(a=>({
    name:a.name,
    path:a.path,
    thumbnail:msgPreviews[a.path]??draftPreviews[a.path],
    kind:'image'
  }));
  return {images:previewImages,initialIndex:index};
}

export function buildMessageMediaPreviewRequest(
  items:readonly RepoMessageAttachment[],
  index:number,
  kind:MediaKind,
  scope?:MessagePreviewScope
):PreviewRequest|null{
  if(index<0 || index>=items.length)return null;
  const previewItems:PreviewImage[]=items.map(a=>({
    name:a.name,
    path:a.path,
    kind,
    mime:a.mime,
    bytes:a.bytes,
    ...(scope?.root?{root:scope.root}:{}),
    ...(scope?.requirement!==undefined?{requirement:scope.requirement}:{})
  }));
  return {images:previewItems,initialIndex:index};
}

function readErrorCode(err:unknown):string{
  if(!err || typeof err!=='object')return '';
  const code=(err as {code?:unknown}).code;
  return typeof code==='string'?code:'';
}

function isPlatformUnavailableCode(code:string):boolean{
  return code==='ERR_FEATURE_UNAVAILABLE_ON_PLATFORM' || code==='unavailable';
}

export function formatAudioErrorMessage(err:unknown,fallback='音频播放失败'):string{
  const code=readErrorCode(err);
  if(code==='ERR_ACCESS_DENIED')return '缺少音频播放或文件读取权限';
  if(isPlatformUnavailableCode(code))return '当前平台暂不支持音频播放';
  if(code==='not-allowed')return '请点击播放按钮开始播放';
  if(code==='decode' || code==='not-supported')return '当前设备不支持该音频格式';
  if(code==='network')return '音频加载中断，请重试';
  if(err && typeof err==='object' && 'message' in err && typeof (err as {message?:unknown}).message==='string'){
    const raw=(err as {message:string}).message.trim();
    if(raw && !(err instanceof Error))return raw;
  }
  return formatAccessError(err,fallback);
}

export function formatVideoErrorMessage(err:unknown,fallback='视频播放失败'):string{
  const code=readErrorCode(err);
  if(code==='ERR_ACCESS_DENIED')return '缺少本地文件读取权限，无法播放视频';
  if(isPlatformUnavailableCode(code))return '当前平台暂不支持视频播放';
  if(err && typeof err==='object' && 'message' in err && typeof (err as {message?:unknown}).message==='string'){
    const raw=(err as {message:string}).message.trim();
    if(raw && !(err instanceof Error))return raw;
  }
  return formatAccessError(err,fallback);
}

function extractSliderNumber(value:SliderValue):number{
  const num=Array.isArray(value)?value[0]:value;
  return Number.isFinite(num)?num:0;
}

export type AudioPlaybackControllerOptions={
  repo:()=>RepoStore;
  path:()=>string;
  name:()=>string;
  scope?:()=>MessagePreviewScope|undefined;
  autoPlay?:()=>boolean;
};

export type AudioPlaybackController={
  readonly status:()=>AudioPlaybackStatus;
  readonly isPlaying:()=>boolean;
  readonly isLoading:()=>boolean;
  readonly isBuffering:()=>boolean;
  readonly isError:()=>boolean;
  readonly isUnavailable:()=>boolean;
  readonly errorMessage:()=>string;
  readonly currentTime:()=>number;
  readonly duration:()=>number;
  readonly canSeek:()=>boolean;
  readonly sliderMax:()=>number;
  readonly sliderValue:()=>number;
  readonly elapsedLabel:()=>string;
  readonly durationLabel:()=>string;
  readonly timeLabel:()=>string;
  readonly statusCaption:()=>string;
  readonly toggleIcon:()=>'play'|'pause';
  readonly toggleAccessibilityLabel:()=>string;
  readonly resolvedMeta:()=>MediaPlaybackResult|null;
  togglePlay:()=>void;
  pause:()=>void;
  retry:()=>void;
  onSeekChange:(value:SliderValue)=>void;
  onSeekEnd:(value:SliderValue)=>void;
  dispose:()=>void;
};

export function createAudioPlaybackController(
  options:AudioPlaybackControllerOptions
):AudioPlaybackController{
  const controllerId=nextGlobalAudioId++;
  const status=signal<AudioPlaybackStatus>('idle');
  const rawCurrentTime=signal(0);
  const duration=signal(0);
  const buffering=signal(false);
  const seeking=signal(false);
  const seekPreviewTime=signal<number|null>(null);
  const errorMessage=signal('');
  const hasPlayer=signal(false);
  const resolvedMeta=signal<MediaPlaybackResult|null>(null);

  let player:AudioPlayer|null=null;
  let unsubs:Array<()=>void>=[];
  let loadAbort:AbortController|null=null;
  let playerUrlAbort:AbortController|null=null;
  let opSeq=0;
  let playerSeq=0;
  let syncSeq=0;
  let disposed=false;
  let initialized=false;
  let lastBindingKey='';

  function disposePlayerOnly(){
    playerSeq++;
    for(const off of unsubs){
      try{off();}catch{}
    }
    unsubs=[];
    if(player){
      const old=player;
      player=null;
      try{old.dispose();}catch{}
    }
    if(playerUrlAbort){
      const ctrl=playerUrlAbort;
      playerUrlAbort=null;
      ctrl.abort();
    }
    if(!disposed)hasPlayer.set(false);
  }

  function abortInflightLoad(){
    if(loadAbort){
      const ctrl=loadAbort;
      loadAbort=null;
      ctrl.abort();
    }
  }

  function resetSignals(){
    if(disposed)return;
    batch(()=>{
      status.set('idle');
      rawCurrentTime.set(0);
      duration.set(0);
      buffering.set(false);
      seeking.set(false);
      seekPreviewTime.set(null);
      errorMessage.set('');
      hasPlayer.set(false);
      resolvedMeta.set(null);
    });
  }

  function pauseInternal(){
    opSeq++;
    abortInflightLoad();
    releaseGlobalAudio(controllerId);
    if(player){
      try{player.pause();}catch{}
    }
    if(disposed)return;
    batch(()=>{
      buffering.set(false);
      const cur=untracked(status);
      if(cur==='playing' || (cur==='loading' && player)){
        status.set('paused');
      }else if(cur==='loading'){
        status.set('idle');
      }
    });
  }

  function handlePlaybackFailure(expectedPlayerSeq:number,err:unknown){
    if(disposed || expectedPlayerSeq!==playerSeq)return;
    const code=readErrorCode(err);
    if(code==='not-allowed'){
      releaseGlobalAudio(controllerId);
      batch(()=>{
        const alreadyPaused=untracked(status)==='paused';
        buffering.set(false);
        seeking.set(false);
        seekPreviewTime.set(null);
        status.set('paused');
        if(!alreadyPaused){
          errorMessage.set('请点击播放按钮开始播放');
        }
      });
      return;
    }
    disposePlayerOnly();
    releaseGlobalAudio(controllerId);
    const nextStatus:AudioPlaybackStatus=isPlatformUnavailableCode(code)?'unavailable':'error';
    batch(()=>{
      buffering.set(false);
      seeking.set(false);
      seekPreviewTime.set(null);
      status.set(nextStatus);
      errorMessage.set(formatAudioErrorMessage(err,'音频播放失败'));
    });
  }

  async function startPlayback(force:boolean,fromAutoPlay=false){
    const targetPath=untracked(options.path);
    if(!targetPath || disposed)return;
    const myOp=++opSeq;
    claimGlobalAudio(controllerId,pauseInternal);
    abortInflightLoad();

    if(!force && player){
      const activePlayer=player;
      const myPlayerSeq=playerSeq;
      if(untracked(status)==='ended'){
        try{activePlayer.seek(0);}catch{}
        rawCurrentTime.set(0);
      }
      batch(()=>{
        errorMessage.set('');
        buffering.set(false);
      });
      try{
        await activePlayer.play();
        if(disposed || myOp!==opSeq || myPlayerSeq!==playerSeq)return;
        const knownDur=activePlayer.duration;
        batch(()=>{
          if(Number.isFinite(knownDur) && knownDur>0)duration.set(knownDur);
          buffering.set(false);
          errorMessage.set('');
          status.set('playing');
        });
      }catch(err){
        if(disposed || myOp!==opSeq || myPlayerSeq!==playerSeq)return;
        if(readErrorCode(err)==='not-allowed'){
          releaseGlobalAudio(controllerId);
          batch(()=>{
            buffering.set(false);
            status.set('paused');
            errorMessage.set(fromAutoPlay?'':'请点击播放按钮开始播放');
          });
          return;
        }
        handlePlaybackFailure(myPlayerSeq,err);
      }
      return;
    }

    disposePlayerOnly();
    batch(()=>{
      status.set('loading');
      buffering.set(false);
      seeking.set(false);
      seekPreviewTime.set(null);
      errorMessage.set('');
      rawCurrentTime.set(0);
      duration.set(0);
    });

    if(typeof AudioPlayer!=='function'){
      releaseGlobalAudio(controllerId);
      if(!disposed && myOp===opSeq){
        batch(()=>{
          status.set('unavailable');
          errorMessage.set('当前环境暂不支持音频播放');
        });
      }
      return;
    }

    if(typeof AudioPlayer.available==='function'){
      const ok=await AudioPlayer.available().catch(()=>false);
      if(disposed || myOp!==opSeq)return;
      if(!ok){
        releaseGlobalAudio(controllerId);
        batch(()=>{
          status.set('unavailable');
          errorMessage.set('当前平台暂不支持音频播放');
        });
        return;
      }
    }

    const abort=new AbortController();
    loadAbort=abort;
    const scope=untracked(()=>options.scope?.());
    let media:MediaPlaybackResult|null=null;
    try{
      media=await untracked(options.repo).loadMediaPlayback(
        targetPath,
        abort.signal,
        {
          ...(scope??{}),
          ...(force?{force:true}:{})
        }
      );
    }catch(err){
      if(loadAbort===abort)loadAbort=null;
      if(disposed || myOp!==opSeq || abort.signal.aborted)return;
      releaseGlobalAudio(controllerId);
      batch(()=>{
        buffering.set(false);
        status.set('error');
        errorMessage.set(formatAudioErrorMessage(err,'音频加载失败'));
      });
      return;
    }
    if(loadAbort===abort)loadAbort=null;
    if(disposed || myOp!==opSeq || abort.signal.aborted){
      abort.abort();
      return;
    }

    if(!media || !media.url){
      abort.abort();
      releaseGlobalAudio(controllerId);
      batch(()=>{
        buffering.set(false);
        status.set('unavailable');
        errorMessage.set('当前环境暂不支持音频播放');
      });
      return;
    }
    resolvedMeta.set(media);

    let instance:AudioPlayer;
    try{
      instance=new AudioPlayer(media.url);
    }catch(err){
      abort.abort();
      releaseGlobalAudio(controllerId);
      const code=readErrorCode(err);
      batch(()=>{
        buffering.set(false);
        status.set(isPlatformUnavailableCode(code)?'unavailable':'error');
        errorMessage.set(formatAudioErrorMessage(err,'音频播放失败'));
      });
      return;
    }

    const myPlayerSeq=++playerSeq;
    player=instance;
    playerUrlAbort=abort;
    hasPlayer.set(true);
    unsubs=[
      instance.on('load',ev=>{
        if(disposed || myPlayerSeq!==playerSeq)return;
        if(Number.isFinite(ev.duration) && ev.duration>0)duration.set(ev.duration);
      }),
      instance.on('progress',ev=>{
        if(disposed || myPlayerSeq!==playerSeq)return;
        batch(()=>{
          if(Number.isFinite(ev.duration) && ev.duration>0)duration.set(ev.duration);
          if(!untracked(seeking) && Number.isFinite(ev.currentTime) && ev.currentTime>=0){
            rawCurrentTime.set(ev.currentTime);
          }
        });
      }),
      instance.on('buffer',ev=>{
        if(disposed || myPlayerSeq!==playerSeq)return;
        buffering.set(!!ev.buffering);
      }),
      instance.on('end',()=>{
        if(disposed || myPlayerSeq!==playerSeq)return;
        releaseGlobalAudio(controllerId);
        batch(()=>{
          buffering.set(false);
          seeking.set(false);
          seekPreviewTime.set(null);
          status.set('ended');
          const dur=untracked(duration);
          if(dur>0)rawCurrentTime.set(dur);
        });
      }),
      instance.on('error',ev=>{
        handlePlaybackFailure(myPlayerSeq,ev);
      })
    ];

    try{
      await instance.play();
      if(disposed || myOp!==opSeq || myPlayerSeq!==playerSeq)return;
      const knownDur=instance.duration;
      batch(()=>{
        if(Number.isFinite(knownDur) && knownDur>0)duration.set(knownDur);
        buffering.set(false);
        errorMessage.set('');
        status.set('playing');
      });
    }catch(err){
      if(disposed || myOp!==opSeq || myPlayerSeq!==playerSeq)return;
      if(readErrorCode(err)==='not-allowed'){
        releaseGlobalAudio(controllerId);
        batch(()=>{
          buffering.set(false);
          status.set('paused');
          errorMessage.set(fromAutoPlay?'':'请点击播放按钮开始播放');
        });
        return;
      }
      handlePlaybackFailure(myPlayerSeq,err);
    }
  }

  effect(()=>{
    const nextPath=options.path();
    const nextScope=options.scope?.();
    const auto=!!options.autoPlay?.();
    const key=`${nextPath}\0${nextScope?.root??''}\0${nextScope?.requirement??''}\0${auto?1:0}`;
    if(key===lastBindingKey)return;
    lastBindingKey=key;
    const wasInitialized=initialized;
    initialized=true;
    if(wasInitialized){
      opSeq++;
      abortInflightLoad();
      disposePlayerOnly();
      releaseGlobalAudio(controllerId);
    }
    if(wasInitialized || (nextPath && auto)){
      const seq=++syncSeq;
      queueMicrotask(()=>{
        if(disposed || seq!==syncSeq)return;
        if(wasInitialized)resetSignals();
        if(nextPath && auto){
          void startPlayback(false,true);
        }
      });
    }
  });

  function dispose(){
    if(disposed)return;
    disposed=true;
    opSeq++;
    syncSeq++;
    abortInflightLoad();
    disposePlayerOnly();
    releaseGlobalAudio(controllerId);
  }
  cleanup(dispose);

  function clampSeek(raw:SliderValue):number{
    const max=untracked(duration);
    if(max<=0)return 0;
    const sec=extractSliderNumber(raw);
    return Math.max(0,Math.min(max,sec));
  }

  function onSeekChange(value:SliderValue){
    if(!player || untracked(duration)<=0)return;
    const clamped=clampSeek(value);
    batch(()=>{
      seeking.set(true);
      seekPreviewTime.set(clamped);
    });
  }

  function onSeekEnd(value:SliderValue){
    const clamped=clampSeek(value);
    batch(()=>{
      seeking.set(false);
      seekPreviewTime.set(null);
      if(player && untracked(duration)>0){
        rawCurrentTime.set(clamped);
        if(untracked(status)==='ended' && clamped<untracked(duration)){
          status.set('paused');
        }
      }
    });
    if(player && untracked(duration)>0){
      try{player.seek(clamped);}catch{}
    }
  }

  function togglePlay(){
    const cur=untracked(status);
    if(cur==='playing' || cur==='loading'){
      pauseInternal();
      return;
    }
    const force=cur==='error' || cur==='unavailable';
    void startPlayback(force,false);
  }

  function retry(){
    void startPlayback(true,false);
  }

  const currentTime=computed(()=>seekPreviewTime()??rawCurrentTime());
  const isPlaying=computed(()=>status()==='playing');
  const isLoading=computed(()=>status()==='loading');
  const isBuffering=computed(()=>buffering() && status()==='playing');
  const isError=computed(()=>status()==='error');
  const isUnavailable=computed(()=>status()==='unavailable');
  const canSeek=computed(()=>{
    const st=status();
    return hasPlayer() && duration()>0 && st!=='loading' && st!=='error' && st!=='unavailable';
  });
  const sliderMax=computed(()=>{
    const dur=duration();
    return dur>0?dur:1;
  });
  const sliderValue=computed(()=>{
    if(!canSeek())return 0;
    return Math.max(0,Math.min(duration(),currentTime()));
  });
  const elapsedLabel=computed(()=>formatMediaDuration(currentTime()));
  const durationLabel=computed(()=>duration()>0?formatMediaDuration(duration()):'--:--');
  const timeLabel=computed(()=>{
    const dur=duration();
    return dur>0?`${elapsedLabel()} / ${durationLabel()}`:elapsedLabel();
  });
  const statusCaption=computed(()=>{
    const st=status();
    if(st==='loading')return '加载中...';
    if(isBuffering())return '缓冲中...';
    if(st==='ended')return '已播完';
    return '';
  });
  const toggleIcon=computed<'play'|'pause'>(()=>status()==='playing'?'pause':'play');
  const toggleAccessibilityLabel=computed(()=>{
    const name=options.name();
    const st=status();
    if(st==='playing')return '暂停 '+name;
    if(st==='loading')return '取消加载 '+name;
    if(st==='ended')return '重新播放 '+name;
    return '播放 '+name;
  });

  return {
    status,
    isPlaying,
    isLoading,
    isBuffering,
    isError,
    isUnavailable,
    errorMessage,
    currentTime,
    duration,
    canSeek,
    sliderMax,
    sliderValue,
    elapsedLabel,
    durationLabel,
    timeLabel,
    statusCaption,
    toggleIcon,
    toggleAccessibilityLabel,
    resolvedMeta,
    togglePlay,
    pause:pauseInternal,
    retry,
    onSeekChange,
    onSeekEnd,
    dispose
  };
}

export type DialogMediaControllerOptions={
  repo:()=>RepoStore;
  request:()=>PreviewRequest|null;
  onClose:()=>void;
};

export type DialogMediaController={
  readonly items:()=>PreviewImage[];
  readonly isOpen:()=>boolean;
  readonly activeIndex:()=>number;
  readonly currentItem:()=>PreviewImage|null;
  readonly currentKind:()=>MediaKind|null;
  readonly isVideo:()=>boolean;
  readonly isAudio:()=>boolean;
  readonly hasMultiple:()=>boolean;
  readonly canPrev:()=>boolean;
  readonly canNext:()=>boolean;
  readonly counterLabel:()=>string;
  readonly title:()=>string;
  readonly metaLabel:()=>string;
  readonly audioSubtitle:()=>string;
  readonly videoStatus:()=>VideoPlaybackStatus;
  readonly videoUrl:()=>string|null;
  readonly videoError:()=>string;
  readonly videoBuffering:()=>boolean;
  readonly videoDurationLabel:()=>string;
  readonly audio:AudioPlaybackController;
  step:(delta:number)=>void;
  retryVideo:()=>void;
  onVideoLoadStart:()=>void;
  onVideoLoad:(e:{duration:number;size:{width:number;height:number}})=>void;
  onVideoBuffer:(e:{isBuffering:boolean})=>void;
  onVideoError:(e:{message:string;code?:string})=>void;
};

export function createDialogMediaController(
  options:DialogMediaControllerOptions
):DialogMediaController{
  const items=computed<PreviewImage[]>(()=>{
    const req=options.request();
    return isMediaPreviewRequest(req)?req!.images:[];
  });
  const isOpen=computed(()=>items().length>0);
  const activeIndex=linkedSignal<number>(()=>{
    const req=options.request();
    if(!isMediaPreviewRequest(req))return 0;
    return Math.max(0,Math.min(req!.images.length-1,Math.trunc(req!.initialIndex || 0)));
  });
  const currentItem=computed<PreviewImage|null>(()=>{
    const list=items();
    if(!list.length)return null;
    const idx=Math.max(0,Math.min(list.length-1,activeIndex()));
    return list[idx]??null;
  });
  const currentKind=computed<MediaKind|null>(()=>{
    const item=currentItem();
    if(!item)return null;
    const kind=resolvePreviewItemKind(item);
    return kind==='image'?null:kind;
  });
  const isVideo=computed(()=>currentKind()==='video');
  const isAudio=computed(()=>currentKind()==='audio');
  const hasMultiple=computed(()=>items().length>1);
  const canPrev=computed(()=>activeIndex()>0);
  const canNext=computed(()=>activeIndex()+1<items().length);
  const counterLabel=computed(()=>`${activeIndex()+1} / ${items().length}`);

  const videoReloadTick=signal(0);
  const videoStatus=signal<VideoPlaybackStatus>('idle');
  const videoUrl=signal<string|null>(null);
  const videoError=signal('');
  const videoBuffering=signal(false);
  const videoDuration=signal(0);
  const videoMeta=signal<MediaPlaybackResult|null>(null);

  let videoSeq=0;
  let activeVideoAbort:AbortController|null=null;
  let videoForceNext=false;
  let disposed=false;

  const audio=createAudioPlaybackController({
    repo:options.repo,
    path:()=>isAudio()?(currentItem()?.path??''):'',
    name:()=>currentItem()?.name??'',
    scope:()=>previewItemScope(currentItem()),
    autoPlay:()=>isAudio()
  });

  function step(delta:number){
    const list=untracked(items);
    if(list.length<=1)return;
    const next=Math.max(0,Math.min(list.length-1,untracked(activeIndex)+delta));
    if(next!==untracked(activeIndex)){
      pauseGlobalAudioPlayback();
      activeIndex.set(next);
    }
  }

  effect(()=>{
    if(!isOpen() || !hasMultiple() || options.repo().mobile)return;
    return keymap.bind({
      left:()=>step(-1),
      right:()=>step(1)
    },{when:'always'});
  });

  effect(()=>{
    const item=currentItem();
    const kind=currentKind();
    const repo=options.repo();
    void videoReloadTick();

    const seq=++videoSeq;
    if(activeVideoAbort){
      activeVideoAbort.abort();
      activeVideoAbort=null;
    }

    if(!item || kind!=='video'){
      queueMicrotask(()=>{
        if(disposed || seq!==videoSeq)return;
        batch(()=>{
          videoStatus.set('idle');
          videoUrl.set(null);
          videoError.set('');
          videoBuffering.set(false);
          videoDuration.set(0);
          videoMeta.set(null);
        });
      });
      return;
    }

    pauseGlobalAudioPlayback();
    const force=videoForceNext;
    videoForceNext=false;
    const controller=new AbortController();
    activeVideoAbort=controller;
    const scope=previewItemScope(item);

    queueMicrotask(()=>{
      if(disposed || seq!==videoSeq || controller.signal.aborted)return;
      batch(()=>{
        videoStatus.set('loading');
        videoUrl.set(null);
        videoError.set('');
        videoBuffering.set(false);
        videoDuration.set(0);
        videoMeta.set(null);
      });
      void repo.loadMediaPlayback(item.path,controller.signal,{
        ...(scope??{}),
        ...(force?{force:true}:{})
      }).then(res=>{
        if(disposed || seq!==videoSeq || controller.signal.aborted)return;
        if(!res || !res.url){
          if(activeVideoAbort===controller)activeVideoAbort=null;
          controller.abort();
          batch(()=>{
            videoStatus.set('unavailable');
            videoUrl.set(null);
            videoError.set('当前环境暂不支持视频播放');
          });
          return;
        }
        batch(()=>{
          videoMeta.set(res);
          videoUrl.set(res.url);
          videoStatus.set('ready');
          videoError.set('');
        });
      }).catch(err=>{
        if(disposed || seq!==videoSeq || controller.signal.aborted)return;
        if(activeVideoAbort===controller)activeVideoAbort=null;
        controller.abort();
        batch(()=>{
          videoStatus.set('error');
          videoUrl.set(null);
          videoBuffering.set(false);
          videoError.set(formatVideoErrorMessage(err,'视频加载失败'));
        });
      });
    });

    return ()=>{
      if(activeVideoAbort===controller)activeVideoAbort=null;
      controller.abort();
    };
  });

  cleanup(()=>{
    disposed=true;
    videoSeq++;
    activeVideoAbort?.abort();
    activeVideoAbort=null;
  });

  function retryVideo(){
    videoForceNext=true;
    videoReloadTick.update(n=>n+1);
  }

  function onVideoLoadStart(){
    if(!disposed)videoBuffering.set(true);
  }

  function onVideoLoad(e:{duration:number;size:{width:number;height:number}}){
    if(disposed)return;
    batch(()=>{
      videoBuffering.set(false);
      if(Number.isFinite(e.duration) && e.duration>0)videoDuration.set(e.duration);
    });
  }

  function onVideoBuffer(e:{isBuffering:boolean}){
    if(!disposed)videoBuffering.set(!!e.isBuffering);
  }

  function onVideoError(e:{message:string;code?:string}){
    if(disposed)return;
    activeVideoAbort?.abort();
    activeVideoAbort=null;
    batch(()=>{
      videoBuffering.set(false);
      videoUrl.set(null);
      videoStatus.set(isPlatformUnavailableCode(e.code??'')?'unavailable':'error');
      videoError.set(formatVideoErrorMessage(e,'视频播放失败'));
    });
  }

  const title=computed(()=>{
    const item=currentItem();
    if(item?.name)return item.name;
    return isVideo()?'视频播放':'音频播放';
  });
  const metaLabel=computed(()=>{
    const item=currentItem();
    const kind=currentKind();
    if(!item || !kind)return '';
    const resolved=kind==='video'?videoMeta():audio.resolvedMeta();
    const bytes=resolved?.bytes??item.bytes;
    const mime=resolved?.mime || item.mime;
    return formatMediaMetaLabel(kind,item.name,bytes,mime);
  });
  const audioSubtitle=computed(()=>[metaLabel(),audio.statusCaption()].filter(Boolean).join(' · '));
  const videoDurationLabel=computed(()=>videoDuration()>0?formatMediaDuration(videoDuration()):'');

  return {
    items,
    isOpen,
    activeIndex,
    currentItem,
    currentKind,
    isVideo,
    isAudio,
    hasMultiple,
    canPrev,
    canNext,
    counterLabel,
    title,
    metaLabel,
    audioSubtitle,
    videoStatus,
    videoUrl,
    videoError,
    videoBuffering,
    videoDurationLabel,
    audio,
    step,
    retryVideo,
    onVideoLoadStart,
    onVideoLoad,
    onVideoBuffer,
    onVideoError
  };
}

export type WorkbenchPreviewState={
  readonly request:()=>PreviewRequest|null;
  openPreview:OpenPreviewFn;
  closePreview:()=>void;
};

export function createWorkbenchPreviewState(options:{
  activeRepo:()=>string;
  requirement:()=>string;
  onMobilePreviewChange?:(open:boolean)=>void;
}):WorkbenchPreviewState{
  const request=linkedSignal<PreviewRequest|null>(()=>{
    void options.activeRepo();
    void options.requirement();
    return null;
  });

  let lastNavKey=untracked(()=>`${options.activeRepo()}\0${options.requirement()}`);
  let mobilePreviewNotified=false;
  effect(()=>{
    const key=`${options.activeRepo()}\0${options.requirement()}`;
    if(key===lastNavKey)return;
    lastNavKey=key;
    pauseGlobalAudioPlayback();
    if(mobilePreviewNotified){
      mobilePreviewNotified=false;
      options.onMobilePreviewChange?.(false);
    }
  });

  cleanup(()=>{
    pauseGlobalAudioPlayback();
  });

  function openPreview(images:PreviewImage[],initialIndex:number){
    if(!images.length)return;
    const clamped=Math.max(0,Math.min(images.length-1,Math.trunc(initialIndex || 0)));
    const next:PreviewRequest={images:images.slice(),initialIndex:clamped};
    if(isMediaPreviewRequest(next))pauseGlobalAudioPlayback();
    mobilePreviewNotified=true;
    batch(()=>{
      request.set(next);
      options.onMobilePreviewChange?.(true);
    });
  }

  function closePreview(){
    const current=untracked(request);
    if(isMediaPreviewRequest(current))pauseGlobalAudioPlayback();
    mobilePreviewNotified=false;
    batch(()=>{
      request.set(null);
      options.onMobilePreviewChange?.(false);
    });
  }

  return {
    request,
    openPreview,
    closePreview
  };
}
